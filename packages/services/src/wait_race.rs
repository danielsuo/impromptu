//! Zero-token [`wait_race`] racing shell commands (`core::process::run_command_pgid`) against
//! `Store` event streams (`Store::subscribe` + `watch_since`), cleanly reaping losing child PGIDs.

use crate::local_io::child::{run_command_pgid, CommandRunOutcome};
use crate::local_io::spill::{
    check_credential_path, default_tool_output_spill_dir, ensure_private_spill_dir,
    prune_spill_dir_matching, strip_home_prefix, write_private_spill_file,
};
use crate::policy::{is_effectively_tainted, ContextPolicyExt};
use impromptu_core::agent::model::{
    authorized_turn_tool_names, read_turn_state, register_turn_tool, remove_turn_tool_spec,
};
use impromptu_core::tool::{
    ceil_char_boundary, extract_shell_clauses, floor_char_boundary, line_spans, tokenize_clause,
    unquote_word, ContextToolExt, DoorClass, FuncToolExt,
};
use impromptu_core::{Context, Func, Output};
use impromptu_core::state::{
    redact_uri_passwords_in_text, watch_since_backend, Caller, Handle, StoreAccessKind,
    StoreBackend, StoreBackendExt, StoreEvent, StoreSubscription, StoreWatchFilter,
};
use std::sync::Arc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicU64;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{interval, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

pub const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 300;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 16 * 1024;
const CATCHUP_POLL_INTERVAL: Duration = Duration::from_millis(500);
const SPILL_MAX_AGE: Duration = Duration::from_secs(24 * 3600);
const SPILL_MAX_FILES: usize = 256;

static WAIT_RACE_SPILL_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WaitRaceRequest {
    pub since_seq: Option<u64>,
    pub filter: StoreWatchFilter,
    pub commands: Vec<String>,
    pub timeout_secs: Option<u64>,
    pub max_output_bytes: Option<usize>,
    pub cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spill_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitRaceWinner {
    StoreEvents,
    CommandExited,
    TimedOut,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitRaceCommandResult {
    pub index: usize,
    pub command: String,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_spill_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_spill_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitRaceOutcome {
    pub winner: WaitRaceWinner,
    pub head_seq: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<StoreEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<WaitRaceCommandResult>,
    pub reaped_commands: usize,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct WaitRaceArgs {
    pub store: Option<String>,
    pub since_seq: Option<u64>,
    pub targets: Option<Vec<String>>,
    pub kinds: Option<Vec<String>>,
    pub mentions: Option<Vec<String>>,
    pub exclude_actor: Option<String>,
    pub commands: Option<Vec<String>>,
    #[serde(alias = "timeout_secs")]
    pub timeout_seconds: Option<u64>,
}

fn has_store_filter(f: &StoreWatchFilter) -> bool {
    !f.targets.is_empty() || !f.kinds.is_empty() || !f.mentions.is_empty() || !f.tags.is_empty()
}

fn validate_command(cmd: &str, cwd: Option<&Path>) -> Result<(), String> {
    if cmd.trim().is_empty() {
        return Err("wait command must not be empty".into());
    }
    let (clauses, nested) = extract_shell_clauses(cmd);
    for clause in clauses.into_iter().chain(nested) {
        for raw_tok in tokenize_clause(clause) {
            let cand = unquote_word(&raw_tok);
            let cand = cand.trim();
            if cand.is_empty() || cand == "-" || cand == "--" {
                continue;
            }
            let (_, expanded) = strip_home_prefix(cand);
            let base = expanded.unwrap_or_else(|| PathBuf::from(cand));
            let resolved = match cwd {
                Some(r) if !base.is_absolute() => r.join(&base),
                _ => base,
            };
            check_credential_path(cand, &resolved, cwd)?;
        }
    }
    Ok(())
}

fn subscribe_for_filter(
    store: &Arc<dyn StoreBackend>,
    filter: &StoreWatchFilter,
) -> Result<StoreSubscription, String> {
    if !filter.tags.is_empty()
        || filter.targets.is_empty()
        || filter.targets.iter().any(|t| t.trim() == "*")
    {
        return Ok(store.subscribe_all());
    }
    let mut handles = Vec::new();
    for raw in &filter.targets {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if let Ok(h) = Handle::parse(t) {
            handles.push(h);
        } else {
            handles.push(Handle::Agent(t.to_string()));
            handles.push(Handle::Role(t.to_string()));
        }
    }
    if handles.is_empty() {
        Ok(store.subscribe_all())
    } else {
        Ok(store.subscribe(&handles))
    }
}

async fn watch_since_async(
    store: &Arc<dyn StoreBackend>,
    caller: &Caller,
    filter: &StoreWatchFilter,
    since: u64,
) -> Result<(Vec<StoreEvent>, u64), String> {
    let store = Arc::clone(store);
    let caller = caller.clone();
    let filter = filter.clone();
    tokio::task::spawn_blocking(move || {
        watch_since_backend(store.as_ref(), &caller, &filter, since)
    })
    .await
    .map_err(|e| format!("wait_race store poll task failed: {e}"))?
}

fn spill_raw_output(dir: &Path, stream_label: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    ensure_private_spill_dir(dir)?;
    prune_spill_dir_matching(
        dir,
        SPILL_MAX_AGE,
        SPILL_MAX_FILES.saturating_sub(1),
        Some("wait_race-"),
        Some(".txt"),
    );
    write_private_spill_file(
        dir,
        &format!("wait_race-{stream_label}"),
        &WAIT_RACE_SPILL_SEQ,
        bytes,
    )
}

/// Truncates `bytes` (lossy UTF-8) to fit strictly within `max_bytes` while preserving both
/// `head + tail` context on UTF-8 boundaries.
pub fn truncate_utf8_bytes(bytes: &[u8], max_bytes: usize) -> String {
    truncate_utf8_bytes_with_spill(bytes, max_bytes, None, "output").0
}

/// Truncates `bytes` (lossy UTF-8) to fit strictly within `max_bytes` while preserving `head + tail`
/// context and optionally spilling full `bytes` to a private `0o600` file in `spill_dir` when
/// oversized.
pub fn truncate_utf8_bytes_with_spill(
    bytes: &[u8],
    max_bytes: usize,
    spill_dir: Option<&Path>,
    stream_label: &str,
) -> (String, Option<PathBuf>) {
    let text = String::from_utf8_lossy(bytes);
    if text.len() <= max_bytes {
        return (text.into_owned(), None);
    }
    let (spill_path, spill_clause) = match spill_dir {
        Some(dir) => match spill_raw_output(dir, stream_label, bytes) {
            Ok(path) => {
                let clause = format!("; full output saved to: {}", path.display());
                (Some(path), clause)
            }
            Err(err) => (None, format!("; spill failed: {err}")),
        },
        None => (None, String::new()),
    };
    if max_bytes == 0 {
        return (String::new(), spill_path);
    }

    let total_bytes = text.len();
    let make_marker = |head_len: usize, tail_len: usize| -> String {
        format!(
            "\n...[head+tail truncated: kept {head_len}+{tail_len} of {total_bytes} bytes{spill_clause}]\n"
        )
    };
    let max_marker_len = make_marker(max_bytes, max_bytes).len();
    if max_bytes <= max_marker_len + 2 {
        let compact = format!("\n...[truncated: {total_bytes}B{spill_clause}]\n");
        let fallback = format!("...[truncated: {total_bytes}B]");
        let chosen = if max_bytes >= compact.len() + 2 {
            compact.as_str()
        } else if max_bytes >= fallback.len() + 2 {
            fallback.as_str()
        } else if max_bytes >= 5 {
            "..."
        } else {
            let cut = floor_char_boundary(&text, max_bytes);
            return (text[..cut].to_string(), spill_path);
        };
        let budget = max_bytes - chosen.len();
        let head_cut = floor_char_boundary(&text, budget / 2);
        let tail_cut =
            ceil_char_boundary(&text, text.len().saturating_sub(budget - budget / 2).max(head_cut));
        return (format!("{}{}{}", &text[..head_cut], chosen, &text[tail_cut..]), spill_path);
    }

    let budget = max_bytes - max_marker_len;
    let head_budget = budget / 2;
    let tail_budget = budget - head_budget;

    let spans = line_spans(&text);
    let (mut head_end, mut head_kept) = (0usize, 0usize);
    for &(s, e) in &spans {
        if head_end + (e - s) > head_budget {
            break;
        }
        head_end = e;
        head_kept += 1;
    }
    let (mut tail_start, mut tail_kept) = (text.len(), 0usize);
    for &(s, _) in spans[head_kept..].iter().rev() {
        if text.len() - s > tail_budget {
            break;
        }
        tail_start = s;
        tail_kept += 1;
    }

    let (head_slice, tail_slice) =
        if head_kept > 0 && tail_kept > 0 && head_kept + tail_kept < spans.len() {
            (&text[..head_end], &text[tail_start..])
        } else {
            let head_cut = floor_char_boundary(&text, head_budget);
            let tail_cut = ceil_char_boundary(
                &text,
                text.len().saturating_sub(tail_budget).max(head_cut),
            );
            (&text[..head_cut], &text[tail_cut..])
        };

    let marker = make_marker(head_slice.len(), tail_slice.len());
    (format!("{head_slice}{marker}{tail_slice}"), spill_path)
}

async fn drain_cmd_tasks(race_cancel: &CancellationToken, set: &mut JoinSet<()>) {
    race_cancel.cancel();
    while set.join_next().await.is_some() {}
}

async fn watch_since_or_drain(
    store: &Arc<dyn StoreBackend>,
    caller: &Caller,
    filter: &StoreWatchFilter,
    cursor: u64,
    race_cancel: &CancellationToken,
    set: &mut JoinSet<()>,
) -> Result<(Vec<StoreEvent>, u64), String> {
    match watch_since_async(store, caller, filter, cursor).await {
        Ok(res) => Ok(res),
        Err(err) => {
            drain_cmd_tasks(race_cancel, set).await;
            Err(err)
        }
    }
}

async fn finish_timeout(
    store: &Arc<dyn StoreBackend>,
    caller: &Caller,
    filter: Option<&StoreWatchFilter>,
    mut cursor: u64,
    total_cmds: usize,
    race_cancel: &CancellationToken,
    set: &mut JoinSet<()>,
) -> Result<WaitRaceOutcome, String> {
    drain_cmd_tasks(race_cancel, set).await;
    if let Some(f) = filter {
        let (events, next_seq) = watch_since_async(store, caller, f, cursor).await?;
        cursor = next_seq;
        if !events.is_empty() {
            return Ok(WaitRaceOutcome {
                winner: WaitRaceWinner::StoreEvents,
                head_seq: cursor,
                events,
                command: None,
                reaped_commands: total_cmds,
            });
        }
    }
    Ok(WaitRaceOutcome {
        winner: WaitRaceWinner::TimedOut,
        head_seq: cursor,
        events: Vec::new(),
        command: None,
        reaped_commands: total_cmds,
    })
}

/// Races optional shell commands (supervised via `core::process::run_command_pgid`) against
/// `Store` event streams (`Store::subscribe` + `watch_since`) at zero tokens until a matching
/// event arrives, a command exits, `timeout_secs` elapses, or `cancel` fires. Every losing child
/// process group is killed and reaped before returning.
pub async fn wait_race(
    store: impl Into<Arc<dyn StoreBackend>>,
    caller: &Caller,
    req: WaitRaceRequest,
    cancel: Option<&CancellationToken>,
) -> Result<WaitRaceOutcome, String> {
    let store_arc: Arc<dyn StoreBackend> = store.into();
    let store = &store_arc;
    if req.timeout_secs == Some(0) {
        return Err("wait_race timeout_secs must be > 0".into());
    }
    let watch_store = has_store_filter(&req.filter)
        || req.since_seq.is_some()
        || req.filter.exclude_actor.is_some();
    if !watch_store && req.commands.is_empty() {
        return Err(
            "wait_race requires at least one command, since_seq, or StoreWatchFilter".into(),
        );
    }
    for cmd in &req.commands {
        validate_command(cmd, req.cwd.as_deref())?;
    }

    let mut effective_filter = req.filter.clone();
    if watch_store && !has_store_filter(&effective_filter) {
        effective_filter.targets.push("*".into());
    }

    let max_output_bytes = req
        .max_output_bytes
        .unwrap_or(DEFAULT_MAX_OUTPUT_BYTES)
        .max(256);
    let timeout = Duration::from_secs(req.timeout_secs.unwrap_or(DEFAULT_WAIT_TIMEOUT_SECS));

    // Subscribe BEFORE reading head_seq / watch_since so zero Store events are missed across the
    // cursor boundary.
    let mut sub = if watch_store {
        Some(subscribe_for_filter(store, &effective_filter)?)
    } else {
        None
    };
    let mut cursor = match req.since_seq {
        Some(s) => s,
        None => store.head_seq()?,
    };

    if watch_store {
        let (events, next_seq) =
            watch_since_async(store, caller, &effective_filter, cursor).await?;
        cursor = next_seq;
        if !events.is_empty() {
            return Ok(WaitRaceOutcome {
                winner: WaitRaceWinner::StoreEvents,
                head_seq: cursor,
                events,
                command: None,
                reaped_commands: 0,
            });
        }
    }

    let total_cmds = req.commands.len();
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Ok(WaitRaceOutcome {
            winner: WaitRaceWinner::Cancelled,
            head_seq: cursor,
            events: Vec::new(),
            command: None,
            reaped_commands: 0,
        });
    }

    let race_cancel = CancellationToken::new();
    let _cancel_guard = race_cancel.clone().drop_guard();
    let mut set = JoinSet::new();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<(usize, String, CommandRunOutcome)>();

    for (idx, cmd_str) in req.commands.into_iter().enumerate() {
        let tx = cmd_tx.clone();
        let tok = race_cancel.clone();
        let cwd = req.cwd.clone();
        let cmd_timeout = timeout.saturating_add(Duration::from_secs(1));
        set.spawn(async move {
            let mut pc = Command::new("bash");
            pc.args(["-c", &cmd_str]);
            if let Some(dir) = cwd {
                pc.current_dir(dir);
            }
            let outcome = match run_command_pgid(pc, None, cmd_timeout, Some(&tok)).await {
                Ok(out) => out,
                Err(err) => CommandRunOutcome::Exited {
                    code: 127,
                    stdout: Vec::new(),
                    stderr: err.to_string().into_bytes(),
                },
            };
            let _ = tx.send((idx, cmd_str, outcome));
        });
    }
    drop(cmd_tx);

    let deadline = Instant::now() + timeout;
    let sleep_fut = tokio::time::sleep_until(deadline);
    tokio::pin!(sleep_fut);

    let mut catchup = interval(CATCHUP_POLL_INTERVAL);
    catchup.set_missed_tick_behavior(MissedTickBehavior::Delay);
    catchup.tick().await;

    loop {
        if Instant::now() >= deadline {
            return finish_timeout(
                store,
                caller,
                watch_store.then_some(&effective_filter),
                cursor,
                total_cmds,
                &race_cancel,
                &mut set,
            )
            .await;
        }

        tokio::select! {
            biased;
            _ = async {
                match cancel {
                    Some(tok) => tok.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                drain_cmd_tasks(&race_cancel, &mut set).await;
                return Ok(WaitRaceOutcome {
                    winner: WaitRaceWinner::Cancelled,
                    head_seq: cursor,
                    events: Vec::new(),
                    command: None,
                    reaped_commands: total_cmds,
                });
            }
            _ = &mut sleep_fut => {
                return finish_timeout(
                    store,
                    caller,
                    watch_store.then_some(&effective_filter),
                    cursor,
                    total_cmds,
                    &race_cancel,
                    &mut set,
                )
                .await;
            }
            note = async {
                match sub.as_mut() {
                    Some(s) => s.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(s) = sub.as_mut() {
                    while s.try_recv().is_some() {}
                }
                if note.is_none() {
                    sub = None;
                }
                let (events, next_seq) = watch_since_or_drain(
                    store,
                    caller,
                    &effective_filter,
                    cursor,
                    &race_cancel,
                    &mut set,
                )
                .await?;
                cursor = next_seq;
                if !events.is_empty() {
                    drain_cmd_tasks(&race_cancel, &mut set).await;
                    return Ok(WaitRaceOutcome {
                        winner: WaitRaceWinner::StoreEvents,
                        head_seq: cursor,
                        events,
                        command: None,
                        reaped_commands: total_cmds,
                    });
                }
                if sub.is_none() && total_cmds == 0 {
                    return Err("store subscription closed while waiting for events".into());
                }
            }
            _ = catchup.tick(), if watch_store => {
                let (events, next_seq) = watch_since_or_drain(
                    store,
                    caller,
                    &effective_filter,
                    cursor,
                    &race_cancel,
                    &mut set,
                )
                .await?;
                cursor = next_seq;
                if !events.is_empty() {
                    drain_cmd_tasks(&race_cancel, &mut set).await;
                    return Ok(WaitRaceOutcome {
                        winner: WaitRaceWinner::StoreEvents,
                        head_seq: cursor,
                        events,
                        command: None,
                        reaped_commands: total_cmds,
                    });
                }
            }
            Some((index, command, outcome)) = cmd_rx.recv(), if total_cmds > 0 => {
                match outcome {
                    CommandRunOutcome::Exited { code, stdout, stderr } => {
                        drain_cmd_tasks(&race_cancel, &mut set).await;
                        let spill_dir = req.spill_dir.as_deref();
                        let (stdout_str, stdout_spill_path) = truncate_utf8_bytes_with_spill(
                            &stdout,
                            max_output_bytes,
                            spill_dir,
                            "stdout",
                        );
                        let (stderr_str, stderr_spill_path) = truncate_utf8_bytes_with_spill(
                            &stderr,
                            max_output_bytes,
                            spill_dir,
                            "stderr",
                        );
                        return Ok(WaitRaceOutcome {
                            winner: WaitRaceWinner::CommandExited,
                            head_seq: cursor,
                            events: Vec::new(),
                            command: Some(WaitRaceCommandResult {
                                index,
                                command,
                                exit_code: code,
                                stdout: stdout_str,
                                stderr: stderr_str,
                                stdout_spill_path,
                                stderr_spill_path,
                            }),
                            reaped_commands: total_cmds.saturating_sub(1),
                        });
                    }
                    CommandRunOutcome::TimedOut => {
                        return finish_timeout(
                            store,
                            caller,
                            watch_store.then_some(&effective_filter),
                            cursor,
                            total_cmds,
                            &race_cancel,
                            &mut set,
                        )
                        .await;
                    }
                    CommandRunOutcome::Cancelled => {
                        drain_cmd_tasks(&race_cancel, &mut set).await;
                        return Ok(WaitRaceOutcome {
                            winner: WaitRaceWinner::Cancelled,
                            head_seq: cursor,
                            events: Vec::new(),
                            command: None,
                            reaped_commands: total_cmds,
                        });
                    }
                }
            }
        }
    }
}

fn wait_tool_spec(allow_commands: bool) -> serde_json::Value {
    let mut props = serde_json::Map::new();
    props.insert(
        "store".into(),
        json!({ "type": ["string", "null"], "description": "Optional Store attachment alias (defaults to the active turn's origin Store)." }),
    );
    props.insert(
        "since_seq".into(),
        json!({ "type": ["integer", "null"], "description": "Resume Store stream after this seq." }),
    );
    props.insert(
        "targets".into(),
        json!({ "type": ["array", "null"], "items": { "type": "string" }, "description": "Store handle targets to watch." }),
    );
    props.insert(
        "kinds".into(),
        json!({ "type": ["array", "null"], "items": { "type": "string" }, "description": "Event kind prefixes to match." }),
    );
    props.insert(
        "mentions".into(),
        json!({ "type": ["array", "null"], "items": { "type": "string" }, "description": "Payload/kind substrings to match." }),
    );
    props.insert(
        "exclude_actor".into(),
        json!({ "type": ["string", "null"], "description": "Ignore Store events authored by this actor." }),
    );
    if allow_commands {
        props.insert(
            "commands".into(),
            json!({ "type": ["array", "null"], "items": { "type": "string" }, "description": "Shell commands raced against Store events." }),
        );
    }
    props.insert(
        "timeout_seconds".into(),
        json!({ "type": ["integer", "null"], "description": "Maximum wait duration in seconds (default 300)." }),
    );
    json!({
        "name": "wait",
        "description": if allow_commands {
            "Sleep at zero tokens until matching Store events arrive, a shell command exits, or timeout_seconds elapses."
        } else {
            "Sleep at zero tokens until matching Store events arrive or timeout_seconds elapses."
        },
        "parameters": {
            "type": "object",
            "additionalProperties": false,
            "properties": props
        }
    })
}

fn build_wait_func(
    store: Arc<dyn StoreBackend>,
    caller: Caller,
    allow_commands: bool,
    door: DoorClass,
    spill_dir: Option<PathBuf>,
) -> Func {
    Func::tool(wait_tool_spec(allow_commands), move |inp| {
        let store = store.clone();
        let caller = caller.clone();
        let spill_dir = spill_dir.clone();
        async move {
            let cancel = inp.ctx().map(|c| c.cancel.clone());
            let cwd = inp.ctx().and_then(|c| {
                c.trusted()
                    .get("cwd")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            });
            let args: WaitRaceArgs = serde_json::from_value(inp.event.payload.clone())
                .map_err(|e| {
                    format!("invalid wait arguments: {}", redact_uri_passwords_in_text(&e.to_string()))
                })?;
            let resolved = crate::services::resolve_turn_store(
                inp.ctx(),
                args.store.as_deref(),
                Some(&store),
                &caller,
                StoreAccessKind::Read,
            )?;
            let commands = args.commands.unwrap_or_default();
            if !allow_commands && !commands.is_empty() {
                return Err("read-only `wait` tool does not permit `commands`".into());
            }
            let req = WaitRaceRequest {
                since_seq: args.since_seq,
                filter: StoreWatchFilter {
                    targets: args.targets.unwrap_or_default(),
                    kinds: args.kinds.unwrap_or_default(),
                    mentions: args.mentions.unwrap_or_default(),
                    exclude_actor: args.exclude_actor,
                    ..Default::default()
                },
                commands,
                timeout_secs: args.timeout_seconds,
                cwd,
                spill_dir,
                ..Default::default()
            };
            let outcome =
                wait_race(Arc::clone(&resolved.store), &resolved.caller, req, cancel.as_ref())
                    .await?;
            let text = serde_json::to_string_pretty(&outcome).map_err(|e| e.to_string())?;
            Ok(Output::text(text))
        }
    })
    .with_door(door)
}

/// Builds a `wait` tool (`DoorClass::OneWay`) that can race `commands` against `Store` events.
pub fn wait_race_tool(store: impl Into<Arc<dyn StoreBackend>>, caller: Caller) -> Func {
    wait_race_tool_with_spill(store, caller, None)
}

/// Builds a `wait` tool (`DoorClass::OneWay`) with optional temp-file `spill_dir` for oversized
/// command output while keeping the tool's JSON schema unchanged.
pub fn wait_race_tool_with_spill(
    store: impl Into<Arc<dyn StoreBackend>>,
    caller: Caller,
    spill_dir: Option<PathBuf>,
) -> Func {
    build_wait_func(store.into(), caller, true, DoorClass::OneWay, spill_dir)
}

/// Builds a read-only Store `wait` tool (`DoorClass::Read`) for actors without shell access.
pub fn wait_store_tool(store: impl Into<Arc<dyn StoreBackend>>, caller: Caller) -> Func {
    build_wait_func(store.into(), caller, false, DoorClass::Read, None)
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct WaitToolConfig {
    enabled: bool,
}

impl Default for WaitToolConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

fn is_wait_tool_enabled(cfg: Option<&Path>) -> Result<bool, String> {
    let Some(cp) = cfg.filter(|p| p.exists()) else {
        return Ok(true);
    };
    let root: serde_json::Value = crate::local_io::config::try_load_config(cp)?;
    let Some(wt) = root.get("swarm").and_then(|s| s.get("wait")) else {
        return Ok(true);
    };
    let parsed: WaitToolConfig = serde_json::from_value(wt.clone())
        .map_err(|e| format!("invalid [swarm.wait] in {}: {e}", cp.display()))?;
    Ok(parsed.enabled)
}

fn is_shell_authorized(ctx: &Context) -> bool {
    if !ctx.funcs.iter().any(|f| f.is_tool() && f.name == "run_shell_command") {
        return false;
    }
    let st = read_turn_state(ctx);
    if is_effectively_tainted(&st) {
        return false;
    }
    let policy = ctx.tool_policy();
    if policy.enabled && policy.max_door.is_some_and(|d| d != DoorClass::OneWay) {
        return false;
    }
    let doors = ctx.tool_doors();
    let has_shell = |names: Vec<String>| names.iter().any(|n| n == "run_shell_command");
    authorized_turn_tool_names(ctx).is_none_or(has_shell)
        && policy.filter_tool_names_with_doors(&st, &doors).is_none_or(has_shell)
}

/// Registers the optional `wait` tool when `store` is present and `[swarm.wait].enabled` is `true`
/// (default). Uses [`wait_race_tool_with_spill`] (`16 KiB` cap + private spill directory) only when
/// `run_shell_command` is registered and fully authorized (respecting `deny`, `allow`,
/// `allow_ceilings`, `max_door`, `tainted`, and any active `ToolAuthorizer`); otherwise registers
/// the read-only [`wait_store_tool`]. Leaves an already-registered `wait` tool untouched.
pub fn register_wait_tool(
    ctx: &mut Context,
    cfg: Option<&Path>,
    store: Option<Arc<dyn StoreBackend>>,
    principal: &str,
) -> Result<(), String> {
    let Some(st) = store else {
        return Ok(());
    };
    if !is_wait_tool_enabled(cfg)? {
        return Ok(());
    }
    if ctx.funcs.iter().any(|f| f.is_tool() && f.name == "wait") {
        return Ok(());
    }
    let caller = Caller::new(principal);
    let tool = if is_shell_authorized(ctx) {
        wait_race_tool_with_spill(st, caller, Some(default_tool_output_spill_dir()))
    } else {
        wait_store_tool(st, caller)
    };
    register_turn_tool(ctx, tool);
    Ok(())
}

/// Rebinds an inherited `wait` tool on a forked child `Context` to the child's own `store` and
/// `principal` (stripping it when store-free, downgrading to read-only when shell-free, and keeping
/// it absent if the child's tool filter already removed `wait`).
pub fn rebind_wait_tool(
    ctx: &mut Context,
    cfg: Option<&Path>,
    store: Option<Arc<dyn StoreBackend>>,
    principal: &str,
) -> Result<(), String> {
    if !ctx.funcs.iter().any(|f| f.is_tool() && f.name == "wait") {
        return Ok(());
    }
    ctx.funcs.retain(|f| !(f.is_tool() && f.name == "wait"));
    // Drop `wait` from `ToolAuthState` before updating `TurnState` so `turn_state()` cannot
    // resurrect it and a later `core::tool` registration of `wait` is not marked suppressed.
    // Inspect the stored extension directly to avoid backfilling an empty taint-only state.
    if let Some(auth) = ctx.extensions.get::<impromptu_core::tool::ToolAuthState>() {
        if auth.tool_specs.iter().any(|v| v["name"].as_str() == Some("wait")) {
            let mut next = (*auth).clone();
            next.tool_specs.retain(|v| v["name"].as_str() != Some("wait"));
            impromptu_core::tool::ContextToolExt::set_tool_auth_state(ctx, next);
        }
    }
    remove_turn_tool_spec(ctx, "wait");
    register_wait_tool(ctx, cfg, store, principal)
}
