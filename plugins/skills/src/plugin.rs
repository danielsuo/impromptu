//! Non-native `impromptu-skills` `core::rpc` protocol runtime.

use crate::contract::{
    SkillsAppStartPayload, SkillsCompactionDonePayload, SkillsPluginConfig, SkillsReloadParams,
    SkillsReloadResult, SkillsToolCallPayload, SkillsToolDonePayload, SkillsTurnDonePayload,
    SkillsTurnStartPayload, EVENT_APP_START, EVENT_COMPACTION_DONE, EVENT_TOOL_CALL,
    EVENT_TOOL_DONE, EVENT_TURN_DONE, EVENT_TURN_START, METHOD_SKILLS_RELOAD, PLUGIN_NAME,
    PLUGIN_VERSION, SKILLS_CALLBACK_SPECS,
};
use crate::{handle_app_start, handle_compaction_done, handle_turn_start};
use impromptu_core::plugin::{CallbackDecl, CallbackMode, EventParams, HelloParams, StateView};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_turn::plugin::{parse_agent_state, EventHandleResult, PluginBuilder};
use impromptu_turn::{StatePatch, TurnState as State};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
#[cfg(feature = "store")]
use {
    crate::store::{
        ensure_skill_tables, read_agent_skill_selection, read_channel_prompt_files,
        read_dynamic_skill_paths, read_role_skill_bindings, seed_skill_paths_from_config,
        sync_skills_state_to_store_inner,
    },
    crate::{
        ChannelPromptFiles, DynamicSkillPaths, RoleSkillBindings, SkillSelection, SkillsState,
    },
    impromptu_core::lock_or_recover,
    impromptu_store::{Caller, RpcStoreOpener, Store, StoreConfig, StoreOpener, StoreTarget},
    serde_json::Value,
    std::path::PathBuf,
    std::time::Instant,
    tokio::sync::{watch, Semaphore},
};

const DEFAULT_STORE_OP_TIMEOUT: Duration = Duration::from_millis(2_500);

#[cfg(feature = "store")]
#[derive(Clone)]
struct StoreBridgeSpec {
    raw_sp: String,
    principal: String,
    role: Option<String>,
    cfg_path: Option<PathBuf>,
    store_socket: Option<PathBuf>,
}

#[cfg(feature = "store")]
impl StoreBridgeSpec {
    fn from_hello(hello: &HelloParams) -> Result<Option<Self>, String> {
        let raw_sp = hello
            .host
            .store_target
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("IMP_STORE_TARGET")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                std::env::var("IMP_STORE_PATH")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            });
        let Some(raw_sp) = raw_sp else {
            return Ok(None);
        };
        let _ = StoreTarget::parse(&raw_sp)?;
        let cfg_path = hello.host.config_path.clone().or_else(|| {
            std::env::var_os("IMP_CONFIG_PATH")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        });
        let principal = hello
            .host
            .principal
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("IMP_PRINCIPAL")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| {
                let t = hello.agent_id.trim();
                if t.is_empty() {
                    "agent".into()
                } else {
                    t.into()
                }
            });
        let role = hello
            .host
            .role
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("IMP_ROLE")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            });
        Ok(Some(Self {
            raw_sp,
            principal,
            role,
            cfg_path,
            store_socket: None,
        }))
    }
}

#[cfg(feature = "store")]
struct StoreSnapshot {
    dyn_val: Value,
    sel_val: Value,
    role_bind_val: Value,
    chan_prompts_val: Option<Value>,
}

#[cfg(feature = "store")]
impl StoreSnapshot {
    fn apply(self, app: &mut State, patch: &mut StatePatch) {
        for (key, val) in [
            (DynamicSkillPaths::KEY, self.dyn_val),
            (SkillSelection::KEY, self.sel_val),
            (RoleSkillBindings::KEY, self.role_bind_val),
        ] {
            app.plugin_state.insert(key.into(), val.clone());
            patch.plugin_state_patch.insert(key.into(), val);
        }
        if let Some(cp) = self.chan_prompts_val {
            app.plugin_state
                .insert(ChannelPromptFiles::KEY.into(), cp.clone());
            patch
                .plugin_state_patch
                .insert(ChannelPromptFiles::KEY.into(), cp);
        }
    }
}

#[cfg(feature = "store")]
fn sync_key_parts(val: &Value) -> (&Value, u64) {
    let gen = val
        .get("reload_generation")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .max(1);
    (val.get("available").unwrap_or(&Value::Null), gen)
}

#[cfg(feature = "store")]
fn sync_key_matches(last: &Mutex<Option<(Value, u64)>>, val: &Value) -> bool {
    let (avail, gen) = sync_key_parts(val);
    let guard = lock_or_recover(last);
    guard
        .as_ref()
        .is_some_and(|(prev_avail, prev_gen)| *prev_gen == gen && avail == prev_avail)
}

#[cfg(feature = "store")]
struct SkillsStoreBridge {
    stores: Vec<Store>,
    principal: String,
    role: Option<String>,
    cfg_path: Option<PathBuf>,
    tables_ensured: std::sync::atomic::AtomicBool,
    last_synced: Mutex<Option<(Value, u64)>>,
}

