//! Out-of-process `core::rpc` coordinator (`TurnRuntime`, `impromptu-turn`) and `PluginBuilder`.

use crate::config::{
    apply_turn_event_obj, build_turn_error_payload, extract_turn_error_text, summarize_turn_error,
    TurnConfig, TurnErrorInfo, DEFAULT_ERROR_MAX_CHARS, TURN_DONE_EVENT, TURN_ERROR_EVENT,
    TURN_STATE_KEY,
};
use crate::contract;
use crate::plugin::{
    CallbackDecl, CallbackMode, ConfigReloadParams, ConfigReloadResult, EmitMsg, EventHandleResult,
    EventParams, GroupConfigEntry, PluginBuilder, StateMeta, StateView,
};
use crate::policy::{self, TurnErrorGuardState, TurnRetry, TURN_ERROR_GUARD_KEY, TURN_RETRY_NAME};
use crate::StatePatch;
use impromptu_core::config::{resolve_config_path, try_load_config_section};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};

#[derive(Debug)]
struct TurnRuntimeState {
    fields: serde_json::Map<String, Value>,
    config_override: Option<TurnConfig>,
    turn_enabled: bool,
    retry_policy: Option<TurnRetry>,
    err_guard: TurnErrorGuardState,
}

impl Default for TurnRuntimeState {
    fn default() -> Self {
        Self {
            fields: serde_json::Map::new(),
            config_override: None,
            turn_enabled: true,
            retry_policy: Some(TurnRetry::default()),
            err_guard: TurnErrorGuardState::default(),
        }
    }
}

#[derive(Debug, Default)]
pub struct TurnRuntime {
    pub config: TurnConfig,
    pub config_err: Option<String>,
    state: Mutex<TurnRuntimeState>,
}

impl TurnRuntime {
    pub fn new(config: TurnConfig) -> Self {
        Self { config, config_err: None, state: Mutex::new(TurnRuntimeState::default()) }
    }

