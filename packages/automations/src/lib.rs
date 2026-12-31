//! Standalone non-native [`CronRuntime`] plugin supporting `[[cron]]` interval & 5-field cron
//! schedules, Store-backed runtime trigger nodes (`kind = "cron_trigger"`), per-tenant `Source`
//! listeners, deterministic pre-filters, and `dedup_key` + `digest_window_ms` coalescing over
//! `core::rpc`.

pub mod automation;
pub mod contract;
pub mod digest;
pub mod filter;
pub mod presence;
mod runner;
pub mod schedule;
pub mod trigger;

pub use automation::{
    register_automation_command_handlers, register_automation_graph_schemas, run_automation_cli,
    run_automation_cli_with_host, run_automation_cli_with_runtime, Automation, AutomationError,
    AutomationRun, AutomationRunEdge, AutomationSignal, AutomationSource, AutomationSourceKind,
    CallableDispatcher, DispatchOutcome, GateReason, GitCommitSignal, Guardrails,
    PeerCallableDispatcher, RunBudgetLedger, WebhookSignal,
};

pub use contract::{CronJobConfig, CronState, CronStoreEventPayload, CronTickPayload, QuietHours};
pub use presence::{
    auto_title, effective_interval_secs, generate_cheap_title, is_presence_signal,
    AutoTitleRequest, AutoTitleResult, AutoTitleSource, PresenceState,
    DEFAULT_AUTO_TITLE_MAX_CHARS, DEFAULT_IDLE_BACKOFF_MULTIPLIER, DEFAULT_MAX_IDLE_BACKOFF_SECS,
    DEFAULT_STALE_PRESENCE_MS,
};

use crate::automation::dispatch::{
    build_git_commit_payload, build_webhook_payload, dispatch_envelope,
    parse_automation_signal_from_ingest, run_automation_daemon_tasks, sync_automations_from_store,
    AutomationRuntimeState, CallerScope, TriggerEnvelope,
};
use crate::automation::{
    automation_node_id, extract_trusted_call_envelope, matches_git_commit, matches_webhook,
    parse_automation_node_id, store_create_automation, store_delete_automation,
    store_get_automation, store_list_automation_runs, store_list_automations,
    store_pause_automation, store_resume_automation, store_update_automation,
    AutomationCreateReq, AutomationDeleteReq, AutomationDeleteRes, AutomationGetReq,
    AutomationGetRes, AutomationListItem, AutomationListReq, AutomationListRes,
    AutomationPauseReq, AutomationResumeReq, AutomationRunNowReq, AutomationRunNowRes,
    AutomationRunsReq, AutomationRunsRes, AutomationUpdateReq, AutomationVersionedRes,
    AUTOMATION_ID_PREFIX, TOOL_AUTOMATION_GET, TOOL_AUTOMATION_LIST,
};
use crate::contract::{
    EVENT_CRON_FIRE, EVENT_CRON_SIGNAL, EVENT_CRON_TICK, EVENT_TURN_START, PLUGIN_NAME,
    PLUGIN_VERSION, TOOL_CRON_TRIGGER_DELETE, TOOL_CRON_TRIGGER_GET, TOOL_CRON_TRIGGER_LIST,
    TOOL_CRON_TRIGGER_PAUSE, TOOL_CRON_TRIGGER_RESUME, TOOL_CRON_TRIGGER_UPSERT,
};
use crate::digest::{resolve_dedup_key, DigestBatch, DigestBuffer, DigestConfig};
use crate::filter::evaluate_filter;
use crate::presence::presence_streak_key;
use crate::runner::run_job_tasks;
use crate::trigger::{
    effective_source_kind, is_shell_free_job, job_from_upsert_req, normalize_tenant_id,
    open_store_from_hello, register_trigger_rpcs_and_tools, resolve_trigger_scope_id,
    validate_jobs, validate_trigger_name, CronTriggerNode, EphemeralTriggerStore, ListenerKind,
    SignalIngestReq, SignalIngestRes, TriggerDeleteReq, TriggerDeleteRes, TriggerGetReq,
    TriggerKeyReq, TriggerListReq, TriggerScopeKey, TriggerStatus, TriggerTarget,
    TriggerUpsertReq, DEFAULT_TENANT_ID,
};
use impromptu_core::pkg::runtime::{
    lookup_config_value, opt_trimmed, parse_config_str, ConfigFormat, DEFAULT_TIMEOUT_SECS,
};
use impromptu_core::plugin::{
    CallbackDecl, CallbackMode, Capability, EmitMsg, EventHandleResult, EventParams, HelloParams,
    PluginBuilder, PluginPeerSlot, StateView,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{
    clamp_lease_ttl_ms, hex_lower, is_loopback_store_target, is_noop_target,
    is_remote_backend_origin, is_remote_origin_target, is_valid_store_uid, parse_lease_node_id,
    redact_store_uri, redact_uri_passwords_in_text, resolve_client_only, sha256_hex_json,
    try_resolve_store_profile_backend, validate_client_op_id, verify_pinned_store_uid_backend,
    BridgeStoreBackend, Caller, CommitError, CommitMeta, CommitOp, CommitProvenance,
    LeaseGraphNode, PluginStoreHost, Precondition, PrimaryStoreConfigMeta, ResolvedTurnChoice,
    StoreAccessKind, StoreAccessMode, StoreBackend, StoreBackendExt, StoreProfile, StoreTarget,
    TurnRouteRequest, LEASE_COMPLETED_TAG, LEASE_NODE_KIND, MAX_CLIENT_OP_ID_LEN, OMITTED_ACTOR,
    PERMISSION_DENIED_PREFIX, STORE_BACKEND_ENV_TARGET, TRUSTED_TURN_STORE,
};
use impromptu_core::tool::{
    classify_turn_store_trust, parse_null_default, ContextToolExt, DoorClass, TurnStoreTrust,
};
use impromptu_core::types::TrustClass;
use impromptu_core::Input;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, Notify};
use tokio_util::sync::CancellationToken;

const BRIDGE_CALLER_PRINCIPAL: &str = "agent:plugin.automations";
const DEFAULT_PRIMARY_ALIAS: &str = "primary";
const STORE_BRIDGE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SIGNAL_DELIVERY_ID_LEN: usize = 256;
const EVENT_CLIENT_OP_DIGEST_HEX_LEN: usize = 48;
pub(crate) const EXTRA_STORE_EMITTED: &str = "store_emitted";
const STORE_NOT_CONFIGURED_MSG: &str = "Store is not configured";

fn resolve_cron_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit.map(Path::to_path_buf).or_else(|| {
        opt_trimmed(std::env::var("IMP_CONFIG_PATH").ok().as_deref()).map(PathBuf::from)
    })
}

fn try_load_config_section<T: DeserializeOwned + Default>(
    path: &Path,
    key: &str,
) -> Result<T, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let fmt = ConfigFormat::from_path(path);
    let root = parse_config_str(Some(fmt.as_str()), &raw)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    match lookup_config_value(&root, key) {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
    }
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

// Intentionally omits `Debug` so `raw_target` is never formatted unredacted.
#[derive(Clone, Default)]
struct PrimaryStoreMeta {
    raw_target: Option<String>,
    configured_profile: Option<StoreProfile>,
    configured_client_only: Option<bool>,
    read_only: bool,
    config_error: bool,
    bridged: bool,
    bridge_can_write: bool,
}

#[derive(Clone, Default)]
enum PrimaryInitState {
    #[default]
    Ready,
    Pending {
        alias: String,
        pinned_uid: Option<String>,
        allow_seed: bool,
    },
    Failed(String),
}

#[derive(Clone, Default)]
struct PrimaryStoreSlot {
    store: Option<Arc<dyn StoreBackend>>,
    ephemeral: Option<Arc<EphemeralTriggerStore>>,
    meta: PrimaryStoreMeta,
    init: PrimaryInitState,
}

impl PrimaryStoreSlot {
    fn trigger_target(&self) -> Option<TriggerTarget> {
        if let Some(s) = &self.store {
            Some(TriggerTarget::Backend(Arc::clone(s)))
        } else {
            self.ephemeral.as_ref().map(|e| TriggerTarget::Ephemeral(Arc::clone(e)))
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrimarySync {
    None,
    Attached,
    Opened,
}

struct RunNowOpts {
    caller_bounds: Option<(Option<String>, CallerScope)>,
    from_turn: bool,
    sync_primary_cache: bool,
}

/// Active one-shot `lease:cron:<trigger_id>:<slot_ms>` token held by a [`CronRuntime`] instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSlotLease {
    pub lease_id: String,
    pub trigger_id: String,
    pub slot_ms: u64,
    pub holder_principal: String,
    pub holder_boot_id: String,
    pub fencing_token: u64,
    pub version: u64,
    pub acquired_at_ms: i64,
    pub expires_at_ms: i64,
    pub ttl_ms: i64,
}

fn new_cron_boot_id() -> String {
    let mut buf = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_ok()
    {
        return format!("cron-{}", hex_lower(&buf));
    }
    static FALLBACK_SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = FALLBACK_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("cron-{}-{}-{seq}", std::process::id(), epoch_now_ms())
}

/// Builds a bounded, collision-free `lease:cron:<key>:<slot_ms>` node ID.
pub fn cron_slot_lease_id(trigger_id: &str, slot_ms: u64) -> String {
    let hashed = || {
        let digest = sha256_hex_json(&Value::String(trigger_id.to_string()));
        format!("lease:cron:sha256:{digest}:{slot_ms}")
    };
    if trigger_id.starts_with("sha256:") {
        return hashed();
    }
    let candidate = format!("lease:cron:{trigger_id}:{slot_ms}");
    if candidate.len() <= 256 && parse_lease_node_id(&candidate).is_ok() {
        candidate
    } else {
        hashed()
    }
}

/// Builds a bounded `client_op_id` (`<= 128` B) for a cron slot lease claim or steal.
pub fn cron_slot_client_op_id(trigger_id: &str, slot_ms: u64, fencing_token: u64) -> String {
    let suffix = if fencing_token <= 1 {
        String::new()
    } else {
        format!(":f{fencing_token}")
    };
    let candidate = format!("cron:{trigger_id}:{slot_ms}{suffix}");
    if candidate.len() <= MAX_CLIENT_OP_ID_LEN && validate_client_op_id(&candidate).is_ok() {
        return candidate;
    }
    let digest = sha256_hex_json(&Value::String(trigger_id.to_string()));
    format!("cron-sha256:{digest}:{slot_ms}{suffix}")
}

/// Builds the deterministic `sched:{scope_id}:{trigger_id}:{slot_ms}` dedupe key for a persisted
/// `cron.tick` Store event.
pub fn cron_tick_dedupe_key(scope_id: &str, trigger_id: &str, slot_ms: u64) -> String {
    format!("sched:{scope_id}:{trigger_id}:{slot_ms}")
}

fn signal_delivery_token(
    delivery_id: Option<&str>,
    text: &str,
    payload: Option<&Value>,
) -> String {
    match opt_trimmed(delivery_id) {
        Some(id)
            if id.len() <= MAX_SIGNAL_DELIVERY_ID_LEN
                && !id.chars().any(|c| c.is_control() || c.is_whitespace()) =>
        {
            id
        }
        Some(id) => sha256_hex_json(&Value::String(id)),
        None => sha256_hex_json(&json!({ "text": text, "payload": payload })),
    }
}

/// Builds the deterministic `wh:{scope_id}:{trigger_id}:{delivery_id_or_sha256}` dedupe key for a
/// persisted `cron.signal` Store event.
pub fn cron_signal_dedupe_key(
    scope_id: &str,
    trigger_id: &str,
    delivery_id: Option<&str>,
    text: &str,
    payload: Option<&Value>,
) -> String {
    let token = signal_delivery_token(delivery_id, text, payload);
    format!("wh:{scope_id}:{trigger_id}:{token}")
}

/// Builds a bounded `client_op_id` (`<= 128` B) from structured event identity parts so
/// delimiter characters (e.g. `:` inside `scope_id` or `trigger_id`) cannot collide.
fn cron_event_client_op_id(kind_tag: &str, key_parts: &Value) -> String {
    let digest = sha256_hex_json(key_parts);
    format!("cron:{kind_tag}:{}", &digest[..EVENT_CLIENT_OP_DIGEST_HEX_LEN])
}

fn cron_event_commit_meta(
    client_op_id: String,
    provenance: CommitProvenance,
    bridged: bool,
) -> CommitMeta {
    // `BridgeStoreBackend::send_commit` rejects privileged `CommitMeta` fields (including
    // `provenance`); bridged commits send only `client_op_id` while keeping typed `provenance`
    // and `trust_class` inside the `CronStoreEventPayload` envelope.
    CommitMeta {
        client_op_id: Some(client_op_id),
        provenance: (!bridged).then_some(provenance),
        ..Default::default()
    }
}

fn evaluate_job_filter(job: &CronJobConfig, text: &str, payload: Option<&Value>) -> bool {
    if job.emit_to_store
        && effective_source_kind(job) == ListenerKind::Schedule
        && !job.signal_only
        && is_shell_free_job(job)
        && job.filter.as_ref().is_none_or(|f| f.non_empty.is_none())
    {
        let mut effective = job.filter.clone().unwrap_or_default();
        effective.non_empty = Some(false);
        return evaluate_filter(Some(&effective), text, payload);
    }
    evaluate_filter(job.filter.as_ref(), text, payload)
}

fn build_tick_store_event(
    node: &CronTriggerNode,
    lease: &CronSlotLease,
    text: &str,
    occurred_at_ms: i64,
) -> Result<(CommitOp, String, CommitProvenance), String> {
    let scope_id = resolve_trigger_scope_id(node);
    let dedupe_key = cron_tick_dedupe_key(&scope_id, &node.id, lease.slot_ms);
    let client_op_id = cron_event_client_op_id("tick", &json!([scope_id, node.id, lease.slot_ms]));
    let shell_free_empty = is_shell_free_job(&node.job) && text.trim().is_empty();
    let provenance = CommitProvenance::Request;
    let trust_class = if shell_free_empty {
        TrustClass::TrustedSystem
    } else {
        TrustClass::InternalTool
    };
    let envelope = CronStoreEventPayload {
        trigger_id: node.id.clone(),
        node_id: node.id.clone(),
        job: node.name.clone(),
        tenant_id: node.tenant_id.clone(),
        scope_id,
        source_kind: node.source_kind,
        dedupe_key,
        provenance,
        trust_class,
        text: text.to_string(),
        turn: !shell_free_empty,
        occurred_at_ms,
        slot_ms: Some(lease.slot_ms),
        fencing_token: Some(lease.fencing_token),
        payload: None,
    };
    let payload = serde_json::to_value(envelope)
        .map_err(|e| format!("encode {EVENT_CRON_TICK} store event: {e}"))?;
    let op = CommitOp::EmitEvent {
        kind: EVENT_CRON_TICK.into(),
        actor: OMITTED_ACTOR.into(),
        target: format!("node:{}", node.id),
        payload,
    };
    Ok((op, client_op_id, provenance))
}

fn build_signal_store_event(
    node: &CronTriggerNode,
    text: &str,
    raw_payload: Option<&Value>,
    delivery_id: Option<&str>,
    now_ms: u64,
) -> Result<(CommitOp, String, CommitProvenance), String> {
    let scope_id = resolve_trigger_scope_id(node);
    let token = signal_delivery_token(delivery_id, text, raw_payload);
    let dedupe_key = format!("wh:{scope_id}:{}:{token}", node.id);
    let client_op_id = cron_event_client_op_id("sig", &json!([scope_id, node.id, token]));
    // Never trust inbound signal/webhook bodies for provenance or trust class.
    let provenance = CommitProvenance::UntrustedData;
    let envelope = CronStoreEventPayload {
        trigger_id: node.id.clone(),
        node_id: node.id.clone(),
        job: node.name.clone(),
        tenant_id: node.tenant_id.clone(),
        scope_id,
        source_kind: node.source_kind,
        dedupe_key,
        provenance,
        trust_class: TrustClass::UntrustedExternal,
        text: text.to_string(),
        turn: false,
        occurred_at_ms: i64::try_from(now_ms).unwrap_or(i64::MAX),
        slot_ms: None,
        fencing_token: None,
        payload: raw_payload.cloned(),
    };
    let payload = serde_json::to_value(envelope)
        .map_err(|e| format!("encode {EVENT_CRON_SIGNAL} store event: {e}"))?;
    let op = CommitOp::EmitEvent {
        kind: EVENT_CRON_SIGNAL.into(),
        actor: OMITTED_ACTOR.into(),
        target: format!("node:{}", node.id),
        payload,
    };
    Ok((op, client_op_id, provenance))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StandaloneStoreSection {
    profile: Option<StoreProfile>,
    client_only: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StandaloneStoreAttachment {
    alias: Option<String>,
    primary: bool,
    mode: Option<StoreAccessMode>,
    profile: Option<StoreProfile>,
    client_only: Option<bool>,
    store_uid: Option<String>,
}

fn load_standalone_primary_store_config(
    cfg_path: Option<&Path>,
) -> Result<PrimaryStoreConfigMeta, String> {
    let default_meta = || PrimaryStoreConfigMeta {
        alias: DEFAULT_PRIMARY_ALIAS.to_string(),
        ..Default::default()
    };
    let Some(path) = cfg_path else {
        return Ok(default_meta());
    };
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(default_meta()),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let fmt = ConfigFormat::from_path(path);
    let root = parse_config_str(Some(fmt.as_str()), &raw)
        .map_err(|e| redact_uri_passwords_in_text(&format!("{}: {e}", path.display())))?;
    let store_cfg: StandaloneStoreSection = match lookup_config_value(&root, "store") {
        None => StandaloneStoreSection::default(),
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
            redact_uri_passwords_in_text(&format!("invalid [store] in {}: {e}", path.display()))
        })?,
    };
    let atts: Vec<StandaloneStoreAttachment> = match lookup_config_value(&root, "stores") {
        None => Vec::new(),
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
            redact_uri_passwords_in_text(&format!("invalid [[stores]] in {}: {e}", path.display()))
        })?,
    };
    if atts.iter().filter(|a| a.primary).count() > 1 {
        return Err(format!(
            "invalid [[stores]] in {}: at most one attachment may set primary = true",
            path.display()
        ));
    }
    if let Some(pa) = atts.iter().find(|a| a.primary).or_else(|| atts.first()) {
        let alias = opt_trimmed(pa.alias.as_deref())
            .unwrap_or_else(|| DEFAULT_PRIMARY_ALIAS.to_string());
        let pinned_store_uid = opt_trimmed(pa.store_uid.as_deref());
        if let Some(ref uid) = pinned_store_uid {
            if !is_valid_store_uid(uid) {
                let scrubbed = redact_uri_passwords_in_text(uid);
                return Err(format!(
                    "store attachment '{alias}' has invalid store_uid '{scrubbed}' (expected 32 lowercase hex chars)"
                ));
            }
        }
        return Ok(PrimaryStoreConfigMeta {
            alias,
            profile: pa.profile,
            client_only: pa.client_only,
            read_only: pa.mode.is_some_and(StoreAccessMode::is_read_only),
            pinned_store_uid,
        });
    }
    Ok(PrimaryStoreConfigMeta {
        alias: DEFAULT_PRIMARY_ALIAS.to_string(),
        profile: store_cfg.profile,
        client_only: store_cfg.client_only,
        read_only: false,
        pinned_store_uid: None,
    })
}

