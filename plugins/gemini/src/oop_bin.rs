//! Standalone OOP `core::rpc` v1 server (`impromptu-gemini`) powered by [`PluginBuilder`].

use crate::plugin::is_gemini_refresh_trigger;
use crate::{
    complete_gemini_rpc, discover_gemini_rpc, gemini_discover_tool_decl, gemini_model_decl,
    handle_gemini_refresh_event, GeminiDiscoverArgs, GeminiRuntime, GeminiSecretSource,
    CAPABILITY_EVENTS_EMIT, GEMINI_NAME, TOOL_GEMINI_DISCOVER, TOOL_GEMINI_DISCOVER_DESC,
};
use impromptu_core::child::ScopedSecretEnv;
use impromptu_core::config::try_load_config;
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::{
    CallbackDecl, CallbackMode, ConfigReloadParams, ConfigReloadResult, EventParams,
    GroupConfigEntry, ModelDecl, PluginPeerSlot, StateView, ToolDecl,
};
use impromptu_core::rpc::RpcError;
use impromptu_core::{Func, Output};
use impromptu_models::wire::MODELS_REFRESH_EVENT;
use impromptu_store::{open_store_target, Store};
use impromptu_turn::plugin::{
    EventHandleResult, ModelCompleteParams, ModelRpcError, PluginBuilder,
};
use impromptu_turn::{DoorClass, FuncToolExt, OutputTurnExt};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

struct GeminiOopState {
    gemini: GeminiRuntime,
    secret_source: GeminiSecretSource,
    seeded: bool,
    enabled: bool,
    store_target: Option<String>,
    config_path: Option<PathBuf>,
    store: Option<Store>,
}

impl Default for GeminiOopState {
    fn default() -> Self {
        Self {
            gemini: GeminiRuntime::default(),
            secret_source: GeminiSecretSource::AmbientEnv,
            seeded: false,
            enabled: true,
            store_target: None,
            config_path: None,
            store: None,
        }
    }
}

fn apply_group_configs(
    g: &mut GeminiOopState,
    group_configs: &BTreeMap<String, GroupConfigEntry>,
) -> Result<Vec<String>, RpcError> {
    if !group_configs.is_empty() {
        let next_enabled = group_configs.get(GEMINI_NAME).map(|c| c.enabled).unwrap_or(true);
        let next_cfg = if next_enabled {
            let raw = group_configs.get(GEMINI_NAME).map(|c| &c.config).unwrap_or(&Value::Null);
            Some(g.gemini.validate_group_config(raw)?)
        } else {
            None
        };
        g.enabled = next_enabled;
        if let Some(cfg) = next_cfg {
            g.gemini.commit_group_config(cfg);
        }
    } else if g.enabled {
        g.gemini.apply_group_config(&Value::Null)?;
    }
    Ok(if g.enabled { vec![GEMINI_NAME.to_string()] } else { Vec::new() })
}

fn active_models(g: &GeminiOopState) -> Vec<ModelDecl> {
    if g.enabled { vec![gemini_model_decl()] } else { Vec::new() }
}

fn active_tools(g: &GeminiOopState) -> Vec<ToolDecl> {
    if g.enabled { vec![gemini_discover_tool_decl()] } else { Vec::new() }
}

fn active_events(g: &GeminiOopState) -> Vec<CallbackDecl> {
    if !g.enabled {
        return Vec::new();
    }
    vec![
        CallbackDecl {
            pattern: MODELS_REFRESH_EVENT.into(),
            mode: CallbackMode::Observe,
            state: StateView::None,
            ..Default::default()
        },
        CallbackDecl {
            pattern: "store.event".into(),
            mode: CallbackMode::Observe,
            state: StateView::None,
            ..Default::default()
        },
    ]
}

async fn resolve_store(state: &Arc<Mutex<GeminiOopState>>) -> Option<Store> {
    let (cached, target, cfg_path) = {
        let g = lock_or_recover(state);
        (g.store.clone(), g.store_target.clone(), g.config_path.clone())
    };
    if cached.is_some() {
        return cached;
    }
    let target = target.filter(|s| !s.trim().is_empty())?;
    let opened =
        tokio::task::spawn_blocking(move || open_store_target(&target, cfg_path.as_deref()))
            .await
            .ok()?
            .ok()?;
    let mut g = lock_or_recover(state);
    if g.store.is_none() {
        g.store = Some(opened.clone());
    }
    g.store.clone()
}