    /// Validates and applies a `plugin/hello` `params.config` payload.
    ///
    /// - `Value::Null` preserves the runtime's existing `self.config`.
    /// - Valid JSON objects override `max_model_retries` (and any future `TurnConfig` fields).
    /// - Non-object or malformed values fail closed with `InvalidParams` (`-32602`).
    pub fn apply_hello_config(&self, raw: &Value) -> Result<(), RpcError> {
        if raw.is_null() {
            return Ok(());
        }
        let parsed = TurnConfig::from_plugin_value(raw)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut rp) = st.retry_policy {
            rp.max_model_retries = parsed.max_model_retries;
        }
        st.config_override = Some(parsed);
        Ok(())
    }

    pub fn apply_group_configs(
        &self,
        group_configs: &BTreeMap<String, GroupConfigEntry>,
    ) -> Result<Vec<String>, RpcError> {
        if group_configs.is_empty() {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut active = Vec::new();
            if st.turn_enabled {
                active.push(contract::PLUGIN_NAME.to_string());
            }
            if st.retry_policy.is_some() {
                active.push(TURN_RETRY_NAME.to_string());
            }
            return Ok(active);
        }
        let turn_en = group_configs.get(contract::PLUGIN_NAME).map(|g| g.enabled).unwrap_or(true);
        let turn_override = match group_configs.get(contract::PLUGIN_NAME) {
            Some(entry) if !entry.config.is_null() && entry.config != json!({}) => {
                let mut clean = entry.config.clone();
                if let Some(m) = clean.as_object_mut() {
                    m.remove("enabled");
                }
                Some(
                    TurnConfig::from_plugin_value(&clean)
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?,
                )
            }
            _ => None,
        };
        let retry_en =
            turn_en && group_configs.get(TURN_RETRY_NAME).map(|g| g.enabled).unwrap_or(true);
        let next_retry = if retry_en {
            let raw = group_configs.get(TURN_RETRY_NAME).map(|g| &g.config).unwrap_or(&Value::Null);
            let mut rp = TurnRetry::from_config_value(raw)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let explicit_rp_retries =
                raw.as_object().is_some_and(|m| m.contains_key("max_model_retries"));
            if !explicit_rp_retries {
                if let Some(ref tc) = turn_override {
                    rp.max_model_retries = tc.max_model_retries;
                }
            }
            Some(rp)
        } else {
            None
        };
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.turn_enabled = turn_en;
        if let Some(tc) = turn_override {
            st.config_override = Some(tc);
        }
        st.retry_policy = next_retry;
        if st.retry_policy.is_none() {
            st.err_guard.reset();
        }
        let mut active = Vec::new();
        if st.turn_enabled {
            active.push(contract::PLUGIN_NAME.to_string());
        }
        if st.retry_policy.is_some() {
            active.push(TURN_RETRY_NAME.to_string());
        }
        Ok(active)
    }

    pub fn from_config_path(cfg_path: Option<&Path>) -> Self {
        match cfg_path {
            Some(p) => {
                let merged = (|| -> Result<TurnConfig, String> {
                    let mut base = serde_json::to_value(try_load_config_section::<TurnConfig>(
                        p,
                        contract::PLUGIN_NAME,
                    )?)
                    .map_err(|e| format!("failed to encode [turn] config: {e}"))?;
                    let plugin_ov = try_load_config_section::<Value>(p, "plugins.turn")?;
                    if let (Some(dst), Some(src)) = (base.as_object_mut(), plugin_ov.as_object()) {
                        let base_effort = dst
                            .get("effort")
                            .and_then(Value::as_str)
                            .map(crate::ReasoningEffort::parse)
                            .transpose()?;
                        for (k, v) in src {
                            if v.is_null() && dst.contains_key(k) {
                                continue;
                            }
                            dst.insert(k.clone(), v.clone());
                        }
                        if let Some(be) = base_effort {
                            if let Some(ov_str) = dst.get("effort").and_then(Value::as_str) {
                                let ov_ef = crate::ReasoningEffort::parse(ov_str)?;
                                let clamped = be.min(ov_ef);
                                dst.insert(
                                    "effort".into(),
                                    Value::String(clamped.as_str().to_string()),
                                );
                            }
                        }
                    }
                    serde_json::from_value::<TurnConfig>(base).map_err(|e| {
                        format!("invalid [turn]/[plugins.turn] in {}: {e}", p.display())
                    })
                })();
                match merged {
                    Ok(config) => Self::new(config),
                    Err(e) => Self {
                        config: TurnConfig::default(),
                        config_err: Some(e),
                        state: Mutex::new(TurnRuntimeState::default()),
                    },
                }
            }
            None => Self::default(),
        }
    }

    pub fn handle_event_with_meta(
        &self,
        kind: &str,
        payload: &Value,
        state_meta: Option<&StateMeta>,
    ) -> Result<EventHandleResult, RpcError> {
        if let Some(ref err) = self.config_err {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.turn_enabled {
            return Ok(EventHandleResult::default());
        }
        let max_retries = match st.retry_policy.as_ref() {
            Some(_) => st
                .config_override
                .as_ref()
                .map(|c| c.max_model_retries)
                .or_else(|| st.retry_policy.as_ref().map(|r| r.max_model_retries))
                .unwrap_or(self.config.max_model_retries),
            None => 0,
        };
        if !apply_turn_event_obj(
            &mut st.fields,
            kind,
            payload,
            max_retries,
            state_meta.map(|m| m.turns),
        ) {
            return Ok(EventHandleResult::default());
        }
        let mut emit = Vec::new();
        let mut guard_updated = false;
        if kind == TURN_DONE_EVENT {
            match payload["status"].as_str().unwrap_or("") {
                "error" if payload["turn_error_dispatched"].as_bool() != Some(true) => {
                    let summary = summarize_turn_error(
                        extract_turn_error_text(payload),
                        DEFAULT_ERROR_MAX_CHARS,
                    );
                    let (consecutive_errors, suppressed) = if let Some(policy) =
                        st.retry_policy.clone()
                    {
                        guard_updated = true;
                        let out =
                            st.err_guard.record_error(&summary, policy::now_epoch_ms(), &policy);
                        st.fields.insert("consecutive_errors".into(), json!(out.0));
                        st.fields.insert("last_error_suppressed".into(), json!(out.1));
                        out
                    } else {
                        (1, false)
                    };
                    if !suppressed {
                        let turn = payload["turn"].as_u64().unwrap_or(0);
                        let step = payload["step"].as_u64().unwrap_or(0);
                        let steps = payload["steps"].as_u64().unwrap_or(step);
                        let source = st
                            .fields
                            .get("source")
                            .and_then(|v| v.as_str())
                            .unwrap_or("turn")
                            .to_string();
                        let trigger_kind = st
                            .fields
                            .get("trigger_kind")
                            .and_then(|v| v.as_str())
                            .unwrap_or(TURN_DONE_EVENT)
                            .to_string();
                        emit.push(EmitMsg {
                            kind: TURN_ERROR_EVENT.into(),
                            payload: build_turn_error_payload(TurnErrorInfo {
                                turn,
                                step,
                                steps,
                                summary: &summary,
                                consecutive_errors,
                                suppressed: false,
                                source: &source,
                                trigger_kind: &trigger_kind,
                            }),
                            parts: Vec::new(),
                            priority: 0,
                            ..Default::default()
                        });
                    }
                }
                "completed" | "ok" => {
                    if st.retry_policy.is_some() {
                        st.err_guard.reset();
                        guard_updated = true;
                    }
                }
                _ => {}
            }
        }
        let mut ps = BTreeMap::new();
        ps.insert(TURN_STATE_KEY.into(), Value::Object(st.fields.clone()));
        if guard_updated {
            ps.insert(TURN_ERROR_GUARD_KEY.into(), json!(st.err_guard));
        }
        Ok(EventHandleResult {
            patch: Some(StatePatch { plugin_state_patch: ps, ..Default::default() }),
            emit,
            ..Default::default()
        })
    }
}