fn load_primary_store_config(
    store_host: Option<&dyn PluginStoreHost>,
    cfg_path: Option<&Path>,
    primary_target: Option<&StoreTarget>,
) -> Result<PrimaryStoreConfigMeta, String> {
    match store_host {
        Some(host) => host.load_primary_store_config(cfg_path, primary_target),
        None => load_standalone_primary_store_config(cfg_path),
    }
}

fn config_profile_clamp(
    store_host: Option<&dyn PluginStoreHost>,
    cfg_path: Option<&Path>,
    primary_target: Option<&StoreTarget>,
) -> PrimaryStoreMeta {
    match load_primary_store_config(store_host, cfg_path, primary_target) {
        Ok(cfg) => PrimaryStoreMeta {
            configured_profile: match cfg.profile {
                Some(StoreProfile::Shared) => Some(StoreProfile::Shared),
                None | Some(StoreProfile::Personal) => None,
            },
            configured_client_only: cfg.client_only,
            read_only: cfg.read_only,
            ..Default::default()
        },
        Err(err) => {
            eprintln!(
                "[cron] warning: failed to load configured store profile (defaulting to shared): {}",
                redact_uri_passwords_in_text(&err)
            );
            PrimaryStoreMeta {
                config_error: true,
                ..Default::default()
            }
        }
    }
}

fn resolve_ephemeral_profile(meta: &PrimaryStoreMeta) -> StoreProfile {
    if meta.config_error || meta.configured_profile == Some(StoreProfile::Shared) {
        StoreProfile::Shared
    } else {
        StoreProfile::Personal
    }
}

fn resolve_store_profile_with_meta(
    store: &dyn StoreBackend,
    meta: &PrimaryStoreMeta,
) -> StoreProfile {
    if meta.config_error {
        return StoreProfile::Shared;
    }
    let raw_target = meta.raw_target.as_deref();
    let origin_remote =
        raw_target.is_some_and(is_remote_origin_target) || is_remote_backend_origin(store);
    // `BridgeStoreBackend` hides the underlying `StoreOpenResult.path` and `is_distributed()`,
    // so a remote-origin bridged target defaults to `Shared` unless explicitly configured
    // `Personal` (which still probes `store:meta` and `store_members` below).
    if meta.bridged && origin_remote && meta.configured_profile != Some(StoreProfile::Personal) {
        return StoreProfile::Shared;
    }
    let store_path = store.path().map(|p| p.to_string_lossy());
    // Prefer a non-loopback endpoint so neither a loopback `StoreOpenResult.path` (stripping
    // `direct_url`) nor a loopback `raw_target` masks a remote Store, while preserving a
    // loopback `raw_target` whose `store.path()` is solely its password-redacted form.
    let target = match (
        raw_target,
        store_path.as_deref().filter(|s| !s.trim().is_empty()),
    ) {
        (Some(raw), Some(sp))
            if is_loopback_store_target(raw)
                && !is_loopback_store_target(sp)
                && redact_store_uri(raw) != sp =>
        {
            Some(sp)
        }
        (Some(raw), _) => Some(raw),
        (None, sp) => sp,
    };
    match try_resolve_store_profile_backend(
        store,
        true,
        origin_remote,
        target,
        meta.configured_profile,
    ) {
        Ok(profile) => profile,
        Err(err) => {
            eprintln!("[store] failed to resolve store profile (defaulting to shared): {err}");
            StoreProfile::Shared
        }
    }
}

fn resolve_target_profile(target: &TriggerTarget, meta: &PrimaryStoreMeta) -> StoreProfile {
    match target {
        TriggerTarget::Backend(s) => resolve_store_profile_with_meta(s.as_ref(), meta),
        TriggerTarget::Ephemeral(_) => resolve_ephemeral_profile(meta),
    }
}

fn is_bridge_not_configured(err: &str) -> bool {
    err == STORE_NOT_CONFIGURED_MSG
        || err.ends_with(&format!(": {STORE_NOT_CONFIGURED_MSG}"))
}

fn build_bridge_store_backend(
    slot: PluginPeerSlot,
    handle: tokio::runtime::Handle,
) -> Arc<dyn StoreBackend> {
    Arc::new(BridgeStoreBackend::new(Arc::new(
        move |method: &str, params: Value| {
            let slot = slot.clone();
            let method = method.to_string();
            let cancel = slot.stop.clone();
            handle.block_on(async move {
                let peer = tokio::time::timeout(STORE_BRIDGE_TIMEOUT, slot.wait())
                    .await
                    .map_err(|_| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            "timed out waiting for Store bridge peer",
                        )
                    })?
                    .ok_or_else(|| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            "Store bridge peer unavailable",
                        )
                    })?
                    .clone();
                peer.call(&method, params, Some(STORE_BRIDGE_TIMEOUT), Some(cancel))
                    .await
            })
        },
    )))
}

fn turn_store_trust(inp: Option<&Input>) -> Option<TurnStoreTrust> {
    inp.and_then(|i| i.ctx.as_deref())
        .map(|ctx| classify_turn_store_trust(&ctx.trusted()))
}

fn reject_clamped_cmd(trust: &TurnStoreTrust, tool_name: &str, action: &str) -> Result<(), String> {
    match trust {
        TurnStoreTrust::Shared {
            origin_alias,
            host_execution_allowed: false,
            ..
        } => Err(format!(
            "permission denied: shared-store turn (origin='{origin_alias}') forbids {action} via '{tool_name}'"
        )),
        TurnStoreTrust::Malformed { reason } => Err(format!(
            "permission denied: shared-store clamp forbids {action} via '{tool_name}' ({reason})"
        )),
        TurnStoreTrust::Personal { .. }
        | TurnStoreTrust::Shared {
            host_execution_allowed: true,
            ..
        } => Ok(()),
    }
}

#[derive(Clone)]
pub struct CronRuntime {
    pub config_err: Option<String>,
    pub timeout_secs: u64,
    boot_id: String,
    client_only_override: Option<bool>,
    cfg_path: Option<PathBuf>,
    host_cfg_path: Arc<StdMutex<Option<PathBuf>>>,
    primary_target: Arc<StdMutex<Option<StoreTarget>>>,
    seeded_jobs: Vec<CronJobConfig>,
    store_host: Option<Arc<dyn PluginStoreHost>>,
    store: Arc<StdMutex<PrimaryStoreSlot>>,
    init_lock: Arc<StdMutex<()>>,
    external_store: Arc<AtomicBool>,
    principal: Arc<StdMutex<String>>,
    default_caller: Arc<StdMutex<Option<Caller>>>,
    triggers: Arc<StdMutex<BTreeMap<TriggerScopeKey, TriggerRuntimeEntry>>>,
    /// Monotonic epoch bumped under `triggers` lock on every mutation or store swap
    /// so an in-flight `sync_from_store_inner` snapshot never overwrites newer state.
    trigger_epoch: Arc<AtomicU64>,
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
    pub(crate) automation: AutomationRuntimeState,
}

impl Default for CronRuntime {
    fn default() -> Self {
        Self::from_jobs(Vec::new(), DEFAULT_TIMEOUT_SECS)
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct WireAgentState {
    turns: u64,
    shutting_down: bool,
    tainted: bool,
    preserve_wire_tool_specs: bool,
    messages: Vec<impromptu_core::agent::Message>,
    plugin_state: BTreeMap<String, Value>,
    system_prompt: String,
    tool_specs: Vec<Value>,
}

fn parse_agent_state(
    plugin_name: &str,
    kind: &str,
    state: Option<Value>,
) -> Result<BTreeMap<String, Value>, RpcError> {
    let raw = state.ok_or_else(|| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!(
                "{plugin_name} '{kind}' callback requires include_state = true (missing state)"
            ),
        )
    })?;
    let parsed = serde_json::from_value::<WireAgentState>(raw).map_err(|e| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!("{plugin_name} '{kind}' callback received invalid agent State: {e}"),
        )
    })?;
    let _ = (
        parsed.turns,
        parsed.shutting_down,
        parsed.tainted,
        parsed.preserve_wire_tool_specs,
        &parsed.messages,
        &parsed.system_prompt,
        &parsed.tool_specs,
    );
    Ok(parsed.plugin_state)
}

fn ok_patch(plugin_state_patch: BTreeMap<String, Value>, emit: Vec<EmitMsg>) -> EventHandleResult {
    EventHandleResult {
        patch: Some(json!({ "plugin_state_patch": plugin_state_patch })),
        emit,
        ..Default::default()
    }
}

impl CronRuntime {
    pub fn from_config_path(cfg_path: Option<&Path>) -> Self {
        Self::from_config_path_inner(cfg_path, None)
    }

    pub fn from_config_path_with_host(
        cfg_path: Option<&Path>,
        host: Arc<dyn PluginStoreHost>,
    ) -> Self {
        Self::from_config_path_inner(cfg_path, Some(host))
    }

    fn from_config_path_inner(
        cfg_path: Option<&Path>,
        store_host: Option<Arc<dyn PluginStoreHost>>,
    ) -> Self {
        let timeout_secs = cron_timeout_secs();
        let path_buf = cfg_path.map(Path::to_path_buf);
        match load_cron_jobs(cfg_path).and_then(|jobs| validate_jobs(&jobs)) {
            Ok(jobs) => Self::new_inner(jobs, None, timeout_secs, path_buf, None, store_host),
            Err(err) => {
                Self::new_inner(Vec::new(), Some(err), timeout_secs, path_buf, None, store_host)
            }
        }
    }

