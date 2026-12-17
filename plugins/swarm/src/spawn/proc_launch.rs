//! OS process-group launching (`proc://` and `stdio://`) and exit watching for `Spawn`.

use super::launch::validate_non_flag_path;
use super::routing::write_stdio_event;
use super::types::{ChildExitInfo, ChildSpec, SpawnConfig};
use super::{ActiveRuntime, ManagedEntry, SpawnHandle, EVENT_AGENT_MESSAGE};
use crate::process::{
    describe_exit, read_log_tail, spawn_process_group, ProcessChild, ProcessSpec,
    DEFAULT_LOG_TAIL_BYTES, DEFAULT_LOG_TAIL_LINES, ENV_STORE_ADMIN_TOKEN, ENV_STORE_AUTH_TOKEN,
};
use impromptu_core::{lock_or_recover, Event};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(super) struct ProcessOverrides<'a> {
    pub(super) scheme: &'a str,
    pub(super) endpoint: String,
    pub(super) stdio_cmd: Option<(PathBuf, Vec<String>)>,
    pub(super) hook_env: BTreeMap<String, String>,
    pub(super) hook_cwd: Option<PathBuf>,
    pub(super) ext_env: BTreeMap<String, String>,
    pub(super) ext_args: Vec<String>,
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
        } = ov;
        let effective_cwd = spec
            .cwd
            .clone()
            .or(hook_cwd)
            .unwrap_or_else(|| cfg.cwd.clone());
        validate_non_flag_path("child cwd", &effective_cwd)?;
        if !effective_cwd.exists() {
            return Err(format!("child cwd '{}' does not exist", effective_cwd.display()));
        }

        let mut env = build_child_process_env(cfg, spec, hook_env, ext_env);
        let pipe_stdin = stdio_cmd.is_some();
        let (program, args) = match stdio_cmd {
            Some((prog, mut a)) => {
                if let Some(ref extra_cmd) = spec.cmd {
                    a.extend(extra_cmd.iter().cloned());
                }
                (prog, a)
            }
            None => build_process_command(cfg, spec, &ext_args)?,
        };
        let child_state_dir = cfg.state_dir.as_ref().map(|dir| dir.join(&spec.principal));
        if let Some(ref csd) = child_state_dir {
            let _ = std::fs::create_dir_all(csd);
            env.entry("XDG_STATE_HOME".into())
                .or_insert_with(|| csd.to_string_lossy().into_owned());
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
    for (k, v) in ext_env {
        env.insert(k, v);
    }
    env.remove(ENV_STORE_ADMIN_TOKEN);
    env
}

fn build_process_command(
    cfg: &SpawnConfig,
    spec: &ChildSpec,
    ext_args: &[String],
) -> Result<(PathBuf, Vec<String>), String> {
    if let Some(ref cmd) = spec.cmd {
        let Some((prog, rest)) = cmd.split_first() else {
            return Err("custom 'cmd' must not be empty".into());
        };
        let prog = prog.trim();
        if prog.is_empty() {
            return Err("custom 'cmd[0]' must not be empty".into());
        }
        return Ok((PathBuf::from(prog), rest.to_vec()));
    }

    let mut args = vec!["--principal".into(), spec.principal.clone()];
    if let Some(ref role) = spec.role {
        args.extend(["--role".into(), role.clone()]);
    }
    if let Some(ref cp) = cfg.config_path {
        args.extend(["--config".into(), cp.to_string_lossy().into_owned()]);
    }
    args.extend(cfg.default_process_args.iter().cloned());
    args.extend(ext_args.iter().cloned());
    args.extend(spec.extra_args.iter().cloned());
    if let Some(ref model) = spec.model {
        args.extend(["--model".into(), model.clone()]);
    }
    if let Some(ref sys) = spec.system_prompt {
        args.extend(["--system".into(), sys.clone()]);
    }
    if let Some(ref skills) = spec.skills {
        for s in skills {
            args.extend(["--skills".into(), s.clone()]);
        }
    }
    if let Some(ref tools) = spec.tools {
        if !tools.is_empty() {
            args.extend(["--tools".into(), tools.join(",")]);
        }
    }
    args.push("run".into());
    let keep_alive = spec.keep_alive.unwrap_or(cfg.persistent);
    if keep_alive {
        args.push("--keep-alive".into());
    }
    if let Some(ref p) = spec.prompt {
        args.extend(["-p".into(), p.clone()]);
    }
    Ok((cfg.imp_binary.clone(), args))
}
