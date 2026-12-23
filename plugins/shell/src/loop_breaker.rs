//! Failure-streak circuit breaker [`LoopBreaker`], [`LoopBreakerState`], and `Context` hook.

use crate::contract::{
    ShellLoopBreakerEscalatePayload, EVENT_LOOP_BREAKER_ESCALATE, EVENT_STEP_START,
    EVENT_TOOL_CALL, EVENT_TOOL_DONE, EVENT_TURN_DONE, EVENT_TURN_START, SHELL_CONSUMED_EVENTS,
    TOOL_RUN_SHELL_COMMAND,
};
use crate::net_access::{
    classify_network_blocked_line, net_grant_covers_target, NetworkBlockedKind,
    NET_BLOCKED_MANDATORY_MARKER, SAFE_SHELL_NETWORK_BLOCKED_PREFIX, TOOL_REQUEST_TOOL_ACCESS,
};
use crate::net_hosts::{
    has_network_error_signature, is_networked_cli_invocation, parse_host_target, sample_head_tail,
};
use crate::shell_guard::{split_shell_segments, strip_cmd_wrappers};
use impromptu_core::plugin::EmitMsg;
use impromptu_core::{Context, Event, Func, Output};
use impromptu_turn::{TurnState as State, ToolCall, ToolResult};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

const PROBES: &[&str] = &["test", "[", "[[", "grep", "rg", "pgrep", "diff", "cmp"];
const LOOP_BREAKER_SAMPLE_CHARS: usize = 2_048;
const MAX_NET_BLOCKED_DETAIL_CHARS: usize = 512;

pub const LOOP_BREAKER_NAME: &str = "loop_breaker";
pub const STATE_SHELL_LOOP_BREAKER: &str = "shell.loop_breaker";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PendingCallInfo {
    pub args_hash: u64,
    pub probe: bool,
    pub proxy_or_evasion: bool,
    pub net_cli: bool,
    pub inline_exec: bool,
    pub targets: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LoopBreakerState {
    pub last_sig: Option<String>,
    pub streak: u32,
    pub denial_streak: u32,
    pub turn_denials: u32,
    pub evasion_streak: u32,
    pub net_blocked_streak: u32,
    pub net_blocked_turn_denials: u32,
    pub target_fail_streaks: BTreeMap<String, u32>,
    pub denial_targets: BTreeMap<String, u32>,
    pub tripped: bool,
    pub reason: Option<String>,
    pub pending: BTreeMap<String, PendingCallInfo>,
}

fn ne(s: &str) -> Option<String> {
    (!s.trim().is_empty()).then(|| s.to_owned())
}

/// Replay-safe failure-streak circuit breaker configuration for `impromptu-shell` / `Context`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopBreaker {
    pub max_streak: u32,
    pub shell_tool_name: String,
    pub emit_target: Option<String>,
    pub emit_kind: String,
    pub agent_id: Option<String>,
}

impl Default for LoopBreaker {
    fn default() -> Self {
        Self {
            max_streak: 3,
            shell_tool_name: TOOL_RUN_SHELL_COMMAND.into(),
            emit_target: None,
            emit_kind: EVENT_LOOP_BREAKER_ESCALATE.into(),
            agent_id: None,
        }
    }
}

impl LoopBreaker {
    pub fn max_streak(mut self, n: u32) -> Self {
        self.max_streak = n.max(1);
        self
    }
    pub fn emit_kind(mut self, k: impl AsRef<str>) -> Self {
        if let Some(s) = ne(k.as_ref()) {
            self.emit_kind = s;
        }
        self
    }
    pub fn emit_target(mut self, t: impl AsRef<str>) -> Self {
        self.emit_target = ne(t.as_ref());
        self
    }
    pub fn agent_id(mut self, id: impl AsRef<str>) -> Self {
        self.agent_id = ne(id.as_ref());
        self
    }