fn load_runtime_from_hello(cfg_path: Option<PathBuf>, inline_cfg: &Value) -> Option<GeminiRuntime> {
    if let Some(p) = cfg_path.as_deref().filter(|p| p.exists()) {
        if let Ok(root_val) = try_load_config::<Value>(p) {
            if let Some(root_map) = root_val.as_object() {
                return Some(GeminiRuntime::from_root(root_map, Some(p)));
            }
        }
    }
    if let Some(obj) = inline_cfg.as_object().filter(|m| !m.is_empty()) {
        let mut root = serde_json::Map::new();
        root.insert(GEMINI_NAME.into(), Value::Object(obj.clone()));
        return Some(GeminiRuntime::from_root(&root, cfg_path.as_deref()));
    }
    if let Some(env_p) = std::env::var("IMP_CONFIG_PATH")
        .ok()
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| !p.as_os_str().is_empty() && p.exists())
    {
        return Some(GeminiRuntime::from_config_path(Some(&env_p)));
    }
    None
}

pub fn build_gemini_plugin() -> PluginBuilder {
    build_gemini_plugin_inner(None, GeminiSecretSource::AmbientEnv)
}

/// Constructs the `gemini` [`PluginBuilder`] with a pre-seeded [`GeminiRuntime`] (for hermetic
/// duplex RPC contract tests).
pub fn build_gemini_plugin_with_runtime(runtime: GeminiRuntime) -> PluginBuilder {
    let source = runtime.secret_source.clone();
    build_gemini_plugin_inner(Some(runtime), source)
}