#[cfg(feature = "store")]
impl SkillsStoreBridge {
    fn open(spec: &StoreBridgeSpec) -> Result<Self, String> {
        let opener = RpcStoreOpener::from_config_path(spec.cfg_path.as_deref())?
            .with_optional_store_socket(spec.store_socket.as_deref());
        let primary_tgt = StoreTarget::parse(&spec.raw_sp)?;
        let mut stores = vec![opener
            .open(&primary_tgt)
            .map_err(|e| format!("skills store open: {e}"))?];
        if let Ok(sc) = StoreConfig::load_from_path(spec.cfg_path.as_deref()) {
            let mut seen = vec![spec.raw_sp.clone()];
            for att in sc.attachments {
                if let Some(raw) = att.path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if let Ok(extra_tgt) = StoreTarget::parse(raw) {
                        let key = match &extra_tgt {
                            StoreTarget::Sqlite(p) => p.to_string_lossy().into_owned(),
                            StoreTarget::Uri(u) => u.clone(),
                            StoreTarget::Memory => "memory".into(),
                        };
                        if !seen.contains(&key) {
                            seen.push(key);
                            if let Ok(extra) = opener.open(&extra_tgt) {
                                stores.push(extra);
                            }
                        }
                    }
                }
            }
        }
        Ok(Self {
            stores,
            principal: spec.principal.clone(),
            role: spec.role.clone(),
            cfg_path: spec.cfg_path.clone(),
            tables_ensured: std::sync::atomic::AtomicBool::new(false),
            last_synced: Mutex::new(None),
        })
    }

    fn ensure_tables_once(&self) -> Result<(), String> {
        if self.tables_ensured.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(());
        }
        for st in &self.stores {
            ensure_skill_tables(st)?;
        }
        self.tables_ensured.store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    fn seed_and_inject(&self, channel: Option<&str>) -> Result<Option<StoreSnapshot>, String> {
        let caller = impromptu_store::human_caller();
        let scoped = std::env::var_os(impromptu_store::STORE_AUTH_TOKEN_ENV).is_some();
        self.ensure_tables_once()?;
        for st in &self.stores {
            if let Err(e) = seed_skill_paths_from_config(st, &caller, self.cfg_path.as_deref()) {
                if !scoped || !e.starts_with("permission denied:") {
                    return Err(e);
                }
            }
        }
        let mut snap = self.refresh_state()?;
        if let (Some(primary), Some(ref mut s), Some(ch)) = (
            self.stores.first(),
            snap.as_mut(),
            channel.map(str::trim).filter(|c| !c.is_empty()),
        ) {
            let cp = read_channel_prompt_files(primary, Some(ch))?;
            if !cp.prompt_files.is_empty() {
                s.chan_prompts_val = Some(
                    serde_json::to_value(&cp)
                        .map_err(|e| format!("encode channel prompt_files: {e}"))?,
                );
            }
        }
        Ok(snap)
    }

    fn refresh_state(&self) -> Result<Option<StoreSnapshot>, String> {
        let Some(primary) = self.stores.first() else {
            return Ok(None);
        };
        self.ensure_tables_once()?;
        let dyn_paths = read_dynamic_skill_paths(primary)?;
        let dyn_val =
            serde_json::to_value(&dyn_paths).map_err(|e| format!("encode dynamic skills: {e}"))?;

        let sel = read_agent_skill_selection(primary, &self.principal, self.role.as_deref())?;
        let sel_val =
            serde_json::to_value(&sel).map_err(|e| format!("encode skill selection: {e}"))?;

        let role_bind = read_role_skill_bindings(primary, self.role.as_deref())?;
        let role_bind_val = serde_json::to_value(&role_bind)
            .map_err(|e| format!("encode role skill bindings: {e}"))?;

        Ok(Some(StoreSnapshot {
            dyn_val,
            sel_val,
            role_bind_val,
            chan_prompts_val: None,
        }))
    }

    fn sync_from_val(&self, val: &Value) -> Result<(), String> {
        let (avail, gen) = sync_key_parts(val);
        let prev_gen = {
            let guard = lock_or_recover(&self.last_synced);
            if let Some((prev_avail, pg)) = guard.as_ref() {
                if *pg == gen && avail == prev_avail {
                    return Ok(());
                }
                Some(*pg)
            } else {
                None
            }
        };
        let force_reread = prev_gen.map_or(gen > 1, |pg| gen > pg);
        let st: SkillsState =
            serde_json::from_value(val.clone()).map_err(|e| format!("decode SkillsState: {e}"))?;
        self.ensure_tables_once()?;
        let scoped = std::env::var_os(impromptu_store::STORE_AUTH_TOKEN_ENV).is_some();
        let caller = if scoped {
            Caller::new(if self.principal.is_empty() { "skills" } else { &self.principal })
        } else {
            impromptu_store::human_caller()
        };
        for store in &self.stores {
            if let Err(e) = sync_skills_state_to_store_inner(
                store,
                &caller,
                &self.principal,
                self.role.as_deref(),
                &st,
                force_reread,
            ) {
                if !scoped || !e.starts_with("permission denied:") {
                    return Err(e);
                }
            }
        }
        *lock_or_recover(&self.last_synced) = Some((avail.clone(), gen));
        Ok(())
    }
}

