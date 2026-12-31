//! Standalone and host-embeddable `automation` CLI subcommands for `impromptu-cron`
//! (`specs/automations.md` §5.3).
//!
//! Standalone mode opens a Store over `core::rpc` via an existing `impromptu-store` Unix socket
//! (`--socket` / `IMP_STORE_SOCKET`) or by spawning `impromptu-store` (`IMP_STORE_BIN` / sibling /
//! `PATH`) and wrapping it in [`BridgeStoreBackend`], keeping zero `impromptu_store` crate dep.

use super::types::{
    AutomationCreateReq, AutomationDeleteReq, AutomationGetReq, AutomationListReq,
    AutomationPauseReq, AutomationResumeReq, AutomationRun, AutomationRunNowReq,
    AutomationRunsReq, AutomationSourceKind, AutomationStatusFilter, AutomationUpdateReq,
};
use crate::CronRuntime;
use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::state::{
    redact_uri_passwords_in_text, BridgeStoreBackend, Caller, PluginStoreHost, StoreBackend,
    StoreOpenParams, StoreOpenResult, StoreTarget, STORE_BACKEND_ENV_TARGET, STORE_BIN_ENV,
    STORE_SOCKET_ENV,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::BufReader;
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

const CLI_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const METHOD_STORE_OPEN: &str = "store/open";
const METHOD_STORE_CLOSE: &str = "store/close";

const USAGE: &str = "\
Usage: impromptu-cron automation <subcommand> [options]

Subcommands:
  create   --file <rule.json> [--json]
  list     [--status enabled|paused|all] [--source <kind>] [--query <q>] [--limit <n>] [--cursor <c>] [--json]
           (source kinds: cron|git_commit|store_event|webhook|conversation|manual)
  get      <id> [--runs <n>] [--json]
  update   <id> --file <patch.json> [--expected-version <v>] [--json]
  pause    <id> [--expected-version <v>] [--json]
  resume   <id> [--expected-version <v>] [--json]
  delete   <id> [--expected-version <v>] --yes [--json]
  run-now  <id> [--event <json>] [--skip-when] [--json]   (alias: run)
  runs     <id> [--limit <n>] [--json]

Common options:
  --store <path|uri>   Store target (defaults to IMP_STORE_TARGET or IMP_STORE_PATH)
  --socket <path>      Connect to a running impromptu-store Unix socket (or IMP_STORE_SOCKET)
  --config <path>      Optional config.toml path
  --tenant <id>        Tenant ID (default: default)
  --principal <id>     Caller principal (defaults to IMP_PRINCIPAL or cron)
  --json               Emit pretty-printed JSON output
  -h, --help           Show this help message";

#[derive(Debug, Default)]
struct CommonOpts {
    store: Option<String>,
    socket: Option<PathBuf>,
    config: Option<PathBuf>,
    tenant: Option<String>,
    principal: Option<String>,
    json: bool,
}

#[derive(Debug)]
enum Subcommand {
    Help,
    Create {
        file: PathBuf,
    },
    List {
        status: Option<AutomationStatusFilter>,
        source_kind: Option<AutomationSourceKind>,
        query: Option<String>,
        limit: Option<usize>,
        cursor: Option<String>,
    },
    Get {
        id: String,
        runs: Option<usize>,
    },
    Update {
        id: String,
        file: PathBuf,
        expected_version: Option<u64>,
    },
    Pause {
        id: String,
        expected_version: Option<u64>,
    },
    Resume {
        id: String,
        expected_version: Option<u64>,
    },
    Delete {
        id: String,
        expected_version: Option<u64>,
        yes: bool,
    },
    RunNow {
        id: String,
        event: Option<Value>,
        skip_when: bool,
    },
    Runs {
        id: String,
        limit: Option<usize>,
    },
}

fn next_val(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    args.get(*idx)
        .cloned()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| format!("{flag} requires a non-empty value"))
}

fn parse_u64(flag: &str, raw: &str) -> Result<u64, String> {
    raw.trim()
        .parse::<u64>()
        .map_err(|e| format!("invalid {flag} '{raw}': {e}"))
}

