//! Standalone non-native [`CronRuntime`] plugin supporting `[[cron]]` interval & 5-field cron
//! schedules, Store-backed runtime trigger nodes (`kind = "cron_trigger"`), per-tenant `Source`
//! listeners, deterministic pre-filters, and `dedup_key` + `digest_window_ms` coalescing over
//! `core::rpc`.

pub mod contract;
pub mod digest;
pub mod filter;
pub mod presence;
mod runner;
pub mod schedule;
pub mod trigger;

pub use contract::{CronJobConfig, CronState, CronTickPayload};
pub use presence::{
    auto_title, effective_interval_secs, generate_cheap_title, is_presence_signal,
    AutoTitleRequest, AutoTitleResult, AutoTitleSource, PresenceState,
    DEFAULT_AUTO_TITLE_MAX_CHARS, DEFAULT_IDLE_BACKOFF_MULTIPLIER, DEFAULT_MAX_IDLE_BACKOFF_SECS,
    DEFAULT_STALE_PRESENCE_MS,
};

use crate::contract::{
    EVENT_CRON_FIRE, EVENT_CRON_SIGNAL, EVENT_CRON_TICK, EVENT_TURN_START, PLUGIN_NAME,
    PLUGIN_VERSION,
};
use impromptu_turn::parse_null_default;
use crate::digest::{resolve_dedup_key, DigestBatch, DigestBuffer, DigestConfig};
use crate::filter::evaluate_filter;
use crate::presence::presence_streak_key;
use crate::runner::run_job_tasks;
use crate::trigger::{
    job_from_upsert_req, normalize_tenant_id, open_store_from_hello,
    register_trigger_rpcs_and_tools, store_delete_trigger, store_get_trigger, store_list_triggers,
    store_put_trigger, store_set_trigger_status, validate_jobs, validate_trigger_name,
    CronTriggerNode, SignalIngestReq, SignalIngestRes, TriggerDeleteReq, TriggerDeleteRes,
    TriggerGetReq, TriggerKeyReq, TriggerListReq, TriggerScopeKey, TriggerStatus, TriggerUpsertReq,
    DEFAULT_TENANT_ID,
};
use impromptu_core::config::{opt_trimmed, try_load_config_section, DEFAULT_TIMEOUT_SECS};
use impromptu_core::plugin::{
    CallbackDecl,
    CallbackMode,
    EmitMsg,
    EventParams,
    HelloParams,
    StateView,
};
use impromptu_turn::plugin::{parse_agent_state, EventHandleResult, PluginBuilder};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_turn::StatePatch;
use impromptu_store::{Caller, Store};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, Notify};

fn resolve_cron_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit.map(Path::to_path_buf).or_else(|| {
        opt_trimmed(std::env::var("IMP_CONFIG_PATH").ok().as_deref()).map(PathBuf::from)
    })
}

fn load_cron_jobs(cfg_path: Option<&Path>) -> Result<Vec<CronJobConfig>, String> {
    match cfg_path {
        Some(p) => try_load_config_section(p, "cron"),
        None => Ok(Vec::new()),
    }
}