#[cfg(feature = "store")]
type OpenWatchRx = watch::Receiver<Option<Result<Arc<SkillsStoreBridge>, String>>>;

#[cfg(feature = "store")]
enum StoreSlotState {
    Disabled,
    ConfigError(Option<String>),
    Pending {
        gen: u64,
        spec: StoreBridgeSpec,
        opening: Option<(Instant, OpenWatchRx)>,
    },
    Ready {
        bridge: Arc<SkillsStoreBridge>,
    },
}

#[cfg(feature = "store")]
#[derive(Clone)]
struct StoreBridgeSlot {
    timeout: Duration,
    store_socket: Option<PathBuf>,
    gen: Arc<Mutex<u64>>,
    inner: Arc<Mutex<StoreSlotState>>,
    open_sem: Arc<Semaphore>,
    read_sem: Arc<Semaphore>,
    sync_sem: Arc<Semaphore>,
}

#[cfg(feature = "store")]
impl StoreBridgeSlot {
    fn new(timeout: Duration, store_socket: Option<PathBuf>) -> Self {
        Self {
            timeout,
            store_socket,
            gen: Arc::new(Mutex::new(0)),
            inner: Arc::new(Mutex::new(StoreSlotState::Disabled)),
            open_sem: Arc::new(Semaphore::new(1)),
            read_sem: Arc::new(Semaphore::new(1)),
            sync_sem: Arc::new(Semaphore::new(1)),
        }
    }

    fn configure_from_hello(&self, hello: &HelloParams) {
        let next_gen = {
            let mut g = lock_or_recover(&self.gen);
            *g = g.wrapping_add(1);
            *g
        };
        match StoreBridgeSpec::from_hello(hello) {
            Ok(Some(mut spec)) => {
                spec.store_socket = self.store_socket.clone();
                {
                    let mut st = lock_or_recover(&self.inner);
                    *st = StoreSlotState::Pending {
                        gen: next_gen,
                        spec,
                        opening: None,
                    };
                }
                if tokio::runtime::Handle::try_current().is_ok() {
                    let _ = self.start_open_if_idle();
                }
            }
            Ok(None) => {
                *lock_or_recover(&self.inner) = StoreSlotState::Disabled;
            }
            Err(e) => {
                *lock_or_recover(&self.inner) = StoreSlotState::ConfigError(Some(e));
            }
        }
    }

