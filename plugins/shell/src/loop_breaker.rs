//! Failure-streak circuit breaker [`LoopBreaker`], [`LoopBreakerState`], and `Context` hook.

use crate::contract::{
    ShellLoopBreakerEscalatePayload, EVENT_LOOP_BREAKER_ESCALATE, EVENT_STEP_START,
    EVENT_TOOL_CALL, EVENT_TOOL_DONE, EVENT_TURN_DONE, EVENT_TURN_START, SHELL_CONSUMED_EVENTS,
    TOOL_RUN_SHELL_COMMAND,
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

pub const LOOP_BREAKER_NAME: &str = "loop_breaker";
pub const STATE_SHELL_LOOP_BREAKER: &str = "shell.loop_breaker";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LoopBreakerState {
    pub last_sig: Option<String>,
    pub streak: u32,
    pub tripped: bool,
    pub reason: Option<String>,
    pub pending: BTreeMap<String, (u64, bool)>,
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
        let segs = split_shell_segments(tc.args["command"].as_str().unwrap_or("")).0;
        let tok = segs.last().and_then(|s| strip_cmd_wrappers(s).first().copied());
        let probe = tc.name == cfg.shell_tool_name && tok.is_some_and(|t| PROBES.contains(&t));
        self.pending.insert(tc.id.clone(), (h.finish(), probe));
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
        let (res, (hash, probe)) =
            (&td.result, self.pending.remove(&td.result.id).unwrap_or_default());
        let (ok_s, err_s) = (res.output.as_deref().ok(), res.output.as_ref().err().map(String::as_str));
        let code =
            ok_s.and_then(|o| o.strip_prefix("exit_code:")?.lines().next()?.trim().parse::<i32>().ok());
        let sh_fail =
            res.name == cfg.shell_tool_name && code.is_some_and(|c| c != 0 && !(probe && c == 1));
        if td.ok && err_s.is_none() && !sh_fail {
            (self.last_sig, self.streak, self.tripped, self.reason) = (None, 0, false, None);
            return None;
        }
        let err: String = err_s.or(ok_s).unwrap_or("tool call failed").chars().take(120).collect();
        let sig = format!("{}:{hash:016x}:{err}", res.name);
        self.streak = if self.last_sig.as_deref() == Some(&sig) { self.streak + 1 } else { 1 };
        self.last_sig = Some(sig);
        if self.streak < cfg.max_streak.max(1) {
            return None;
        }
        let r = format!("{} failed {} consecutive times: {err}", res.name, self.streak);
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