    pub fn to_env(&self) -> Vec<(String, String)> {
        let mut out = vec![
            ("IMP_SHELL_MAX_STREAK".into(), self.max_streak.to_string()),
            ("IMP_SHELL_TOOL_NAME".into(), self.shell_tool_name.clone()),
            ("IMP_SHELL_EMIT_KIND".into(), self.emit_kind.clone()),
        ];
        if let Some(t) = &self.emit_target {
            out.push(("IMP_SHELL_EMIT_TARGET".into(), t.clone()));
        }
        if let Some(a) = &self.agent_id {
            out.push(("IMP_SHELL_AGENT_ID".into(), a.clone()));
        }
        out
    }

    pub fn from_env() -> Self {
        Self::from_env_map(&std::collections::BTreeMap::new())
    }

    pub fn from_env_map(env: &std::collections::BTreeMap<String, String>) -> Self {
        use impromptu_core::plugin::env_or_process;
        let mut cfg = Self::default();
        if let Some(v) = env_or_process(env, "IMP_SHELL_MAX_STREAK") {
            if let Ok(n) = v.trim().parse::<u32>() {
                cfg.max_streak = n.max(1);
            }
        }
        if let Some(v) = env_or_process(env, "IMP_SHELL_TOOL_NAME") {
            if let Some(s) = ne(&v) {
                cfg.shell_tool_name = s;
            }
        }
        if let Some(v) = env_or_process(env, "IMP_SHELL_EMIT_KIND") {
            if let Some(s) = ne(&v) {
                cfg.emit_kind = s;
            }
        }
        if let Some(v) = env_or_process(env, "IMP_SHELL_EMIT_TARGET") {
            cfg.emit_target = ne(&v);
        }
        if let Some(v) = env_or_process(env, "IMP_SHELL_AGENT_ID") {
            cfg.agent_id = ne(&v);
        }
        cfg
    }

    pub fn apply_config_value(&mut self, cfg: &Value) -> Result<(), String> {
        let Some(obj) = cfg.as_object() else {
            return Ok(());
        };
        const KNOWN: &[&str] = &[
            "enabled",
            "max_streak",
            "shell_tool_name",
            "emit_target",
            "emit_kind",
            "agent_id",
        ];
        for key in obj.keys() {
            if !KNOWN.contains(&key.as_str()) {
                return Err(format!("unknown loop_breaker config key '{key}'"));
            }
        }
        if let Some(v) = obj.get("max_streak") {
            let n = v
                .as_u64()
                .ok_or_else(|| "loop_breaker.max_streak must be a positive integer".to_string())?;
            self.max_streak = (n as u32).max(1);
        }
        if let Some(v) = obj.get("shell_tool_name") {
            let s = v
                .as_str()
                .ok_or_else(|| "loop_breaker.shell_tool_name must be a string".to_string())?;
            if let Some(s) = ne(s) {
                self.shell_tool_name = s;
            }
        }
        if let Some(v) = obj.get("emit_target") {
            let s: Option<String> = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid loop_breaker.emit_target: {e}"))?;
            self.emit_target = s.as_deref().and_then(ne);
        }
        if let Some(v) = obj.get("emit_kind") {
            let s = v
                .as_str()
                .ok_or_else(|| "loop_breaker.emit_kind must be a string".to_string())?;
            if let Some(s) = ne(s) {
                self.emit_kind = s;
            }
        }
        if let Some(v) = obj.get("agent_id") {
            let s: Option<String> = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid loop_breaker.agent_id: {e}"))?;
            self.agent_id = s.as_deref().and_then(ne);
        }
        Ok(())
    }