    fn start_open_if_idle(&self) -> Option<(Instant, OpenWatchRx)> {
        let mut st = lock_or_recover(&self.inner);
        let StoreSlotState::Pending {
            gen,
            spec,
            opening,
        } = &mut *st
        else {
            return None;
        };
        if let Some((started_at, rx)) = opening {
            return Some((*started_at, rx.clone()));
        }
        let Ok(permit) = self.open_sem.clone().try_acquire_owned() else {
            return None;
        };
        let (tx, rx) = watch::channel(None);
        let started_at = Instant::now();
        *opening = Some((started_at, rx.clone()));
        let cur_gen = *gen;
        let spec_c = spec.clone();
        let inner_arc = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let res = SkillsStoreBridge::open(&spec_c).map(Arc::new);
            {
                let mut g = lock_or_recover(&inner_arc);
                if let StoreSlotState::Pending {
                    gen: active_gen,
                    opening: active_open,
                    ..
                } = &mut *g
                {
                    if *active_gen == cur_gen {
                        match &res {
                            Ok(br) => {
                                *g = StoreSlotState::Ready {
                                    bridge: Arc::clone(br),
                                };
                            }
                            Err(_) => {
                                *active_open = None;
                            }
                        }
                    }
                }
            }
            let _ = tx.send(Some(res));
        });
        Some((started_at, rx))
    }

    async fn get_bridge_bounded(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<Option<Arc<SkillsStoreBridge>>, RpcError> {
        let wait_target = {
            let mut st = lock_or_recover(&self.inner);
            match &mut *st {
                StoreSlotState::Disabled => return Ok(None),
                StoreSlotState::ConfigError(err_opt) => {
                    if let Some(err) = err_opt.take() {
                        return Err(RpcError::new(RpcErrorCode::InternalError, err));
                    }
                    return Ok(None);
                }
                StoreSlotState::Ready { bridge } => return Ok(Some(Arc::clone(bridge))),
                StoreSlotState::Pending { opening, .. } => {
                    opening.as_ref().map(|(s, rx)| (*s, rx.clone()))
                }
            }
        };

        let (started_at, mut rx) = match wait_target {
            Some(pair) => pair,
            None => match self.start_open_if_idle() {
                Some(pair) => pair,
                None => {
                    let st = lock_or_recover(&self.inner);
                    return match &*st {
                        StoreSlotState::Ready { bridge } => Ok(Some(Arc::clone(bridge))),
                        _ => Ok(None),
                    };
                }
            },
        };

        if let Some(res) = rx.borrow().as_ref() {
            return match res {
                Ok(br) => Ok(Some(Arc::clone(br))),
                Err(e) => {
                    eprintln!("[skills] store bridge open unavailable (failing open): {e}");
                    Ok(None)
                }
            };
        }

        let elapsed = started_at.elapsed();
        if elapsed >= self.timeout {
            return Ok(None);
        }
        let rem = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(self.timeout.saturating_sub(elapsed));
        if rem.is_zero() {
            return Ok(None);
        }

        let waited = tokio::time::timeout(rem, rx.wait_for(|v| v.is_some())).await;
        match waited {
            Ok(Ok(guard)) => match guard.as_ref() {
                Some(Ok(br)) => Ok(Some(Arc::clone(br))),
                Some(Err(e)) => {
                    eprintln!("[skills] store bridge open unavailable (failing open): {e}");
                    Ok(None)
                }
                None => Ok(None),
            },
            Ok(Err(_)) => Ok(None),
            Err(_) => {
                eprintln!(
                    "[skills] store bridge open timed out after {:?} (failing open)",
                    self.timeout
                );
                Ok(None)
            }
        }
    }

    async fn seed_and_inject_bounded(
        &self,
        bridge: &Arc<SkillsStoreBridge>,
        channel: Option<String>,
        deadline: tokio::time::Instant,
    ) -> Result<(Option<StoreSnapshot>, bool), String> {
        let Ok(permit) = self.read_sem.clone().try_acquire_owned() else {
            eprintln!("[skills] store seed/read busy (failing open)");
            return Ok((None, false));
        };
        let rem = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(self.timeout);
        if rem.is_zero() {
            return Ok((None, false));
        }
        let br = Arc::clone(bridge);
        let fut = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            br.seed_and_inject(channel.as_deref())
        });
        match tokio::time::timeout(rem, fut).await {
            Ok(Ok(Ok(snap))) => Ok((snap, true)),
            Ok(Ok(Err(e))) if e.starts_with("invalid ") => Err(e),
            Ok(Ok(Err(e))) => {
                eprintln!("[skills] store seed_and_inject failed (failing open): {e}");
                Ok((None, false))
            }
            Ok(Err(e)) => {
                eprintln!("[skills] store seed_and_inject join error (failing open): {e}");
                Ok((None, false))
            }
            Err(_) => {
                eprintln!(
                    "[skills] store seed_and_inject timed out after {:?} (failing open)",
                    rem
                );
                Ok((None, false))
            }
        }
    }

    async fn refresh_state_bounded(
        &self,
        bridge: &Arc<SkillsStoreBridge>,
        deadline: tokio::time::Instant,
    ) -> (Option<StoreSnapshot>, bool) {
        let Ok(permit) = self.read_sem.clone().try_acquire_owned() else {
            eprintln!("[skills] store refresh busy (failing open)");
            return (None, false);
        };
        let rem = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(self.timeout);
        if rem.is_zero() {
            return (None, false);
        }
        let br = Arc::clone(bridge);
        let fut = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            br.refresh_state()
        });
        match tokio::time::timeout(rem, fut).await {
            Ok(Ok(Ok(snap))) => (snap, true),
            Ok(Ok(Err(e))) => {
                eprintln!("[skills] store refresh_state failed (failing open): {e}");
                (None, false)
            }
            Ok(Err(e)) => {
                eprintln!("[skills] store refresh_state join error (failing open): {e}");
                (None, false)
            }
            Err(_) => {
                eprintln!(
                    "[skills] store refresh_state timed out after {:?} (failing open)",
                    rem
                );
                (None, false)
            }
        }
    }

    async fn sync_from_val_bounded(
        &self,
        bridge: &Arc<SkillsStoreBridge>,
        val: Value,
        deadline: tokio::time::Instant,
    ) {
        if sync_key_matches(&bridge.last_synced, &val) {
            return;
        }
        let Ok(permit) = self.sync_sem.clone().try_acquire_owned() else {
            return;
        };
        let rem = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(self.timeout);
        if rem.is_zero() {
            return;
        }
        let br = Arc::clone(bridge);
        let fut = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            br.sync_from_val(&val)
        });
        match tokio::time::timeout(rem, fut).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => {
                eprintln!("[skills] store sync failed (failing open): {e}");
            }
            Ok(Err(e)) => {
                eprintln!("[skills] store sync join error (failing open): {e}");
            }
            Err(_) => {
                eprintln!("[skills] store sync timed out after {:?} (failing open)", rem);
            }
        }
    }
}

fn merge_patch(dst: &mut StatePatch, src: StatePatch) {
    if src.prepend_system.is_some() {
        dst.prepend_system = src.prepend_system;
    }
    if src.append_system.is_some() {
        dst.append_system = src.append_system;
    }
    if src.replace_messages.is_some() {
        dst.replace_messages = src.replace_messages;
    }
    if !src.append_messages.is_empty() {
        dst.append_messages.extend(src.append_messages);
    }
    if src.allow_tools.is_some() {
        dst.allow_tools = src.allow_tools;
    }
    if src.deny_tools.is_some() {
        dst.deny_tools = src.deny_tools;
    }
    for (k, v) in src.plugin_state_patch {
        dst.plugin_state_patch.insert(k, v);
    }
}

