//! OS process-group launching (`proc://` and `stdio://`) and exit watching for `Spawn`.

use super::launch::validate_non_flag_path;
use super::routing::write_stdio_event;
use super::types::{ChildExitInfo, ChildSpec, SpawnConfig};
use super::{ActiveRuntime, ManagedEntry, SpawnHandle, EVENT_AGENT_MESSAGE};
use crate::process::{
    describe_exit, read_log_tail, spawn_process_group, ProcessChild, ProcessSpec,
    DEFAULT_LOG_TAIL_BYTES, DEFAULT_LOG_TAIL_LINES, ENV_STORE_ADMIN_TOKEN, ENV_STORE_AUTH_TOKEN,
};
use impromptu_core::config::{
    render_config_toml, state_dir, try_load_config, write_file_atomic_mode,
};
use impromptu_core::{lock_or_recover, Event};
use impromptu_turn::allows_tool_patterns;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CHILD_OVERLAY_CONFIG_NAME: &str = "child.config.toml";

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
    spec: ChildSpec,
    shutdown: tokio_util::sync::CancellationToken,
}

impl SpawnHandle {
    pub(super) async fn launch_process(
        &self,
        cfg: &SpawnConfig,
        spec: &ChildSpec,
        child_depth: u32,
        ov: ProcessOverrides<'_>,
    ) -> Result<(Option<u32>, String), String> {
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
        } = ov;
        let effective_cwd = spec.cwd.clone().or(hook_cwd).unwrap_or_else(|| cfg.cwd.clone());
        validate_non_flag_path("child cwd", &effective_cwd)?;
        if !effective_cwd.exists() {
            return Err(format!("child cwd '{}' does not exist", effective_cwd.display()));
        }

        let mut env = build_child_process_env(cfg, spec, hook_env, ext_env);
        let child_state_dir = cfg.state_dir.as_ref().map(|dir| dir.join(&spec.principal));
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
            None => build_process_command(
                cfg,
                spec,
                &ext_args,
                child_state_dir.as_deref(),
                host_configured,
                &trusted_plugins,
            )?,
        };
        if let Some(target) = extracted_store_target {
            env.entry("IMP_STORE_TARGET".into()).or_insert(target);
        }
        let log_path = child_state_dir.as_ref().map(|csd| csd.join("agent.stderr.log"));

        let pspec = ProcessSpec {
            program,
            args,
            cwd: effective_cwd,
            env,
            parent_id: cfg.self_principal.clone(),
            child_depth,
            log_path: log_path.clone(),
            pipe_stdin,
            survive_parent_shutdown: spec.detach_on_shutdown && !pipe_stdin,
        };
        let mut child = spawn_process_group(&pspec)?;
        let mut child_stdin = child.take_stdin();
        if pipe_stdin {
            if let (Some(ref mut sin), Some(ref prompt)) = (&mut child_stdin, &spec.prompt) {
                let init_ev = Event::new(
                    EVENT_AGENT_MESSAGE,
                    json!({
                        "from": cfg.self_principal,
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
                },
            },
        );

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
            spec: spec.clone(),
            shutdown: cfg.shutdown.clone(),
        });

        Ok((Some(pid), endpoint))
    }

    fn spawn_process_exit_watcher(&self, w: ProcessWatcherArgs) {
        let handle = self.clone();
        tokio::spawn(async move {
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
            {
                let mut g = lock_or_recover(&handle.shared.active);
                let same = matches!(
                    g.get(&w.principal).map(|e| &e.runtime),
                    Some(ActiveRuntime::Process { pid: cur_pid, .. }) if *cur_pid == w.pid
                );
                if same {
                    g.remove(&w.principal);
                }
            }
            let (exit_code, summary, clean) = describe_exit(status);
            if w.suppress_exit_hook.load(Ordering::Acquire) {
                return;
            }
            let log_tail = w
                .log_path
                .as_deref()
                .and_then(|lp| read_log_tail(lp, DEFAULT_LOG_TAIL_BYTES, DEFAULT_LOG_TAIL_LINES));
            handle
                .finalize_exit(ChildExitInfo {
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
                })
                .await;
        });
    }
}