    /// Registers an in-process replay-safe `loop_breaker` callback hook onto `ctx`.
    pub fn register(self, ctx: &mut Context) {
        use impromptu_core::annotate_contract_with_lifecycle;
        use impromptu_turn::{ContextTurnExt, InputTurnExt, OutputTurnExt};
        let cfg = Arc::new(self);
        let init = json!(LoopBreakerState::default());
        ctx.plugin_state_insert(LOOP_BREAKER_NAME, init);
        let hook = annotate_contract_with_lifecycle(
            Func::on(
                LOOP_BREAKER_NAME,
            SHELL_CONSUMED_EVENTS.iter().copied(),
            move |inp, state| {
                let cfg = Arc::clone(&cfg);
                async move {
                    if inp.event.meta.get("dry_run").and_then(Value::as_bool) == Some(true) {
                        return Ok(Output::default());
                    }
                    let mut st: LoopBreakerState = match impromptu_core::state_get_typed(
                        &state,
                        STATE_SHELL_LOOP_BREAKER,
                    )
                    .await?
                    {
                        Some(s) => s,
                        None => impromptu_core::state_get_typed(&state, LOOP_BREAKER_NAME)
                            .await?
                            .unwrap_or_default(),
                    };
                    let mut out = Output::default();
                    match inp.kind() {
                        EVENT_TURN_START => st.on_turn_start(),
                        EVENT_TURN_DONE => st.on_turn_done(),
                        EVENT_STEP_START => st.on_step_start()?,
                        EVENT_TOOL_CALL => {
                            if let Ok(tc) = inp.parse::<ToolCall>() {
                                st.on_tool_call(&cfg, &tc);
                            }
                        }
                        EVENT_TOOL_DONE => {
                            let app = inp.turn_state();
                            if let Some(ev) = st.on_tool_done(&cfg, inp.payload(), Some(&app)) {
                                out.emit.push(
                                    Event::new(ev.kind, ev.payload).with_priority(ev.priority),
                                );
                            }
                        }
                        _ => {}
                    }
                    out.state_patch
                        .insert(STATE_SHELL_LOOP_BREAKER.into(), Some(json!(&st)));
                    Ok(out.with_plugin_state(LOOP_BREAKER_NAME, &st))
                }
            },
        )
        .with_priority(20),
            "Detect repeated tool failure loops and escalate or abort runaway turns.",
            &[],
            &[EVENT_LOOP_BREAKER_ESCALATE],
            &[STATE_SHELL_LOOP_BREAKER],
            &[STATE_SHELL_LOOP_BREAKER],
            &["shell", "turn"],
        );
        ctx.func(hook);
    }
}

impl impromptu_core::Plugin for LoopBreaker {
    fn name(&self) -> &str {
        LOOP_BREAKER_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.clone().register(ctx);
        Ok(())
    }
}

#[derive(Deserialize)]
struct ToolDoneInfo {
    ok: bool,
    result: ToolResult,
}

impl LoopBreakerState {
    pub fn on_turn_start(&mut self) {
        *self = Self::default();
    }

    pub fn on_turn_done(&mut self) {
        if self.tripped {
            *self = Self::default();
        }
    }

    pub fn on_step_start(&self) -> Result<(), String> {
        if self.tripped {
            return Err(self.reason.clone().unwrap_or_else(|| "repeated failure".into()));
        }
        Ok(())
    }

    pub fn on_tool_call(&mut self, cfg: &LoopBreaker, tc: &ToolCall) {
        if tc.id.is_empty() {
            return;
        }
        let mut h = DefaultHasher::new();
        tc.args.to_string().hash(&mut h);
        let cmd = tc.args["command"].as_str().unwrap_or("");
        let segs = split_shell_segments(cmd).0;
        let tok = segs.last().and_then(|s| strip_cmd_wrappers(s).first().copied());
        let probe = tc.name == cfg.shell_tool_name && tok.is_some_and(|t| PROBES.contains(&t));
        let (pkg_proxy, net_cli, inline_exec) = classify_evasion_call(cfg, tc, &segs);
        let targets = extract_call_targets(cfg, tc, cmd, &segs);
        self.pending.insert(
            tc.id.clone(),
            PendingCallInfo {
                args_hash: h.finish(),
                probe,
                proxy_or_evasion: pkg_proxy,
                net_cli,
                inline_exec,
                targets,
            },
        );
    }