fn retain_enabled_group_callbacks(
    reply: &mut impromptu_core::plugin::HelloReply,
    skills_enabled: bool,
    guards_enabled: bool,
) {
    if skills_enabled && guards_enabled {
        return;
    }
    reply.events.retain(|cb| {
        let wanted_by_skills = skills_enabled
            && matches!(
                cb.pattern.as_str(),
                EVENT_APP_START | EVENT_TURN_START | EVENT_TURN_DONE | EVENT_COMPACTION_DONE
            );
        let wanted_by_guards =
            guards_enabled && crate::SKILL_GUARDS_EVENTS.contains(&cb.pattern.as_str());
        wanted_by_skills || wanted_by_guards
    });
}

struct HelloConfigSlot {
    hello: HelloParams,
    config: SkillsPluginConfig,
    /// `true` once `config/reload` supplies an explicit non-null `config`, allowing it to override
    /// on-disk `host.config_path` values (including clearing `pinned_skills` to `[]`).
    reloaded: bool,
    env: std::collections::BTreeMap<String, String>,
}

fn parse_skills_env_list(raw: &str) -> Vec<String> {
    let t = raw.trim();
    if t.is_empty() {
        return Vec::new();
    }
    if t.starts_with('[') {
        if let Ok(items) = serde_json::from_str::<Vec<String>>(t) {
            return items.into_iter().filter(|s| !s.trim().is_empty()).collect();
        }
    }
    vec![t.to_string()]
}

fn hydrate_skills_config_state(s: &mut State, hello_slot: &Arc<Mutex<Option<HelloConfigSlot>>>) {
    let guard = impromptu_core::lock_or_recover(hello_slot);
    let Some(HelloConfigSlot {
        hello: ref h,
        config: ref parsed_cfg,
        reloaded,
        ref env,
    }) = *guard
    else {
        return;
    };
    let mut cfg_st: crate::SkillsConfigState =
        crate::read_plugin_state(s, crate::SkillsConfigState::KEY).unwrap_or_default();
    if cfg_st.config_path.is_none() {
        cfg_st.config_path = h.host.config_path.clone();
    }
    if cfg_st.role.is_none() {
        cfg_st.role = h.host.role.clone().or_else(|| {
            env.get("IMP_ROLE")
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        });
    }
    if cfg_st.cwd.is_none() {
        cfg_st.cwd = h.host.cwd.clone().or_else(|| {
            env.get("IMP_CWD")
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from)
        });
    }
    if cfg_st.channel.is_none() {
        if let Some(ch) = env.get("IMP_CHANNEL").map(|v| v.trim()).filter(|v| !v.is_empty()) {
            cfg_st.channel = Some(ch.to_string());
        }
    }
    if cfg_st.workspace.is_none() {
        if let Some(ws) = env.get("IMP_WORKSPACE").map(|v| v.trim()).filter(|v| !v.is_empty()) {
            cfg_st.workspace = Some(std::path::PathBuf::from(ws));
        }
    }
    if cfg_st.paths.is_empty() {
        if let Some(raw) = env.get("IMP_SKILLS_CLI") {
            cfg_st.paths = parse_skills_env_list(raw);
        }
    }
    if cfg_st.fallback_paths.is_empty() {
        if let Some(raw) = env.get("IMP_SKILL_FALLBACK_PATHS") {
            cfg_st.fallback_paths = parse_skills_env_list(raw)
                .into_iter()
                .map(std::path::PathBuf::from)
                .collect();
        }
    }
    if cfg_st.config_path.is_none() {
        if cfg_st.workspace.is_none() {
            if let Some(ws) = parsed_cfg.workspace.as_deref() {
                cfg_st.workspace = Some(std::path::PathBuf::from(ws.trim()));
            }
        }
        if parsed_cfg.enforce_allowed_tools && cfg_st.enforce_allowed_tools.is_none() {
            cfg_st.enforce_allowed_tools = Some(true);
        }
        if cfg_st.fallback_paths.is_empty()
            && cfg_st.paths.is_empty()
            && !parsed_cfg.paths.is_empty()
        {
            cfg_st.fallback_paths = parsed_cfg
                .paths
                .iter()
                .map(|p| std::path::PathBuf::from(p.trim()))
                .collect();
        }
        if cfg_st.pinned_skills.is_empty() && !parsed_cfg.pinned_skills.is_empty() {
            cfg_st.pinned_skills = parsed_cfg.pinned_skills.clone();
        }
        if cfg_st.channel_prompt_files.is_empty() && !parsed_cfg.channel_prompt_files.is_empty() {
            cfg_st.channel_prompt_files = parsed_cfg.channel_prompt_files.clone();
        }
    }
    if reloaded {
        cfg_st.pinned_skills = parsed_cfg.pinned_skills.clone();
        cfg_st.pinned_skills_override = true;
        cfg_st.channel_prompt_files = parsed_cfg.channel_prompt_files.clone();
        cfg_st.channel_prompt_files_override = true;
    }
    if parsed_cfg.no_global_skills {
        cfg_st.no_global_skills = true;
    }
    if cfg_st.paths.is_empty() {
        if let Some(cli_p) = parsed_cfg.skills_cli.as_deref() {
            cfg_st.paths = vec![cli_p.trim().to_string()];
        }
    }
    if let Ok(v) = serde_json::to_value(&cfg_st) {
        s.plugin_state.insert(crate::SkillsConfigState::KEY.into(), v);
    }
}