fn parse_usize(flag: &str, raw: &str) -> Result<usize, String> {
    raw.trim()
        .parse::<usize>()
        .map_err(|e| format!("invalid {flag} '{raw}': {e}"))
}

fn consume_common(
    args: &[String],
    idx: &mut usize,
    opts: &mut CommonOpts,
) -> Result<bool, String> {
    match args[*idx].as_str() {
        "--store" => opts.store = Some(next_val(args, idx, "--store")?),
        "--socket" => opts.socket = Some(PathBuf::from(next_val(args, idx, "--socket")?)),
        "--config" => opts.config = Some(PathBuf::from(next_val(args, idx, "--config")?)),
        "--tenant" => opts.tenant = Some(next_val(args, idx, "--tenant")?),
        "--principal" => opts.principal = Some(next_val(args, idx, "--principal")?),
        "--json" => opts.json = true,
        _ => return Ok(false),
    }
    Ok(true)
}

fn parse_cli(args: &[String]) -> Result<(CommonOpts, Subcommand), String> {
    let mut opts = CommonOpts::default();
    let mut i = 0usize;
    while i < args.len() {
        if matches!(args[i].as_str(), "-h" | "--help" | "help") {
            return Ok((opts, Subcommand::Help));
        }
        if consume_common(args, &mut i, &mut opts)? {
            i += 1;
            continue;
        }
        break;
    }
    let Some(cmd) = args.get(i).map(String::as_str) else {
        return Ok((opts, Subcommand::Help));
    };
    i += 1;

    let mut positional: Vec<String> = Vec::new();
    let mut file: Option<PathBuf> = None;
    let mut status: Option<AutomationStatusFilter> = None;
    let mut source_kind: Option<AutomationSourceKind> = None;
    let mut query: Option<String> = None;
    let mut limit: Option<usize> = None;
    let mut cursor: Option<String> = None;
    let mut runs: Option<usize> = None;
    let mut expected_version: Option<u64> = None;
    let mut yes = false;
    let mut event: Option<Value> = None;
    let mut skip_when = false;

    while i < args.len() {
        let tok = args[i].as_str();
        if matches!(tok, "-h" | "--help") {
            return Ok((opts, Subcommand::Help));
        }
        if consume_common(args, &mut i, &mut opts)? {
            i += 1;
            continue;
        }
        match (cmd, tok) {
            ("create" | "update", "--file") => {
                file = Some(PathBuf::from(next_val(args, &mut i, "--file")?));
            }
            ("list", "--status") => {
                let raw = next_val(args, &mut i, "--status")?;
                status = Some(AutomationStatusFilter::parse(&raw).map_err(|e| e.to_string())?);
            }
            ("list", "--source") => {
                let raw = next_val(args, &mut i, "--source")?;
                source_kind = Some(AutomationSourceKind::parse(&raw).map_err(|e| e.to_string())?);
            }
            ("list", "--query") => query = Some(next_val(args, &mut i, "--query")?),
            ("list" | "runs", "--limit") => {
                let raw = next_val(args, &mut i, "--limit")?;
                limit = Some(parse_usize("--limit", &raw)?);
            }
            ("list", "--cursor") => cursor = Some(next_val(args, &mut i, "--cursor")?),
            ("get", "--runs") => {
                let raw = next_val(args, &mut i, "--runs")?;
                runs = Some(parse_usize("--runs", &raw)?);
            }
            ("update" | "pause" | "resume" | "delete", "--expected-version") => {
                let raw = next_val(args, &mut i, "--expected-version")?;
                expected_version = Some(parse_u64("--expected-version", &raw)?);
            }
            ("delete", "--yes" | "-y") => yes = true,
            ("run-now" | "run", "--event") => {
                let raw = next_val(args, &mut i, "--event")?;
                let parsed: Value = serde_json::from_str(&raw)
                    .map_err(|e| format!("invalid --event JSON: {e}"))?;
                event = Some(parsed);
            }
            ("run-now" | "run", "--skip-when") => skip_when = true,
            (_, flag) if flag.starts_with('-') => {
                return Err(format!(
                    "unknown flag '{flag}' for `automation {cmd}` (try --help)"
                ));
            }
            (_, val) => positional.push(val.to_string()),
        }
        i += 1;
    }

    let require_one_id = |pos: &[String]| -> Result<String, String> {
        if pos.len() != 1 {
            return Err(format!(
                "`automation {cmd}` expects exactly one <id> argument (got {})",
                pos.len()
            ));
        }
        Ok(pos[0].clone())
    };
    let require_no_pos = |pos: &[String]| -> Result<(), String> {
        if !pos.is_empty() {
            return Err(format!(
                "unexpected positional argument '{}' for `automation {cmd}`",
                pos[0]
            ));
        }
        Ok(())
    };

    let sub = match cmd {
        "create" => {
            require_no_pos(&positional)?;
            Subcommand::Create {
                file: file.ok_or("`automation create` requires --file <rule.json>")?,
            }
        }
        "list" => {
            require_no_pos(&positional)?;
            Subcommand::List {
                status,
                source_kind,
                query,
                limit,
                cursor,
            }
        }
        "get" => Subcommand::Get {
            id: require_one_id(&positional)?,
            runs,
        },
        "update" => Subcommand::Update {
            id: require_one_id(&positional)?,
            file: file.ok_or("`automation update` requires --file <patch.json>")?,
            expected_version,
        },
        "pause" => Subcommand::Pause {
            id: require_one_id(&positional)?,
            expected_version,
        },
        "resume" => Subcommand::Resume {
            id: require_one_id(&positional)?,
            expected_version,
        },
        "delete" => Subcommand::Delete {
            id: require_one_id(&positional)?,
            expected_version,
            yes,
        },
        "run-now" | "run" => Subcommand::RunNow {
            id: require_one_id(&positional)?,
            event,
            skip_when,
        },
        "runs" => Subcommand::Runs {
            id: require_one_id(&positional)?,
            limit,
        },
        other => {
            return Err(format!(
                "unknown automation subcommand '{other}' (try --help)"
            ));
        }
    };
    Ok((opts, sub))
}