fn cron_timeout_secs() -> u64 {
    std::env::var("IMP_TIMEOUT_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
}

pub fn epoch_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn payload_from_digest_batch(
    batch: DigestBatch,
    tick: u64,
    trigger: Option<&CronTriggerNode>,
) -> CronTickPayload {
    let mut extra = BTreeMap::new();
    extra.insert("digest".into(), json!(true));
    extra.insert("dedup_key".into(), json!(batch.dedup_key));
    extra.insert("count".into(), json!(batch.total_count));
    extra.insert("unique_keys".into(), json!(batch.unique_keys));
    extra.insert("dropped_count".into(), json!(batch.dropped_count));
    extra.insert("window_ms".into(), json!(batch.window_ms));
    CronTickPayload {
        job: batch.job,
        tick,
        text: batch.text,
        turn: false,
        tenant_id: Some(batch.tenant_id),
        trigger_id: trigger.map(|t| t.id.clone()),
        source_kind: trigger.map(|t| t.source_kind),
        extra,
    }
}

#[derive(Debug, Clone)]
struct TriggerRuntimeEntry {
    node: CronTriggerNode,
    generation: u64,
}

#[derive(Clone)]
pub struct CronRuntime {
    pub config_err: Option<String>,
    pub timeout_secs: u64,
    cfg_path: Option<PathBuf>,
    seeded_jobs: Vec<CronJobConfig>,
    store: Arc<StdMutex<Option<Store>>>,
    external_store: Arc<AtomicBool>,
    principal: Arc<StdMutex<String>>,
    triggers: Arc<StdMutex<BTreeMap<TriggerScopeKey, TriggerRuntimeEntry>>>,
    next_gen: Arc<AtomicU64>,
    digest: Arc<StdMutex<DigestBuffer>>,
    digest_notify: Arc<Notify>,
    trigger_notify: Arc<Notify>,
    store_notify: Arc<Notify>,
    presence: Arc<StdMutex<PresenceState>>,
    presence_notify: Arc<Notify>,
    job_ticks: Arc<StdMutex<BTreeMap<TriggerScopeKey, u64>>>,
    direct_tx: mpsc::UnboundedSender<CronTickPayload>,
    direct_rx: Arc<StdMutex<Option<mpsc::UnboundedReceiver<CronTickPayload>>>>,
}

impl Default for CronRuntime {
    fn default() -> Self {
        Self::from_jobs(Vec::new(), DEFAULT_TIMEOUT_SECS)
    }
}

fn ok_patch(cron_state: Value, emit: Vec<EmitMsg>) -> EventHandleResult {
    let mut patch = StatePatch::default();
    patch
        .plugin_state_patch
        .insert(CronState::KEY.into(), cron_state);
    EventHandleResult {
        patch: Some(patch),
        emit,
        ..Default::default()
    }
}

impl CronRuntime {
    pub fn from_config_path(cfg_path: Option<&Path>) -> Self {
        let timeout_secs = cron_timeout_secs();
        let path_buf = cfg_path.map(Path::to_path_buf);
        match load_cron_jobs(cfg_path).and_then(|jobs| validate_jobs(&jobs)) {
            Ok(jobs) => Self::new_inner(jobs, None, timeout_secs, path_buf, None),
            Err(err) => Self::new_inner(Vec::new(), Some(err), timeout_secs, path_buf, None),
        }
    }

    pub fn from_jobs(jobs: Vec<CronJobConfig>, timeout_secs: u64) -> Self {
        match validate_jobs(&jobs) {
            Ok(norm) => Self::new_inner(norm, None, timeout_secs.max(1), None, None),
            Err(err) => Self::new_inner(Vec::new(), Some(err), timeout_secs.max(1), None, None),
        }
    }

    pub fn with_store(
        jobs: Vec<CronJobConfig>,
        timeout_secs: u64,
        store: Store,
    ) -> Result<Self, String> {
        let norm = validate_jobs(&jobs)?;
        Ok(Self::new_inner(
            norm,
            None,
            timeout_secs.max(1),
            None,
            Some(store),
        ))
    }

    fn new_inner(
        jobs: Vec<CronJobConfig>,
        config_err: Option<String>,
        timeout_secs: u64,
        cfg_path: Option<PathBuf>,
        external: Option<Store>,
    ) -> Self {
        let (direct_tx, direct_rx) = mpsc::unbounded_channel();
        let has_ext = external.is_some();
        let init_store = if config_err.is_none() {
            Some(external.unwrap_or_else(impromptu_store::in_memory_store))
        } else {
            None
        };
        let rt = Self {
            config_err,
            timeout_secs,
            cfg_path,
            seeded_jobs: jobs.clone(),
            store: Arc::new(StdMutex::new(init_store)),
            external_store: Arc::new(AtomicBool::new(has_ext)),
            principal: Arc::new(StdMutex::new("cron".into())),
            triggers: Arc::new(StdMutex::new(BTreeMap::new())),
            next_gen: Arc::new(AtomicU64::new(1)),
            digest: Arc::new(StdMutex::new(DigestBuffer::default())),
            digest_notify: Arc::new(Notify::new()),
            trigger_notify: Arc::new(Notify::new()),
            store_notify: Arc::new(Notify::new()),
            presence: Arc::new(StdMutex::new(PresenceState::default())),
            presence_notify: Arc::new(Notify::new()),
            job_ticks: Arc::new(StdMutex::new(BTreeMap::new())),
            direct_tx,
            direct_rx: Arc::new(StdMutex::new(Some(direct_rx))),
        };
        if rt.config_err.is_none() {
            let _ = rt.seed_and_sync();
        }
        rt
    }

    fn seed_and_sync(&self) -> Result<(), String> {
        let Some(store) = self.current_store() else {
            return Ok(());
        };
        let caller = self.caller_for_tenant(None);
        for job in &self.seeded_jobs {
            let tenant_id = job.tenant_id.as_deref().unwrap_or(DEFAULT_TENANT_ID);
            let exists = store_get_trigger(
                &store,
                &TriggerGetReq {
                    tenant_id: Some(tenant_id.to_string()),
                    name: Some(job.name.clone()),
                    id: None,
                },
            )?;
            if exists.is_none() {
                let _ = store_put_trigger(&store, &caller, job, None)?;
            }
        }
        let _ = self.sync_from_store()?;
        Ok(())
    }

    pub fn attach_store(&self, store: Store) -> Result<(), String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        {
            let mut guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(store);
        }
        self.external_store.store(true, Ordering::Release);
        self.seed_and_sync()?;
        self.store_notify.notify_one();
        self.trigger_notify.notify_one();
        Ok(())
    }

    pub fn current_store(&self) -> Option<Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn has_background_work(&self, attached_store: bool) -> bool {
        self.config_err.is_none()
            && (self.external_store.load(Ordering::Acquire)
                || attached_store
                || !self.seeded_jobs.is_empty()
                || !self
                    .triggers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty())
    }

    fn caller_for_tenant(&self, tenant_id: Option<&str>) -> Caller {
        if let Some(t) = opt_trimmed(tenant_id) {
            return Caller::new(t);
        }
        let p = self
            .principal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if p.trim().is_empty() {
            Caller::new("cron")
        } else {
            Caller::new(p)
        }
    }

    fn bump_gen(&self) -> u64 {
        self.next_gen.fetch_add(1, Ordering::Relaxed)
    }

    pub fn sync_from_store(&self) -> Result<bool, String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        let Some(store) = self.current_store() else {
            return Ok(false);
        };
        let nodes = store_list_triggers(&store, &TriggerListReq::default())?;
        let mut changed = false;
        let mut cleared_scopes: Vec<(String, String)> = Vec::new();
        {
            let mut map = self.triggers.lock().unwrap_or_else(|e| e.into_inner());
            let mut next_map = BTreeMap::new();
            for node in nodes {
                let key = node.scope_key();
                let gen = match map.get(&key) {
                    Some(prev)
                        if prev.node.job == node.job
                            && prev.node.status == node.status
                            && prev.node.source_kind == node.source_kind =>
                    {
                        prev.generation
                    }
                    Some(prev) => {
                        changed = true;
                        if prev.node.status != node.status && node.status == TriggerStatus::Paused
                            || prev.node.job.filter != node.job.filter
                            || prev.node.job.digest_window_ms != node.job.digest_window_ms
                        {
                            cleared_scopes.push((node.tenant_id.clone(), node.name.clone()));
                        }
                        self.bump_gen()
                    }
                    None => {
                        changed = true;
                        self.bump_gen()
                    }
                };
                next_map.insert(
                    key,
                    TriggerRuntimeEntry {
                        node,
                        generation: gen,
                    },
                );
            }
            for old_key in map.keys() {
                if !next_map.contains_key(old_key) {
                    changed = true;
                    cleared_scopes.push((old_key.tenant_id.clone(), old_key.name.clone()));
                }
            }
            *map = next_map;
        }
        if !cleared_scopes.is_empty() {
            let mut buf = self.digest.lock().unwrap_or_else(|e| e.into_inner());
            for (t, n) in cleared_scopes {
                buf.clear_scope(&t, &n);
            }
        }
        if changed {
            self.trigger_notify.notify_one();
            self.digest_notify.notify_one();
        }
        Ok(changed)
    }

    pub fn upsert_trigger(&self, req: TriggerUpsertReq) -> Result<CronTriggerNode, String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        let store = self
            .current_store()
            .ok_or_else(|| "cron store is not initialized".to_string())?;
        let expected = req.expected_version;
        let job = job_from_upsert_req(req)?;
        let tenant = job.tenant_id.as_deref();
        let caller = self.caller_for_tenant(tenant);
        let node = store_put_trigger(&store, &caller, &job, expected)?;
        self.apply_updated_node(node.clone());
        Ok(node)
    }

    pub fn pause_trigger(&self, key: TriggerKeyReq) -> Result<CronTriggerNode, String> {
        self.set_trigger_status(key, TriggerStatus::Paused)
    }

    pub fn resume_trigger(&self, key: TriggerKeyReq) -> Result<CronTriggerNode, String> {
        self.set_trigger_status(key, TriggerStatus::Active)
    }

    fn set_trigger_status(
        &self,
        key: TriggerKeyReq,
        status: TriggerStatus,
    ) -> Result<CronTriggerNode, String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        let store = self
            .current_store()
            .ok_or_else(|| "cron store is not initialized".to_string())?;
        let parsed_tenant = key
            .id
            .as_deref()
            .and_then(|s| s.trim().strip_prefix(trigger::CRON_TRIGGER_ID_PREFIX))
            .and_then(|r| r.split_once(':'))
            .map(|(t, _)| t);
        let caller = self.caller_for_tenant(key.tenant_id.as_deref().or(parsed_tenant));
        let node = store_set_trigger_status(&store, &caller, &key, status)?;
        self.apply_updated_node(node.clone());
        Ok(node)
    }

    pub fn delete_trigger(&self, req: TriggerDeleteReq) -> Result<TriggerDeleteRes, String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        let store = self
            .current_store()
            .ok_or_else(|| "cron store is not initialized".to_string())?;
        let parsed_tenant = req
            .id
            .as_deref()
            .and_then(|s| s.trim().strip_prefix(trigger::CRON_TRIGGER_ID_PREFIX))
            .and_then(|r| r.split_once(':'))
            .map(|(t, _)| t);
        let caller = self.caller_for_tenant(req.tenant_id.as_deref().or(parsed_tenant));
        let res = store_delete_trigger(&store, &caller, &req)?;
        if res.deleted {
            let scope = TriggerScopeKey::new(res.tenant_id.clone(), res.name.clone());
            self.triggers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&scope);
            self.digest
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear_scope(&res.tenant_id, &res.name);
            self.trigger_notify.notify_one();
            self.digest_notify.notify_one();
        }
        Ok(res)
    }

    pub fn get_trigger(&self, req: TriggerGetReq) -> Result<Option<CronTriggerNode>, String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        let store = self
            .current_store()
            .ok_or_else(|| "cron store is not initialized".to_string())?;
        store_get_trigger(&store, &req)
    }

    pub fn list_triggers(&self, req: TriggerListReq) -> Result<Vec<CronTriggerNode>, String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        let store = self
            .current_store()
            .ok_or_else(|| "cron store is not initialized".to_string())?;
        store_list_triggers(&store, &req)
    }

    fn apply_updated_node(&self, node: CronTriggerNode) {
        let key = node.scope_key();
        let gen = self.bump_gen();
        let mut should_clear = node.status == TriggerStatus::Paused;
        {
            let mut map = self.triggers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = map.get(&key) {
                if prev.node.job.filter != node.job.filter
                    || prev.node.job.digest_window_ms != node.job.digest_window_ms
                {
                    should_clear = true;
                }
            }
            map.insert(
                key,
                TriggerRuntimeEntry {
                    node: node.clone(),
                    generation: gen,
                },
            );
        }
        if should_clear {
            self.digest
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear_scope(&node.tenant_id, &node.name);
        }
        self.trigger_notify.notify_one();
        self.digest_notify.notify_one();
    }

    fn active_trigger_snapshots(&self) -> Vec<(TriggerScopeKey, u64, CronTriggerNode)> {
        let map = self.triggers.lock().unwrap_or_else(|e| e.into_inner());
        map.iter()
            .filter(|(_, e)| {
                e.node.status == TriggerStatus::Active
                    && !e.node.job.signal_only
                    && (e.node.job.every_secs > 0 || e.node.job.cron.is_some())
            })
            .map(|(k, e)| (k.clone(), e.generation, e.node.clone()))
            .collect()
    }

    pub fn update_presence(&self, active: bool, active_clients: Option<usize>, ts_ms: u64) {
        let now_ms = epoch_now_ms();
        {
            let mut guard = self.presence.lock().unwrap_or_else(|e| e.into_inner());
            guard.record(active, active_clients, ts_ms, now_ms);
        }
        self.presence_notify.notify_waiters();
    }

    pub fn presence_state(&self) -> PresenceState {
        self.presence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn job_wait_secs(&self, job: &CronJobConfig, now_ms: u64) -> u64 {
        let guard = self.presence.lock().unwrap_or_else(|e| e.into_inner());
        effective_interval_secs(job.every_secs, job, &guard, now_ms)
    }

    pub fn note_idle_tick(&self, job: &CronJobConfig, now_ms: u64) {
        if !job.presence_aware || job.urgent {
            return;
        }
        let stale_ms = job.stale_presence_ms.unwrap_or(DEFAULT_STALE_PRESENCE_MS);
        let mut guard = self.presence.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.is_active(now_ms, stale_ms) {
            guard.note_idle(&presence_streak_key(job));
        }
    }

    fn next_job_tick(&self, tenant_id: &str, job: &str) -> u64 {
        let mut map = self.job_ticks.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(TriggerScopeKey::new(tenant_id, job)).or_insert(0);
        *entry = entry.saturating_add(1);
        *entry
    }

    fn route_output(
        &self,
        node: &CronTriggerNode,
        text: &str,
        payload: Option<&Value>,
        now_ms: u64,
        explicit_dedup_key: Option<&str>,
    ) -> RouteOutcome {
        if node.status == TriggerStatus::Paused {
            return RouteOutcome::Paused;
        }
        let job = &node.job;
        if !evaluate_filter(job.filter.as_ref(), text, payload) {
            return RouteOutcome::FilteredOut;
        }
        let dkey = explicit_dedup_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                resolve_dedup_key(job.dedup_key.as_deref(), &job.name, text, payload)
            });
        let window_ms = job.digest_window_ms.unwrap_or(0);
        if window_ms > 0 {
            let cfg = DigestConfig::from_job(
                job.digest_window_ms,
                job.max_digest_items,
                job.max_digest_bytes,
            );
            self.digest
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_scoped(&node.tenant_id, &job.name, &dkey, text, now_ms, cfg);
            self.digest_notify.notify_one();
            return RouteOutcome::QueuedDigest;
        }
        if job.dedup_key.is_some() || explicit_dedup_key.is_some() {
            let accepted = self
                .digest
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .accept_direct_scoped(&node.tenant_id, &job.name, &dkey, text);
            if !accepted {
                return RouteOutcome::DedupSuppressed;
            }
        }
        let tick = self.next_job_tick(&node.tenant_id, &job.name);
        let mut extra = BTreeMap::new();
        if job.dedup_key.is_some() || explicit_dedup_key.is_some() {
            extra.insert("dedup_key".into(), json!(dkey));
        }
        if job.auto_title {
            let existing = payload
                .and_then(|v| v.get("title"))
                .and_then(Value::as_str)
                .map(str::to_string);
            if let Ok(titled) = generate_cheap_title(&AutoTitleRequest {
                existing_title: existing,
                text: Some(text.to_string()),
                ..Default::default()
            }) {
                extra.insert("title".into(), json!(titled.title));
            }
        }
        RouteOutcome::Emit(CronTickPayload {
            job: job.name.clone(),
            tick,
            text: text.to_string(),
            turn: false,
            tenant_id: Some(node.tenant_id.clone()),
            trigger_id: Some(node.id.clone()),
            source_kind: Some(node.source_kind),
            extra,
        })
    }

    fn resolve_trigger_for_signal(
        &self,
        tenant_id: Option<&str>,
        trigger_id: Option<&str>,
        job_name: Option<&str>,
    ) -> Result<CronTriggerNode, RpcError> {
        let map = self.triggers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tid) = opt_trimmed(trigger_id) {
            let found = map
                .values()
                .find(|e| e.node.id == tid)
                .map(|e| e.node.clone());
            if let Some(node) = found {
                if let Some(req_tenant) = opt_trimmed(tenant_id) {
                    let norm_t = normalize_tenant_id(Some(&req_tenant))
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    if node.tenant_id != norm_t {
                        return Err(RpcError::new(
                            RpcErrorCode::InvalidParams,
                            format!(
                                "cron.signal tenant_id '{norm_t}' does not match trigger '{tid}'"
                            ),
                        ));
                    }
                }
                return Ok(node);
            }
            return Err(RpcError::new(
                RpcErrorCode::InvalidParams,
                format!("cron.signal references unknown trigger_id '{tid}'"),
            ));
        }

        let norm_tenant = normalize_tenant_id(tenant_id)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        let name = match opt_trimmed(job_name) {
            Some(raw) => validate_trigger_name(&raw)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?,
            None => {
                let mut tenant_matches = map
                    .values()
                    .filter(|e| e.node.tenant_id == norm_tenant)
                    .map(|e| e.node.clone());
                let first = tenant_matches.next();
                let second = tenant_matches.next();
                match (first, second) {
                    (Some(only), None) => return Ok(only),
                    _ => {
                        return Err(RpcError::new(
                            RpcErrorCode::InvalidParams,
                            "cron.signal missing `job`",
                        ));
                    }
                }
            }
        };
        let key = TriggerScopeKey::new(norm_tenant.clone(), name.clone());
        map.get(&key).map(|e| e.node.clone()).ok_or_else(|| {
            RpcError::new(
                RpcErrorCode::InvalidParams,
                format!("cron.signal references unknown job '{name}' for tenant '{norm_tenant}'"),
            )
        })
    }

    pub fn ingest_signal_req(
        &self,
        req: SignalIngestReq,
        now_ms: u64,
    ) -> Result<SignalIngestRes, RpcError> {
        if let Some(err) = &self.config_err {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
        }
        let node = self.resolve_trigger_for_signal(
            req.tenant_id.as_deref(),
            req.trigger_id.as_deref(),
            req.job.as_deref(),
        )?;
        let payload_ref = req.payload.as_ref();
        let text = opt_trimmed(req.text.as_deref())
            .or_else(|| {
                payload_ref
                    .and_then(|v| v.get("text"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| payload_ref.map(Value::to_string).unwrap_or_default());
        let explicit_key = req.dedup_key.as_deref().or_else(|| {
            payload_ref
                .and_then(|v| v.get("dedup_key"))
                .and_then(Value::as_str)
        });
        let outcome = self.route_output(&node, &text, payload_ref, now_ms, explicit_key);
        let res = match outcome {
            RouteOutcome::Paused => SignalIngestRes {
                accepted: false,
                filtered_out: false,
                paused: true,
                queued_digest: false,
                tenant_id: node.tenant_id,
                trigger_id: node.id,
                payload: None,
            },
            RouteOutcome::FilteredOut | RouteOutcome::DedupSuppressed => SignalIngestRes {
                accepted: false,
                filtered_out: true,
                paused: false,
                queued_digest: false,
                tenant_id: node.tenant_id,
                trigger_id: node.id,
                payload: None,
            },
            RouteOutcome::QueuedDigest => SignalIngestRes {
                accepted: true,
                filtered_out: false,
                paused: false,
                queued_digest: true,
                tenant_id: node.tenant_id,
                trigger_id: node.id,
                payload: None,
            },
            RouteOutcome::Emit(p) => SignalIngestRes {
                accepted: true,
                filtered_out: false,
                paused: false,
                queued_digest: false,
                tenant_id: node.tenant_id,
                trigger_id: node.id,
                payload: Some(p),
            },
        };
        Ok(res)
    }

    pub(crate) fn enqueue_signal_req(
        &self,
        req: SignalIngestReq,
        now_ms: u64,
    ) -> Result<SignalIngestRes, RpcError> {
        let res = self.ingest_signal_req(req, now_ms)?;
        if let Some(ref payload) = res.payload {
            let _ = self.direct_tx.send(payload.clone());
        }
        Ok(res)
    }

    pub fn ingest_signal(
        &self,
        payload: Value,
        now_ms: u64,
    ) -> Result<Option<CronTickPayload>, RpcError> {
        if let Some(err) = &self.config_err {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
        }
        {
            let mut guard = self.presence.lock().unwrap_or_else(|e| e.into_inner());
            if guard.update_from_signal(&payload, now_ms) {
                drop(guard);
                self.presence_notify.notify_waiters();
                return Ok(None);
            }
        }
        let req = SignalIngestReq {
            tenant_id: payload
                .get("tenant_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            trigger_id: payload
                .get("trigger_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            job: payload
                .get("job")
                .or_else(|| payload.get("trigger"))
                .and_then(Value::as_str)
                .map(str::to_string),
            text: payload
                .get("text")
                .and_then(Value::as_str)
                .map(str::to_string),
            dedup_key: payload
                .get("dedup_key")
                .and_then(Value::as_str)
                .map(str::to_string),
            payload: Some(payload),
        };
        self.ingest_signal_req(req, now_ms).map(|r| r.payload)
    }

    pub fn flush_due_digests(&self, now_ms: u64) -> Vec<CronTickPayload> {
        let batches = self
            .digest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .flush_due(now_ms);
        let map = self.triggers.lock().unwrap_or_else(|e| e.into_inner());
        batches
            .into_iter()
            .filter_map(|b| {
                let key = TriggerScopeKey::new(b.tenant_id.clone(), b.job.clone());
                let node = map.get(&key).map(|e| &e.node);
                if node.is_some_and(|n| n.status == TriggerStatus::Paused) {
                    return None;
                }
                let tick = self.next_job_tick(&b.tenant_id, &b.job);
                Some(payload_from_digest_batch(b, tick, node))
            })
            .collect()
    }

    fn next_digest_deadline_ms(&self) -> Option<u64> {
        self.digest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .next_deadline_ms()
    }

    pub fn handle_event(
        &self,
        kind: &str,
        payload: Value,
        state: Option<Value>,
    ) -> Result<EventHandleResult, RpcError> {
        match kind {
            EVENT_TURN_START => {
                if let Some(err) = &self.config_err {
                    return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
                }
                let next = parse_agent_state(PLUGIN_NAME, kind, state)?;
                if !next.plugin_state.contains_key(CronState::KEY) {
                    return Ok(ok_patch(json!(CronState::default()), Vec::new()));
                }
                Ok(EventHandleResult::default())
            }
            EVENT_CRON_FIRE => {
                let next = parse_agent_state(PLUGIN_NAME, kind, state)?;
                let mut tick: CronTickPayload = parse_null_default(payload).map_err(|e| {
                    RpcError::new(
                        RpcErrorCode::InvalidParams,
                        format!("invalid {EVENT_CRON_FIRE} payload: {e}"),
                    )
                })?;
                tick.turn = true;
                let mut cs = match next.plugin_state.get(CronState::KEY) {
                    Some(raw) => serde_json::from_value::<CronState>(raw.clone()).map_err(|e| {
                        RpcError::new(
                            RpcErrorCode::InvalidParams,
                            format!(
                                "cron '{kind}' callback received invalid plugin_state['cron']: {e}"
                            ),
                        )
                    })?,
                    None => CronState::default(),
                };
                cs.ticks_seen += 1;
                cs.last_job = Some(tick.job.clone());
                let count_key = match tick.tenant_id.as_deref() {
                    Some(t) if !t.is_empty() && t != DEFAULT_TENANT_ID => {
                        format!("{t}:{}", tick.job)
                    }
                    _ => tick.job.clone(),
                };
                *cs.job_counts.entry(count_key).or_insert(0) += 1;
                let cron_val = serde_json::to_value(cs)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?;
                let mut emit_payload = serde_json::to_value(&tick)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?;
                if let Some(obj) = emit_payload.as_object_mut() {
                    obj.entry("source").or_insert_with(|| json!(tick.job));
                }
                let mut res = ok_patch(
                    cron_val,
                    vec![EmitMsg {
                        kind: EVENT_CRON_TICK.into(),
                        payload: emit_payload,
                        parts: Vec::new(),
                        priority: 0,
                        ..Default::default()
                    }],
                );
                let pstate = self.presence_state();
                if pstate.updated_ms > 0 {
                    if let Some(ref mut patch) = res.patch {
                        patch
                            .plugin_state_patch
                            .insert(CronState::PRESENCE_KEY.into(), json!(pstate));
                    }
                }
                Ok(res)
            }
            _ => Ok(EventHandleResult::default()),
        }
    }
}

pub(crate) enum RouteOutcome {
    Paused,
    FilteredOut,
    DedupSuppressed,
    QueuedDigest,
    Emit(CronTickPayload),
}

pub fn plugin_builder(runtime: CronRuntime) -> PluginBuilder {
    let rt = Arc::new(runtime);
    let can_run_source = rt.config_err.is_none();
    let initial_has_bg = rt.has_background_work(false);
    let cb = |pattern: &str| CallbackDecl {
        pattern: pattern.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Own,
        include_state: true,
        ..CallbackDecl::default()
    };
    let obs = CallbackDecl {
        pattern: EVENT_CRON_SIGNAL.into(),
        mode: CallbackMode::Observe,
        state: StateView::None,
        include_state: false,
        ..CallbackDecl::default()
    };
    let rt_hello = Arc::clone(&rt);
    let rt_handle = Arc::clone(&rt);
    let rt_obs = Arc::clone(&rt);
    let mut builder = PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .callbacks([cb(EVENT_TURN_START), cb(EVENT_CRON_FIRE), obs])
        .has_background_source(initial_has_bg)
        .on_hello(move |params: HelloParams, reply, _slot| {
            let principal = opt_trimmed(params.host.principal.as_deref())
                .or_else(|| opt_trimmed(std::env::var("IMP_PRINCIPAL").ok().as_deref()))
                .or_else(|| opt_trimmed(Some(&params.agent_id)))
                .unwrap_or_else(|| "cron".into());
            *rt_hello.principal.lock().unwrap_or_else(|e| e.into_inner()) = principal;
            let mut attached_store = false;
            if !rt_hello.external_store.load(Ordering::Acquire) && rt_hello.config_err.is_none() {
                if let Some(store) =
                    open_store_from_hello(&params.host, rt_hello.cfg_path.as_deref())
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?
                {
                    rt_hello
                        .attach_store(store)
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    attached_store = true;
                }
            }
            reply.has_background_source = rt_hello.has_background_work(attached_store);
            Ok(())
        })
        .on_event_handle(move |ev: EventParams| {
            let rt = Arc::clone(&rt_handle);
            async move { rt.handle_event(&ev.kind, ev.payload, ev.state) }
        })
        .on_event_observe(move |ev: EventParams| {
            let rt = Arc::clone(&rt_obs);
            async move {
                if ev.kind == EVENT_CRON_SIGNAL {
                    if let Some(payload) = rt.ingest_signal(ev.payload, epoch_now_ms())? {
                        let _ = rt.direct_tx.send(payload);
                    }
                }
                Ok(())
            }
        });
    builder = register_trigger_rpcs_and_tools(builder, Arc::clone(&rt));
    if can_run_source {
        let rt_src = Arc::clone(&rt);
        builder = builder.source(move |_host, emitter, stop| {
            let rt = Arc::clone(&rt_src);
            async move { run_job_tasks(rt, emitter, stop).await }
        });
    }
    builder
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W, runtime: CronRuntime) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder(runtime).serve_io(reader, writer).await
}

pub async fn run_stdio_plugin(explicit_cfg: Option<&Path>) -> Result<(), String> {
    let cfg_path = resolve_cron_config_path(explicit_cfg);
    let runtime = CronRuntime::from_config_path(cfg_path.as_deref());
    run_plugin_io(tokio::io::stdin(), tokio::io::stdout(), runtime).await
}