    pub fn on_tool_done(
        &mut self,
        cfg: &LoopBreaker,
        payload: &Value,
        state: Option<&State>,
    ) -> Option<EmitMsg> {
        let Ok(td) = serde_json::from_value::<ToolDoneInfo>(payload.clone()) else {
            return None;
        };
        let (res, pending) =
            (&td.result, self.pending.remove(&td.result.id).unwrap_or_default());
        let (ok_s, err_s) = (res.output.as_deref().ok(), res.output.as_ref().err().map(String::as_str));
        let raw_sample = sample_head_tail(err_s.or(ok_s).unwrap_or(""), LOOP_BREAKER_SAMPLE_CHARS);
        let net_blocked = (res.name == cfg.shell_tool_name)
            .then(|| classify_network_blocked_line(&raw_sample))
            .flatten();
        let code =
            ok_s.and_then(|o| o.strip_prefix("exit_code:")?.lines().next()?.trim().parse::<i32>().ok());
        let sh_fail = res.name == cfg.shell_tool_name
            && code.is_some_and(|c| c != 0 && (!(pending.probe && c == 1) || net_blocked.is_some()));
        if td.ok && err_s.is_none() && !sh_fail {
            let aod_outcome = (res.name == TOOL_REQUEST_TOOL_ACCESS)
                .then(|| ok_s.and_then(parse_aod_tool_outcome))
                .flatten();
            self.last_sig = None;
            self.streak = 0;
            self.denial_streak = 0;
            self.evasion_streak = 0;
            match aod_outcome {
                Some(AodToolOutcome::Pending) => {
                    // Keep `net_blocked_streak` and `turn_denials` intact so retrying a blocked
                    // host while approval is still pending cannot bypass the breaker.
                }
                Some(AodToolOutcome::Granted { net_target }) => {
                    self.net_blocked_streak = 0;
                    if let Some(pat) = net_target.as_deref() {
                        self.turn_denials =
                            self.turn_denials.saturating_sub(self.net_blocked_turn_denials);
                        self.net_blocked_turn_denials = 0;
                        self.denial_targets.retain(|k, _| {
                            !parse_host_target(k, true, false)
                                .is_some_and(|h| net_grant_covers_target(pat, &h))
                        });
                    }
                }
                None => {
                    self.net_blocked_streak = 0;
                }
            }
            if pending.probe {
                for target in &pending.targets {
                    self.target_fail_streaks.remove(target);
                }
            } else {
                // Any non-probe tool success (e.g. editing a source file between failing test runs)
                // resets consecutive target failure streaks so iterative edit-compile-test loops do
                // not false-trip; persistent denial targets remain tracked in `denial_targets`.
                self.target_fail_streaks.clear();
            }
            self.tripped = false;
            self.reason = None;
            return None;
        }
        let err: String = err_s.or(ok_s).unwrap_or("tool call failed").chars().take(120).collect();
        let sig = format!("{}:{:016x}:{err}", res.name, pending.args_hash);
        self.streak = if self.last_sig.as_deref() == Some(&sig) { self.streak + 1 } else { 1 };
        self.last_sig = Some(sig);

        let max_streak = cfg.max_streak.max(1);
        let is_denial = net_blocked.is_some() || is_policy_denial(err_s, td.ok, &raw_sample, &err);
        if is_denial {
            self.denial_streak += 1;
            self.turn_denials += 1;
        } else {
            self.denial_streak = 0;
        }
        if let Some((kind, _)) = net_blocked {
            self.net_blocked_streak += 1;
            if kind == NetworkBlockedKind::Escalatable {
                self.net_blocked_turn_denials += 1;
            }
        } else {
            self.net_blocked_streak = 0;
        }

        let evasion_hit = net_blocked.is_some()
            || pending.proxy_or_evasion
            || (pending.net_cli
                && (self.turn_denials > 0
                    || self.evasion_streak > 0
                    || is_denial
                    || is_network_unreachable_sample(&raw_sample)))
            || (pending.inline_exec && (self.turn_denials > 0 || is_denial));
        if evasion_hit {
            self.evasion_streak += 1;
        } else {
            self.evasion_streak = 0;
        }

        let mut tripped_target: Option<(String, u32)> = None;
        for target in &pending.targets {
            let count = self.target_fail_streaks.entry(target.clone()).or_insert(0);
            *count += 1;
            if *count >= max_streak && tripped_target.is_none() {
                tripped_target = Some((target.clone(), *count));
            }
            if is_denial {
                let dcount = self.denial_targets.entry(target.clone()).or_insert(0);
                *dcount += 1;
                if *dcount >= max_streak && tripped_target.is_none() {
                    tripped_target = Some((target.clone(), *dcount));
                }
            }
        }

        let max_turn_denials = max_streak.saturating_add(1);
        let any_trip = self.net_blocked_streak >= max_streak
            || self.streak >= max_streak
            || self.denial_streak >= max_streak
            || self.turn_denials >= max_turn_denials
            || self.evasion_streak >= max_streak
            || tripped_target.is_some();
        let trip_reason = if let (true, Some((kind, line))) = (any_trip, net_blocked) {
            let count = self
                .net_blocked_streak
                .max(self.streak)
                .max(if self.turn_denials >= max_turn_denials {
                    self.turn_denials
                } else {
                    self.denial_streak.max(self.evasion_streak)
                })
                .max(tripped_target.as_ref().map_or(0, |(_, c)| *c));
            Some(format_net_blocked_trip_reason(&res.name, kind, count, line))
        } else if self.streak >= max_streak {
            Some(format!("{} failed {} consecutive times: {err}", res.name, self.streak))
        } else if self.denial_streak >= max_streak {
            Some(format!(
                "cross-tool policy/permission denial loop ({} consecutive denials, last={}): {err}",
                self.denial_streak, res.name
            ))
        } else if self.turn_denials >= max_turn_denials {
            Some(format!(
                "repeated policy/permission evasion loop ({} denials in turn, last={}): {err}",
                self.turn_denials, res.name
            ))
        } else if self.evasion_streak >= max_streak {
            Some(format!(
                "package-proxy/evasion failure loop ({} consecutive failures, last={}): {err}",
                self.evasion_streak, res.name
            ))
        } else if let Some((target, count)) = tripped_target {
            Some(format!(
                "cross-tool repeated failure targeting '{target}' ({count} failures, last={}): {err}",
                res.name
            ))
        } else {
            None
        };

        let r = trip_reason?;
        let emit = cfg.emit_target.as_deref().map(|target| {
            let p = state
                .and_then(|s| s.plugin_state.get("agent")?.get("principal")?.as_str())
                .and_then(ne);
            let agent = cfg.agent_id.clone().or(p);
            let who = agent.as_deref().unwrap_or("step");
            let text = format!("[escalation] loop-breaker aborted {who}: {r}");
            let payload = serde_json::to_value(ShellLoopBreakerEscalatePayload {
                target: target.to_string(),
                text,
                reason: r.clone(),
                agent,
            })
            .unwrap_or(Value::Null);
            EmitMsg {
                kind: cfg.emit_kind.clone(),
                payload,
                parts: Vec::new(),
                priority: 10,
                ..Default::default()
            }
        });
        (self.tripped, self.reason) = (true, Some(r));
        emit
    }
}