fn read_json_file(path: &Path) -> Result<Value, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("invalid JSON in {}: {e}", path.display()))
}

fn pretty<T: serde::Serialize>(val: &T) -> Result<String, String> {
    serde_json::to_string_pretty(val).map_err(|e| format!("encode JSON: {e}"))
}

fn format_run_line(r: &AutomationRun) -> String {
    let reason = r
        .when_verdict
        .as_ref()
        .map(|v| v.reason.as_str())
        .or_else(|| r.when_error.as_ref().map(|e| e.message.as_str()))
        .or_else(|| r.do_error.as_ref().map(|e| e.message.as_str()))
        .unwrap_or("-");
    format!(
        "{}\twhen={}\tdo={}\t{}ms\t{}",
        r.run_id,
        r.when_decision.as_str(),
        r.do_status.as_str(),
        r.duration_ms,
        reason
    )
}

async fn execute_parsed(
    rt: &Arc<CronRuntime>,
    opts: &CommonOpts,
    sub: Subcommand,
) -> Result<String, String> {
    let tenant = opts.tenant.clone();
    let as_json = opts.json;
    match sub {
        Subcommand::Help => Ok(USAGE.to_string()),
        Subcommand::Create { file } => {
            let val = read_json_file(&file)?;
            let mut req: AutomationCreateReq = serde_json::from_value(val)
                .map_err(|e| format!("invalid automation rule in {}: {e}", file.display()))?;
            if req.tenant_id.is_none() {
                req.tenant_id = tenant;
            }
            let rt_c = Arc::clone(rt);
            let res = tokio::task::spawn_blocking(move || rt_c.create_automation(req))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            if as_json {
                pretty(&res)
            } else {
                Ok(format!(
                    "created {} (v{}, enabled={})",
                    res.automation.id, res.version, res.automation.enabled
                ))
            }
        }
        Subcommand::List {
            status,
            source_kind,
            query,
            limit,
            cursor,
        } => {
            let req = AutomationListReq {
                store: None,
                tenant_id: tenant,
                status,
                source_kind,
                query,
                limit,
                cursor,
            };
            let rt_c = Arc::clone(rt);
            let res = tokio::task::spawn_blocking(move || rt_c.list_automations(req))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            if as_json {
                pretty(&res)
            } else if res.items.is_empty() {
                Ok("(no automations)".to_string())
            } else {
                let mut lines: Vec<String> = res
                    .items
                    .iter()
                    .map(|item| {
                        let st = if item.automation.enabled {
                            "enabled"
                        } else {
                            "paused"
                        };
                        format!(
                            "{}\t{}\t{}\tv{}\t{}",
                            item.automation.id,
                            st,
                            item.automation.source.kind().as_str(),
                            item.version,
                            item.automation.title
                        )
                    })
                    .collect();
                if let Some(cur) = res.next_cursor {
                    lines.push(format!("next_cursor={cur}"));
                }
                Ok(lines.join("\n"))
            }
        }
        Subcommand::Get { id, runs } => {
            let req = AutomationGetReq {
                store: None,
                tenant_id: tenant,
                id,
                include_runs: Some(runs.is_some()),
                runs_limit: runs,
            };
            let rt_c = Arc::clone(rt);
            let res = tokio::task::spawn_blocking(move || rt_c.get_automation(req))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            pretty(&res)
        }
        Subcommand::Update {
            id,
            file,
            expected_version,
        } => {
            let mut val = read_json_file(&file)?;
            let obj = val.as_object_mut().ok_or_else(|| {
                format!("patch in {} must be a JSON object", file.display())
            })?;
            if let Some(existing_id) = obj.get("id").and_then(Value::as_str) {
                if existing_id != id {
                    return Err(format!(
                        "patch id '{existing_id}' does not match CLI argument '{id}'"
                    ));
                }
            }
            obj.insert("id".to_string(), Value::String(id));
            if let Some(ev) = expected_version {
                obj.insert("expected_version".to_string(), json!(ev));
            }
            if let Some(ref t) = tenant {
                obj.entry("tenant_id".to_string())
                    .or_insert_with(|| Value::String(t.clone()));
            }
            let req: AutomationUpdateReq = serde_json::from_value(val)
                .map_err(|e| format!("invalid automation patch in {}: {e}", file.display()))?;
            let rt_c = Arc::clone(rt);
            let res = tokio::task::spawn_blocking(move || rt_c.update_automation(req))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            if as_json {
                pretty(&res)
            } else {
                Ok(format!(
                    "updated {} (v{}, enabled={})",
                    res.automation.id, res.version, res.automation.enabled
                ))
            }
        }
        Subcommand::Pause {
            id,
            expected_version,
        } => {
            let req = AutomationPauseReq {
                store: None,
                tenant_id: tenant,
                id,
                expected_version,
            };
            let rt_c = Arc::clone(rt);
            let res = tokio::task::spawn_blocking(move || rt_c.pause_automation(req))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            if as_json {
                pretty(&res)
            } else {
                Ok(format!("paused {} (v{})", res.automation.id, res.version))
            }
        }
        Subcommand::Resume {
            id,
            expected_version,
        } => {
            let req = AutomationResumeReq {
                store: None,
                tenant_id: tenant,
                id,
                expected_version,
            };
            let rt_c = Arc::clone(rt);
            let res = tokio::task::spawn_blocking(move || rt_c.resume_automation(req))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            if as_json {
                pretty(&res)
            } else {
                Ok(format!("resumed {} (v{})", res.automation.id, res.version))
            }
        }
        Subcommand::Delete {
            id,
            expected_version,
            yes,
        } => {
            if !yes {
                return Err(format!(
                    "refusing to delete automation '{id}' without --yes (one_way action)"
                ));
            }
            let req = AutomationDeleteReq {
                store: None,
                tenant_id: tenant,
                id,
                expected_version,
            };
            let rt_c = Arc::clone(rt);
            let res = tokio::task::spawn_blocking(move || rt_c.delete_automation(req))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            if as_json {
                pretty(&res)
            } else {
                Ok(format!("deleted {}", res.id))
            }
        }
        Subcommand::RunNow {
            id,
            event,
            skip_when,
        } => {
            let req = AutomationRunNowReq {
                store: None,
                tenant_id: tenant,
                id,
                event,
                skip_when: Some(skip_when),
            };
            let res = rt
                .run_automation_now(req, CancellationToken::new())
                .await
                .map_err(|e| e.to_string())?;
            if as_json {
                pretty(&res)
            } else {
                Ok(format_run_line(&res.run))
            }
        }
        Subcommand::Runs { id, limit } => {
            let req = AutomationRunsReq {
                store: None,
                tenant_id: tenant,
                id,
                limit,
            };
            let rt_c = Arc::clone(rt);
            let res = tokio::task::spawn_blocking(move || rt_c.list_automation_runs(req))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            if as_json {
                pretty(&res)
            } else if res.runs.is_empty() {
                Ok("(no runs)".to_string())
            } else {
                Ok(res
                    .runs
                    .iter()
                    .map(format_run_line)
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
        }
    }
}

fn resolve_store_target(opts: &CommonOpts) -> Result<String, String> {
    opt_trimmed(opts.store.as_deref())
        .or_else(|| opt_trimmed(std::env::var(STORE_BACKEND_ENV_TARGET).ok().as_deref()))
        .or_else(|| opt_trimmed(std::env::var("IMP_STORE_PATH").ok().as_deref()))
        .ok_or_else(|| {
            "missing Store target: pass --store <path|uri> or set IMP_STORE_TARGET / IMP_STORE_PATH"
                .to_string()
        })
}

fn resolve_caller(opts: &CommonOpts) -> Caller {
    let p = opt_trimmed(opts.principal.as_deref())
        .or_else(|| opt_trimmed(std::env::var("IMP_PRINCIPAL").ok().as_deref()))
        .unwrap_or_else(|| "cron".to_string());
    Caller::new(p)
}

fn resolve_store_bin() -> PathBuf {
    if let Some(p) = opt_trimmed(std::env::var(STORE_BIN_ENV).ok().as_deref()) {
        return PathBuf::from(p);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("impromptu-store");
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    PathBuf::from("impromptu-store")
}

struct CliStoreSession {
    peer: Arc<RpcPeer>,
    store_id: String,
    child: Option<Child>,
}

impl CliStoreSession {
    async fn open(opts: &CommonOpts, target: &str) -> Result<(Self, Arc<dyn StoreBackend>), String> {
        let socket = opts.socket.clone().or_else(|| {
            opt_trimmed(std::env::var(STORE_SOCKET_ENV).ok().as_deref()).map(PathBuf::from)
        });
        let (peer, child) = if let Some(sock_path) = socket {
            #[cfg(unix)]
            {
                let stream = tokio::net::UnixStream::connect(&sock_path)
                    .await
                    .map_err(|e| {
                        format!(
                            "failed to connect to store socket {}: {e}",
                            sock_path.display()
                        )
                    })?;
                let (r, w) = stream.into_split();
                (
                    Arc::new(RpcPeer::spawn(BufReader::new(r), w, RpcRegistry::new())),
                    None,
                )
            }
            #[cfg(not(unix))]
            {
                let _ = sock_path;
                return Err("--socket is only supported on Unix platforms".to_string());
            }
        } else {
            let bin = resolve_store_bin();
            let mut proc = Command::new(&bin)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| {
                    format!(
                        "failed to spawn '{}' ({e}); set {STORE_BIN_ENV} or {STORE_SOCKET_ENV}",
                        bin.display()
                    )
                })?;
            let stdin = proc
                .stdin
                .take()
                .ok_or("failed to capture impromptu-store stdin")?;
            let stdout = proc
                .stdout
                .take()
                .ok_or("failed to capture impromptu-store stdout")?;
            (
                Arc::new(RpcPeer::spawn(
                    BufReader::new(stdout),
                    stdin,
                    RpcRegistry::new(),
                )),
                Some(proc),
            )
        };

        let open_params = StoreOpenParams {
            target: target.to_string(),
            config_path: opts.config.as_ref().map(|p| p.display().to_string()),
            ..Default::default()
        };
        let opened: StoreOpenResult = peer
            .call_typed(METHOD_STORE_OPEN, &open_params, Some(CLI_RPC_TIMEOUT), None)
            .await
            .map_err(|e| {
                format!(
                    "store/open failed: {}",
                    redact_uri_passwords_in_text(&e.message)
                )
            })?;
        let store_id = opened.store_id;
        let peer_rpc = Arc::clone(&peer);
        let sid_rpc = store_id.clone();
        let handle = tokio::runtime::Handle::current();
        let backend: Arc<dyn StoreBackend> = Arc::new(BridgeStoreBackend::new(Arc::new(
            move |method: &str, mut params: Value| {
                if let Some(obj) = params.as_object_mut() {
                    obj.remove("store");
                    obj.remove("file");
                    obj.insert("store_id".to_string(), Value::String(sid_rpc.clone()));
                }
                let peer = Arc::clone(&peer_rpc);
                let method = method.to_string();
                handle.block_on(async move {
                    peer.call(&method, params, Some(CLI_RPC_TIMEOUT), None)
                        .await
                })
            },
        )));
        Ok((
            Self {
                peer,
                store_id,
                child,
            },
            backend,
        ))
    }

    async fn close(mut self) {
        let _ = self
            .peer
            .call(
                METHOD_STORE_CLOSE,
                json!({ "store_id": self.store_id }),
                Some(Duration::from_secs(2)),
                None,
            )
            .await;
        drop(self.peer);
        if let Some(ref mut child) = self.child {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

/// Runs `automation <subcommand>` against an already-constructed [`CronRuntime`].
pub async fn run_automation_cli_with_runtime(
    args: &[String],
    rt: &Arc<CronRuntime>,
) -> Result<String, String> {
    let (opts, sub) = parse_cli(args)?;
    execute_parsed(rt, &opts, sub).await
}

/// Runs `automation <subcommand>` opening the Store through a host-injected [`PluginStoreHost`].
pub async fn run_automation_cli_with_host(
    args: &[String],
    host: Arc<dyn PluginStoreHost>,
) -> Result<String, String> {
    let (opts, sub) = parse_cli(args)?;
    if matches!(sub, Subcommand::Help) {
        return Ok(USAGE.to_string());
    }
    let raw_target = resolve_store_target(&opts)?;
    let cfg = opts.config.clone();
    let caller = resolve_caller(&opts);
    let rt = tokio::task::spawn_blocking(move || {
        let tgt = StoreTarget::parse(&raw_target).map_err(|e| redact_uri_passwords_in_text(&e))?;
        let store = host
            .open_from_config(&tgt, cfg.as_deref())
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        let rt = CronRuntime::from_config_path_with_host(cfg.as_deref(), host)
            .with_default_caller(caller);
        rt.attach_store_without_seed(store)?;
        Ok::<Arc<CronRuntime>, String>(Arc::new(rt))
    })
    .await
    .map_err(|e| e.to_string())??;
    execute_parsed(&rt, &opts, sub).await
}

/// Runs standalone `impromptu-cron automation <subcommand>` via `impromptu-store` `core::rpc`.
pub async fn run_automation_cli(args: &[String]) -> Result<String, String> {
    let (opts, sub) = parse_cli(args)?;
    if matches!(sub, Subcommand::Help) {
        return Ok(USAGE.to_string());
    }
    let raw_target = resolve_store_target(&opts)?;
    let (session, backend) = CliStoreSession::open(&opts, &raw_target).await?;
    let cfg = opts.config.clone();
    let caller = resolve_caller(&opts);
    let rt_res = tokio::task::spawn_blocking(move || {
        let rt = CronRuntime::from_config_path(cfg.as_deref()).with_default_caller(caller);
        rt.attach_store_without_seed(backend)?;
        Ok::<Arc<CronRuntime>, String>(Arc::new(rt))
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);
    let out = match rt_res {
        Ok(rt) => execute_parsed(&rt, &opts, sub).await,
        Err(err) => Err(err),
    };
    session.close().await;
    out
}