    pub fn from_jobs(jobs: Vec<CronJobConfig>, timeout_secs: u64) -> Self {
        match validate_jobs(&jobs) {
            Ok(norm) => Self::new_inner(norm, None, timeout_secs.max(1), None, None, None),
            Err(err) => {
                Self::new_inner(Vec::new(), Some(err), timeout_secs.max(1), None, None, None)
            }
        }
    }

    pub fn with_store(
        jobs: Vec<CronJobConfig>,
        timeout_secs: u64,
        store: Arc<dyn StoreBackend>,
    ) -> Result<Self, String> {
        let norm = validate_jobs(&jobs)?;
        Ok(Self::new_inner(
            norm,
            None,
            timeout_secs.max(1),
            None,
            Some(store),
            None,
        ))
    }

    pub fn with_store_host(mut self, host: Arc<dyn PluginStoreHost>) -> Self {
        self.store_host = Some(host);
        self
    }

    /// Sets an explicit fallback [`Caller`] used for slot leases when no non-default `principal`
    /// was supplied via `plugin/hello` (matching `Store::with_caller`).
    pub fn with_default_caller(self, caller: Caller) -> Self {
        *self.default_caller.lock().unwrap_or_else(|e| e.into_inner()) = Some(caller);
        self
    }

    /// Attaches a host-supplied [`CallableDispatcher`] used to evaluate automation `when` and `do`
    /// callables (takes precedence over the OOP [`PeerCallableDispatcher`]).
    pub fn with_callable_dispatcher(self, dispatcher: Arc<dyn CallableDispatcher>) -> Self {
        *self
            .automation
            .dispatcher
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(dispatcher);
        self
    }

    /// Sets the host-authoritative tool ceiling enforced on `automation.create`,
    /// `automation.update`, and automation dispatch.
    pub fn with_automation_tool_ceiling(self, ceiling: BTreeSet<String>) -> Self {
        *self
            .automation
            .tool_ceiling
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(ceiling);
        self
    }

    /// Shares an explicit host-owned [`RunBudgetLedger`] across automation runs.
    pub fn with_automation_budget_ledger(self, ledger: RunBudgetLedger) -> Self {
        *self
            .automation
            .ledger
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = ledger;
        self
    }

    /// Returns the shared [`RunBudgetLedger`] tracking per-run automation sibling budgets.
    pub fn automation_budget_ledger(&self) -> RunBudgetLedger {
        self.automation.ledger()
    }

    /// Overrides the UTC epoch-ms clock used by automation CRUD, backoff, cooldown, and rate-limit
    /// checks (defaults to `StoreBackend::now_ms`).
    pub fn with_automation_clock(self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        *self
            .automation
            .clock
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(clock);
        self
    }

    fn new_inner(
        jobs: Vec<CronJobConfig>,
        config_err: Option<String>,
        timeout_secs: u64,
        cfg_path: Option<PathBuf>,
        external: Option<Arc<dyn StoreBackend>>,
        store_host: Option<Arc<dyn PluginStoreHost>>,
    ) -> Self {
        let (direct_tx, direct_rx) = mpsc::unbounded_channel();
        let has_ext = external.is_some();
        let init_slot = if config_err.is_none() {
            let (store, ephemeral) = match external {
                Some(s) => (Some(s), None),
                None => match store_host.as_deref() {
                    Some(h) => (Some(h.in_memory_backend()), None),
                    None => (None, Some(Arc::new(EphemeralTriggerStore::default()))),
                },
            };
            PrimaryStoreSlot {
                store,
                ephemeral,
                meta: config_profile_clamp(store_host.as_deref(), cfg_path.as_deref(), None),
                init: PrimaryInitState::Ready,
            }
        } else {
            PrimaryStoreSlot::default()
        };
        let rt = Self {
            config_err,
            timeout_secs,
            boot_id: new_cron_boot_id(),
            client_only_override: None,
            host_cfg_path: Arc::new(StdMutex::new(cfg_path.clone())),
            primary_target: Arc::new(StdMutex::new(None)),
            cfg_path,
            seeded_jobs: jobs.clone(),
            store_host,
            store: Arc::new(StdMutex::new(init_slot)),
            init_lock: Arc::new(StdMutex::new(())),
            external_store: Arc::new(AtomicBool::new(has_ext)),
            principal: Arc::new(StdMutex::new("cron".into())),
            default_caller: Arc::new(StdMutex::new(None)),
            triggers: Arc::new(StdMutex::new(BTreeMap::new())),
            trigger_epoch: Arc::new(AtomicU64::new(0)),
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
            automation: AutomationRuntimeState::default(),
        };
        if rt.config_err.is_none() {
            let _ = rt.seed_and_sync();
        }
        rt
    }

    /// Sets an explicit `client_only` override on this [`CronRuntime`].
    ///
    /// Read-only attachments (`mode = "ro"`), malformed store configs, and a configured
    /// `client_only = true` always take precedence over `false`. When opting in via
    /// `with_client_only(false)` after construction, missing `[[cron]]` seeds are reconciled
    /// against the attached Store.
    pub fn with_client_only(mut self, client_only: bool) -> Self {
        self.client_only_override = Some(client_only);
        if !client_only && !self.seeded_jobs.is_empty() && self.config_err.is_none() {
            let slot = self.current_store_slot();
            if !slot.meta.read_only && !slot.meta.config_error {
                let _ = self.seed_and_sync();
            }
        }
        self
    }

    pub fn boot_id(&self) -> &str {
        &self.boot_id
    }