fn build_child_process_env(
    cfg: &SpawnConfig,
    spec: &ChildSpec,
    hook_env: BTreeMap<String, String>,
    ext_env: BTreeMap<String, String>,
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
    // `IMP_FORK_PREFIX_PATH` may only be injected by host-only `BeforeSpawnPatch` (`ext_env`).
    env.remove(crate::process::ENV_FORK_PREFIX_PATH);
    for (k, v) in ext_env {
        env.insert(k, v);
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
        if arg == "--store" {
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
        } else if let Some(val) = arg.strip_prefix("--store=") {
            if store_arg_has_embedded_password(val, 0) {
                extracted = Some(val.to_string());
            } else {
                out.push(arg);
            }
        } else if arg == "--stores" {
            if let Some(val) = iter.next() {
                let rhs = val.split_once('=').map_or(val.as_str(), |(_, r)| r);
                if store_arg_has_embedded_password(rhs, 0) {
                    return Err(
                        "refusing to pass --stores URI with embedded password in child argv (configure via environment instead)"
                            .into(),
                    );
                }
                out.push(arg);
                out.push(val);
            } else {
                out.push(arg);
            }
        } else if let Some(val) = arg.strip_prefix("--stores=") {
            let rhs = val.split_once('=').map_or(val, |(_, r)| r);
            if store_arg_has_embedded_password(rhs, 0) {
                return Err(
                    "refusing to pass --stores URI with embedded password in child argv (configure via environment instead)"
                        .into(),
                );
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
    effort: Option<impromptu_turn::ReasoningEffort>,
    token_job: Option<impromptu_turn::TokenJob>,
    allowed_peers: Option<&'a [String]>,
    host_configured: bool,
}

/// Materializes a per-child `0600` TOML overlay config so `proc://` `imp` spawns carry
/// `system_prompt`, multi-entry `skills`, `tools` allowlists, and operator-configured `plugins`
/// via a single `--config <path>` (real `imp` has no `--system`/`--tools` flags and accepts
/// `--skills` at most once).
fn write_child_overlay_config(inp: ChildOverlayInput<'_>) -> Result<PathBuf, String> {
    let (mut root_val, base_dir) = if let Some(p) = inp.explicit_base_cfg {
        (try_load_config::<Value>(p)?, p.parent().map(Path::to_path_buf))
    } else if let Some(p) = inp.default_base_cfg.filter(|p| p.exists()) {
        (try_load_config::<Value>(p)?, p.parent().map(Path::to_path_buf))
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
            .map(impromptu_turn::ReasoningEffort::parse)
            .transpose()?;
        let turn_tbl = ensure_object(root, "turn", "turn")?;
        let clamped_effort = if let Some(ef) = inp.effort {
            let base_turn_ef = turn_tbl
                .get("effort")
                .and_then(Value::as_str)
                .map(impromptu_turn::ReasoningEffort::parse)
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

    let rendered = render_config_toml(&root_val)?;
    let overlay_dir = match inp.child_state_dir {
        Some(dir) => dir.to_path_buf(),
        None => state_dir().join("agents").join(inp.principal),
    };
    let overlay_path = overlay_dir.join(CHILD_OVERLAY_CONFIG_NAME);
    write_file_atomic_mode(&overlay_path, rendered.as_bytes(), true)?;
    Ok(overlay_path)
}

fn build_process_command(
    cfg: &SpawnConfig,
    spec: &ChildSpec,
    ext_args: &[String],
    child_state_dir: Option<&Path>,
    host_configured: bool,
    trusted_plugins: &[String],
) -> Result<(PathBuf, Vec<String>, Option<String>), String> {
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

    let sys = spec.system_prompt.as_deref().filter(|s| !s.trim().is_empty());
    let skills = clean_non_empty(spec.skills.as_deref());
    let tools = clean_non_empty(spec.tools.as_deref());
    let plugins: Vec<String> = trusted_plugins
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let single_cli_skill = sys.is_none()
        && tools.is_empty()
        && plugins.is_empty()
        && spec.effort.is_none()
        && spec.token_job.is_none()
        && spec.allowed_peers.is_none()
        && skills.len() == 1
        && child_state_dir.is_none();
    let needs_overlay = !single_cli_skill
        && (sys.is_some()
            || !skills.is_empty()
            || !tools.is_empty()
            || !plugins.is_empty()
            || spec.effort.is_some()
            || spec.token_job.is_some()
            || spec.allowed_peers.is_some());

    let mut args = vec!["--principal".into(), spec.principal.clone()];
    if let Some(ref role) = spec.role {
        args.extend(["--role".into(), role.clone()]);
    }
    if needs_overlay {
        let (def_cfg, def_rest) = strip_config_args(&cfg.default_process_args)?;
        let (ext_cfg, ext_rest) = strip_config_args(ext_args)?;
        let (spec_cfg, spec_rest) = strip_config_args(&spec.extra_args)?;
        let explicit_base = spec_cfg.or(ext_cfg).or(def_cfg);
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
        })?;
        args.extend(["--config".into(), overlay_path.to_string_lossy().into_owned()]);
        args.extend(def_rest);
        args.extend(ext_rest);
        args.extend(spec_rest);
    } else {
        let has_config_override = spec
            .extra_args
            .iter()
            .chain(ext_args.iter())
            .chain(cfg.default_process_args.iter())
            .any(|a| a == "--config" || a.starts_with("--config="));
        if !has_config_override {
            if let Some(ref cp) = cfg.config_path {
                args.extend(["--config".into(), cp.to_string_lossy().into_owned()]);
            }
        }
        args.extend(cfg.default_process_args.iter().cloned());
        args.extend(ext_args.iter().cloned());
        args.extend(spec.extra_args.iter().cloned());
    }
    if let Some(ref model) = spec.model {
        args.extend(["--model".into(), model.clone()]);
    }
    if single_cli_skill {
        args.extend(["--skills".into(), skills[0].clone()]);
    }
    args.push("run".into());
    let keep_alive = spec.keep_alive.unwrap_or(cfg.persistent);
    if keep_alive {
        args.push("--keep-alive".into());
    }
    if let Some(ref p) = spec.prompt {
        args.extend(["-p".into(), p.clone()]);
    }
    let (args, extracted_store_target) = strip_credentialed_store_args(args)?;
    Ok((cfg.imp_binary.clone(), args, extracted_store_target))
}