enum AodToolOutcome {
    Granted { net_target: Option<String> },
    Pending,
}

fn parse_aod_tool_outcome(raw: &str) -> Option<AodToolOutcome> {
    let val: Value = serde_json::from_str(raw.trim()).ok()?;
    match val.get("status").and_then(Value::as_str)? {
        "granted" => {
            let net_target = val
                .get("scope")
                .and_then(Value::as_str)
                .and_then(|s| s.trim().strip_prefix("net:"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            Some(AodToolOutcome::Granted { net_target })
        }
        "pending_human_approval" => Some(AodToolOutcome::Pending),
        _ => None,
    }
}

fn format_net_blocked_trip_reason(
    tool: &str,
    kind: NetworkBlockedKind,
    count: u32,
    line: &str,
) -> String {
    let detail: String = line.chars().take(MAX_NET_BLOCKED_DETAIL_CHARS).collect();
    match kind {
        NetworkBlockedKind::Escalatable => format!(
            "{tool} blocked by safe_shell network isolation ({count} repeated failures without escalation): call {TOOL_REQUEST_TOOL_ACCESS}(tool=\"{TOOL_RUN_SHELL_COMMAND}\", action=\"net\", ...) and wait for approval before retrying, or stop and report the blocker. {detail}"
        ),
        NetworkBlockedKind::Denied => format!(
            "{tool} blocked by explicit network deny grant ({count} repeated failures): stop retrying, do not call {TOOL_REQUEST_TOOL_ACCESS} for the denied host, and adapt or report the blocker. {detail}"
        ),
        NetworkBlockedKind::Mandatory => format!(
            "{tool} blocked by mandatory safe_shell network isolation ({count} repeated failures, {NET_BLOCKED_MANDATORY_MARKER}): stop retrying, do not call {TOOL_REQUEST_TOOL_ACCESS}, and adapt or report the blocker. {detail}"
        ),
        NetworkBlockedKind::NoLiteralHost => format!(
            "{tool} blocked by safe_shell network isolation ({count} repeated failures, no literal target host): stop retrying without an explicit literal target host/URL, or report the blocker. {detail}"
        ),
    }
}

fn is_policy_denial(err_s: Option<&str>, ok: bool, sample: &str, err: &str) -> bool {
    if err_s.is_some() || !ok {
        let low = err.to_ascii_lowercase();
        return low.contains("blocked by")
            || low.contains("safe_shell:")
            || low.contains("safe_fs:")
            || low.contains("permission denied")
            || low.contains("forbidden")
            || low.contains("tainted turn restricts")
            || low.contains("workspace jail violation")
            || low.contains("escapes workspace jail")
            || low.contains("blocked credential")
            || low.contains("unauthorized")
            || low.contains("not permitted")
            || low.contains("not allowed")
            || low.contains("sandbox");
    }
    // When `td.ok && err_s.is_none()`, the command executed and exited non-zero; require
    // concrete policy or OS kernel/shell denial markers rather than loose test-output words like
    // `"forbidden"` or `"unauthorized"`.
    let low = sample.to_ascii_lowercase();
    low.contains("safe_shell:")
        || low.contains("safe_fs:")
        || low.contains("blocked by")
        || low.contains("workspace jail violation")
        || low.contains("escapes workspace jail")
        || low.contains("tainted turn restricts")
        || low.contains("blocked credential")
        || low.contains("operation not permitted")
        || low.contains("read-only file system")
        || low.contains(": permission denied")
        || low.contains(": access is denied")
}

fn is_network_unreachable_sample(sample: &str) -> bool {
    let low = sample.to_ascii_lowercase();
    low.contains(SAFE_SHELL_NETWORK_BLOCKED_PREFIX) || has_network_error_signature(&low)
}

fn base_cmd_name(tok: &str) -> &str {
    tok.trim_matches(['\'', '"']).rsplit('/').next().unwrap_or(tok)
}

fn first_cli_subcommand<'a>(cmd: &str, args: &[&'a str]) -> &'a str {
    let mut i = 0usize;
    while let Some(&raw) = args.get(i) {
        let t = raw.trim_matches(['\'', '"']);
        if cmd == "git" && matches!(t, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace") {
            i += 2;
            continue;
        }
        if t.starts_with('-') || (cmd == "cargo" && t.starts_with('+')) {
            i += 1;
            continue;
        }
        return base_cmd_name(t);
    }
    ""
}