#[cfg(feature = "store")]
fn resolve_store_channel_hint(s: &State, payload: &Value) -> Option<String> {
    if let Some(ch) = payload
        .get("channel")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        return Some(ch.to_string());
    }
    let cfg_st: crate::SkillsConfigState =
        crate::read_plugin_state(s, crate::SkillsConfigState::KEY).unwrap_or_default();
    if let Some(ch) = cfg_st.channel.filter(|c| !c.trim().is_empty()) {
        return Some(ch);
    }
    if let Ok(ch) = std::env::var("IMP_CHANNEL") {
        if !ch.trim().is_empty() {
            return Some(ch);
        }
    }
    if let Ok(rs) = crate::discovery::resolve_role_settings(
        cfg_st.config_path.as_deref(),
        cfg_st.role.as_deref(),
        cfg_st.shell_access,
        cfg_st.no_global_skills,
        &[],
    ) {
        if rs.channel.is_some() {
            return rs.channel;
        }
    }
    None
}

async fn dispatch_plugin_event(
    kind: &str,
    payload: &serde_json::Value,
    s: &mut State,
    skills_enabled: bool,
    guards_policy: &crate::SkillGuards,
    bust_cache_slot: &AtomicBool,
    #[cfg(feature = "store")] store_slot: &StoreBridgeSlot,
) -> Result<StatePatch, RpcError> {
    let bad = |e: String| RpcError::new(RpcErrorCode::InvalidParams, e);
    match kind {
        EVENT_APP_START => {
            let _ = SkillsAppStartPayload::from_event_payload(payload)?;
            if !skills_enabled {
                return Ok(StatePatch::default());
            }
            let mut out = StatePatch::default();
            #[cfg(feature = "store")]
            let (bridge_opt, store_healthy) = {
                let deadline = tokio::time::Instant::now() + store_slot.timeout;
                let br = store_slot.get_bridge_bounded(deadline).await?;
                let mut healthy = true;
                if let Some(ref b) = br {
                    let ch_hint = resolve_store_channel_hint(s, payload);
                    let (snap, ok) = store_slot
                        .seed_and_inject_bounded(b, ch_hint, deadline)
                        .await
                        .map_err(bad)?;
                    if let Some(snap) = snap {
                        snap.apply(s, &mut out);
                    }
                    healthy = ok;
                }
                (br, healthy)
            };
            let snap = s.clone();
            let p_c = payload.clone();
            let sub = tokio::task::spawn_blocking(move || handle_app_start(&snap, &p_c))
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
                .map_err(bad)?;
            merge_patch(&mut out, sub);
            #[cfg(feature = "store")]
            if store_healthy {
                if let (Some(br), Some(sv)) = (
                    bridge_opt.as_ref(),
                    out.plugin_state_patch.get(SkillsState::KEY).cloned(),
                ) {
                    let deadline = tokio::time::Instant::now() + store_slot.timeout;
                    store_slot.sync_from_val_bounded(br, sv, deadline).await;
                }
            }
            Ok(out)
        }
        EVENT_TURN_START => {
            let _ = SkillsTurnStartPayload::from_event_payload(payload)?;
            let mut out = StatePatch::default();
            if skills_enabled {
                #[cfg(feature = "store")]
                let (bridge_opt, store_healthy) = {
                    let deadline = tokio::time::Instant::now() + store_slot.timeout;
                    let br = store_slot.get_bridge_bounded(deadline).await?;
                    let mut healthy = true;
                    if let Some(ref b) = br {
                        let (snap, ok) = store_slot.refresh_state_bounded(b, deadline).await;
                        if let Some(snap) = snap {
                            snap.apply(s, &mut out);
                        }
                        healthy = ok;
                    }
                    (br, healthy)
                };
                let rpc_bust = bust_cache_slot.swap(false, Ordering::AcqRel);
                let turn_payload = if rpc_bust {
                    let mut obj = match payload {
                        serde_json::Value::Object(map) => map.clone(),
                        _ => serde_json::Map::new(),
                    };
                    obj.insert("bust_cache".into(), serde_json::Value::Bool(true));
                    std::borrow::Cow::Owned(serde_json::Value::Object(obj))
                } else {
                    std::borrow::Cow::Borrowed(payload)
                };
                let snap = s.clone();
                let tp_owned = turn_payload.into_owned();
                let guards_on = guards_policy.enabled;
                let sub = tokio::task::spawn_blocking(move || {
                    if guards_on {
                        handle_turn_start(&snap, &tp_owned)
                    } else {
                        crate::handle_turn_start_capability_only(&snap, &tp_owned)
                    }
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
                .map_err(bad)?;
                merge_patch(&mut out, sub);
                #[cfg(feature = "store")]
                if store_healthy {
                    if let (Some(br), Some(sv)) = (
                        bridge_opt.as_ref(),
                        out.plugin_state_patch.get(SkillsState::KEY).cloned(),
                    ) {
                        let deadline = tokio::time::Instant::now() + store_slot.timeout;
                        store_slot.sync_from_val_bounded(br, sv, deadline).await;
                    }
                }
            } else if guards_policy.enabled {
                let snap = s.clone();
                let gp = guards_policy.clone();
                out = tokio::task::spawn_blocking(move || crate::handle_guard_turn_start(&snap, &gp))
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
                    .map_err(bad)?;
            }
            Ok(out)
        }
        EVENT_TURN_DONE => {
            let _ = SkillsTurnDonePayload::from_event_payload(payload)?;
            if skills_enabled {
                #[cfg(feature = "store")]
                if let Some(sv) = s.plugin_state.get(SkillsState::KEY).cloned() {
                    let deadline = tokio::time::Instant::now() + store_slot.timeout;
                    if let Some(ref br) = store_slot.get_bridge_bounded(deadline).await? {
                        store_slot.sync_from_val_bounded(br, sv, deadline).await;
                    }
                }
            }
            Ok(StatePatch::default())
        }
        EVENT_COMPACTION_DONE => {
            let _ = SkillsCompactionDonePayload::from_event_payload(payload)?;
            if !skills_enabled {
                return Ok(StatePatch::default());
            }
            let snap = s.clone();
            let p_c = payload.clone();
            tokio::task::spawn_blocking(move || handle_compaction_done(&snap, &p_c))
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
                .map_err(bad)
        }
        EVENT_TOOL_CALL => {
            let _ = SkillsToolCallPayload::from_event_payload(payload)?;
            crate::handle_tool_call_with_policy(s, payload, guards_policy).map_err(bad)
        }
        EVENT_TOOL_DONE => {
            let _ = SkillsToolDonePayload::from_event_payload(payload)?;
            crate::handle_tool_done_with_policy(s, payload, guards_policy).map_err(bad)
        }
        _ => Ok(StatePatch::default()),
    }
}

pub fn plugin_builder() -> PluginBuilder {
    plugin_builder_with_store_timeout(DEFAULT_STORE_OP_TIMEOUT)
}

#[doc(hidden)]
pub fn plugin_builder_with_store_timeout(store_timeout: Duration) -> PluginBuilder {
    plugin_builder_with_opts(store_timeout, std::collections::BTreeMap::new(), true)
}

fn plugin_builder_with_opts(
    store_timeout: Duration,
    env: std::collections::BTreeMap<String, String>,
    allow_chdir: bool,
) -> PluginBuilder {
    #[cfg(not(feature = "store"))]
    let _ = store_timeout;
    let hello_slot: Arc<Mutex<Option<HelloConfigSlot>>> = Arc::default();
    let groups_slot: Arc<Mutex<(bool, crate::SkillGuards)>> =
        Arc::new(Mutex::new((true, crate::SkillGuards::default())));
    let bust_cache_slot = Arc::new(AtomicBool::new(false));
    let (hello_set, hello_reload) = (hello_slot.clone(), hello_slot.clone());
    let (groups_hello, groups_reload, groups_reload_rpc) =
        (groups_slot.clone(), groups_slot.clone(), groups_slot.clone());
    let bust_rpc = bust_cache_slot.clone();
    #[cfg(feature = "store")]
    let store_socket = env
        .get(impromptu_store::STORE_SOCKET_ENV)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    #[cfg(feature = "store")]
    let store_slot = StoreBridgeSlot::new(store_timeout, store_socket);
    #[cfg(feature = "store")]
    let store_hello = store_slot.clone();

    let callbacks: Vec<CallbackDecl> = SKILLS_CALLBACK_SPECS
        .iter()
        .map(|spec| CallbackDecl {
            pattern: spec.pattern.into(),
            mode: CallbackMode::Blocking,
            state: StateView::Own,
            include_state: true,
            timeout_ms: Some(spec.timeout_ms),
            on_timeout: spec.on_timeout,
            ..CallbackDecl::default()
        })
        .collect();

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .callbacks(callbacks)
        .config_schema(SkillsPluginConfig::ui_config_schema())
        .on_hello(move |params, reply, _| {
            let parsed_cfg = SkillsPluginConfig::from_plugin_value(&params.config)?;
            let skills_enabled = params
                .group_configs
                .get(PLUGIN_NAME)
                .is_none_or(|g| g.enabled);
            let guards = parse_skill_guards_group(&params.group_configs)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            retain_enabled_group_callbacks(reply, skills_enabled, guards.enabled);
            if allow_chdir {
                if let Some(cwd) = params.host.cwd.as_deref() {
                    let _ = std::env::set_current_dir(cwd);
                }
            }
            *impromptu_core::lock_or_recover(&hello_set) = Some(HelloConfigSlot {
                hello: params.clone(),
                config: parsed_cfg,
                reloaded: false,
                env: env.clone(),
            });
            *impromptu_core::lock_or_recover(&groups_hello) = (skills_enabled, guards);
            #[cfg(feature = "store")]
            {
                let mut store_params = params;
                if store_params.host.role.is_none() {
                    store_params.host.role = env
                        .get("IMP_ROLE")
                        .map(|v| v.trim().to_string())
                        .filter(|v| !v.is_empty());
                }
                store_hello.configure_from_hello(&store_params);
            }
            Ok(())
        })
        .on_config_reload(move |params: impromptu_core::plugin::ConfigReloadParams| {
            let groups_reload = groups_reload.clone();
            let hello_reload = hello_reload.clone();
            async move {
                if !params.config.is_null() {
                    let parsed = SkillsPluginConfig::from_plugin_value(&params.config)?;
                    if let Some(ref mut slot) = *impromptu_core::lock_or_recover(&hello_reload) {
                        slot.config = parsed;
                        slot.reloaded = true;
                    }
                }
                let mut active_groups = Vec::new();
                {
                    let mut gs = impromptu_core::lock_or_recover(&groups_reload);
                    if let Some(sg) = params.group_configs.get(PLUGIN_NAME) {
                        gs.0 = sg.enabled;
                    }
                    if params.group_configs.contains_key(crate::SKILL_GUARDS_NAME) {
                        gs.1 = parse_skill_guards_group(&params.group_configs)
                            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    }
                    if gs.0 {
                        active_groups.push(PLUGIN_NAME.to_string());
                    }
                    if gs.1.enabled {
                        active_groups.push(crate::SKILL_GUARDS_NAME.to_string());
                    }
                }
                Ok(impromptu_core::plugin::ConfigReloadResult {
                    ok: true,
                    active_groups,
                    ..Default::default()
                })
            }
        })
        .rpc_method(METHOD_SKILLS_RELOAD, move |params: SkillsReloadParams| {
            let groups_reload_rpc = groups_reload_rpc.clone();
            let bust_rpc = bust_rpc.clone();
            async move {
                let skills_enabled = impromptu_core::lock_or_recover(&groups_reload_rpc).0;
                if !skills_enabled {
                    return Ok(SkillsReloadResult {
                        ok: false,
                        bust_cache: params.bust_cache,
                        pending_bust_cache: false,
                    });
                }
                if params.bust_cache {
                    bust_rpc.store(true, Ordering::Release);
                }
                Ok(SkillsReloadResult {
                    ok: true,
                    bust_cache: params.bust_cache,
                    pending_bust_cache: bust_rpc.load(Ordering::Acquire),
                })
            }
        })
        .on_event_handle(move |ev: EventParams| {
            #[cfg(feature = "store")]
            let store_ev = store_slot.clone();
            let hello_ev = hello_slot.clone();
            let groups_ev = groups_slot.clone();
            let bust_ev = bust_cache_slot.clone();
            async move {
                let mut s = parse_agent_state(PLUGIN_NAME, &ev.kind, ev.state)?;
                hydrate_skills_config_state(&mut s, &hello_ev);
                let (skills_enabled, guards_policy) =
                    impromptu_core::lock_or_recover(&groups_ev).clone();
                let patch = dispatch_plugin_event(
                    &ev.kind,
                    &ev.payload,
                    &mut s,
                    skills_enabled,
                    &guards_policy,
                    &bust_ev,
                    #[cfg(feature = "store")]
                    &store_ev,
                )
                .await?;
                Ok(EventHandleResult { patch: Some(patch), ..Default::default() })
            }
        })
}

fn parse_skill_guards_group(
    groups: &std::collections::BTreeMap<String, impromptu_core::plugin::GroupConfigEntry>,
) -> Result<crate::SkillGuards, String> {
    match groups.get(crate::SKILL_GUARDS_NAME) {
        Some(g) => {
            let mut parsed = crate::SkillGuards::from_config_value(&g.config)?;
            if !g.enabled {
                parsed.enabled = false;
            }
            Ok(parsed)
        }
        None => Ok(crate::SkillGuards::default()),
    }
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder().serve_io(reader, writer).await
}

/// Runs the `skills` plugin in-process over `(reader, writer)` using per-instance `env` without
/// mutating the host process environment or working directory.
pub async fn run_plugin_io_with_env<R, W>(
    reader: R,
    writer: W,
    env: std::collections::BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder_with_opts(DEFAULT_STORE_OP_TIMEOUT, env, false)
        .serve_io(reader, writer)
        .await
}

#[doc(hidden)]
pub async fn run_plugin_io_with_store_timeout<R, W>(
    reader: R,
    writer: W,
    store_timeout: Duration,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder_with_store_timeout(store_timeout)
        .serve_io(reader, writer)
        .await
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    plugin_builder().serve_stdio().await
}