    fn effective_configured_client_only(&self, meta: &PrimaryStoreMeta) -> Option<bool> {
        if self.config_err.is_some() || meta.config_error || meta.read_only {
            return Some(true);
        }
        match (meta.configured_client_only, self.client_only_override) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), _) | (_, Some(false)) => Some(false),
            (None, None) => None,
        }
    }

    fn set_init_state_if_same(&self, expected: &Arc<dyn StoreBackend>, next: PrimaryInitState) {
        let mut guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        if guard.store.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, expected)) {
            guard.init = next;
        }
    }

    /// Runs deferred OOP bridge initialization (`verify_pinned_store_uid_backend` + initial
    /// seed/sync) once outside `on_hello`. Any pinned `store_uid` failure (other than a transient
    /// pre-`attach_oop_store` `"Store is not configured"`) latches sticky `Failed` across all
    /// subsequent watcher ticks and tool calls.
    pub(crate) fn ensure_primary_initialized(&self) -> Result<(), String> {
        match self.current_store_slot().init {
            PrimaryInitState::Ready => return Ok(()),
            PrimaryInitState::Failed(err) => return Err(err),
            PrimaryInitState::Pending { .. } => {}
        }
        let _guard = self.init_lock.lock().unwrap_or_else(|e| e.into_inner());
        let slot = self.current_store_slot();
        let (alias, pinned_uid, allow_seed) = match slot.init {
            PrimaryInitState::Ready => return Ok(()),
            PrimaryInitState::Failed(err) => return Err(err),
            PrimaryInitState::Pending { alias, pinned_uid, allow_seed } => {
                (alias, pinned_uid, allow_seed)
            }
        };
        let Some(store) = slot.store.clone() else {
            return Err("cron store is not initialized".to_string());
        };
        if let Some(uid) = pinned_uid.as_deref() {
            if let Err(err) = verify_pinned_store_uid_backend(&alias, store.as_ref(), uid) {
                let scrubbed = redact_uri_passwords_in_text(&err);
                if !is_bridge_not_configured(&scrubbed) {
                    self.set_init_state_if_same(&store, PrimaryInitState::Failed(scrubbed.clone()));
                }
                return Err(scrubbed);
            }
        }
        let res = if allow_seed {
            self.seed_and_sync_inner()
        } else {
            self.sync_from_store_inner().map(|_| ())
        };
        match res {
            Ok(()) => {
                self.set_init_state_if_same(&store, PrimaryInitState::Ready);
                self.trigger_notify.notify_one();
                Ok(())
            }
            Err(err) => {
                let scrubbed = redact_uri_passwords_in_text(&err);
                if scrubbed.starts_with(PERMISSION_DENIED_PREFIX) {
                    self.set_init_state_if_same(&store, PrimaryInitState::Failed(scrubbed.clone()));
                }
                Err(scrubbed)
            }
        }
    }

    fn seed_and_sync(&self) -> Result<(), String> {
        self.ensure_primary_initialized()?;
        self.seed_and_sync_inner()
    }

    fn seed_and_sync_inner(&self) -> Result<(), String> {
        let slot = self.current_store_slot();
        let Some(target) = slot.trigger_target() else {
            return Ok(());
        };
        if self.seeded_jobs.is_empty() {
            let _ = self.sync_from_store_inner()?;
            return Ok(());
        }
        let eff_configured_co = self.effective_configured_client_only(&slot.meta);
        if eff_configured_co == Some(true) {
            let _ = self.sync_from_store_inner()?;
            return Ok(());
        }
        let mut cached_profile: Option<StoreProfile> = None;
        let caller = if slot.meta.bridged {
            Caller::raw(BRIDGE_CALLER_PRINCIPAL)
        } else {
            self.caller_for_tenant(None)
        };
        for job in &self.seeded_jobs {
            let tenant_id = job.tenant_id.as_deref().unwrap_or(DEFAULT_TENANT_ID);
            let exists = target.get(&TriggerGetReq {
                store: None,
                tenant_id: Some(tenant_id.to_string()),
                name: Some(job.name.clone()),
                id: None,
            })?;
            if exists.is_some() {
                continue;
            }
            if job.cmd.is_some() {
                let profile = *cached_profile
                    .get_or_insert_with(|| resolve_target_profile(&target, &slot.meta));
                if resolve_client_only(true, StoreAccessMode::Rw, profile, eff_configured_co) {
                    break;
                }
                if !profile.is_personal() {
                    if self.external_store.load(Ordering::Acquire) {
                        eprintln!(
                            "[cron] warning: skipping cmd-bearing seeded trigger '{tenant_id}:{}' on non-personal store",
                            job.name
                        );
                    }
                    continue;
                }
            } else if eff_configured_co.is_none() {
                let profile = *cached_profile
                    .get_or_insert_with(|| resolve_target_profile(&target, &slot.meta));
                if resolve_client_only(true, StoreAccessMode::Rw, profile, None) {
                    break;
                }
            }
            if slot.meta.bridged && !slot.meta.bridge_can_write {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}cron Store bridge requires capability '{}'",
                    Capability::GraphWrite.as_str()
                ));
            }
            if let Err(err) = target.put(&caller, job, Some(0)) {
                if err.starts_with(PERMISSION_DENIED_PREFIX) {
                    return Err(err);
                }
                let raced = target.get(&TriggerGetReq {
                    store: None,
                    tenant_id: Some(tenant_id.to_string()),
                    name: Some(job.name.clone()),
                    id: None,
                })?;
                if raced.is_none() {
                    return Err(err);
                }
            }
        }
        let _ = self.sync_from_store_inner()?;
        Ok(())
    }

    pub fn attach_store(&self, store: Arc<dyn StoreBackend>) -> Result<(), String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        *self.primary_target.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let meta = config_profile_clamp(self.store_host.as_deref(), self.cfg_path.as_deref(), None);
        self.attach_store_inner(store, true, meta)
    }

    /// Attaches a primary Store backend without seeding legacy `[[cron.jobs]]` entries from config
    /// (used by read/CLI entrypoints and host command-registry wiring).
    pub fn attach_store_without_seed(
        &self,
        store: Arc<dyn StoreBackend>,
    ) -> Result<(), String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        *self.primary_target.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let meta = config_profile_clamp(self.store_host.as_deref(), self.cfg_path.as_deref(), None);
        self.attach_store_inner(store, false, meta)
    }

    fn attach_store_inner(
        &self,
        store: Arc<dyn StoreBackend>,
        allow_seed: bool,
        meta: PrimaryStoreMeta,
    ) -> Result<(), String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        {
            let mut guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
            *guard = PrimaryStoreSlot {
                store: Some(store),
                ephemeral: None,
                meta,
                init: PrimaryInitState::Ready,
            };
            self.external_store.store(true, Ordering::Release);
        }
        {
            let _map = self.triggers.lock().unwrap_or_else(|e| e.into_inner());
            self.trigger_epoch.fetch_add(1, Ordering::Release);
        }
        self.automation.clear_for_store_swap();
        if allow_seed {
            self.seed_and_sync_inner()?;
        } else {
            let _ = self.sync_from_store_inner()?;
        }
        let _ = sync_automations_from_store(self);
        self.store_notify.notify_one();
        self.trigger_notify.notify_one();
        self.automation.store_notify.notify_one();
        self.automation.notify.notify_waiters();
        Ok(())
    }

    fn attach_deferred_bridge(
        &self,
        store: Option<Arc<dyn StoreBackend>>,
        meta: PrimaryStoreMeta,
        init: PrimaryInitState,
    ) {
        {
            let mut guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
            *guard = PrimaryStoreSlot {
                store,
                ephemeral: None,
                meta,
                init,
            };
            self.external_store.store(true, Ordering::Release);
        }
        // Clear any pre-hello ephemeral triggers so nothing fires before deferred init succeeds.
        {
            let mut map = self.triggers.lock().unwrap_or_else(|e| e.into_inner());
            map.clear();
            self.trigger_epoch.fetch_add(1, Ordering::Release);
        }
        self.automation.clear_for_store_swap();
        *self.digest.lock().unwrap_or_else(|e| e.into_inner()) = DigestBuffer::default();
        self.store_notify.notify_one();
        self.trigger_notify.notify_one();
        self.automation.store_notify.notify_one();
        self.automation.notify.notify_waiters();
    }

    fn current_store_slot(&self) -> PrimaryStoreSlot {
        self.store.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn mark_store_config_error(&self) {
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .meta
            .config_error = true;
    }

    pub fn current_store(&self) -> Option<Arc<dyn StoreBackend>> {
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store
            .clone()
    }

    pub(crate) fn resolve_primary_fire_gate(&self) -> (StoreProfile, bool, bool) {
        let (slot, external) = {
            let guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
            (guard.clone(), self.external_store.load(Ordering::Acquire))
        };
        if self.config_err.is_some() {
            return (StoreProfile::Shared, true, external);
        }
        let eff_configured_co = self.effective_configured_client_only(&slot.meta);
        if eff_configured_co == Some(true) {
            return (StoreProfile::Shared, true, external);
        }
        if self.ensure_primary_initialized().is_err() {
            return (StoreProfile::Shared, true, external);
        }
        let (slot, external) = {
            let guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
            (guard.clone(), self.external_store.load(Ordering::Acquire))
        };
        let eff_configured_co = self.effective_configured_client_only(&slot.meta);
        if eff_configured_co == Some(true) {
            return (StoreProfile::Shared, true, external);
        }
        let Some(target) = slot.trigger_target() else {
            return (StoreProfile::Shared, true, external);
        };
        let profile = resolve_target_profile(&target, &slot.meta);
        let mode = if slot.meta.read_only {
            StoreAccessMode::Ro
        } else {
            StoreAccessMode::Rw
        };
        let client_only = resolve_client_only(true, mode, profile, eff_configured_co);
        (profile, client_only, external)
    }

    fn slot_lease_ttl_ms(&self) -> i64 {
        let requested = i64::try_from(
            self.timeout_secs
                .saturating_mul(1000)
                .saturating_add(15_000),
        )
        .unwrap_or(i64::MAX);
        clamp_lease_ttl_ms(Some(requested))
    }

    fn lease_caller(&self, meta: &PrimaryStoreMeta) -> Caller {
        if meta.bridged {
            return Caller::raw(BRIDGE_CALLER_PRINCIPAL);
        }
        let p = self
            .principal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let trimmed = p.trim();
        if !trimmed.is_empty() && trimmed != "cron" {
            Caller::new(trimmed)
        } else if let Some(c) = self
            .default_caller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            Caller::new(c.principal.trim())
        } else if !trimmed.is_empty() {
            Caller::new(trimmed)
        } else {
            Caller::new("cron")
        }
    }

    fn require_lease_store_with_meta(
        &self,
    ) -> Result<(Arc<dyn StoreBackend>, Caller, PrimaryStoreMeta), String> {
        self.ensure_primary_initialized()?;
        let slot = self.current_store_slot();
        if slot.meta.bridged && !slot.meta.bridge_can_write {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}cron Store bridge requires capability '{}'",
                Capability::GraphWrite.as_str()
            ));
        }
        let store = slot
            .store
            .ok_or_else(|| "cron store is not initialized".to_string())?;
        let caller = self.lease_caller(&slot.meta);
        Ok((store, caller, slot.meta))
    }

    fn require_lease_store(&self) -> Result<(Arc<dyn StoreBackend>, Caller), String> {
        let (store, caller, _) = self.require_lease_store_with_meta()?;
        Ok((store, caller))
    }

    fn require_event_store(
        &self,
    ) -> Result<(Arc<dyn StoreBackend>, Caller, PrimaryStoreMeta), String> {
        let (store, caller, meta) = self.require_lease_store_with_meta()?;
        if meta.read_only {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}cron primary store is read-only"
            ));
        }
        Ok((store, caller, meta))
    }

    fn verify_claimed_lease(
        store: &dyn StoreBackend,
        lease_id: &str,
        trigger_id: &str,
        slot_ms: u64,
        holder_principal: &str,
        holder_boot_id: &str,
        fencing_token: u64,
    ) -> Result<Option<CronSlotLease>, String> {
        let Some(node) = store.node_get(lease_id)?.filter(|n| !n.deleted) else {
            return Ok(None);
        };
        if node.has_tag(LEASE_COMPLETED_TAG) {
            return Ok(None);
        }
        let Ok(parsed) = serde_json::from_value::<LeaseGraphNode>(node.body.clone()) else {
            return Ok(None);
        };
        if parsed.holder_principal != holder_principal
            || parsed.holder_boot_id != holder_boot_id
            || parsed.fencing_token != fencing_token
            || parsed.expires_at_ms <= 0
            || parsed.expires_at_ms <= store.now_ms()
        {
            return Ok(None);
        }
        Ok(Some(CronSlotLease {
            lease_id: lease_id.to_string(),
            trigger_id: trigger_id.to_string(),
            slot_ms,
            holder_principal: parsed.holder_principal,
            holder_boot_id: parsed.holder_boot_id,
            fencing_token: parsed.fencing_token,
            version: node.version,
            acquired_at_ms: parsed.acquired_at_ms,
            expires_at_ms: parsed.expires_at_ms,
            ttl_ms: parsed.ttl_ms,
        }))
    }

    fn is_lease_fenced(store: &dyn StoreBackend, lease: &CronSlotLease) -> Result<bool, String> {
        let Some(node) = store.node_get(&lease.lease_id)?.filter(|n| !n.deleted) else {
            return Ok(true);
        };
        if node.version != lease.version || node.has_tag(LEASE_COMPLETED_TAG) {
            return Ok(true);
        }
        let Ok(parsed) = serde_json::from_value::<LeaseGraphNode>(node.body.clone()) else {
            return Ok(true);
        };
        Ok(parsed.holder_principal != lease.holder_principal
            || parsed.holder_boot_id != lease.holder_boot_id
            || parsed.fencing_token != lease.fencing_token)
    }

    /// Claims or steals a one-shot `lease:cron:<trigger_id>:<slot_ms>` for this runtime instance.
    ///
    /// Returns `Ok(Some(lease))` when this instance holds the slot after verifying the committed
    /// node state, or `Ok(None)` when another replica holds or already completed the slot.
    pub fn claim_slot_lease(
        &self,
        trigger_id: &str,
        slot_ms: u64,
    ) -> Result<Option<CronSlotLease>, String> {
        let (store, caller) = self.require_lease_store()?;
        self.claim_slot_lease_on(store.as_ref(), &caller, trigger_id, slot_ms)
    }

    pub(crate) fn claim_slot_lease_on(
        &self,
        store: &dyn StoreBackend,
        caller: &Caller,
        trigger_id: &str,
        slot_ms: u64,
    ) -> Result<Option<CronSlotLease>, String> {
        let holder_principal = caller.principal.clone();
        let holder_boot_id = self.boot_id.clone();
        let lease_id = cron_slot_lease_id(trigger_id, slot_ms);
        let ttl_ms = self.slot_lease_ttl_ms();

        for _ in 0..3 {
            let existing = store.node_get(&lease_id)?.filter(|n| !n.deleted);
            let now_ms = store.now_ms();
            match existing {
                None => {
                    let fencing_token = 1u64;
                    let body = serde_json::to_value(LeaseGraphNode {
                        holder_principal: holder_principal.clone(),
                        holder_boot_id: holder_boot_id.clone(),
                        fencing_token,
                        acquired_at_ms: now_ms,
                        expires_at_ms: now_ms.saturating_add(ttl_ms),
                        ttl_ms,
                        completed_at_ms: None,
                    })
                    .map_err(|e| format!("encode lease body: {e}"))?;
                    let client_op_id = cron_slot_client_op_id(trigger_id, slot_ms, fencing_token);
                    let res = store.commit_with_meta(
                        &caller.principal,
                        &[Precondition::NodeVersion {
                            id: lease_id.clone(),
                            expected: 0,
                        }],
                        &[CommitOp::PutNode {
                            id: Some(lease_id.clone()),
                            tags: vec![LEASE_NODE_KIND.into()],
                            owner: OMITTED_ACTOR.into(),
                            body,
                        }],
                        &CommitMeta::with_client_op_id(client_op_id),
                    );
                    match res {
                        Ok(_) => {
                            return Self::verify_claimed_lease(
                                store,
                                &lease_id,
                                trigger_id,
                                slot_ms,
                                &holder_principal,
                                &holder_boot_id,
                                fencing_token,
                            );
                        }
                        Err(
                            CommitError::PreconditionFailed(_)
                            | CommitError::IdempotencyConflict(_),
                        ) => continue,
                        Err(err) => return Err(err.to_string()),
                    }
                }
                Some(node) => {
                    if node.has_tag(LEASE_COMPLETED_TAG) {
                        return Ok(None);
                    }
                    let prev: LeaseGraphNode = serde_json::from_value(node.body.clone())
                        .map_err(|e| format!("invalid lease '{lease_id}': {e}"))?;
                    if !prev.holder_boot_id.is_empty() && now_ms < prev.expires_at_ms {
                        return Ok(None);
                    }
                    let fencing_token = prev
                        .fencing_token
                        .checked_add(1)
                        .ok_or_else(|| format!("lease '{lease_id}' fencing_token overflow"))?;
                    let client_op_id = cron_slot_client_op_id(trigger_id, slot_ms, fencing_token);
                    let patch = json!({
                        "holder_principal": holder_principal,
                        "holder_boot_id": holder_boot_id,
                        "fencing_token": fencing_token,
                        "acquired_at_ms": now_ms,
                        "expires_at_ms": now_ms.saturating_add(ttl_ms),
                        "ttl_ms": ttl_ms,
                    });
                    let res = store.commit_with_meta(
                        &caller.principal,
                        &[Precondition::NodeVersion {
                            id: lease_id.clone(),
                            expected: node.version,
                        }],
                        &[CommitOp::PatchNode {
                            id: lease_id.clone(),
                            patch,
                            actor: OMITTED_ACTOR.into(),
                        }],
                        &CommitMeta::with_client_op_id(client_op_id),
                    );
                    match res {
                        Ok(_) => {
                            return Self::verify_claimed_lease(
                                store,
                                &lease_id,
                                trigger_id,
                                slot_ms,
                                &holder_principal,
                                &holder_boot_id,
                                fencing_token,
                            );
                        }
                        Err(
                            CommitError::PreconditionFailed(_)
                            | CommitError::IdempotencyConflict(_),
                        ) => continue,
                        Err(err) => return Err(err.to_string()),
                    }
                }
            }
        }
        Ok(None)
    }

    /// Atomically marks a held slot lease terminal (`status:completed`) under CAS on its version
    /// before emitting output. Returns `Ok(false)` when expired or fenced out by a successor.
    pub fn complete_slot_lease(&self, lease: &CronSlotLease) -> Result<bool, String> {
        self.complete_slot_lease_inner(lease, None)
    }

    /// Atomically completes a held slot lease and, when `node.job.emit_to_store` is `true` and the
    /// tick passes the trigger's filter/dedup gate, persists a typed `cron.tick`
    /// [`CommitOp::EmitEvent`] in the same CAS-fenced commit.
    ///
    /// Returns `Ok(false)` when the lease is expired, fenced out by a successor, or already
    /// committed under the same deterministic `client_op_id`.
    pub fn complete_slot_lease_with_tick(
        &self,
        lease: &CronSlotLease,
        node: &CronTriggerNode,
        text: &str,
    ) -> Result<bool, String> {
        if lease.trigger_id != node.id {
            return Err(format!(
                "slot lease '{}' belongs to trigger '{}', expected '{}'",
                lease.lease_id, lease.trigger_id, node.id
            ));
        }
        if !node.job.emit_to_store {
            return self.complete_slot_lease_inner(lease, None);
        }
        self.complete_slot_lease_inner(lease, Some((node, text)))
    }

    pub(crate) fn complete_slot_lease_on(
        &self,
        store: &dyn StoreBackend,
        caller: &Caller,
        lease: &CronSlotLease,
    ) -> Result<bool, String> {
        self.complete_slot_lease_on_inner(store, caller, false, lease, None)
    }

    fn complete_slot_lease_inner(
        &self,
        lease: &CronSlotLease,
        tick: Option<(&CronTriggerNode, &str)>,
    ) -> Result<bool, String> {
        let (store, caller, store_meta) = if tick.is_some() {
            self.require_event_store()?
        } else {
            self.require_lease_store_with_meta()?
        };
        self.complete_slot_lease_on_inner(
            store.as_ref(),
            &caller,
            store_meta.bridged,
            lease,
            tick,
        )
    }

    fn complete_slot_lease_on_inner(
        &self,
        store: &dyn StoreBackend,
        caller: &Caller,
        bridged: bool,
        lease: &CronSlotLease,
        tick: Option<(&CronTriggerNode, &str)>,
    ) -> Result<bool, String> {
        if caller.principal != lease.holder_principal || self.boot_id != lease.holder_boot_id {
            return Ok(false);
        }
        let now_ms = store.now_ms();
        if now_ms >= lease.expires_at_ms {
            return Ok(false);
        }
        let pre = [Precondition::NodeVersion {
            id: lease.lease_id.clone(),
            expected: lease.version,
        }];
        let mut ops = vec![
            CommitOp::PatchNode {
                id: lease.lease_id.clone(),
                patch: json!({
                    "holder_boot_id": "",
                    "expires_at_ms": 0,
                    "fencing_token": lease.fencing_token,
                    "completed_at_ms": now_ms,
                }),
                actor: OMITTED_ACTOR.into(),
            },
            CommitOp::AddTags {
                id: lease.lease_id.clone(),
                tags: vec![LEASE_COMPLETED_TAG.into()],
                actor: OMITTED_ACTOR.into(),
            },
        ];
        let commit_meta = match tick {
            Some((node, text)) if self.would_accept_output(node, text, None, None) => {
                let (emit_op, client_op_id, provenance) =
                    build_tick_store_event(node, lease, text, now_ms)?;
                ops.push(emit_op);
                Some(cron_event_commit_meta(
                    client_op_id,
                    provenance,
                    bridged,
                ))
            }
            _ => None,
        };
        let res = match commit_meta {
            Some(ref meta) => store.commit_with_meta(&caller.principal, &pre, &ops, meta),
            None => store.commit_as(caller, &pre, &ops),
        };
        match res {
            Ok(cr) => Ok(!cr.deduped),
            Err(CommitError::PreconditionFailed(_) | CommitError::IdempotencyConflict(_)) => {
                Ok(false)
            }
            Err(CommitError::PermissionDenied(msg)) => {
                if Self::is_lease_fenced(store, lease)? {
                    Ok(false)
                } else {
                    Err(msg)
                }
            }
            Err(err) => Err(err.to_string()),
        }
    }

    /// Persists an accepted inbound `cron/signal_ingest` event as `cron.signal` via
    /// [`CommitOp::EmitEvent`] with `CommitProvenance::UntrustedData`. Returns `Ok(true)` when a
    /// new event was committed and `Ok(false)` when deduplicated by `client_op_id`.
    fn emit_signal_to_store(
        &self,
        node: &CronTriggerNode,
        text: &str,
        raw_payload: Option<&Value>,
        delivery_id: Option<&str>,
        now_ms: u64,
    ) -> Result<bool, RpcError> {
        let (store, caller, store_meta) = self.require_event_store().map_err(|err| {
            let code = if err.starts_with(PERMISSION_DENIED_PREFIX) {
                RpcErrorCode::Forbidden
            } else {
                RpcErrorCode::InternalError
            };
            RpcError::new(code, redact_uri_passwords_in_text(&err))
        })?;
        let (emit_op, client_op_id, provenance) =
            build_signal_store_event(node, text, raw_payload, delivery_id, now_ms)
                .map_err(|err| RpcError::new(RpcErrorCode::InternalError, err))?;
        let meta = cron_event_commit_meta(client_op_id, provenance, store_meta.bridged);
        match store.commit_with_meta(&caller.principal, &[], &[emit_op], &meta) {
            Ok(cr) => Ok(!cr.deduped),
            Err(CommitError::IdempotencyConflict(_)) => Ok(false),
            Err(err @ (CommitError::PermissionDenied(_) | CommitError::Vetoed { .. })) => Err(
                RpcError::new(
                    RpcErrorCode::Forbidden,
                    redact_uri_passwords_in_text(&err.to_string()),
                ),
            ),
            Err(err) => Err(RpcError::new(
                RpcErrorCode::InternalError,
                redact_uri_passwords_in_text(&err.to_string()),
            )),
        }
    }

    /// Releases a held slot lease in place without setting `status:completed` (used on
    /// cancellation so another replica may reclaim the slot).
    pub fn release_slot_lease(&self, lease: &CronSlotLease) -> Result<bool, String> {
        let (store, caller) = self.require_lease_store()?;
        self.release_slot_lease_on(store.as_ref(), &caller, lease)
    }

    pub(crate) fn release_slot_lease_on(
        &self,
        store: &dyn StoreBackend,
        caller: &Caller,
        lease: &CronSlotLease,
    ) -> Result<bool, String> {
        if caller.principal != lease.holder_principal || self.boot_id != lease.holder_boot_id {
            return Ok(false);
        }
        let res = store.commit_as(
            caller,
            &[Precondition::NodeVersion {
                id: lease.lease_id.clone(),
                expected: lease.version,
            }],
            &[CommitOp::PatchNode {
                id: lease.lease_id.clone(),
                patch: json!({
                    "holder_boot_id": "",
                    "expires_at_ms": 0,
                    "fencing_token": lease.fencing_token,
                }),
                actor: OMITTED_ACTOR.into(),
            }],
        );
        match res {
            Ok(_) => Ok(true),
            Err(CommitError::PreconditionFailed(_)) => Ok(false),
            Err(CommitError::PermissionDenied(msg)) => {
                if Self::is_lease_fenced(store, lease)? {
                    Ok(false)
                } else {
                    Err(msg)
                }
            }
            Err(err) => Err(err.to_string()),
        }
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
                    .is_empty()
                || !self
                    .automation
                    .automations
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
        self.ensure_primary_initialized()?;
        self.sync_from_store_inner()
    }

    fn sync_from_store_inner(&self) -> Result<bool, String> {
        self.sync_from_store_with(|| {
            let Some(target) = self.current_store_slot().trigger_target() else {
                return Ok(None);
            };
            target.list(&TriggerListReq::default()).map(Some)
        })
    }

    fn sync_from_store_with(
        &self,
        mut list_snapshot: impl FnMut() -> Result<Option<Vec<CronTriggerNode>>, String>,
    ) -> Result<bool, String> {
        const MAX_SYNC_ATTEMPTS: usize = 8;
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        let mut changed = false;
        let mut cleared_scopes: Vec<(String, String)> = Vec::new();
        let mut applied = false;
        for _ in 0..MAX_SYNC_ATTEMPTS {
            let epoch_before = self.trigger_epoch.load(Ordering::Acquire);
            let Some(nodes) = list_snapshot()? else {
                return Ok(false);
            };
            let mut map = self.triggers.lock().unwrap_or_else(|e| e.into_inner());
            if self.trigger_epoch.load(Ordering::Acquire) != epoch_before {
                // A concurrent upsert, delete, store swap, or sync mutated
                // `triggers` while the snapshot was in flight; re-read instead
                // of overwriting newer state with a stale snapshot.
                continue;
            }
            let mut version_changed = false;
            let mut next_map = BTreeMap::new();
            for node in nodes {
                let key = node.scope_key();
                let gen = match map.get(&key) {
                    Some(prev)
                        if prev.node.job == node.job
                            && prev.node.status == node.status
                            && prev.node.source_kind == node.source_kind =>
                    {
                        if prev.node.version != node.version {
                            version_changed = true;
                        }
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
            if changed || version_changed {
                self.trigger_epoch.fetch_add(1, Ordering::Release);
            }
            applied = true;
            break;
        }
        if !applied {
            return Ok(false);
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

    fn resolve_store_for_turn(
        &self,
        requested_store: Option<&str>,
        inp: Option<&Input>,
        access: StoreAccessKind,
        tenant_id: Option<&str>,
    ) -> Result<(TriggerTarget, Caller, PrimarySync), String> {
        let cfg_path = self
            .host_cfg_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .or_else(|| self.cfg_path.clone());
        let primary_target = self
            .primary_target
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let has_external_store = self.external_store.load(Ordering::Acquire);
        let has_scoped_ctx = inp.and_then(|i| i.ctx.as_deref()).is_some_and(|c| {
            if self.store_host.as_deref().is_some_and(|h| h.has_scoped_router(c)) {
                return true;
            }
            let t = c.trusted();
            t.contains_key(TRUSTED_TURN_STORE)
                || t.contains_key("stores")
                || t.contains_key("principal")
                || t.contains_key("caller")
                || t.contains_key("spawn_id")
        });
        let fallback_caller = if has_scoped_ctx || requested_store.is_some() {
            self.caller_for_tenant(None)
        } else {
            self.caller_for_tenant(tenant_id)
        };
        let Some(host) = self.store_host.as_deref() else {
            if let Some(raw) = requested_store {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}explicit store alias '{}' requires a host-injected PluginStoreHost",
                    redact_uri_passwords_in_text(raw)
                ));
            }
            if inp.and_then(|i| i.ctx.as_deref()).is_some_and(|c| {
                let t = c.trusted();
                t.contains_key(TRUSTED_TURN_STORE) || t.contains_key("stores")
            }) {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}turn-scoped store routing requires a host-injected PluginStoreHost"
                ));
            }
            let cfg_meta = load_standalone_primary_store_config(cfg_path.as_deref())?;
            if access == StoreAccessKind::Write && cfg_meta.read_only {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}store '{}' is read-only",
                    cfg_meta.alias
                ));
            }
            self.ensure_primary_initialized()?;
            let slot = self.current_store_slot();
            if access == StoreAccessKind::Write && slot.meta.bridged && !slot.meta.bridge_can_write {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}cron Store bridge requires capability '{}'",
                    Capability::GraphWrite.as_str()
                ));
            }
            let caller = if slot.meta.bridged {
                Caller::raw(BRIDGE_CALLER_PRINCIPAL)
            } else {
                fallback_caller
            };
            if let Some(store) = slot.store {
                if let Some(uid) = cfg_meta.pinned_store_uid.as_deref() {
                    if let Err(err) =
                        verify_pinned_store_uid_backend(&cfg_meta.alias, store.as_ref(), uid)
                    {
                        let scrubbed = redact_uri_passwords_in_text(&err);
                        if slot.meta.bridged && !is_bridge_not_configured(&scrubbed) {
                            self.set_init_state_if_same(
                                &store,
                                PrimaryInitState::Failed(scrubbed.clone()),
                            );
                        }
                        return Err(scrubbed);
                    }
                }
                return Ok((TriggerTarget::Backend(store), caller, PrimarySync::Attached));
            }
            if let Some(eph) = slot.ephemeral {
                if let Some(uid) = cfg_meta.pinned_store_uid.as_deref() {
                    return Err(format!(
                        "store attachment '{}' failed to verify pinned store_uid '{uid}': no Store backend attached",
                        cfg_meta.alias
                    ));
                }
                return Ok((TriggerTarget::Ephemeral(eph), caller, PrimarySync::Attached));
            }
            return Err("cron store is not initialized".to_string());
        };
        let opts = TurnRouteRequest {
            label: PLUGIN_NAME,
            cfg_path: cfg_path.as_deref(),
            primary_target: primary_target.as_ref(),
            primary_socket: None,
            cfg_store_id: None,
            preconfigured: has_external_store,
            fallback_caller: &fallback_caller,
        };
        match host.resolve_turn_store(requested_store, inp, access, &opts)? {
            ResolvedTurnChoice::Primary { alias, caller, pinned_uid, .. } => {
                self.ensure_primary_initialized()?;
                let slot = self.current_store_slot();
                let target = slot
                    .trigger_target()
                    .ok_or_else(|| "cron store is not initialized".to_string())?;
                if let Some(uid) = pinned_uid.as_deref() {
                    match &target {
                        TriggerTarget::Backend(store) => {
                            verify_pinned_store_uid_backend(&alias, store.as_ref(), uid)
                                .map_err(|e| redact_uri_passwords_in_text(&e))?;
                        }
                        TriggerTarget::Ephemeral(_) => {
                            return Err(format!(
                                "store attachment '{alias}' failed to verify pinned store_uid '{uid}': no Store backend attached"
                            ));
                        }
                    }
                }
                Ok((target, caller, PrimarySync::Attached))
            }
            ResolvedTurnChoice::HostDirect { raw, .. } => Err(format!(
                "permission denied: invalid store alias '{}'",
                redact_uri_passwords_in_text(&raw)
            )),
            ResolvedTurnChoice::Opened { backend, caller, is_primary, .. } => {
                let sync = if is_primary && has_external_store {
                    PrimarySync::Opened
                } else {
                    PrimarySync::None
                };
                Ok((TriggerTarget::Backend(backend), caller, sync))
            }
        }
    }

    pub fn upsert_trigger(&self, req: TriggerUpsertReq) -> Result<CronTriggerNode, String> {
        self.upsert_trigger_for_turn(req, None)
    }

    pub(crate) fn upsert_trigger_for_turn(
        &self,
        req: TriggerUpsertReq,
        inp: Option<&Input>,
    ) -> Result<CronTriggerNode, String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        if req.cmd.is_some() {
            if let Some(trust) = turn_store_trust(inp) {
                reject_clamped_cmd(&trust, TOOL_CRON_TRIGGER_UPSERT, "host-local 'cmd' triggers")?;
            }
        }
        let requested_store = req.store.clone();
        let expected = req.expected_version;
        let job = job_from_upsert_req(req)?;
        let (store, caller, sync) = self.resolve_store_for_turn(
            requested_store.as_deref(),
            inp,
            cron_tool_access_kind(TOOL_CRON_TRIGGER_UPSERT),
            job.tenant_id.as_deref(),
        )?;
        let node = store.put(&caller, &job, expected)?;
        self.sync_updated_node(sync, &node);
        Ok(node)
    }

    pub fn pause_trigger(&self, key: TriggerKeyReq) -> Result<CronTriggerNode, String> {
        self.pause_trigger_for_turn(key, None)
    }

    pub(crate) fn pause_trigger_for_turn(
        &self,
        key: TriggerKeyReq,
        inp: Option<&Input>,
    ) -> Result<CronTriggerNode, String> {
        self.set_trigger_status(
            key,
            TriggerStatus::Paused,
            inp,
            cron_tool_access_kind(TOOL_CRON_TRIGGER_PAUSE),
        )
    }

    pub fn resume_trigger(&self, key: TriggerKeyReq) -> Result<CronTriggerNode, String> {
        self.resume_trigger_for_turn(key, None)
    }

    pub(crate) fn resume_trigger_for_turn(
        &self,
        key: TriggerKeyReq,
        inp: Option<&Input>,
    ) -> Result<CronTriggerNode, String> {
        self.set_trigger_status(
            key,
            TriggerStatus::Active,
            inp,
            cron_tool_access_kind(TOOL_CRON_TRIGGER_RESUME),
        )
    }

    fn set_trigger_status(
        &self,
        key: TriggerKeyReq,
        status: TriggerStatus,
        inp: Option<&Input>,
        access: StoreAccessKind,
    ) -> Result<CronTriggerNode, String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        let clamped_resume = (status == TriggerStatus::Active)
            .then(|| turn_store_trust(inp))
            .flatten()
            .filter(TurnStoreTrust::is_host_clamped);
        let parsed_tenant = key
            .id
            .as_deref()
            .and_then(|s| s.trim().strip_prefix(trigger::CRON_TRIGGER_ID_PREFIX))
            .and_then(|r| r.split_once(':'))
            .map(|(t, _)| t);
        let (store, caller, sync) = self.resolve_store_for_turn(
            key.store.as_deref(),
            inp,
            access,
            key.tenant_id.as_deref().or(parsed_tenant),
        )?;
        let node = if let Some(trust) = clamped_resume {
            let existing = store.get(&TriggerGetReq {
                store: None,
                tenant_id: key.tenant_id.clone(),
                name: key.name.clone(),
                id: key.id.clone(),
            })?;
            let Some(mut decoded) = existing else {
                let id = match opt_trimmed(key.id.as_deref()) {
                    Some(id) => id,
                    None => trigger::trigger_node_id(
                        &normalize_tenant_id(key.tenant_id.as_deref())?,
                        &validate_trigger_name(key.name.as_deref().unwrap_or(""))?,
                    ),
                };
                return Err(format!("cron trigger '{id}' not found"));
            };
            if decoded.job.cmd.is_some() {
                reject_clamped_cmd(
                    &trust,
                    TOOL_CRON_TRIGGER_RESUME,
                    "resuming a 'cmd'-bearing trigger",
                )?;
            }
            decoded.job.status = Some(status);
            let expected = key.expected_version.or(Some(decoded.version));
            store.put(&caller, &decoded.job, expected)?
        } else {
            store.set_status(&caller, &key, status)?
        };
        self.sync_updated_node(sync, &node);
        Ok(node)
    }

    pub fn delete_trigger(&self, req: TriggerDeleteReq) -> Result<TriggerDeleteRes, String> {
        self.delete_trigger_for_turn(req, None)
    }

    pub(crate) fn delete_trigger_for_turn(
        &self,
        req: TriggerDeleteReq,
        inp: Option<&Input>,
    ) -> Result<TriggerDeleteRes, String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        let parsed_tenant = req
            .id
            .as_deref()
            .and_then(|s| s.trim().strip_prefix(trigger::CRON_TRIGGER_ID_PREFIX))
            .and_then(|r| r.split_once(':'))
            .map(|(t, _)| t);
        let (store, caller, sync) = self.resolve_store_for_turn(
            req.store.as_deref(),
            inp,
            cron_tool_access_kind(TOOL_CRON_TRIGGER_DELETE),
            req.tenant_id.as_deref().or(parsed_tenant),
        )?;
        let res = store.delete(&caller, &req)?;
        if res.deleted {
            match sync {
                PrimarySync::None => {}
                PrimarySync::Attached => {
                    let scope = TriggerScopeKey::new(res.tenant_id.clone(), res.name.clone());
                    {
                        let mut map = self.triggers.lock().unwrap_or_else(|e| e.into_inner());
                        map.remove(&scope);
                        self.trigger_epoch.fetch_add(1, Ordering::Release);
                    }
                    self.digest
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clear_scope(&res.tenant_id, &res.name);
                    self.trigger_notify.notify_one();
                    self.digest_notify.notify_one();
                }
                PrimarySync::Opened => {
                    let _ = self.sync_from_store();
                }
            }
        }
        Ok(res)
    }

    pub fn get_trigger(&self, req: TriggerGetReq) -> Result<Option<CronTriggerNode>, String> {
        self.get_trigger_for_turn(req, None)
    }

    pub(crate) fn get_trigger_for_turn(
        &self,
        req: TriggerGetReq,
        inp: Option<&Input>,
    ) -> Result<Option<CronTriggerNode>, String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        let (store, _, _) = self.resolve_store_for_turn(
            req.store.as_deref(),
            inp,
            cron_tool_access_kind(TOOL_CRON_TRIGGER_GET),
            req.tenant_id.as_deref(),
        )?;
        store.get(&req)
    }

    pub fn list_triggers(&self, req: TriggerListReq) -> Result<Vec<CronTriggerNode>, String> {
        self.list_triggers_for_turn(req, None)
    }

    pub(crate) fn list_triggers_for_turn(
        &self,
        req: TriggerListReq,
        inp: Option<&Input>,
    ) -> Result<Vec<CronTriggerNode>, String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        let (store, _, _) = self.resolve_store_for_turn(
            req.store.as_deref(),
            inp,
            cron_tool_access_kind(TOOL_CRON_TRIGGER_LIST),
            req.tenant_id.as_deref(),
        )?;
        store.list(&req)
    }

    fn sync_updated_node(&self, sync: PrimarySync, node: &CronTriggerNode) {
        match sync {
            PrimarySync::None => {}
            PrimarySync::Attached => self.apply_updated_node(node.clone()),
            PrimarySync::Opened => {
                let _ = self.sync_from_store();
            }
        }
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
            self.trigger_epoch.fetch_add(1, Ordering::Release);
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

    fn would_accept_output(
        &self,
        node: &CronTriggerNode,
        text: &str,
        payload: Option<&Value>,
        explicit_dedup_key: Option<&str>,
    ) -> bool {
        if node.status == TriggerStatus::Paused {
            return false;
        }
        let job = &node.job;
        if !evaluate_job_filter(job, text, payload) {
            return false;
        }
        if job.digest_window_ms.unwrap_or(0) > 0 {
            return true;
        }
        if job.dedup_key.is_some() || explicit_dedup_key.is_some() {
            let dkey = explicit_dedup_key
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    resolve_dedup_key(job.dedup_key.as_deref(), &job.name, text, payload)
                });
            return self
                .digest
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .would_accept_direct_scoped(&node.tenant_id, &job.name, &dkey, text);
        }
        true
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
        if !evaluate_job_filter(job, text, payload) {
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

    pub(crate) fn automation_primary_store_and_caller(
        &self,
    ) -> Result<(Arc<dyn StoreBackend>, Caller), AutomationError> {
        let (store, caller, _) = self
            .require_event_store()
            .map_err(AutomationError::from_store_msg)?;
        Ok((store, caller))
    }

    fn resolve_automation_store(
        &self,
        requested_store: Option<&str>,
        inp: Option<&Input>,
        access: StoreAccessKind,
        tenant_id: Option<&str>,
    ) -> Result<(Arc<dyn StoreBackend>, Caller, PrimarySync), AutomationError> {
        if let Some(err) = &self.config_err {
            return Err(AutomationError::InvalidArguments(err.clone()));
        }
        let (target, caller, sync) = self
            .resolve_store_for_turn(requested_store, inp, access, tenant_id)
            .map_err(AutomationError::from_store_msg)?;
        match target {
            TriggerTarget::Backend(store) => Ok((store, caller, sync)),
            TriggerTarget::Ephemeral(_) => Err(AutomationError::StoreUnavailable(
                "automations require an attached Store backend (no Store configured)".into(),
            )),
        }
    }

    /// Computes the effective tool ceiling for a turn by intersecting the host ceiling with any
    /// trusted `call_context.allowed_tools`.
    ///
    /// Note: `(None, None)` permits any non-wildcard tool name, so host integrations (such as
    /// `imp/`) must call [`Self::with_automation_tool_ceiling`] to enforce a host-wide ceiling on
    /// top-level turns without a `call_context`.
    fn effective_caller_tool_ceiling(
        &self,
        inp: Option<&Input>,
    ) -> Result<Option<BTreeSet<String>>, AutomationError> {
        let host_ceiling = self.automation.tool_ceiling();
        let ctx_env = extract_trusted_call_envelope(inp.and_then(|i| i.ctx.as_deref()))?;
        Ok(match (host_ceiling, ctx_env) {
            (Some(h), Some(env)) => Some(h.intersection(&env.context.allowed_tools).cloned().collect()),
            (Some(h), None) => Some(h),
            (None, Some(env)) => Some(env.context.allowed_tools),
            (None, None) => None,
        })
    }

    fn sync_updated_automation(&self, sync: PrimarySync, tenant_id: &str, res: &AutomationVersionedRes) {
        if sync != PrimarySync::None {
            self.automation.upsert_cached(AutomationListItem {
                node_id: automation_node_id(tenant_id, &res.automation.id),
                tenant_id: tenant_id.to_string(),
                automation: res.automation.clone(),
                version: res.version,
            });
        }
    }

    /// Reconciles the in-memory automation cache from the attached primary Store.
    pub fn sync_automations(&self) -> Result<bool, String> {
        if let Some(err) = &self.config_err {
            return Err(err.clone());
        }
        self.ensure_primary_initialized()?;
        sync_automations_from_store(self)
    }

    pub fn create_automation(
        &self,
        req: AutomationCreateReq,
    ) -> Result<AutomationVersionedRes, AutomationError> {
        self.create_automation_for_turn(req, None)
    }

    pub(crate) fn create_automation_for_turn(
        &self,
        req: AutomationCreateReq,
        inp: Option<&Input>,
    ) -> Result<AutomationVersionedRes, AutomationError> {
        let ceiling = self.effective_caller_tool_ceiling(inp)?;
        let tenant = normalize_tenant_id(req.tenant_id.as_deref())
            .map_err(AutomationError::InvalidArguments)?;
        let (store, caller, sync) = self.resolve_automation_store(
            req.store.as_deref(),
            inp,
            StoreAccessKind::Write,
            Some(&tenant),
        )?;
        let now_ms = self.automation.now_ms(Some(store.as_ref()));
        let res = store_create_automation(store.as_ref(), &caller, req, ceiling.as_ref(), now_ms)?;
        self.sync_updated_automation(sync, &tenant, &res);
        Ok(res)
    }

    pub fn list_automations(
        &self,
        req: AutomationListReq,
    ) -> Result<AutomationListRes, AutomationError> {
        self.list_automations_for_turn(req, None)
    }

    pub(crate) fn list_automations_for_turn(
        &self,
        req: AutomationListReq,
        inp: Option<&Input>,
    ) -> Result<AutomationListRes, AutomationError> {
        let (store, _, _) = self.resolve_automation_store(
            req.store.as_deref(),
            inp,
            StoreAccessKind::Read,
            req.tenant_id.as_deref(),
        )?;
        store_list_automations(store.as_ref(), &req)
    }

    pub fn get_automation(
        &self,
        req: AutomationGetReq,
    ) -> Result<AutomationGetRes, AutomationError> {
        self.get_automation_for_turn(req, None)
    }

    pub(crate) fn get_automation_for_turn(
        &self,
        req: AutomationGetReq,
        inp: Option<&Input>,
    ) -> Result<AutomationGetRes, AutomationError> {
        let (store, _, _) = self.resolve_automation_store(
            req.store.as_deref(),
            inp,
            StoreAccessKind::Read,
            req.tenant_id.as_deref(),
        )?;
        let (automation, version) =
            store_get_automation(store.as_ref(), req.tenant_id.as_deref(), &req.id)?
                .ok_or_else(|| AutomationError::NotFound(format!("automation '{}' not found", req.id)))?;
        let runs = if req.include_runs.unwrap_or(false) {
            Some(store_list_automation_runs(
                store.as_ref(),
                req.tenant_id.as_deref(),
                &automation.id,
                req.runs_limit,
            )?)
        } else {
            None
        };
        Ok(AutomationGetRes {
            automation,
            version,
            runs,
        })
    }

    pub fn update_automation(
        &self,
        req: AutomationUpdateReq,
    ) -> Result<AutomationVersionedRes, AutomationError> {
        self.update_automation_for_turn(req, None)
    }

    pub(crate) fn update_automation_for_turn(
        &self,
        req: AutomationUpdateReq,
        inp: Option<&Input>,
    ) -> Result<AutomationVersionedRes, AutomationError> {
        let ceiling = self.effective_caller_tool_ceiling(inp)?;
        let tenant = normalize_tenant_id(req.tenant_id.as_deref())
            .map_err(AutomationError::InvalidArguments)?;
        let (store, caller, sync) = self.resolve_automation_store(
            req.store.as_deref(),
            inp,
            StoreAccessKind::Write,
            Some(&tenant),
        )?;
        let now_ms = self.automation.now_ms(Some(store.as_ref()));
        let res = store_update_automation(store.as_ref(), &caller, req, ceiling.as_ref(), now_ms)?;
        self.sync_updated_automation(sync, &tenant, &res);
        Ok(res)
    }

    pub fn pause_automation(
        &self,
        req: AutomationPauseReq,
    ) -> Result<AutomationVersionedRes, AutomationError> {
        self.pause_automation_for_turn(req, None)
    }

    pub(crate) fn pause_automation_for_turn(
        &self,
        req: AutomationPauseReq,
        inp: Option<&Input>,
    ) -> Result<AutomationVersionedRes, AutomationError> {
        let tenant = normalize_tenant_id(req.tenant_id.as_deref())
            .map_err(AutomationError::InvalidArguments)?;
        let (store, caller, sync) = self.resolve_automation_store(
            req.store.as_deref(),
            inp,
            StoreAccessKind::Write,
            Some(&tenant),
        )?;
        let now_ms = self.automation.now_ms(Some(store.as_ref()));
        let res = store_pause_automation(store.as_ref(), &caller, &req, now_ms)?;
        self.sync_updated_automation(sync, &tenant, &res);
        Ok(res)
    }

    pub fn resume_automation(
        &self,
        req: AutomationResumeReq,
    ) -> Result<AutomationVersionedRes, AutomationError> {
        self.resume_automation_for_turn(req, None)
    }

    pub(crate) fn resume_automation_for_turn(
        &self,
        req: AutomationResumeReq,
        inp: Option<&Input>,
    ) -> Result<AutomationVersionedRes, AutomationError> {
        let tenant = normalize_tenant_id(req.tenant_id.as_deref())
            .map_err(AutomationError::InvalidArguments)?;
        let (store, caller, sync) = self.resolve_automation_store(
            req.store.as_deref(),
            inp,
            StoreAccessKind::Write,
            Some(&tenant),
        )?;
        let now_ms = self.automation.now_ms(Some(store.as_ref()));
        let res = store_resume_automation(store.as_ref(), &caller, &req, now_ms)?;
        self.sync_updated_automation(sync, &tenant, &res);
        Ok(res)
    }

    pub fn delete_automation(
        &self,
        req: AutomationDeleteReq,
    ) -> Result<AutomationDeleteRes, AutomationError> {
        self.delete_automation_for_turn(req, None)
    }

    pub(crate) fn delete_automation_for_turn(
        &self,
        req: AutomationDeleteReq,
        inp: Option<&Input>,
    ) -> Result<AutomationDeleteRes, AutomationError> {
        let tenant = normalize_tenant_id(req.tenant_id.as_deref())
            .map_err(AutomationError::InvalidArguments)?;
        let (store, caller, sync) = self.resolve_automation_store(
            req.store.as_deref(),
            inp,
            StoreAccessKind::Write,
            Some(&tenant),
        )?;
        let now_ms = self.automation.now_ms(Some(store.as_ref()));
        let res = store_delete_automation(store.as_ref(), &caller, &req, now_ms)?;
        if sync != PrimarySync::None {
            self.automation
                .remove_cached(&automation_node_id(&tenant, &res.id));
        }
        Ok(res)
    }

    pub fn list_automation_runs(
        &self,
        req: AutomationRunsReq,
    ) -> Result<AutomationRunsRes, AutomationError> {
        let (store, _, _) = self.resolve_automation_store(
            req.store.as_deref(),
            None,
            StoreAccessKind::Read,
            req.tenant_id.as_deref(),
        )?;
        let runs = store_list_automation_runs(
            store.as_ref(),
            req.tenant_id.as_deref(),
            &req.id,
            req.limit,
        )?;
        Ok(AutomationRunsRes { runs })
    }

    /// Manually evaluates and runs an automation once (`automation.run_now`).
    pub async fn run_automation_now(
        &self,
        req: AutomationRunNowReq,
        cancel: CancellationToken,
    ) -> Result<AutomationRunNowRes, AutomationError> {
        self.run_automation_now_for_turn(req, None, cancel).await
    }

    pub(crate) async fn run_automation_now_for_turn(
        &self,
        req: AutomationRunNowReq,
        inp: Option<&Input>,
        cancel: CancellationToken,
    ) -> Result<AutomationRunNowRes, AutomationError> {
        let caller_bounds = match extract_trusted_call_envelope(inp.and_then(|i| i.ctx.as_deref()))?
        {
            Some(env) => {
                if env.context.remaining_depth == 0 {
                    return Err(AutomationError::Forbidden(
                        crate::automation::CallError::new(
                            crate::automation::CallErrorCode::DepthLimitExceeded,
                            "automation.run_now cannot execute nested automation at remaining_depth 0",
                        )
                        .to_string(),
                    ));
                }
                let tool_ceiling = match self.automation.tool_ceiling() {
                    Some(h) => h
                        .intersection(&env.context.allowed_tools)
                        .cloned()
                        .collect(),
                    None => env.context.allowed_tools,
                };
                Some((
                    env.context.origin_automation_id,
                    CallerScope {
                        max_remaining_depth: env.context.remaining_depth - 1,
                        tool_ceiling,
                        max_timeout_s: env.context.timeout_s,
                    },
                ))
            }
            None => None,
        };
        let rt_c = self.clone();
        let req_store = req.store.clone();
        let req_tenant = req.tenant_id.clone();
        let from_turn = inp.is_some();
        let inp_owned = inp.cloned();
        let (store, caller, sync) = tokio::task::spawn_blocking(move || {
            rt_c.resolve_automation_store(
                req_store.as_deref(),
                inp_owned.as_ref(),
                StoreAccessKind::Write,
                req_tenant.as_deref(),
            )
        })
        .await
        .map_err(|e| AutomationError::Internal(format!("cron worker join: {e}")))??;
        self.run_automation_now_inner(
            store,
            caller,
            req,
            RunNowOpts {
                caller_bounds,
                from_turn,
                sync_primary_cache: sync != PrimarySync::None,
            },
            cancel,
        )
        .await
    }

    /// Runs `automation.run_now` directly against a caller-supplied Store (used by
    /// [`register_automation_command_handlers`]).
    pub async fn run_automation_now_on_store(
        &self,
        store: Arc<dyn StoreBackend>,
        caller: Caller,
        req: AutomationRunNowReq,
        cancel: CancellationToken,
    ) -> Result<AutomationRunNowRes, AutomationError> {
        self.run_automation_now_inner(
            store,
            caller,
            req,
            RunNowOpts {
                caller_bounds: None,
                from_turn: false,
                sync_primary_cache: false,
            },
            cancel,
        )
        .await
    }

    async fn run_automation_now_inner(
        &self,
        store: Arc<dyn StoreBackend>,
        caller: Caller,
        req: AutomationRunNowReq,
        opts: RunNowOpts,
        cancel: CancellationToken,
    ) -> Result<AutomationRunNowRes, AutomationError> {
        let tenant = normalize_tenant_id(req.tenant_id.as_deref())
            .map_err(AutomationError::InvalidArguments)?;
        let id = crate::automation::validate_automation_id(&req.id)?;
        let (origin_automation_id, caller_scope) = match opts.caller_bounds {
            Some((orig, scope)) => (orig, Some(scope)),
            None => (None, None),
        };
        let origin_chain = origin_automation_id.iter().cloned().collect();
        let env = TriggerEnvelope {
            tenant_id: tenant,
            automation_id: id,
            source_kind: AutomationSourceKind::Manual,
            payload: req.event.unwrap_or_else(|| json!({})),
            slot_key: None,
            origin_automation_id,
            origin_chain,
            is_manual: true,
            from_turn: opts.from_turn,
            skip_when: req.skip_when.unwrap_or(false),
            suppress_self_run_record: false,
            now_override_ms: None,
            caller_scope,
        };
        match dispatch_envelope(self, store, caller, env, opts.sync_primary_cache, cancel).await? {
            DispatchOutcome::Executed(run) => Ok(AutomationRunNowRes { run: *run }),
            DispatchOutcome::Gated(reason) => Err(AutomationError::Conflict(format!(
                "automation.run_now gated: {reason:?}"
            ))),
        }
    }

    /// Dispatches a single scheduled `cron` tick for `(tenant_id, id)` at `now_ms`, guarded by a
    /// fenced Store slot `Lease` and all deterministic guardrails.
    pub async fn dispatch_cron_tick_at(
        &self,
        tenant_id: &str,
        id: &str,
        slot_ms: u64,
        now_ms: i64,
        cancel: CancellationToken,
    ) -> Result<DispatchOutcome, AutomationError> {
        let tenant = normalize_tenant_id(Some(tenant_id)).map_err(AutomationError::InvalidArguments)?;
        let clean_id = crate::automation::validate_automation_id(id)?;
        let rt_c = self.clone();
        let (store, caller) = tokio::task::spawn_blocking(move || {
            rt_c.automation_primary_store_and_caller()
        })
        .await
        .map_err(|e| AutomationError::Internal(format!("cron worker join: {e}")))??;
        let node_id = automation_node_id(&tenant, &clean_id);
        let env = TriggerEnvelope {
            tenant_id: tenant,
            automation_id: clean_id,
            source_kind: AutomationSourceKind::Cron,
            payload: json!({
                "source_kind": "cron",
                "slot_ms": slot_ms,
                "occurred_at_ms": now_ms,
            }),
            slot_key: Some((node_id, slot_ms)),
            origin_automation_id: None,
            origin_chain: Vec::new(),
            is_manual: false,
            from_turn: false,
            skip_when: false,
            suppress_self_run_record: false,
            now_override_ms: Some(now_ms),
            caller_scope: None,
        };
        dispatch_envelope(self, store, caller, env, true, cancel).await
    }

    /// Dispatches an authenticated inbound [`WebhookSignal`] to all matching automations, keeping
    /// `sig.payload` strictly nested under `"payload"`.
    pub async fn dispatch_webhook(
        &self,
        sig: WebhookSignal,
        cancel: CancellationToken,
    ) -> Result<Vec<DispatchOutcome>, AutomationError> {
        let tenant = normalize_tenant_id(sig.tenant_id.as_deref())
            .map_err(AutomationError::InvalidArguments)?;
        let rt_c = self.clone();
        let (store, caller) = tokio::task::spawn_blocking(move || {
            let pair = rt_c.automation_primary_store_and_caller()?;
            let _ = sync_automations_from_store(&rt_c);
            Ok::<_, AutomationError>(pair)
        })
        .await
        .map_err(|e| AutomationError::Internal(format!("cron worker join: {e}")))??;
        let now_ms = self.automation.now_ms(Some(store.as_ref()));
        let payload = build_webhook_payload(&sig, &tenant, now_ms);
        let matches: Vec<AutomationListItem> = self
            .automation
            .snapshot()
            .into_iter()
            .filter(|item| {
                item.tenant_id == tenant
                    && sig
                        .target_node_id
                        .as_deref()
                        .is_none_or(|t| t == item.node_id)
                    && matches_webhook(
                        &item.automation.source,
                        &sig.provider,
                        sig.event.as_deref(),
                    )
            })
            .collect();
        let mut outcomes = Vec::with_capacity(matches.len());
        for item in matches {
            let slot_key = sig.delivery_id.as_ref().map(|did| {
                let digest = sha256_hex_json(&json!([item.node_id, "wh", did]));
                (format!("auto_wh:{digest}"), 0u64)
            });
            let env = TriggerEnvelope {
                tenant_id: item.tenant_id,
                automation_id: item.automation.id,
                source_kind: AutomationSourceKind::Webhook,
                payload: payload.clone(),
                slot_key,
                origin_automation_id: sig.origin_automation_id.clone(),
                origin_chain: sig.origin_chain.clone(),
                is_manual: false,
                from_turn: false,
                skip_when: false,
                suppress_self_run_record: false,
                now_override_ms: Some(now_ms),
                caller_scope: None,
            };
            outcomes.push(
                dispatch_envelope(
                    self,
                    Arc::clone(&store),
                    caller.clone(),
                    env,
                    true,
                    cancel.child_token(),
                )
                .await?,
            );
        }
        Ok(outcomes)
    }

    /// Dispatches an inbound [`GitCommitSignal`] to all matching `git_commit` automations.
    pub async fn dispatch_git_commit(
        &self,
        sig: GitCommitSignal,
        cancel: CancellationToken,
    ) -> Result<Vec<DispatchOutcome>, AutomationError> {
        let tenant = normalize_tenant_id(sig.tenant_id.as_deref())
            .map_err(AutomationError::InvalidArguments)?;
        let rt_c = self.clone();
        let (store, caller) = tokio::task::spawn_blocking(move || {
            let pair = rt_c.automation_primary_store_and_caller()?;
            let _ = sync_automations_from_store(&rt_c);
            Ok::<_, AutomationError>(pair)
        })
        .await
        .map_err(|e| AutomationError::Internal(format!("cron worker join: {e}")))??;
        let now_ms = self.automation.now_ms(Some(store.as_ref()));
        let payload = build_git_commit_payload(&sig, &tenant, now_ms);
        let matches: Vec<AutomationListItem> = self
            .automation
            .snapshot()
            .into_iter()
            .filter(|item| {
                item.tenant_id == tenant
                    && sig
                        .target_node_id
                        .as_deref()
                        .is_none_or(|t| t == item.node_id)
                    && matches_git_commit(
                        &item.automation.source,
                        &sig.repo,
                        sig.branch.as_deref(),
                        &sig.paths,
                    )
            })
            .collect();
        let mut outcomes = Vec::with_capacity(matches.len());
        for item in matches {
            let slot_key = sig.sha.as_ref().map(|sha| {
                let digest = sha256_hex_json(&json!([item.node_id, "git", sha]));
                (format!("auto_git:{digest}"), 0u64)
            });
            let env = TriggerEnvelope {
                tenant_id: item.tenant_id,
                automation_id: item.automation.id,
                source_kind: AutomationSourceKind::GitCommit,
                payload: payload.clone(),
                slot_key,
                origin_automation_id: sig.origin_automation_id.clone(),
                origin_chain: sig.origin_chain.clone(),
                is_manual: false,
                from_turn: false,
                skip_when: false,
                suppress_self_run_record: false,
                now_override_ms: Some(now_ms),
                caller_scope: None,
            };
            outcomes.push(
                dispatch_envelope(
                    self,
                    Arc::clone(&store),
                    caller.clone(),
                    env,
                    true,
                    cancel.child_token(),
                )
                .await?,
            );
        }
        Ok(outcomes)
    }

    /// Enqueues a [`WebhookSignal`] or [`GitCommitSignal`] onto the bounded background automation
    /// daemon queue. Returns `false` when the queue is full or the daemon receiver has closed.
    pub fn enqueue_automation_signal(&self, signal: AutomationSignal) -> bool {
        self.automation.signal_tx.try_send(signal).is_ok()
    }

    /// Runs the push-based automation daemon (live Store subscriber, inbound signal loop, and
    /// reconciled `cron` timers) until `stop` is cancelled.
    pub async fn run_automation_daemon(self: Arc<Self>, stop: CancellationToken) {
        run_automation_daemon_tasks(self, stop).await;
    }

    fn try_ingest_automation_signal(
        &self,
        req: &SignalIngestReq,
    ) -> Result<Option<SignalIngestRes>, RpcError> {
        if let Some(tid) = opt_trimmed(req.trigger_id.as_deref()) {
            if !tid.starts_with(AUTOMATION_ID_PREFIX) {
                return Ok(None);
            }
            let (node_tenant, auto_id) = parse_automation_node_id(&tid).ok_or_else(|| {
                RpcError::new(
                    RpcErrorCode::InvalidParams,
                    format!("invalid automation trigger_id '{tid}'"),
                )
            })?;
            if let Some(req_tenant) = opt_trimmed(req.tenant_id.as_deref()) {
                let norm = normalize_tenant_id(Some(&req_tenant))
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                if norm != node_tenant {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidParams,
                        format!("cron.signal tenant_id '{norm}' does not match automation '{tid}'"),
                    ));
                }
            }
            let (store, _) = self
                .automation_primary_store_and_caller()
                .map_err(|e| e.to_rpc_error())?;
            let (automation, _) = store_get_automation(store.as_ref(), Some(&node_tenant), &auto_id)
                .map_err(|e| e.to_rpc_error())?
                .ok_or_else(|| {
                    RpcError::new(
                        RpcErrorCode::NotFound,
                        format!("automation '{tid}' not found"),
                    )
                })?;
            if !automation.enabled {
                return Ok(Some(SignalIngestRes {
                    accepted: false,
                    filtered_out: false,
                    paused: true,
                    queued_digest: false,
                    tenant_id: node_tenant,
                    trigger_id: tid,
                    payload: None,
                }));
            }
            let sig = parse_automation_signal_from_ingest(
                Some(&node_tenant),
                Some(&tid),
                req.dedup_key.as_deref(),
                req.payload.as_ref(),
                Some(automation.source.kind()),
            )
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?
            .ok_or_else(|| {
                RpcError::new(RpcErrorCode::InvalidParams, "missing automation signal payload")
            })?;
            let accepted = self.enqueue_automation_signal(sig);
            return Ok(Some(SignalIngestRes {
                accepted,
                filtered_out: false,
                paused: false,
                queued_digest: false,
                tenant_id: node_tenant,
                trigger_id: tid,
                payload: None,
            }));
        }

        if opt_trimmed(req.job.as_deref()).is_some() {
            return Ok(None);
        }
        let Some(sig) = parse_automation_signal_from_ingest(
            req.tenant_id.as_deref(),
            None,
            req.dedup_key.as_deref(),
            req.payload.as_ref(),
            None,
        )
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?
        else {
            return Ok(None);
        };
        let tenant = normalize_tenant_id(req.tenant_id.as_deref())
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        let label = match &sig {
            AutomationSignal::Webhook(w) => format!("automation:webhook:{}", w.provider),
            AutomationSignal::GitCommit(g) => format!("automation:git_commit:{}", g.repo),
        };
        let accepted = self.enqueue_automation_signal(sig);
        Ok(Some(SignalIngestRes {
            accepted,
            filtered_out: false,
            paused: false,
            queued_digest: false,
            tenant_id: tenant,
            trigger_id: label,
            payload: None,
        }))
    }

    pub fn ingest_signal_req(
        &self,
        req: SignalIngestReq,
        now_ms: u64,
    ) -> Result<SignalIngestRes, RpcError> {
        if let Some(err) = &self.config_err {
            return Err(RpcError::new(RpcErrorCode::InvalidParams, err.clone()));
        }
        if let Some(res) = self.try_ingest_automation_signal(&req)? {
            return Ok(res);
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
        let mut store_persisted = false;
        if node.job.emit_to_store
            && self.would_accept_output(&node, &text, payload_ref, explicit_key)
        {
            // Prefer an explicit per-delivery `payload.delivery_id` over `dedup_key` so
            // updated-text deliveries sharing a stateful `dedup_key` persist distinctly.
            let delivery_id = payload_ref
                .and_then(|v| v.get("delivery_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| explicit_key.filter(|s| !s.trim().is_empty()));
            store_persisted =
                self.emit_signal_to_store(&node, &text, payload_ref, delivery_id, now_ms)?;
        }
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
            RouteOutcome::Emit(mut p) => {
                if store_persisted {
                    p.extra.insert(EXTRA_STORE_EMITTED.into(), json!(true));
                }
                SignalIngestRes {
                    accepted: true,
                    filtered_out: false,
                    paused: false,
                    queued_digest: false,
                    tenant_id: node.tenant_id,
                    trigger_id: node.id,
                    payload: Some(p),
                }
            }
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
                let plugin_state = parse_agent_state(PLUGIN_NAME, kind, state)?;
                if !plugin_state.contains_key(CronState::KEY) {
                    return Ok(ok_patch(
                        BTreeMap::from([(CronState::KEY.into(), json!(CronState::default()))]),
                        Vec::new(),
                    ));
                }
                Ok(EventHandleResult::default())
            }
            EVENT_CRON_FIRE => {
                let plugin_state = parse_agent_state(PLUGIN_NAME, kind, state)?;
                let mut tick: CronTickPayload = parse_null_default(payload).map_err(|e| {
                    RpcError::new(
                        RpcErrorCode::InvalidParams,
                        format!("invalid {EVENT_CRON_FIRE} payload: {e}"),
                    )
                })?;
                // Shell-free/empty `emit_to_store` ticks stay non-turn so they produce zero LLM
                // turns when consumed purely via the Store event log. Non-empty signals
                // (including JSON payloads stringified into `text`) intentionally keep legacy
                // in-process `turn = true` waking while their persisted `cron.signal` Store
                // event records `turn = false`.
                let store_emitted_empty = tick.text.trim().is_empty()
                    && tick
                        .extra
                        .get(EXTRA_STORE_EMITTED)
                        .and_then(Value::as_bool)
                        == Some(true);
                tick.turn = !store_emitted_empty;
                let mut cs = match plugin_state.get(CronState::KEY) {
                    Some(raw) => serde_json::from_value::<CronState>(raw.clone()).map_err(|e| {
                        RpcError::new(
                            RpcErrorCode::InvalidParams,
                            format!(
                                "{PLUGIN_NAME} '{kind}' callback received invalid plugin_state['{}']: {e}",
                                CronState::KEY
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
                let mut state_patch = BTreeMap::from([(CronState::KEY.into(), cron_val)]);
                let pstate = self.presence_state();
                if pstate.updated_ms > 0 {
                    state_patch.insert(CronState::PRESENCE_KEY.into(), json!(pstate));
                }
                Ok(ok_patch(
                    state_patch,
                    vec![EmitMsg {
                        kind: EVENT_CRON_TICK.into(),
                        payload: emit_payload,
                        parts: Vec::new(),
                        priority: 0,
                        ..Default::default()
                    }],
                ))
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
        .on_hello(move |params: HelloParams, reply, slot| {
            let principal = opt_trimmed(params.host.principal.as_deref())
                .or_else(|| opt_trimmed(std::env::var("IMP_PRINCIPAL").ok().as_deref()))
                .or_else(|| opt_trimmed(Some(&params.agent_id)))
                .unwrap_or_else(|| "cron".into());
            *rt_hello.principal.lock().unwrap_or_else(|e| e.into_inner()) = principal;
            let resolved_cfg = rt_hello
                .cfg_path
                .clone()
                .or_else(|| params.host.config_path.clone())
                .or_else(|| {
                    opt_trimmed(std::env::var("IMP_CONFIG_PATH").ok().as_deref())
                        .map(PathBuf::from)
                });
            *rt_hello
                .host_cfg_path
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = resolved_cfg.clone();
            let explicit_host_target = opt_trimmed(params.host.store_target.as_deref());
            let raw_target = explicit_host_target
                .clone()
                .or_else(|| {
                    opt_trimmed(std::env::var(STORE_BACKEND_ENV_TARGET).ok().as_deref())
                })
                .or_else(|| opt_trimmed(std::env::var("IMP_STORE_PATH").ok().as_deref()));
            let parsed_target = raw_target
                .as_deref()
                .map(StoreTarget::parse)
                .transpose()
                .map_err(|e| {
                    RpcError::new(RpcErrorCode::InvalidParams, redact_uri_passwords_in_text(&e))
                })?;
            *rt_hello
                .primary_target
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = parsed_target.clone();
            let mut attached_store = false;
            if rt_hello.config_err.is_none() {
                if !rt_hello.external_store.load(Ordering::Acquire) {
                    if let Some(host) = rt_hello.store_host.as_deref() {
                        if let Some(store) = open_store_from_hello(
                            &params.host,
                            rt_hello.cfg_path.as_deref(),
                            host,
                        )
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?
                        {
                            let cfg_meta = host
                                .load_primary_store_config(
                                    resolved_cfg.as_deref(),
                                    parsed_target.as_ref(),
                                )
                                .map_err(|e| {
                                    rt_hello.mark_store_config_error();
                                    RpcError::new(RpcErrorCode::InternalError, e)
                                })?;
                            if let Some(uid) = cfg_meta.pinned_store_uid.as_deref() {
                                verify_pinned_store_uid_backend(
                                    &cfg_meta.alias,
                                    store.as_ref(),
                                    uid,
                                )
                                .map_err(|e| {
                                    RpcError::new(
                                        RpcErrorCode::InternalError,
                                        redact_uri_passwords_in_text(&e),
                                    )
                                })?;
                            }
                            let allow_seed = !cfg_meta.read_only;
                            let meta = PrimaryStoreMeta {
                                raw_target,
                                configured_profile: cfg_meta.profile,
                                configured_client_only: cfg_meta.client_only,
                                read_only: cfg_meta.read_only,
                                ..Default::default()
                            };
                            rt_hello
                                .attach_store_inner(store, allow_seed, meta)
                                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                            attached_store = true;
                        } else {
                            let clamp =
                                config_profile_clamp(Some(host), resolved_cfg.as_deref(), None);
                            rt_hello.store.lock().unwrap_or_else(|e| e.into_inner()).meta = clamp;
                        }
                    } else if raw_target.as_deref().is_some_and(|t| !is_noop_target(t)) {
                        let cfg_meta = load_standalone_primary_store_config(
                            resolved_cfg.as_deref(),
                        )
                        .map_err(|e| {
                            rt_hello.mark_store_config_error();
                            RpcError::new(RpcErrorCode::InternalError, e)
                        })?;
                        let has_graph_read = params
                            .granted
                            .iter()
                            .any(|c| c == Capability::GraphRead.as_str());
                        let has_graph_write = params
                            .granted
                            .iter()
                            .any(|c| c == Capability::GraphWrite.as_str());
                        let meta = PrimaryStoreMeta {
                            raw_target,
                            configured_profile: cfg_meta.profile,
                            configured_client_only: cfg_meta.client_only,
                            read_only: cfg_meta.read_only,
                            config_error: false,
                            bridged: true,
                            bridge_can_write: has_graph_write,
                        };
                        let (backend, init) = if !has_graph_read {
                            (
                                None,
                                PrimaryInitState::Failed(format!(
                                    "{PERMISSION_DENIED_PREFIX}cron Store bridge requires capability '{}'",
                                    Capability::GraphRead.as_str()
                                )),
                            )
                        } else {
                            match tokio::runtime::Handle::try_current() {
                                Ok(handle) => (
                                    Some(build_bridge_store_backend(slot.clone(), handle)),
                                    PrimaryInitState::Pending {
                                        alias: cfg_meta.alias,
                                        pinned_uid: cfg_meta.pinned_store_uid,
                                        allow_seed: !cfg_meta.read_only,
                                    },
                                ),
                                Err(e) => (
                                    None,
                                    PrimaryInitState::Failed(format!(
                                        "cron Store bridge runtime unavailable: {e}"
                                    )),
                                ),
                            }
                        };
                        rt_hello.attach_deferred_bridge(backend, meta, init);
                        attached_store = true;
                    } else {
                        let clamp = config_profile_clamp(None, resolved_cfg.as_deref(), None);
                        rt_hello.store.lock().unwrap_or_else(|e| e.into_inner()).meta = clamp;
                    }
                } else {
                    let clamp =
                        if rt_hello.cfg_path.is_none() && params.host.config_path.is_some() {
                            Some(config_profile_clamp(
                                rt_hello.store_host.as_deref(),
                                params.host.config_path.as_deref(),
                                explicit_host_target.as_ref().and(parsed_target.as_ref()),
                            ))
                        } else {
                            None
                        };
                    if explicit_host_target.is_some() || clamp.is_some() {
                        let mut guard = rt_hello.store.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(raw) = explicit_host_target {
                            if guard
                                .meta
                                .raw_target
                                .as_deref()
                                .is_none_or(is_loopback_store_target)
                            {
                                guard.meta.raw_target = Some(raw);
                            }
                        }
                        if let Some(c) = clamp {
                            guard.meta.config_error |= c.config_error;
                            guard.meta.read_only |= c.read_only;
                            if c.configured_profile == Some(StoreProfile::Shared) {
                                guard.meta.configured_profile = Some(StoreProfile::Shared);
                            }
                            if c.configured_client_only == Some(true)
                                || (guard.meta.configured_client_only.is_none()
                                    && c.configured_client_only == Some(false))
                            {
                                guard.meta.configured_client_only = c.configured_client_only;
                            }
                        }
                    }
                }
            }
            let has_tools_invoke = params
                .granted
                .iter()
                .any(|c| c == Capability::ToolsInvoke.as_str());
            *rt_hello
                .automation
                .peer_dispatcher
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = has_tools_invoke
                .then(|| Arc::new(PeerCallableDispatcher::new(slot.clone())) as Arc<dyn CallableDispatcher>);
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
                    let rt_sig = Arc::clone(&rt);
                    let payload = tokio::task::spawn_blocking(move || {
                        rt_sig.ingest_signal(ev.payload, epoch_now_ms())
                    })
                    .await
                    .map_err(|e| {
                        RpcError::new(RpcErrorCode::InternalError, format!("cron worker join: {e}"))
                    })??;
                    if let Some(payload) = payload {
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

pub async fn run_stdio_plugin_with_host(
    explicit_cfg: Option<&Path>,
    host: Arc<dyn PluginStoreHost>,
) -> Result<(), String> {
    let cfg_path = resolve_cron_config_path(explicit_cfg);
    let runtime = CronRuntime::from_config_path_with_host(cfg_path.as_deref(), host);
    run_plugin_io(tokio::io::stdin(), tokio::io::stdout(), runtime).await
}

/// Classifies a `cron_trigger_*` or `automation.*` tool name as read or write, defaulting unknown
/// or mutating tools to [`StoreAccessKind::Write`].
pub fn cron_tool_access_kind(name: &str) -> StoreAccessKind {
    match name {
        TOOL_CRON_TRIGGER_GET
        | TOOL_CRON_TRIGGER_LIST
        | TOOL_AUTOMATION_GET
        | TOOL_AUTOMATION_LIST => StoreAccessKind::from_door(DoorClass::Read),
        _ => StoreAccessKind::Write,
    }
}

#[cfg(test)]
mod sync_epoch_tests {
    use super::*;

    fn webhook_upsert(name: &str) -> TriggerUpsertReq {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "source_kind": "webhook",
            "filter": { "non_empty": false }
        }))
        .expect("valid webhook upsert")
    }

    #[test]
    fn stale_sync_snapshot_retries_instead_of_clobbering_concurrent_upsert_or_delete() {
        let rt = CronRuntime::default();

        // 1. Stale empty snapshot captured before a concurrent upsert must retry and keep the job.
        let mut attempts = 0usize;
        let changed = rt
            .sync_from_store_with(|| {
                attempts += 1;
                if attempts == 1 {
                    let stale = rt.list_triggers(TriggerListReq::default())?;
                    assert!(stale.is_empty());
                    rt.upsert_trigger(webhook_upsert("cos.proj-alpha.hook"))?;
                    return Ok(Some(stale));
                }
                rt.list_triggers(TriggerListReq::default()).map(Some)
            })
            .expect("sync succeeds");
        assert_eq!(attempts, 2);
        assert!(!changed);
        let sig = rt
            .ingest_signal_req(
                SignalIngestReq {
                    job: Some("cos.proj-alpha.hook".into()),
                    text: Some(String::new()),
                    ..Default::default()
                },
                1_000,
            )
            .expect("upserted trigger survives stale sync");
        assert!(sig.accepted);

        // 2. Stale non-empty snapshot captured before a concurrent delete must not resurrect it.
        let mut del_attempts = 0usize;
        let changed = rt
            .sync_from_store_with(|| {
                del_attempts += 1;
                if del_attempts == 1 {
                    let stale = rt.list_triggers(TriggerListReq::default())?;
                    assert_eq!(stale.len(), 1);
                    let res = rt.delete_trigger(TriggerDeleteReq {
                        name: Some("cos.proj-alpha.hook".into()),
                        ..Default::default()
                    })?;
                    assert!(res.deleted);
                    return Ok(Some(stale));
                }
                rt.list_triggers(TriggerListReq::default()).map(Some)
            })
            .expect("sync succeeds");
        assert_eq!(del_attempts, 2);
        assert!(!changed);
        assert!(rt
            .ingest_signal_req(
                SignalIngestReq {
                    job: Some("cos.proj-alpha.hook".into()),
                    text: Some(String::new()),
                    ..Default::default()
                },
                2_000,
            )
            .is_err());

        // 3. Persistent contention stops after bounded retries without applying a stale snapshot.
        let mut busy_attempts = 0usize;
        let changed = rt
            .sync_from_store_with(|| {
                busy_attempts += 1;
                rt.upsert_trigger(webhook_upsert(&format!("busy.hook.{busy_attempts}")))?;
                Ok(Some(Vec::new()))
            })
            .expect("bounded retry returns cleanly");
        assert_eq!(busy_attempts, 8);
        assert!(!changed);
        assert_eq!(rt.triggers.lock().unwrap().len(), 8);
    }
}