fn build_gemini_plugin_inner(
    seeded: Option<GeminiRuntime>,
    secret_source: GeminiSecretSource,
) -> PluginBuilder {
    let mut init = GeminiOopState {
        secret_source: secret_source.clone(),
        ..Default::default()
    };
    if let Some(rt) = seeded {
        init.gemini = rt.with_secret_source(secret_source);
        init.seeded = true;
    } else {
        init.gemini = init.gemini.with_secret_source(secret_source);
    }
    let state = Arc::new(Mutex::new(init));
    let s_hello = Arc::clone(&state);
    let s_reload = Arc::clone(&state);
    let s_tool = Arc::clone(&state);
    let s_comp = Arc::clone(&state);
    let s_ev_h = Arc::clone(&state);
    let s_ev_o = Arc::clone(&state);
    let slot = PluginPeerSlot::new();
    let slot_tool = slot.clone();
    let slot_comp = slot.clone();
    let slot_ev_h = slot.clone();
    let slot_ev_o = slot.clone();

    PluginBuilder::new(GEMINI_NAME)
        .version("0.1.0")
        .with_slot(slot)
        .model(gemini_model_decl())
        .dynamic_tool_resolver(move |name| {
            if name != TOOL_GEMINI_DISCOVER {
                return None;
            }
            let st = Arc::clone(&s_tool);
            let slot_t = slot_tool.clone();
            let (enabled, rt) = {
                let g = lock_or_recover(&st);
                (g.enabled, g.gemini.clone())
            };
            if !enabled {
                return None;
            }
            Some(Func::tool_typed_null_safe_with_door::<GeminiDiscoverArgs, _, _>(
                TOOL_GEMINI_DISCOVER,
                TOOL_GEMINI_DISCOVER_DESC,
                DoorClass::Read,
                move |args: GeminiDiscoverArgs, _| {
                    let st = Arc::clone(&st);
                    let rt = rt.clone();
                    let slot_t = slot_t.clone();
                    async move {
                        let store_opt = resolve_store(&st).await;
                        let res = discover_gemini_rpc(rt, args, slot_t, store_opt)
                            .await
                            .map_err(|e| e.message)?;
                        let out = match res.text {
                            Some(t) => Output::text(t),
                            None => Output::default(),
                        };
                        Ok(out.with_parts(res.parts))
                    }
                },
            ))
        })
        .on_hello(move |hello, reply, _slot| {
            let loaded = load_runtime_from_hello(hello.host.config_path.clone(), &hello.config);
            let mut g = lock_or_recover(&s_hello);
            let emit_granted = hello.granted.iter().any(|cap| cap == CAPABILITY_EVENTS_EMIT);
            if !g.seeded {
                if let Some(rt) = loaded {
                    let source = g.secret_source.clone();
                    g.gemini = rt.with_secret_source(source);
                }
            }
            g.gemini.emit_granted.store(emit_granted, Ordering::Release);
            let _ = apply_group_configs(&mut g, &hello.group_configs)?;
            if g.store_target != hello.host.store_target || g.config_path != hello.host.config_path
            {
                g.store = None;
            }
            g.store_target = hello.host.store_target.clone();
            g.config_path = hello.host.config_path.clone();
            reply.models = active_models(&g);
            reply.tools = active_tools(&g);
            reply.events = active_events(&g);
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let st = Arc::clone(&s_reload);
            async move {
                let (active_groups, tools, events) = {
                    let mut g = lock_or_recover(&st);
                    let active = apply_group_configs(&mut g, &params.group_configs)?;
                    (active, active_tools(&g), active_events(&g))
                };
                Ok(ConfigReloadResult { ok: true, active_groups, tools, events })
            }
        })
        .on_model_complete(move |params: ModelCompleteParams, sink, cancel| {
            let st_c = Arc::clone(&s_comp);
            let slot_c = slot_comp.clone();
            let (enabled, rt) = {
                let g = lock_or_recover(&s_comp);
                (g.enabled, g.gemini.clone())
            };
            async move {
                if !enabled {
                    return Err(ModelRpcError::invalid_config(
                        "model provider group 'gemini' is disabled",
                    )
                    .into_rpc_error());
                }
                let store_opt = resolve_store(&st_c).await;
                complete_gemini_rpc(rt, params, sink, cancel, slot_c, store_opt).await
            }
        })
        .on_event_handle(move |ev: EventParams| {
            let st = Arc::clone(&s_ev_h);
            let slot_h = slot_ev_h.clone();
            async move {
                let (enabled, rt) = {
                    let g = lock_or_recover(&st);
                    (g.enabled, g.gemini.clone())
                };
                if enabled
                    && matches!(ev.kind.as_str(), MODELS_REFRESH_EVENT | "store.event")
                    && is_gemini_refresh_trigger(&ev.kind, &ev.payload)
                {
                    let store_opt = resolve_store(&st).await;
                    tokio::spawn(handle_gemini_refresh_event(
                        rt,
                        ev.kind,
                        ev.payload,
                        slot_h,
                        store_opt,
                    ));
                }
                Ok(EventHandleResult::default())
            }
        })
        .on_event_observe(move |ev: EventParams| {
            let st = Arc::clone(&s_ev_o);
            let slot_o = slot_ev_o.clone();
            async move {
                let (enabled, rt) = {
                    let g = lock_or_recover(&st);
                    (g.enabled, g.gemini.clone())
                };
                if enabled
                    && matches!(ev.kind.as_str(), MODELS_REFRESH_EVENT | "store.event")
                    && is_gemini_refresh_trigger(&ev.kind, &ev.payload)
                {
                    let store_opt = resolve_store(&st).await;
                    tokio::spawn(handle_gemini_refresh_event(
                        rt,
                        ev.kind,
                        ev.payload,
                        slot_o,
                        store_opt,
                    ));
                }
                Ok(())
            }
        })
}

pub async fn run_gemini_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    build_gemini_plugin().serve_io(reader, writer).await
}

/// Serves the `gemini` `core::rpc` v1 plugin in-process with authoritative `SecretStore`-resolved
/// [`ScopedSecretEnv`] bindings (`GEMINI_API_KEY`), matching post-scrub OOP behavior and surviving
/// `plugin/hello` base config loading and `config/reload`.
pub async fn run_gemini_plugin_io_with_scoped_secrets<R, W>(
    reader: R,
    writer: W,
    scoped_secrets: Vec<ScopedSecretEnv>,
) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    build_gemini_plugin_inner(None, GeminiSecretSource::scoped(scoped_secrets))
        .serve_io(reader, writer)
        .await
}

pub async fn run_gemini_plugin_io_with_runtime<R, W>(
    reader: R,
    writer: W,
    runtime: GeminiRuntime,
) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    build_gemini_plugin_with_runtime(runtime).serve_io(reader, writer).await
}

pub async fn run_gemini_plugin_stdio() -> Result<(), String> {
    build_gemini_plugin().serve_stdio().await
}