pub fn plugin_builder(runtime: TurnRuntime) -> PluginBuilder {
    let rt = Arc::new(runtime);
    let rt_hello = rt.clone();
    let rt_reload = rt.clone();
    let cb = |pattern: &str| CallbackDecl {
        pattern: pattern.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Meta,
        include_state: false,
        ..CallbackDecl::default()
    };
    PluginBuilder::new(contract::PLUGIN_NAME)
        .version(contract::PLUGIN_VERSION)
        .config::<TurnConfig>()
        .callbacks(contract::TURN_CONSUMED_EVENTS.iter().map(|p| cb(p)))
        .on_hello(move |params, _reply, _| {
            rt_hello.apply_hello_config(&params.config)?;
            let _ = rt_hello.apply_group_configs(&params.group_configs)?;
            Ok(())
        })
        .on_event_handle(move |ev: EventParams| {
            let rt = rt.clone();
            async move { rt.handle_event_with_meta(&ev.kind, &ev.payload, ev.state_meta.as_ref()) }
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let rt = rt_reload.clone();
            async move {
                rt.apply_hello_config(&params.config)?;
                let active_groups = rt.apply_group_configs(&params.group_configs)?;
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups,
                    tools: Vec::new(),
                    events: Vec::new(),
                })
            }
        })
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W, runtime: TurnRuntime) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder(runtime).serve_io(reader, writer).await
}

pub async fn run_stdio_plugin(explicit_cfg: Option<&Path>) -> Result<(), String> {
    let cfg_path = resolve_config_path(explicit_cfg);
    let runtime = TurnRuntime::from_config_path(cfg_path.as_deref());
    run_plugin_io(tokio::io::stdin(), tokio::io::stdout(), runtime).await
}