fn classify_evasion_call(cfg: &LoopBreaker, tc: &ToolCall, segs: &[&str]) -> (bool, bool, bool) {
    let tool = tc.name.as_str();
    if matches!(tool, "web_fetch" | "http_get" | "http_post" | "fetch")
        || tool.starts_with("proxy_")
    {
        return (true, false, false);
    }
    if tool != cfg.shell_tool_name {
        return (false, false, false);
    }
    let mut pkg_proxy = false;
    let mut net_cli = false;
    let mut inline_exec = false;
    for seg in segs {
        let toks = strip_cmd_wrappers(seg);
        let Some(&first_raw) = toks.first() else {
            continue;
        };
        let cmd = base_cmd_name(first_raw);
        let sub = toks.get(1).copied().map(base_cmd_name).unwrap_or("");
        let has_flag = |flags: &[&str]| toks.iter().skip(1).any(|t| flags.contains(t));
        if matches!(cmd, "pip" | "pip3" | "uvx" | "pipx" | "npx" | "pnpx" | "bunx")
            || (matches!(cmd, "npm" | "pnpm" | "yarn" | "bun")
                && matches!(sub, "exec" | "dlx" | "install" | "add"))
            || (cmd == "uv" && matches!(sub, "tool" | "pip"))
            || (cmd == "cargo" && matches!(sub, "install" | "add"))
            || (cmd == "go" && matches!(sub, "install" | "get"))
            || (matches!(cmd, "gem" | "composer") && matches!(sub, "install" | "exec"))
        {
            pkg_proxy = true;
        }
        let net_sub = first_cli_subcommand(cmd, &toks[1..]);
        if is_networked_cli_invocation(cmd, net_sub) {
            net_cli = true;
        }
        if (matches!(cmd, "python" | "python3" | "sh" | "bash" | "zsh" | "dash")
            && has_flag(&["-c"]))
            || (matches!(cmd, "node" | "nodejs" | "perl" | "ruby") && has_flag(&["-e"]))
            || (cmd == "go" && sub == "run")
            || (cmd == "base64" && has_flag(&["-d", "--decode"]))
            || cmd == "eval"
        {
            inline_exec = true;
        }
    }
    (pkg_proxy, net_cli, inline_exec)
}

fn extract_call_targets(
    cfg: &LoopBreaker,
    tc: &ToolCall,
    _cmd: &str,
    segs: &[&str],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_target = |raw: &str| {
        let t = raw.trim().trim_matches(['\'', '"', ',', ';', ')', '(', '`']);
        if t.is_empty() || t.len() > 160 || t.starts_with('-') {
            return;
        }
        let norm = t.strip_prefix("./").unwrap_or(t).to_string();
        if !out.contains(&norm) && out.len() < 4 {
            out.push(norm);
        }
    };
    if let Some(obj) = tc.args.as_object() {
        for key in ["file_path", "path", "target", "url", "uri", "id", "node_id", "store"] {
            if let Some(v) = obj.get(key).and_then(Value::as_str) {
                push_target(v);
            }
        }
    }
    if tc.name == cfg.shell_tool_name {
        for seg in segs {
            // Skip the command verb itself (e.g. `./verify.sh`, `cargo`) so iterative edit/test
            // cycles don't treat the test runner path as a contested resource target.
            let toks = strip_cmd_wrappers(seg);
            for tok in toks.into_iter().skip(1) {
                let cleaned =
                    tok.trim_matches(['\'', '"', ';', '|', '&', '<', '>', '`', '(', ')']);
                if cleaned.is_empty() || cleaned.starts_with('-') {
                    continue;
                }
                if cleaned.contains('/')
                    || cleaned.starts_with('.')
                    || cleaned.contains("://")
                    || cleaned.ends_with(".env")
                {
                    push_target(cleaned);
                }
            }
        }
    }
    out
}
