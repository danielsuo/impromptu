//! Self-contained, Store-backed versioned `Knowledge` store and hybrid fuzzy search engine
//! (`BM25 + Damerau-Levenshtein + character trigrams`) for Impromptu.

#![forbid(unsafe_code)]

pub mod command_handlers;
pub mod dream;
pub mod index;
pub mod memory;
pub mod tools;

pub use command_handlers::{
    register_knowledge_command_handlers, KnowledgeDreamConsolidateHandler,
    OP_KNOWLEDGE_DREAM_CONSOLIDATE,
};

pub use dream::{
    dream_lesson_node_id, dream_observations_digest, join_span_ifc_labels,
    normalize_dream_fingerprint, plan_dream_consolidation, DreamCompactionPayload, DreamCompactor,
    DreamConsolidateReport, DreamConsolidateReq, DreamObservation, DreamObservationKind,
    AC_LINEAGE_PARTIAL_TAG, DREAM_COMPACTION_KIND, DREAM_COMPACTOR_ID, DREAM_COMPACTOR_TRIGGERS,
    DREAM_LESSON_ID_PREFIX, DREAM_OBSERVATION_SPAN_KIND, KB_INDEX_NODE_ID,
    METHOD_KNOWLEDGE_DREAM_CONSOLIDATE, ROSETTA_HARD_CAP_BYTES, ROSETTA_TARGET_BYTES,
};
pub use index::{
    is_node_owner_only, KnowledgeIndex, KnowledgeSearchHit, SearchFilter, SearchResultPage,
    ARTIFACT_NODE_KIND, ARTIFACT_VERSION_NODE_KIND, DEFAULT_SEARCH_LIMIT, MAX_SEARCH_LIMIT,
    MAX_SNIPPET_CHARS, VISIBILITY_BOARD_TAG, VISIBILITY_OWNER_ONLY_TAG,
};

/// Idempotently registers `packages/knowledge` graph node schemas (`artifact`, `artifact_version`,
/// `blob_ref`) onto `reg` and records them in the process-wide known-kind set.
pub fn register_knowledge_graph_schemas(
    reg: &mut impromptu_core::state::GraphSchemaRegistry,
) -> Result<(), String> {
    use impromptu_core::state::{register_known_node_kinds, NodeKind, NodeSchema};
    let kinds = [ARTIFACT_NODE_KIND, ARTIFACT_VERSION_NODE_KIND, "blob_ref"];
    register_known_node_kinds(kinds);
    for kind in kinds {
        let schema = NodeSchema::new(NodeKind::new(kind)?);
        if reg.node_schema(kind).is_none_or(|cur| cur != &schema) {
            reg.register_node(schema)?;
        }
    }
    Ok(())
}
pub use memory::{
    effective_expires_at_ms, has_generalized_lesson_evidence, independent_evidence_ids,
    is_expired_at, is_lesson_generalized, kb_budget_for_role, render_kb_index_markdown,
    resolve_kb_budget_bytes, resolve_kb_budget_for_profile, uses_default_provisional_ttl,
    HydrationProfile, MemoryStatePatch, MemoryTurnState, ProvenanceMode, StartupMemoryState,
    StoredExpiry, APPLIES_WHEN_TAG_PREFIX,
    DECISIONS_DELTA_CLOSE, DECISIONS_DELTA_OPEN, DEFAULT_PROVISIONAL_TTL_MS,
    DREAM_DISMISSED_TAG_PREFIX, DREAM_FP_TAG_PREFIX, EVIDENCE_TAG_PREFIX, KB_BUDGET_DEFAULT_BYTES,
    KB_BUDGET_LEAD_BYTES, KB_CANDIDATE_TAG, KB_FENCE_CLOSE, KB_FENCE_OPEN, KB_INDEX_MAX_BYTES,
    KB_PAGE_TAGS, KB_PROVENANCE_BANNER, MAX_DECISIONS_BUDGET_BYTES, MAX_DECISIONS_INJECTED,
    MAX_DECISION_CHARS_INJECTED, MAX_KB_BUDGET_BYTES, MAX_NOTES_BUDGET_BYTES, MAX_NOTES_INJECTED,
    MAX_NOTE_CHARS_INJECTED, MIN_LESSON_EVIDENCE_SESSIONS, OWNER_APPROVED_PROVENANCE_PREFIX,
    STATE_INJECTED_DECISIONS, STATE_STARTUP_MEMORY,
};
pub use tools::{
    enforce_lesson_generalization_gate, CreateKnowledgeReq, DeleteKnowledgeReq, KnowledgeConfig,
    KnowledgeEngine, KnowledgeFormat, KnowledgeHeader, KnowledgeId, KnowledgeKind,
    KnowledgeLinks, KnowledgeReadResult, KnowledgeRecord, KnowledgeRevisionMeta, KnowledgeScope,
    ReadKnowledgeReq, SearchKnowledgeReq, UpdateKnowledgeReq, DEFAULT_READ_MAX_CHARS,
    MAX_BODY_BYTES, MAX_READ_MAX_CHARS, MAX_REVISIONS, MAX_SUMMARY_CHARS, MAX_TITLE_CHARS,
};

use impromptu_core::plugin::{
    core_contract_methods, CallbackDecl, CallbackMode, Capability, EventHandleResult, EventParams,
    HelloParams, HostContext, OnTimeout, PluginBuilder, PluginPeerSlot, StateView,
    ToolCallEnvelope, ToolCallResult, CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD,
    METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    find_contract_method, MethodSpec, RpcError, RpcErrorCode, RPC_CANCEL_METHOD,
    RPC_METHODS_METHOD,
};
use impromptu_core::state::{
    check_turn_store_access, is_human_principal, is_memory_target, is_noop_target,
    is_store_principal, normalize_store_arg, opt_trimmed, parse_trusted_store_entry,
    parse_trusted_stores_map, redact_uri_passwords_in_text, resolve_alias_caller,
    trusted_stores_primary_alias, turn_store_scope_from_trusted, validate_store_identifier,
    verify_pinned_store_uid_backend, AttachedBackend, BridgeStoreBackend, Caller, PluginStoreHost,
    ResolvedTurnChoice, StoreAccessKind, StoreAccessMode, StoreBackend, StoreTarget,
    TurnRouteRequest, TurnStoreScope, DEFAULT_STORE_ALIAS, PERMISSION_DENIED_PREFIX,
    STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV, STORE_SOCKET_ENV, TRUSTED_TURN_STORE,
};
use impromptu_core::tool::{
    tool_decl_from_func, ContextToolExt, DoorClass, OutputTurnExt, TrustedConfig,
};
use impromptu_core::{
    lock_or_recover, CancellationToken, Context, Event, Func, Input, Plugin, StateFn,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tools::{load_config_json, load_store_scoped_tenancy, load_trusted_tenancy, validate_trusted_role};

pub const PLUGIN_NAME: &str = "knowledge";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const KNOWLEDGE_PLUGIN_TOML: &str = include_str!("../plugin.toml");
pub const KNOWLEDGE_BIN_NAME: &str = "impromptu-knowledge";

pub const EVENT_TURN_START: &str = "turn.start";
pub const EVENT_COMPACTION_DONE: &str = "compaction.done";
pub const KNOWLEDGE_CONSUMED_EVENTS: &[&str] = &[EVENT_TURN_START, EVENT_COMPACTION_DONE];
pub const CALLBACK_TIMEOUT_TURN_START_MS: u64 = 10_000;
pub const CALLBACK_TIMEOUT_COMPACTION_DONE_MS: u64 = 10_000;

pub const METHOD_KNOWLEDGE_CREATE: &str = "knowledge/create";
pub const METHOD_KNOWLEDGE_UPDATE: &str = "knowledge/update";
pub const METHOD_KNOWLEDGE_READ: &str = "knowledge/read";
pub const METHOD_KNOWLEDGE_SEARCH: &str = "knowledge/search";
pub const METHOD_KNOWLEDGE_DELETE: &str = "knowledge/delete";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeleteKnowledgeResp {
    pub ok: bool,
    pub id: String,
}

const BRIDGE_CALLER_PRINCIPAL: &str = "agent:plugin.knowledge";
const STORE_BRIDGE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Default, Deserialize)]
#[serde(default)]
struct StandaloneStoreSection {
    path: Option<String>,
    // Standalone-only fail-closed extension over `StoreConfig` (in-proc `PluginStoreHost` ignores
    // top-level `mode`/`store_uid` unless configured on a `[[stores]]`/`[[store.attachments]]` entry).
    mode: StoreAccessMode,
    store_uid: Option<String>,
    attachments: Vec<StandaloneAttachmentRaw>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StandaloneAttachmentRaw {
    alias: String,
    path: Option<String>,
    mode: StoreAccessMode,
    primary: bool,
    store_uid: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct StandaloneAttachmentEntry {
    alias: String,
    mode: StoreAccessMode,
    store_uid: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct StandaloneStoreMeta {
    primary_alias: Option<String>,
    /// Keyed by ASCII-lowercased alias to match case-insensitive `load_config_attachments` lookup.
    attachments: BTreeMap<String, StandaloneAttachmentEntry>,
    single_store_ro: bool,
    single_store_uid: Option<String>,
}

impl StandaloneStoreMeta {
    fn get_entry(&self, alias: &str) -> Option<&StandaloneAttachmentEntry> {
        self.attachments.get(&alias.to_ascii_lowercase())
    }

    fn contains_alias(&self, alias: &str) -> bool {
        self.get_entry(alias).is_some()
    }

    fn canonical_alias(&self, alias: &str) -> Option<&str> {
        self.get_entry(alias).map(|e| e.alias.as_str())
    }

    fn is_read_only(&self, alias: &str, is_primary: bool) -> bool {
        self.get_entry(alias)
            .is_some_and(|e| e.mode.is_read_only())
            || (self.attachments.is_empty() && is_primary && self.single_store_ro)
    }

    fn pinned_uid(&self, alias: &str, is_primary: bool) -> Option<&str> {
        self.get_entry(alias)
            .and_then(|e| e.store_uid.as_deref())
            .or_else(|| {
                (self.attachments.is_empty() && is_primary)
                    .then_some(self.single_store_uid.as_deref())
                    .flatten()
            })
    }
}

fn parse_standalone_stores_value(raw: &Value) -> Result<Vec<StandaloneAttachmentRaw>, String> {
    match raw {
        Value::Null => Ok(Vec::new()),
        Value::Array(arr) => arr
            .iter()
            .map(|v| {
                let mut att: StandaloneAttachmentRaw = serde_json::from_value(v.clone())
                    .map_err(|e| format!("invalid [[stores]] entry: {e}"))?;
                att.alias = validate_store_identifier("store alias", &att.alias)?;
                Ok(att)
            })
            .collect(),
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| {
                let alias = validate_store_identifier("store alias", k)?;
                let mut att: StandaloneAttachmentRaw = serde_json::from_value(v.clone())
                    .map_err(|e| format!("invalid [stores.{alias}] entry: {e}"))?;
                let inner = att.alias.trim();
                if !inner.is_empty() && inner != alias {
                    return Err(format!(
                        "[stores.{alias}] alias '{inner}' does not match section key '{alias}'"
                    ));
                }
                att.alias = alias;
                Ok(att)
            })
            .collect(),
        _ => Err(
            "[stores] must be an array of tables (`[[stores]]`) or table map (`[stores.<alias>]`)"
                .into(),
        ),
    }
}

/// Parses primary alias, `mode = "ro"`, and pinned `store_uid` metadata from `cfg_path` when no
/// host-injected [`PluginStoreHost`] is present, failing closed with URI password redaction.
fn load_standalone_store_meta(cfg_path: Option<&Path>) -> Result<StandaloneStoreMeta, String> {
    let Some(path) = cfg_path else {
        return Ok(StandaloneStoreMeta::default());
    };
    let root = load_config_json(path).map_err(|e| redact_uri_passwords_in_text(&e))?;
    let mut store_cfg: StandaloneStoreSection =
        match impromptu_core::pkg::runtime::lookup_config_value(&root, "store") {
            None | Some(Value::Null) => StandaloneStoreSection::default(),
            Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                redact_uri_passwords_in_text(&format!(
                    "invalid [store] in {}: {e}",
                    path.display()
                ))
            })?,
        };
    for att in &mut store_cfg.attachments {
        att.alias = validate_store_identifier("store alias", &att.alias)
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
    }
    if let Some(raw_stores) = impromptu_core::pkg::runtime::lookup_config_value(&root, "stores") {
        let extra = parse_standalone_stores_value(raw_stores)
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        store_cfg.attachments.extend(extra);
    }
    let single_store_ro = store_cfg.mode.is_read_only();
    let single_store_uid = opt_trimmed(store_cfg.store_uid.as_deref());
    if store_cfg.attachments.is_empty() {
        return Ok(StandaloneStoreMeta {
            single_store_ro,
            single_store_uid,
            ..Default::default()
        });
    }
    let has_single_path = opt_trimmed(store_cfg.path.as_deref()).is_some();
    let mut seen = BTreeSet::new();
    let mut ordered: Vec<(String, bool)> =
        Vec::with_capacity(store_cfg.attachments.len() + usize::from(has_single_path));
    let mut attachments = BTreeMap::new();
    if has_single_path {
        let default_key = DEFAULT_STORE_ALIAS.to_ascii_lowercase();
        seen.insert(default_key.clone());
        ordered.push((DEFAULT_STORE_ALIAS.to_string(), false));
        attachments.insert(
            default_key,
            StandaloneAttachmentEntry {
                alias: DEFAULT_STORE_ALIAS.to_string(),
                mode: store_cfg.mode,
                store_uid: single_store_uid.clone(),
            },
        );
    }
    for att in store_cfg.attachments {
        let key = att.alias.to_ascii_lowercase();
        if !seen.insert(key.clone()) {
            return Err(format!("duplicate store alias '{}'", att.alias));
        }
        if opt_trimmed(att.path.as_deref()).is_none() {
            return Err(format!("store attachment '{}' requires a valid path", att.alias));
        }
        ordered.push((att.alias.clone(), att.primary));
        attachments.insert(
            key,
            StandaloneAttachmentEntry {
                alias: att.alias,
                mode: att.mode,
                store_uid: opt_trimmed(att.store_uid.as_deref()),
            },
        );
    }
    if ordered.iter().filter(|(_, primary)| *primary).count() > 1 {
        return Err("at most one store attachment may set primary = true".into());
    }
    let primary_alias = ordered
        .iter()
        .find(|(_, primary)| *primary)
        .or_else(|| ordered.first())
        .map(|(alias, _)| alias.clone());
    Ok(StandaloneStoreMeta {
        primary_alias,
        attachments,
        single_store_ro: false,
        single_store_uid: None,
    })
}

fn build_bridge_store_backend(
    slot: PluginPeerSlot,
    handle: tokio::runtime::Handle,
    store_alias: Option<&str>,
) -> Arc<dyn StoreBackend> {
    let mut bridge = BridgeStoreBackend::new(Arc::new(move |method: &str, params: Value| {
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
                    RpcError::new(RpcErrorCode::InternalError, "Store bridge peer unavailable")
                })?
                .clone();
            peer.call(&method, params, Some(STORE_BRIDGE_TIMEOUT), Some(cancel))
                .await
        })
    }));
    if let Some(alias) = store_alias {
        bridge = bridge.with_store_alias(alias);
    }
    Arc::new(bridge)
}

fn bridge_cap_deny(cap: Capability) -> String {
    format!(
        "{PERMISSION_DENIED_PREFIX}knowledge Store bridge requires capability '{}'",
        cap.as_str()
    )
}

fn check_bridge_caps(spec: &PendingStoreSpec, access: StoreAccessKind) -> Result<(), String> {
    if access == StoreAccessKind::Write && !spec.bridge_can_write {
        return Err(bridge_cap_deny(Capability::GraphWrite));
    }
    if !spec.bridge_can_read {
        return Err(bridge_cap_deny(Capability::GraphRead));
    }
    Ok(())
}

/// Validates and rejects delegated `trusted["caller"]` / `trusted["principal"]` /
/// `trusted["spawn_id"]` principals over the standalone Store bridge.
///
/// Permits a host-forwarded non-human, non-`store` `trusted["principal"]` matching the session's
/// `plugin/hello` agent principal (and non-human, non-`store` subagent `spawn_id`) while keeping
/// actual bridge commits bound strictly to [`BRIDGE_CALLER_PRINCIPAL`]; rejects `store`, `human:*`,
/// bare `"human"`, non-string values, explicit `trusted["caller"]` delegation, and foreign
/// `trusted["principal"]` identities fail-closed with URI redaction.
fn reject_bridged_delegated_caller(
    trusted: Option<&BTreeMap<String, Value>>,
    session_caller: &Caller,
) -> Result<(), String> {
    let Some(map) = trusted else {
        return Ok(());
    };
    let session_is_unprivileged_agent = !is_human_principal(&session_caller.principal)
        && !is_store_principal(&session_caller.principal)
        && !session_caller.principal.eq_ignore_ascii_case("human");
    for key in ["caller", "principal", "spawn_id"] {
        let Some(val) = map.get(key) else {
            continue;
        };
        if val.is_null() {
            continue;
        }
        let Some(raw) = val.as_str() else {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}trusted field '{key}' must be a string"
            ));
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let safe = redact_uri_passwords_in_text(trimmed);
        if is_store_principal(trimmed)
            || is_human_principal(trimmed)
            || trimmed.eq_ignore_ascii_case("human")
        {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}delegated caller '{safe}' is forbidden over the standalone Store bridge"
            ));
        }
        let cand =
            Caller::from_external(trimmed).map_err(|e| redact_uri_passwords_in_text(&e))?;
        if is_store_principal(&cand.principal) || is_human_principal(&cand.principal) {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}delegated caller '{safe}' is forbidden over the standalone Store bridge"
            ));
        }
        let allowed = match key {
            "caller" => cand.principal == BRIDGE_CALLER_PRINCIPAL,
            "principal" => {
                cand.principal == BRIDGE_CALLER_PRINCIPAL
                    || (session_is_unprivileged_agent
                        && cand.principal == session_caller.principal)
            }
            "spawn_id" => cand.principal.starts_with("agent:"),
            _ => false,
        };
        if !allowed {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}delegated caller '{safe}' requires a host-injected PluginStoreHost"
            ));
        }
    }
    Ok(())
}

fn validate_standalone_store_alias(raw: &str) -> Result<String, String> {
    let alias = normalize_store_arg(raw).map_err(|e| redact_uri_passwords_in_text(&e))?;
    if is_memory_target(raw) || is_memory_target(alias) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}invalid store alias '{}'",
            redact_uri_passwords_in_text(raw)
        ));
    }
    Ok(alias.to_string())
}

fn parse_trusted_role_field(trusted: Option<&BTreeMap<String, Value>>) -> Result<Option<String>, String> {
    let Some(val) = trusted.and_then(|t| t.get("role")) else {
        return Ok(None);
    };
    match val {
        Value::Null => Ok(None),
        Value::String(s) => opt_trimmed(Some(s)).as_deref().map(validate_trusted_role).transpose(),
        _ => Err(format!("{PERMISSION_DENIED_PREFIX}trusted field 'role' must be a string")),
    }
}

#[derive(Debug, Clone, Default)]
struct PendingStoreSpec {
    preconfigured: bool,
    opened_read_only: bool,
    target: Option<StoreTarget>,
    target_is_noop: bool,
    store_alias: Option<String>,
    cfg_path: Option<PathBuf>,
    host_author: Option<String>,
    host_role: Option<String>,
    config: KnowledgeConfig,
    caller: Caller,
    bridge_can_read: bool,
    bridge_can_write: bool,
}

impl PendingStoreSpec {
    fn same_store_key(&self, other: &Self) -> bool {
        self.preconfigured == other.preconfigured
            && self.target == other.target
            && self.target_is_noop == other.target_is_noop
            && self.store_alias == other.store_alias
            && self.cfg_path == other.cfg_path
            && self.caller == other.caller
            && self.bridge_can_read == other.bridge_can_read
            && self.bridge_can_write == other.bridge_can_write
    }
}

fn parse_store_alias(raw_target: Option<&str>) -> Option<String> {
    let t = raw_target?.trim();
    if t.is_empty()
        || t.contains('/')
        || t.contains('\\')
        || t.contains(':')
        || t.ends_with(".db")
        || t.ends_with(".sqlite")
        || t.eq_ignore_ascii_case("memory")
        || is_noop_target(t)
    {
        return None;
    }
    Some(t.to_string())
}

fn apply_host_fallbacks(
    mut cfg: KnowledgeConfig,
    host_author: Option<&str>,
    host_role: Option<&str>,
    cfg_path: Option<&Path>,
    store_alias: Option<&str>,
) -> Result<KnowledgeConfig, String> {
    if cfg.default_author.is_none() {
        cfg.default_author = host_author.map(str::to_string);
    }
    if let Some(role) = host_role {
        cfg.role = Some(role.to_string());
    }
    if cfg.provenance_mode.is_none() || cfg.owners.is_empty() {
        if let Some(path) = cfg_path {
            if let Some((mode, tenancy_owners)) = load_trusted_tenancy(path, store_alias)? {
                if cfg.provenance_mode.is_none() {
                    cfg.provenance_mode = Some(mode);
                }
                if cfg.owners.is_empty() {
                    cfg.owners = tenancy_owners;
                }
            }
        }
    }
    cfg.validated()
}

struct WithoutHostTurnArgs<'a> {
    requested_store: Option<&'a str>,
    ctx: Option<&'a Context>,
    trusted: Option<&'a BTreeMap<String, Value>>,
    scope: Option<&'a TurnStoreScope>,
    is_shared_turn: bool,
    access: StoreAccessKind,
}

type EventEngine = (Arc<KnowledgeEngine>, Option<String>);

#[derive(Clone, Default)]
struct EngineSlot {
    inner: Arc<Mutex<(Option<Arc<KnowledgeEngine>>, PendingStoreSpec)>>,
    store_host: Option<Arc<dyn PluginStoreHost>>,
    store_socket: Option<PathBuf>,
    env: BTreeMap<String, String>,
    peer_slot: Option<PluginPeerSlot>,
}

impl EngineSlot {
    fn with_engine(
        engine: Arc<KnowledgeEngine>,
        config: KnowledgeConfig,
        store_host: Option<Arc<dyn PluginStoreHost>>,
    ) -> Self {
        let caller = engine.caller().clone();
        let host_author = config.default_author.clone();
        Self {
            inner: Arc::new(Mutex::new((
                Some(engine),
                PendingStoreSpec {
                    preconfigured: true,
                    host_author,
                    config,
                    caller,
                    ..PendingStoreSpec::default()
                },
            ))),
            store_host,
            store_socket: None,
            env: BTreeMap::new(),
            peer_slot: None,
        }
    }

    fn with_env(env: &BTreeMap<String, String>) -> Self {
        let store_socket = env
            .get(STORE_SOCKET_ENV)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        Self {
            store_socket,
            env: env.clone(),
            ..Default::default()
        }
    }

    fn snapshot(&self) -> Self {
        let state = lock_or_recover(&self.inner).clone();
        Self {
            inner: Arc::new(Mutex::new(state)),
            store_host: self.store_host.clone(),
            store_socket: self.store_socket.clone(),
            env: self.env.clone(),
            peer_slot: self.peer_slot.clone(),
        }
    }

    fn env_var(&self, key: &str) -> Option<String> {
        self.env
            .get(key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                std::env::var(key)
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
    }

    fn socket_override(&self) -> Option<PathBuf> {
        // Return only explicit launch-env `store_socket` (never ambient `std::env::var`), because
        // `PluginStoreHost::open_primary_read_only` uses `primary_socket` unconditionally for
        // `memory` targets while `RpcStoreOpener` already handles backend-matched `std::env`.
        self.store_socket.clone()
    }

    fn has_ambient_auth(&self) -> bool {
        self.env_var(STORE_AUTH_TOKEN_ENV).is_some()
            || self.env_var(STORE_ADMIN_TOKEN_ENV).is_some()
    }

    fn is_preconfigured(&self) -> bool {
        lock_or_recover(&self.inner).1.preconfigured
    }

    fn apply_preconfigured_host(&self, host: &HostContext) -> Result<(), String> {
        let host_role = host
            .role
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(validate_trusted_role)
            .transpose()?;
        let store_alias = parse_store_alias(host.store_target.as_deref());
        let cfg_path = host.config_path.clone();
        let mut g = lock_or_recover(&self.inner);
        let base_cfg = g
            .1
            .config
            .clone()
            .validated()
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        let host_author = g.1.host_author.clone();
        let merged = apply_host_fallbacks(
            base_cfg,
            host_author.as_deref(),
            host_role.as_deref(),
            cfg_path.as_deref(),
            store_alias.as_deref(),
        )
        .map_err(|e| redact_uri_passwords_in_text(&e))?;
        g.1.host_role = host_role;
        g.1.cfg_path = cfg_path;
        g.1.store_alias = store_alias;
        if merged != g.1.config {
            g.1.config = merged.clone();
            let caller = g.1.caller.clone();
            if let Some(ref eng) = g.0 {
                let store = Arc::clone(eng.store_arc());
                let bridge_caller = eng.bridge_commit_caller().cloned();
                g.0 = Some(Arc::new(KnowledgeEngine::with_optional_bridge_caller(
                    store,
                    merged,
                    caller,
                    bridge_caller,
                )));
            }
        }
        Ok(())
    }

    fn configure_from_hello(&self, params: &HelloParams) -> Result<(), String> {
        let raw_cfg = params.group_config(PLUGIN_NAME).unwrap_or(&params.config);
        let base_cfg = KnowledgeConfig::from_plugin_value(raw_cfg)?;
        let principal_raw = params
            .host
            .principal
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.env_var("IMP_PRINCIPAL"))
            .or_else(|| {
                let id = params.agent_id.trim();
                (!id.is_empty()).then(|| id.to_string())
            });
        let caller = match principal_raw.as_deref() {
            Some(raw) => Caller::from_external(raw).map_err(|e| redact_uri_passwords_in_text(&e))?,
            None if self.store_host.is_some() => Caller::default(),
            None => Caller::raw(BRIDGE_CALLER_PRINCIPAL),
        };
        let host_author = principal_raw.or_else(|| Some(caller.principal.clone()));
        let host_role = params
            .host
            .role
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(validate_trusted_role)
            .transpose()?;

        let raw_target = params
            .host
            .store_target
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.env_var("IMP_STORE_TARGET"))
            .or_else(|| self.env_var("IMP_STORE_PATH"));
        let target_is_noop = raw_target.as_deref().is_some_and(is_noop_target);
        let store_alias = parse_store_alias(raw_target.as_deref());
        let target = raw_target
            .as_deref()
            .map(StoreTarget::parse)
            .transpose()
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        let cfg_path = params
            .host
            .config_path
            .clone()
            .or_else(|| self.env_var("IMP_CONFIG_PATH").map(PathBuf::from));
        if self.store_host.is_none() && target.is_some() && !target_is_noop {
            let _ = load_standalone_store_meta(cfg_path.as_deref())?;
        }
        let cfg = apply_host_fallbacks(
            base_cfg,
            host_author.as_deref(),
            host_role.as_deref(),
            cfg_path.as_deref(),
            store_alias.as_deref(),
        )
        .map_err(|e| redact_uri_passwords_in_text(&e))?;
        let bridge_can_read =
            params.granted.iter().any(|c| c == Capability::GraphRead.as_str());
        let bridge_can_write =
            params.granted.iter().any(|c| c == Capability::GraphWrite.as_str());

        let mut g = lock_or_recover(&self.inner);
        g.0 = None;
        g.1 = PendingStoreSpec {
            preconfigured: false,
            opened_read_only: false,
            target,
            target_is_noop,
            store_alias,
            cfg_path,
            host_author,
            host_role,
            config: cfg,
            caller,
            bridge_can_read,
            bridge_can_write,
        };
        Ok(())
    }

    fn reload_config(&self, raw: &Value) -> Result<(), String> {
        let next_cfg = KnowledgeConfig::from_plugin_value(raw)?;
        let mut g = lock_or_recover(&self.inner);
        if raw.is_null() && g.1.preconfigured {
            return Ok(());
        }
        let fallback_author = g
            .1
            .host_author
            .clone()
            .or_else(|| g.1.config.default_author.clone());
        let host_role = g.1.host_role.clone();
        let cfg_path = g.1.cfg_path.clone();
        let store_alias = g.1.store_alias.clone();
        let merged = apply_host_fallbacks(
            next_cfg,
            fallback_author.as_deref(),
            host_role.as_deref(),
            cfg_path.as_deref(),
            store_alias.as_deref(),
        )
        .map_err(|e| redact_uri_passwords_in_text(&e))?;
        g.1.config = merged.clone();
        if let Some(ref eng) = g.0 {
            let store = Arc::clone(eng.store_arc());
            let caller = eng.caller().clone();
            let bridge_caller = eng.bridge_commit_caller().cloned();
            g.0 = Some(Arc::new(KnowledgeEngine::with_optional_bridge_caller(
                store,
                merged,
                caller,
                bridge_caller,
            )));
        }
        Ok(())
    }

    fn build_bridge_backend(&self, store_alias: Option<&str>) -> Result<Arc<dyn StoreBackend>, String> {
        let peer_slot = self
            .peer_slot
            .clone()
            .ok_or_else(|| "knowledge Store bridge peer unavailable".to_string())?;
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|e| format!("knowledge Store bridge runtime unavailable: {e}"))?;
        Ok(build_bridge_store_backend(peer_slot, handle, store_alias))
    }

    fn try_get_or_open(&self) -> Result<Option<Arc<KnowledgeEngine>>, String> {
        let spec = lock_or_recover(&self.inner).1.clone();
        if spec.preconfigured {
            return Ok(lock_or_recover(&self.inner).0.clone());
        }
        if spec.target.is_none() || (self.store_host.is_none() && spec.target_is_noop) {
            return Ok(None);
        }
        if let Some(host) = self.store_host.as_deref() {
            let meta = host
                .load_primary_store_config(spec.cfg_path.as_deref(), spec.target.as_ref())
                .map_err(|e| redact_uri_passwords_in_text(&e))?;
            let Some(eng) =
                self.try_get_or_open_with(Some(host), StoreAccessKind::Read, meta.read_only, true)?
            else {
                return Ok(None);
            };
            if let Some(uid) = meta.pinned_store_uid.as_deref() {
                verify_pinned_store_uid_backend(&meta.alias, eng.store(), uid)
                    .map_err(|e| redact_uri_passwords_in_text(&e))?;
            }
            return Ok(Some(eng));
        }
        let cfg_meta = load_standalone_store_meta(spec.cfg_path.as_deref())?;
        let alias = cfg_meta
            .primary_alias
            .clone()
            .or_else(|| spec.store_alias.clone())
            .unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
        let cfg_ro = cfg_meta.is_read_only(&alias, true);
        let Some(eng) = self.try_get_or_open_with(None, StoreAccessKind::Read, cfg_ro, cfg_ro)? else {
            return Ok(None);
        };
        if let Some(uid) = cfg_meta.pinned_uid(&alias, true) {
            verify_pinned_store_uid_backend(&alias, eng.store(), uid)
                .map_err(|e| redact_uri_passwords_in_text(&e))?;
        }
        Ok(Some(eng))
    }

    fn try_get_or_open_with(
        &self,
        host: Option<&dyn PluginStoreHost>,
        access: StoreAccessKind,
        open_ro: bool,
        cache_ro: bool,
    ) -> Result<Option<Arc<KnowledgeEngine>>, String> {
        let (cached, spec) = {
            let g = lock_or_recover(&self.inner);
            (g.0.clone(), g.1.clone())
        };
        if spec.preconfigured {
            return Ok(cached);
        }
        let Some(ref target) = spec.target else {
            return Ok(None);
        };
        let allow_cache = !open_ro || cache_ro;

        if let Some(host) = host {
            let uses_slot_host = self.store_host.is_some();
            if uses_slot_host && (open_ro || !spec.opened_read_only) {
                if let Some(eng) = cached {
                    return Ok(Some(eng));
                }
            }
            let socket = self.socket_override();
            let backend = if open_ro {
                let alias = spec
                    .store_alias
                    .as_deref()
                    .unwrap_or(DEFAULT_STORE_ALIAS);
                let opts = TurnRouteRequest {
                    label: PLUGIN_NAME,
                    cfg_path: spec.cfg_path.as_deref(),
                    primary_target: Some(target),
                    primary_socket: socket.as_deref(),
                    cfg_store_id: None,
                    preconfigured: spec.preconfigured,
                    fallback_caller: &spec.caller,
                };
                host.open_primary_read_only(alias, target, &opts)
            } else {
                host.open_from_config_with_socket(
                    target,
                    spec.cfg_path.as_deref(),
                    socket.as_deref(),
                )
            }
            .map_err(|e| format!("knowledge store open: {}", redact_uri_passwords_in_text(&e)))?;
            let mut eng = Arc::new(KnowledgeEngine::with_caller(
                backend,
                spec.config.clone(),
                spec.caller.clone(),
            ));
            if uses_slot_host && allow_cache {
                let mut g = lock_or_recover(&self.inner);
                if !g.1.preconfigured && g.1.same_store_key(&spec) {
                    if let Some(existing) =
                        g.0.as_ref().filter(|_| open_ro || !g.1.opened_read_only)
                    {
                        return Ok(Some(Arc::clone(existing)));
                    }
                    if g.1.config != spec.config {
                        eng = Arc::new(KnowledgeEngine::with_caller(
                            Arc::clone(eng.store_arc()),
                            g.1.config.clone(),
                            g.1.caller.clone(),
                        ));
                    }
                    g.0 = Some(Arc::clone(&eng));
                    g.1.opened_read_only = open_ro;
                }
            }
            return Ok(Some(eng));
        }

        if spec.target_is_noop {
            return Ok(None);
        }
        check_bridge_caps(&spec, access)?;
        if let Some(eng) = cached {
            return Ok(Some(eng));
        }
        let backend = self.build_bridge_backend(None)?;
        let mut eng = Arc::new(KnowledgeEngine::with_optional_bridge_caller(
            backend,
            spec.config.clone(),
            spec.caller.clone(),
            Some(Caller::raw(BRIDGE_CALLER_PRINCIPAL)),
        ));
        if allow_cache {
            let mut g = lock_or_recover(&self.inner);
            if !g.1.preconfigured && g.1.same_store_key(&spec) {
                if let Some(existing) = g.0.as_ref() {
                    return Ok(Some(Arc::clone(existing)));
                }
                if g.1.config != spec.config {
                    eng = Arc::new(KnowledgeEngine::with_optional_bridge_caller(
                        Arc::clone(eng.store_arc()),
                        g.1.config.clone(),
                        g.1.caller.clone(),
                        Some(Caller::raw(BRIDGE_CALLER_PRINCIPAL)),
                    ));
                }
                g.0 = Some(Arc::clone(&eng));
                g.1.opened_read_only = false;
            }
        }
        Ok(Some(eng))
    }

    fn require_engine(&self) -> Result<Arc<KnowledgeEngine>, String> {
        self.try_get_or_open()?
            .ok_or_else(|| "knowledge store not configured (missing store_target)".to_string())
    }

    fn require_engine_with(
        &self,
        host: Option<&dyn PluginStoreHost>,
        access: StoreAccessKind,
        open_ro: bool,
        cache_ro: bool,
    ) -> Result<Arc<KnowledgeEngine>, String> {
        self.try_get_or_open_with(host, access, open_ro, cache_ro)?
            .ok_or_else(|| "knowledge store not configured (missing store_target)".to_string())
    }

    fn ambient_auth_socket_err(alias: &str) -> String {
        format!(
            "{PERMISSION_DENIED_PREFIX}non-primary store '{}' requires an explicit unix socket when ambient store auth credentials are set",
            redact_uri_passwords_in_text(alias)
        )
    }

    /// Rejects known socketless non-primary stores *before* [`PluginStoreHost::resolve_turn_store`]
    /// opens or probes any backend when launch-env ambient auth (`IMP_STORE_AUTH_TOKEN` /
    /// `IMP_STORE_ADMIN_TOKEN`) is set, preserving scope/mode/caller error ordering.
    fn precheck_launch_ambient_auth(
        &self,
        host: &dyn PluginStoreHost,
        spec: &PendingStoreSpec,
        args: &WithoutHostTurnArgs<'_>,
        target_alias: Option<&str>,
    ) -> Result<(), String> {
        if !self.has_ambient_auth() || args.ctx.is_some_and(|c| host.has_scoped_router(c)) {
            return Ok(());
        }
        let trusted_stores = parse_trusted_stores_map(args.trusted, args.scope.is_some())
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        if let (Some(t), Some(map)) = (args.trusted, trusted_stores) {
            let trusted_primary = trusted_stores_primary_alias(map)
                .map_err(|e| redact_uri_passwords_in_text(&e))?;
            if args.scope.is_some_and(|sc| !map.contains_key(&sc.origin_alias)) {
                return Ok(());
            }
            let eff_alias = target_alias.or(trusted_primary).unwrap_or(DEFAULT_STORE_ALIAS);
            if let Some(raw_entry) = map.get(eff_alias) {
                let entry = parse_trusted_store_entry(t, eff_alias, raw_entry)
                    .map_err(|e| redact_uri_passwords_in_text(&e))?;
                check_turn_store_access(eff_alias, args.scope, Some(t), entry.read_only, args.access)
                    .map_err(|e| redact_uri_passwords_in_text(&e))?;
                resolve_alias_caller(Some(t), eff_alias, entry.primary, &spec.caller, None)
                    .map_err(|e| redact_uri_passwords_in_text(&e))?;
                if !entry.primary
                    && entry.socket.is_none()
                    && entry.auth_token.is_none()
                    && entry.path.is_some()
                {
                    return Err(Self::ambient_auth_socket_err(eff_alias));
                }
            }
            return Ok(());
        }

        // Config-backed attachment table (no `trusted["stores"]`): reject any known non-primary
        // attachment before `resolve_turn_store` invokes `open_alias_store`.
        let Some(alias) = target_alias else {
            return Ok(());
        };
        let modes = host
            .load_store_attachment_modes(spec.cfg_path.as_deref(), spec.target.as_ref())
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        let cfg_meta = load_standalone_store_meta(spec.cfg_path.as_deref())?;
        let Some(primary) = modes
            .primary_alias
            .as_deref()
            .or(cfg_meta.primary_alias.as_deref())
        else {
            return Ok(());
        };
        if alias.eq_ignore_ascii_case(primary) {
            return Ok(());
        }
        if args
            .scope
            .is_some_and(|sc| !cfg_meta.contains_alias(&sc.origin_alias) && !sc.origin_alias.eq_ignore_ascii_case(primary))
        {
            return Ok(());
        }
        if !cfg_meta.contains_alias(alias) {
            return Ok(());
        }
        let canon = cfg_meta.canonical_alias(alias).unwrap_or(alias);
        let is_ro = modes
            .read_only_aliases
            .iter()
            .any(|a| a.eq_ignore_ascii_case(alias))
            || cfg_meta.is_read_only(alias, false);
        check_turn_store_access(canon, args.scope, None, is_ro, args.access)
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        Err(Self::ambient_auth_socket_err(canon))
    }

    /// Defense-in-depth post-open guard for any `ResolvedTurnChoice::Opened { is_primary: false }`
    /// (including `target_alias == None` defaulting to [`DEFAULT_STORE_ALIAS`]).
    fn enforce_launch_ambient_auth(
        &self,
        host: &dyn PluginStoreHost,
        ctx: Option<&Context>,
        trusted: Option<&BTreeMap<String, Value>>,
        alias: &str,
    ) -> Result<(), String> {
        if !self.has_ambient_auth() || ctx.is_some_and(|c| host.has_scoped_router(c)) {
            return Ok(());
        }
        if let (Some(t), Some(map)) = (
            trusted,
            parse_trusted_stores_map(trusted, false)
                .map_err(|e| redact_uri_passwords_in_text(&e))?,
        ) {
            if let Some(raw_entry) = map.get(alias) {
                let entry = parse_trusted_store_entry(t, alias, raw_entry)
                    .map_err(|e| redact_uri_passwords_in_text(&e))?;
                if !entry.primary && entry.socket.is_none() {
                    return Err(Self::ambient_auth_socket_err(alias));
                }
                return Ok(());
            }
        }
        Err(Self::ambient_auth_socket_err(alias))
    }

    fn config_for_turn(
        spec: &PendingStoreSpec,
        caller: &Caller,
        bridged: bool,
        role: Option<&str>,
        alias: Option<&str>,
        isolate_tenancy: bool,
    ) -> Result<KnowledgeConfig, String> {
        let mut cfg = spec.config.clone();
        if !bridged
            && caller != &spec.caller
            && (cfg.default_author.is_none() || cfg.default_author == spec.host_author)
        {
            cfg.default_author = Some(caller.principal.clone());
        }
        if let Some(r) = role {
            cfg.role = Some(validate_trusted_role(r)?);
        }
        if isolate_tenancy {
            cfg.owners.clear();
            cfg.provenance_mode = Some(ProvenanceMode::MultiUser);
            if let (Some(path), Some(al)) = (spec.cfg_path.as_deref(), alias) {
                if let Some((mode, tenancy_owners)) = load_store_scoped_tenancy(path, al)
                    .map_err(|e| redact_uri_passwords_in_text(&e))?
                {
                    cfg.provenance_mode = Some(mode);
                    cfg.owners = tenancy_owners;
                }
            }
            cfg = cfg.validated()?;
        }
        Ok(cfg)
    }

    fn engine_for_turn(
        &self,
        requested_store: Option<&str>,
        inp: Option<&Input>,
        access: StoreAccessKind,
    ) -> Result<Arc<KnowledgeEngine>, String> {
        self.engine_for_turn_with_meta(requested_store, inp, access)
            .map(|(eng, _)| eng)
    }

    fn engine_for_turn_with_meta(
        &self,
        requested_store: Option<&str>,
        inp: Option<&Input>,
        access: StoreAccessKind,
    ) -> Result<(Arc<KnowledgeEngine>, bool), String> {
        let spec = lock_or_recover(&self.inner).1.clone();
        let ctx = inp.and_then(Input::ctx);
        let trusted = ctx.map(ContextToolExt::trusted);
        let scope = trusted
            .as_deref()
            .map(turn_store_scope_from_trusted)
            .transpose()?
            .flatten();
        let is_shared_turn = trusted.as_deref().is_some_and(is_shared_turn_store);

        let ctx_host = if self.store_host.is_none() {
            ctx.and_then(|c| c.extensions.get::<Arc<dyn PluginStoreHost>>())
        } else {
            None
        };
        let Some(host) = self
            .store_host
            .as_deref()
            .or_else(|| ctx_host.as_deref().map(Arc::as_ref))
        else {
            return self.engine_for_turn_without_host(
                &spec,
                WithoutHostTurnArgs {
                    requested_store,
                    ctx,
                    trusted: trusted.as_deref(),
                    scope: scope.as_ref(),
                    is_shared_turn,
                    access,
                },
            );
        };

        let target_alias = match requested_store {
            Some(raw) => Some(
                normalize_store_arg(raw)
                    .map_err(|e| redact_uri_passwords_in_text(&e))?
                    .to_string(),
            ),
            None => scope.as_ref().map(|s| s.origin_alias.clone()),
        };
        self.precheck_launch_ambient_auth(
            host,
            &spec,
            &WithoutHostTurnArgs {
                requested_store,
                ctx,
                trusted: trusted.as_deref(),
                scope: scope.as_ref(),
                is_shared_turn,
                access,
            },
            target_alias.as_deref(),
        )?;
        let primary_socket = self.socket_override();
        let opts = TurnRouteRequest {
            label: PLUGIN_NAME,
            cfg_path: spec.cfg_path.as_deref(),
            primary_target: spec.target.as_ref(),
            primary_socket: primary_socket.as_deref(),
            cfg_store_id: None,
            preconfigured: spec.preconfigured,
            fallback_caller: &spec.caller,
        };
        match host
            .resolve_turn_store(requested_store, inp, access, &opts)
            .map_err(|e| redact_uri_passwords_in_text(&e))?
        {
            ResolvedTurnChoice::Primary {
                alias,
                caller,
                pinned_uid,
                role,
                write_deny,
            } => {
                if access == StoreAccessKind::Write {
                    if let Some(deny) = write_deny {
                        return Err(redact_uri_passwords_in_text(&deny));
                    }
                }
                // Never cache a transient turn-scoped read-only open across turns.
                let eng =
                    self.require_engine_with(Some(host), access, write_deny.is_some(), false)?;
                if let Some(uid) = pinned_uid.as_deref() {
                    verify_pinned_store_uid_backend(&alias, eng.store(), uid)
                        .map_err(|e| redact_uri_passwords_in_text(&e))?;
                }
                let isolate = is_shared_turn;
                if !isolate && &caller == eng.caller() && role.is_none() {
                    return Ok((eng, true));
                }
                let cfg =
                    Self::config_for_turn(&spec, &caller, false, role.as_deref(), Some(&alias), isolate)?;
                Ok((
                    Arc::new(KnowledgeEngine::with_caller(
                        Arc::clone(eng.store_arc()),
                        cfg,
                        caller,
                    )),
                    true,
                ))
            }
            ResolvedTurnChoice::HostDirect { raw, .. } => Err(format!(
                "{PERMISSION_DENIED_PREFIX}invalid store alias '{}'",
                redact_uri_passwords_in_text(&raw)
            )),
            ResolvedTurnChoice::Opened {
                backend,
                caller,
                is_primary,
                role,
                write_deny,
            } => {
                if access == StoreAccessKind::Write {
                    if let Some(deny) = write_deny {
                        return Err(redact_uri_passwords_in_text(&deny));
                    }
                }
                let eff_alias = target_alias
                    .as_deref()
                    .or_else(|| (!is_primary).then_some(DEFAULT_STORE_ALIAS));
                if !is_primary {
                    self.enforce_launch_ambient_auth(
                        host,
                        ctx,
                        trusted.as_deref(),
                        eff_alias.unwrap_or(DEFAULT_STORE_ALIAS),
                    )?;
                }
                let isolate = !is_primary || is_shared_turn;
                let cfg = Self::config_for_turn(
                    &spec,
                    &caller,
                    false,
                    role.as_deref(),
                    eff_alias,
                    isolate,
                )?;
                Ok((Arc::new(KnowledgeEngine::with_caller(backend, cfg, caller)), is_primary))
            }
        }
    }

    fn engine_for_turn_without_host(
        &self,
        spec: &PendingStoreSpec,
        args: WithoutHostTurnArgs<'_>,
    ) -> Result<(Arc<KnowledgeEngine>, bool), String> {
        let WithoutHostTurnArgs {
            requested_store,
            ctx,
            trusted,
            scope,
            is_shared_turn,
            access,
        } = args;
        let bridged = !spec.preconfigured;
        if bridged {
            reject_bridged_delegated_caller(trusted, &spec.caller)?;
        }
        let explicit_alias = requested_store
            .map(validate_standalone_store_alias)
            .transpose()?;
        let cfg_meta = load_standalone_store_meta(spec.cfg_path.as_deref())?;
        let stores_map = parse_trusted_stores_map(trusted, scope.is_some())
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        let trusted_primary = stores_map
            .map(trusted_stores_primary_alias)
            .transpose()
            .map_err(|e| redact_uri_passwords_in_text(&e))?
            .flatten();

        if let Some(sc) = scope {
            if let Some(map) = stores_map {
                if !map.contains_key(&sc.origin_alias) {
                    return Err(format!(
                        "{PERMISSION_DENIED_PREFIX}unknown store '{}'",
                        redact_uri_passwords_in_text(&sc.origin_alias)
                    ));
                }
            } else if !cfg_meta.attachments.is_empty()
                && !cfg_meta.contains_alias(&sc.origin_alias)
            {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}unknown store '{}'",
                    redact_uri_passwords_in_text(&sc.origin_alias)
                ));
            }
        }

        let primary_alias = trusted_primary
            .map(str::to_string)
            .or_else(|| cfg_meta.primary_alias.clone())
            .or_else(|| spec.store_alias.clone())
            .unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());

        if let Some(att) = ctx.and_then(|c| c.extensions.get::<AttachedBackend>()) {
            if !att.primary || !att.alias.eq_ignore_ascii_case(&primary_alias) {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}attached store '{}' requires a host-injected PluginStoreHost",
                    redact_uri_passwords_in_text(&att.alias)
                ));
            }
        }

        let target_alias = explicit_alias
            .clone()
            .or_else(|| scope.map(|s| s.origin_alias.clone()))
            .unwrap_or_else(|| primary_alias.clone());

        let trusted_entry = match (trusted, stores_map) {
            (Some(t), Some(map)) => {
                let raw_entry = map.get(&target_alias).ok_or_else(|| {
                    format!(
                        "{PERMISSION_DENIED_PREFIX}unknown store '{}'",
                        redact_uri_passwords_in_text(&target_alias)
                    )
                })?;
                let entry = parse_trusted_store_entry(t, &target_alias, raw_entry)
                    .map_err(|e| redact_uri_passwords_in_text(&e))?;
                if let Some(ref raw_p) = entry.principal {
                    let cand = Caller::from_external(raw_p)
                        .map_err(|e| redact_uri_passwords_in_text(&e))?;
                    if bridged
                        && (is_human_principal(&cand.principal)
                            || is_store_principal(&cand.principal))
                    {
                        return Err(format!(
                            "{PERMISSION_DENIED_PREFIX}delegated caller '{}' is forbidden over the standalone Store bridge",
                            redact_uri_passwords_in_text(raw_p)
                        ));
                    }
                }
                Some(entry)
            }
            _ => {
                if explicit_alias.is_some()
                    && !cfg_meta.attachments.is_empty()
                    && !cfg_meta.contains_alias(&target_alias)
                {
                    return Err(format!(
                        "{PERMISSION_DENIED_PREFIX}unknown store '{}'",
                        redact_uri_passwords_in_text(&target_alias)
                    ));
                }
                None
            }
        };

        let is_primary = if stores_map.is_some() {
            trusted_entry.as_ref().is_some_and(|e| e.primary)
        } else if !cfg_meta.attachments.is_empty() {
            cfg_meta
                .primary_alias
                .as_deref()
                .is_some_and(|pa| target_alias.eq_ignore_ascii_case(pa))
        } else if explicit_alias.is_some() {
            target_alias.eq_ignore_ascii_case(&primary_alias)
        } else if let Some(sc) = scope {
            // Unmapped single-store `origin_alias == "default"` (or matching `primary_alias`) uses
            // primary; any distinct alias stays non-primary so it never falls back to primary.
            sc.origin_alias.eq_ignore_ascii_case(&primary_alias)
        } else {
            true
        };

        let cfg_ro = cfg_meta.is_read_only(&target_alias, is_primary);
        let trusted_ro = trusted_entry.as_ref().is_some_and(|e| e.read_only);
        let local_ro = cfg_ro || trusted_ro;
        check_turn_store_access(&target_alias, scope, trusted, local_ro, access)
            .map_err(|e| redact_uri_passwords_in_text(&e))?;

        let role = match trusted_entry.as_ref().and_then(|e| e.role.as_deref()) {
            Some(r) => Some(validate_trusted_role(r)?),
            None => parse_trusted_role_field(trusted)?,
        };
        let mut pinned_uids: Vec<&str> = Vec::new();
        if let Some(uid) = cfg_meta.pinned_uid(&target_alias, is_primary) {
            pinned_uids.push(uid);
        }
        if let Some(uid) = trusted_entry.as_ref().and_then(|e| e.store_uid.as_deref()) {
            if !pinned_uids.contains(&uid) {
                pinned_uids.push(uid);
            }
        }

        if !is_primary {
            if !bridged {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}non-primary store '{}' requires a host-injected PluginStoreHost",
                    redact_uri_passwords_in_text(&target_alias)
                ));
            }
            if spec.target.is_none() || spec.target_is_noop {
                return Err("knowledge store not configured (missing store_target)".into());
            }
            check_bridge_caps(spec, access)?;
            let bridge_alias = if stores_map.is_none() {
                cfg_meta.canonical_alias(&target_alias).unwrap_or(&target_alias)
            } else {
                target_alias.as_str()
            };
            let backend = self.build_bridge_backend(Some(bridge_alias))?;
            for uid in pinned_uids {
                verify_pinned_store_uid_backend(&target_alias, backend.as_ref(), uid)
                    .map_err(|e| redact_uri_passwords_in_text(&e))?;
            }
            let caller = spec.caller.clone();
            let cfg = Self::config_for_turn(
                spec,
                &caller,
                true,
                role.as_deref(),
                Some(&target_alias),
                true,
            )?;
            return Ok((
                Arc::new(KnowledgeEngine::with_optional_bridge_caller(
                    backend,
                    cfg,
                    caller,
                    Some(Caller::raw(BRIDGE_CALLER_PRINCIPAL)),
                )),
                false,
            ));
        }

        let open_ro = check_turn_store_access(
            &target_alias,
            scope,
            trusted,
            local_ro,
            StoreAccessKind::Write,
        )
        .is_err();
        let eng = self.require_engine_with(None, access, open_ro, cfg_ro)?;
        for uid in pinned_uids {
            verify_pinned_store_uid_backend(&target_alias, eng.store(), uid)
                .map_err(|e| redact_uri_passwords_in_text(&e))?;
        }
        let caller = if bridged {
            spec.caller.clone()
        } else {
            resolve_alias_caller(trusted, &target_alias, true, &spec.caller, None)
                .map_err(|e| redact_uri_passwords_in_text(&e))?
        };
        let isolate = is_shared_turn;
        if !isolate && &caller == eng.caller() && role.is_none() {
            return Ok((eng, true));
        }
        let cfg = Self::config_for_turn(
            spec,
            &caller,
            bridged,
            role.as_deref(),
            Some(&target_alias),
            isolate,
        )?;
        let bridge_caller = eng.bridge_commit_caller().cloned();
        Ok((
            Arc::new(KnowledgeEngine::with_optional_bridge_caller(
                Arc::clone(eng.store_arc()),
                cfg,
                caller,
                bridge_caller,
            )),
            true,
        ))
    }

    fn engine_for_event(&self, inp: Option<&Input>) -> Result<Option<EventEngine>, String> {
        let trusted = inp.and_then(Input::ctx).map(ContextToolExt::trusted);
        let has_turn_store = trusted
            .as_deref()
            .and_then(|t| t.get(TRUSTED_TURN_STORE))
            .is_some_and(|v| !v.is_null());
        let is_shared_ctx = trusted.as_deref().is_some_and(is_shared_turn_store);
        if !has_turn_store && !is_shared_ctx {
            if !self.is_preconfigured() && self.store_host.is_none() {
                let spec = lock_or_recover(&self.inner).1.clone();
                if spec.target.is_none() || spec.target_is_noop {
                    return Ok(None);
                }
                reject_bridged_delegated_caller(trusted.as_deref(), &spec.caller)?;
            }
            return Ok(self.try_get_or_open()?.map(|eng| (eng, None)));
        }
        let parsed = trusted
            .as_deref()
            .map(|t| {
                TrustedConfig::parse_turn_store_partition(
                    t.get(TRUSTED_TURN_STORE),
                    t.get(TRUSTED_STORES_KEY),
                )
            })
            .transpose()?
            .flatten();
        let (eng, is_primary) = self.engine_for_turn_with_meta(None, inp, StoreAccessKind::Read)?;
        let partition_key = match parsed {
            Some((alias, tier, acl)) => {
                let eff_tier = if is_primary { tier } else { TrustedConfig::TRUST_TIER_SHARED };
                if eff_tier == TrustedConfig::TRUST_TIER_OWNER
                    && acl == TrustedConfig::DEFAULT_ACL_HASH
                {
                    None
                } else {
                    Some(format!("{alias}/{eff_tier}/{acl}"))
                }
            }
            None => {
                let alias = lock_or_recover(&self.inner)
                    .1
                    .store_alias
                    .clone()
                    .unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
                Some(format!(
                    "{alias}/{}/{}",
                    TrustedConfig::TRUST_TIER_SHARED,
                    TrustedConfig::DEFAULT_ACL_HASH
                ))
            }
        };
        Ok(Some((eng, partition_key)))
    }

    fn require_primary_host_write_engine(&self) -> Result<(Arc<KnowledgeEngine>, String), String> {
        let spec = lock_or_recover(&self.inner).1.clone();
        if let Some(host) = self.store_host.as_deref() {
            let primary_socket = self.socket_override();
            let opts = TurnRouteRequest {
                label: PLUGIN_NAME,
                cfg_path: spec.cfg_path.as_deref(),
                primary_target: spec.target.as_ref(),
                primary_socket: primary_socket.as_deref(),
                cfg_store_id: None,
                preconfigured: spec.preconfigured,
                fallback_caller: &spec.caller,
            };
            return match host
                .resolve_turn_store(None, None, StoreAccessKind::Write, &opts)
                .map_err(|e| redact_uri_passwords_in_text(&e))?
            {
                ResolvedTurnChoice::Primary {
                    alias,
                    pinned_uid,
                    write_deny,
                    ..
                } => {
                    if let Some(deny) = write_deny {
                        return Err(redact_uri_passwords_in_text(&deny));
                    }
                    let eng = self.require_engine_with(
                        Some(host),
                        StoreAccessKind::Write,
                        false,
                        false,
                    )?;
                    if let Some(uid) = pinned_uid.as_deref() {
                        verify_pinned_store_uid_backend(&alias, eng.store(), uid)
                            .map_err(|e| redact_uri_passwords_in_text(&e))?;
                    }
                    let eff_alias = if alias == DEFAULT_STORE_ALIAS {
                        spec.store_alias.unwrap_or(alias)
                    } else {
                        alias
                    };
                    Ok((eng, eff_alias))
                }
                ResolvedTurnChoice::Opened {
                    is_primary: true,
                    backend,
                    caller,
                    write_deny,
                    ..
                } => {
                    if let Some(deny) = write_deny {
                        return Err(redact_uri_passwords_in_text(&deny));
                    }
                    let eff_alias = spec
                        .store_alias
                        .unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
                    Ok((
                        Arc::new(KnowledgeEngine::with_caller(backend, spec.config, caller)),
                        eff_alias,
                    ))
                }
                ResolvedTurnChoice::Opened { is_primary: false, .. }
                | ResolvedTurnChoice::HostDirect { .. } => Err(format!(
                    "{PERMISSION_DENIED_PREFIX}host-only knowledge write requires the primary store"
                )),
            };
        }

        let cfg_meta = load_standalone_store_meta(spec.cfg_path.as_deref())?;
        let eff_alias = cfg_meta
            .primary_alias
            .clone()
            .or_else(|| spec.store_alias.clone())
            .unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
        if cfg_meta.is_read_only(&eff_alias, true) {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}store '{}' is mounted read-only (mode=ro)",
                redact_uri_passwords_in_text(&eff_alias)
            ));
        }
        let eng = self.require_engine_with(None, StoreAccessKind::Write, false, false)?;
        if let Some(uid) = cfg_meta.pinned_uid(&eff_alias, true) {
            verify_pinned_store_uid_backend(&eff_alias, eng.store(), uid)
                .map_err(|e| redact_uri_passwords_in_text(&e))?;
        }
        Ok((eng, eff_alias))
    }
}

pub(crate) fn validate_dream_observations_for_primary(
    req: &DreamConsolidateReq,
    primary_alias: &str,
) -> Result<(), String> {
    for obs in &req.observations {
        for tag in &obs.tags {
            let trimmed = tag.trim();
            if trimmed.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("store:")) {
                let alias = trimmed[6..].trim();
                if !TrustedConfig::is_valid_store_alias(alias) || alias != primary_alias {
                    return Err(format!(
                        "permission denied: dream observation tagged for store '{}' cannot consolidate into primary store '{primary_alias}'",
                        redact_uri_passwords_in_text(alias)
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Classifies a `knowledge_*` tool name as read or write, defaulting unknown or mutating tools to
/// [`StoreAccessKind::Write`].
pub fn knowledge_tool_access_kind(name: &str) -> StoreAccessKind {
    match name {
        "knowledge_read" | "knowledge_search" => StoreAccessKind::from_door(DoorClass::Read),
        _ => StoreAccessKind::Write,
    }
}

pub(crate) fn tools_for_preconfigured_engine(
    engine: Arc<KnowledgeEngine>,
    config: KnowledgeConfig,
) -> Vec<Func> {
    let slot = EngineSlot::with_engine(engine, config, None);
    KnowledgeEngine::tools_with(move |st, inp, acc| slot.engine_for_turn(st, inp, acc))
}

async fn run_blocking_knowledge_rpc<T, F>(f: F) -> Result<T, RpcError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| {
            RpcError::new(RpcErrorCode::InternalError, format!("knowledge worker join: {e}"))
        })?
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
}

const TRUSTED_STORES_KEY: &str = "stores";

fn parse_opt_bool(entry: &serde_json::Map<String, Value>, key: &str, default: bool) -> Option<bool> {
    match entry.get(key) {
        None | Some(Value::Null) => Some(default),
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => None,
    }
}

fn parse_entry_uid(entry: &serde_json::Map<String, Value>) -> Option<Option<&str>> {
    match entry.get("store_uid") {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(s)) => Some(Some(s.trim()).filter(|u| !u.is_empty())),
        Some(_) => None,
    }
}

/// Fail-closed check returning `true` for any shared or malformed (non-personal) turn Store scope,
/// even when `shared_execution = true`. Built on [`TrustedConfig::parse_turn_store_partition`] and
/// [`turn_store_scope_from_trusted`] so `impromptu_knowledge` stays independent of
/// `impromptu_turn`.
fn is_shared_turn_store(trusted: &BTreeMap<String, Value>) -> bool {
    let raw_scope = trusted.get(TRUSTED_TURN_STORE).filter(|v| !v.is_null());
    let host_stores = trusted.get(TRUSTED_STORES_KEY);
    if let Some(raw) = raw_scope {
        let Ok(Some(scope)) = turn_store_scope_from_trusted(trusted) else {
            return true;
        };
        let Ok(Some((alias, tier, _))) =
            TrustedConfig::parse_turn_store_partition(Some(raw), host_stores)
        else {
            return true;
        };
        if tier != TrustedConfig::TRUST_TIER_OWNER {
            return true;
        }
        if let Some(Value::Object(map)) = host_stores {
            let Some(entry) = map.get(&alias).and_then(Value::as_object) else {
                return true;
            };
            if parse_opt_bool(entry, "remote", false).is_none() {
                return true;
            }
            let Some(host_uid) = parse_entry_uid(entry) else {
                return true;
            };
            let scope_uid = Some(scope.origin_uid.trim()).filter(|u| !u.is_empty());
            if let (Some(hu), Some(su)) = (host_uid, scope_uid) {
                if hu != su {
                    return true;
                }
            }
        }
        return false;
    }

    let map = match host_stores {
        None | Some(Value::Null) => return false,
        Some(Value::Object(m)) if m.is_empty() => return false,
        Some(Value::Object(m)) => m,
        Some(_) => return true,
    };
    let Some((alias, entry_val)) = map
        .iter()
        .find(|(_, v)| v.get("primary").and_then(Value::as_bool) == Some(true))
        .or_else(|| map.iter().next())
    else {
        return false;
    };
    if !TrustedConfig::is_valid_store_alias(alias) {
        return true;
    }
    let Some(entry) = entry_val.as_object() else {
        return true;
    };
    let (Some(host_primary), Some(remote)) =
        (parse_opt_bool(entry, "primary", true), parse_opt_bool(entry, "remote", false))
    else {
        return true;
    };
    if parse_entry_uid(entry).is_none() {
        return true;
    }
    let is_personal = match entry.get("profile") {
        None | Some(Value::Null) => host_primary && !remote,
        Some(Value::String(p)) => p.trim() == "personal" && host_primary,
        Some(_) => false,
    };
    !is_personal
}

fn host_context_from_trusted(trusted: &BTreeMap<String, Value>) -> HostContext {
    HostContext {
        config_path: trusted
            .get("config_path")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from),
        role: trusted
            .get("role")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string),
        store_target: trusted
            .get("store_target")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string),
        ..HostContext::default()
    }
}

/// Self-contained `Knowledge` plugin supporting in-process tool registration (`impl Plugin`) and
/// full `core::rpc` NDJSON serving (tools, typed RPCs, and `turn.start` / `compaction.done`
/// hydration callbacks via [`plugin_builder`] / [`run_plugin_io_with_env`] / [`run_stdio_plugin`]).
///
/// Direct [`Plugin::register`] installs only the four `knowledge_*` tools; hosts integrating
/// `turn.start` / `compaction.done` in-process without `core::rpc` should call
/// [`Self::turn_start_patch_for_input`] and [`Self::compaction_done_patch_for_input`] with any
/// pending pre-start `turn_store` scope already resolved into `ctx.trusted()["turn_store"]`.
#[derive(Clone)]
pub struct Knowledge {
    engine: Arc<KnowledgeEngine>,
    slot: EngineSlot,
}

impl Knowledge {
    pub fn new(store: Arc<dyn StoreBackend>, config: KnowledgeConfig) -> Self {
        let engine = Arc::new(KnowledgeEngine::new(store, config.clone()));
        let slot = EngineSlot::with_engine(Arc::clone(&engine), config, None);
        Self { engine, slot }
    }

    pub fn with_caller(
        store: Arc<dyn StoreBackend>,
        config: KnowledgeConfig,
        caller: Caller,
    ) -> Self {
        let engine = Arc::new(KnowledgeEngine::with_caller(store, config.clone(), caller));
        let slot = EngineSlot::with_engine(Arc::clone(&engine), config, None);
        Self { engine, slot }
    }

    /// Attaches a host-injected [`PluginStoreHost`] for multi-store `turn_store` routing.
    pub fn with_store_host(mut self, host: Arc<dyn PluginStoreHost>) -> Self {
        self.slot.store_host = Some(host);
        self
    }

    /// Returns a copy configured with trusted host fallbacks (`config_path`, `role`,
    /// `store_target`) without mutating `self`.
    pub fn with_host_context(&self, host: &HostContext) -> Result<Self, String> {
        let slot = self.slot.snapshot();
        slot.apply_preconfigured_host(host)?;
        let engine = slot.require_engine()?;
        Ok(Self { engine, slot })
    }

    pub fn engine(&self) -> &Arc<KnowledgeEngine> {
        &self.engine
    }

    /// Computes the Store-partition-scoped `turn.start` [`MemoryStatePatch`] for `inp`.
    /// Callers must pass any pending pre-start `turn_store` scope resolved into
    /// `inp.ctx().trusted()["turn_store"]`.
    pub fn turn_start_patch_for_input(
        &self,
        inp: Option<&Input>,
        own_state: &MemoryTurnState,
    ) -> Result<MemoryStatePatch, String> {
        let Some((eng, part_key)) = self.slot.engine_for_event(inp)? else {
            return Ok(MemoryStatePatch::default());
        };
        eng.turn_start_memory_patch_for_partition(own_state, part_key.as_deref())
    }

    /// Computes the Store-partition-scoped `compaction.done` [`MemoryStatePatch`] for `inp`.
    /// Callers must pass any pending pre-start `turn_store` scope resolved into
    /// `inp.ctx().trusted()["turn_store"]`.
    pub fn compaction_done_patch_for_input(
        &self,
        inp: Option<&Input>,
        payload: &Value,
    ) -> Result<MemoryStatePatch, String> {
        let Some((eng, _)) = self.slot.engine_for_event(inp)? else {
            return Ok(MemoryStatePatch::default());
        };
        eng.compaction_done_patch(payload)
    }

    pub fn plugin_builder(&self) -> PluginBuilder {
        build_plugin_from_slot(self.slot.snapshot())
    }
}

impl Plugin for Knowledge {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        let host = host_context_from_trusted(&ctx.trusted());
        let configured = self.with_host_context(&host)?;
        let mut slot_tools = configured.slot;
        if slot_tools.store_host.is_none() {
            slot_tools.store_host = ctx
                .extensions
                .get::<Arc<dyn PluginStoreHost>>()
                .map(|h| Arc::clone(h.as_ref()));
        }
        for tool in KnowledgeEngine::tools_with(move |st, inp, acc| {
            slot_tools.engine_for_turn(st, inp, acc)
        }) {
            ctx.tool(tool);
        }
        Ok(())
    }
}

/// Builds the standalone `impromptu-knowledge` [`PluginBuilder`] used by `run_stdio_plugin`
/// (accessing the host's Store over the capability-gated reverse-RPC `store/bridge`).
pub fn plugin_builder() -> PluginBuilder {
    build_plugin_from_slot(EngineSlot::default())
}

fn build_plugin_from_slot(mut slot: EngineSlot) -> PluginBuilder {
    let builder = PluginBuilder::new(PLUGIN_NAME);
    let peer_slot = builder.slot().clone();
    slot.peer_slot = Some(peer_slot.clone());

    let slot_hello = slot.clone();
    let slot_reload = slot.clone();
    let slot_ev = slot.clone();
    let slot_tools = slot.clone();
    let slot_rpc_create = slot.clone();
    let slot_rpc_update = slot.clone();
    let slot_rpc_read = slot.clone();
    let slot_rpc_search = slot.clone();
    let slot_rpc_delete = slot.clone();
    let slot_rpc_dream = slot.clone();

    let enabled_slot = Arc::new(Mutex::new(true));
    let enabled_hello = Arc::clone(&enabled_slot);
    let enabled_reload = Arc::clone(&enabled_slot);
    let enabled_ev = Arc::clone(&enabled_slot);

    let turn_start_cb = CallbackDecl {
        pattern: EVENT_TURN_START.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Own,
        include_state: true,
        timeout_ms: Some(CALLBACK_TIMEOUT_TURN_START_MS),
        on_timeout: OnTimeout::FailOpen,
        ..CallbackDecl::default()
    };
    let compaction_done_cb = CallbackDecl {
        pattern: EVENT_COMPACTION_DONE.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Own,
        include_state: true,
        timeout_ms: Some(CALLBACK_TIMEOUT_COMPACTION_DONE_MS),
        on_timeout: OnTimeout::FailOpen,
        ..CallbackDecl::default()
    };

    let tools = KnowledgeEngine::tools_with(move |st, inp, acc| {
        slot_tools.engine_for_turn(st, inp, acc)
    });
    let tool_decls: Vec<_> = tools.iter().map(|f| tool_decl_from_func(f, None)).collect();
    let tool_map: Arc<BTreeMap<String, Func>> =
        Arc::new(tools.into_iter().map(|f| (f.name.clone(), f)).collect());

    builder
        .version(PLUGIN_VERSION)
        .config::<KnowledgeConfig>()
        .callbacks([turn_start_cb, compaction_done_cb])
        .tool_decls_extend(tool_decls)
        .on_tool_call(move |env, cancel| {
            let func = tool_map.get(&env.name).cloned();
            let peer_slot = peer_slot.clone();
            invoke_knowledge_tool(func, env, peer_slot, cancel)
        })
        .on_hello(move |params, reply, _| {
            let enabled = params
                .group_configs
                .get(PLUGIN_NAME)
                .is_none_or(|g| g.enabled);
            *lock_or_recover(&enabled_hello) = enabled;
            if !enabled {
                reply.events.clear();
            }
            if slot_hello.is_preconfigured() {
                slot_hello
                    .apply_preconfigured_host(&params.host)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            } else {
                slot_hello
                    .configure_from_hello(&params)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            }
            Ok(())
        })
        .on_config_reload(move |params: impromptu_core::plugin::ConfigReloadParams| {
            let slot_reload = slot_reload.clone();
            let enabled_reload = Arc::clone(&enabled_reload);
            async move {
                let raw_cfg = params.group_config(PLUGIN_NAME).unwrap_or(&params.config);
                slot_reload
                    .reload_config(raw_cfg)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let mut active_groups = Vec::new();
                let mut g = lock_or_recover(&enabled_reload);
                if let Some(entry) = params.group_configs.get(PLUGIN_NAME) {
                    *g = entry.enabled;
                }
                if *g {
                    active_groups.push(PLUGIN_NAME.to_string());
                }
                Ok(impromptu_core::plugin::ConfigReloadResult {
                    ok: true,
                    active_groups,
                    ..Default::default()
                })
            }
        })
        .on_event_handle_with_trusted(move |ev: EventParams, trusted| {
            let slot_ev = slot_ev.clone();
            let enabled_ev = Arc::clone(&enabled_ev);
            async move {
                if !*lock_or_recover(&enabled_ev)
                    || !matches!(ev.kind.as_str(), EVENT_TURN_START | EVENT_COMPACTION_DONE)
                {
                    return Ok(EventHandleResult::default());
                }
                let state = parse_memory_turn_state(&ev.kind, ev.state)?;
                let kind = ev.kind;
                let turn = ev.turn;
                let payload = ev.payload;
                let patch = tokio::task::spawn_blocking(move || {
                    let inp = (!trusted.is_empty()).then(|| {
                        let mut c = Context::new();
                        c.set_trusted_map(Arc::new(trusted));
                        Input::new(PLUGIN_NAME, Event::new(kind.clone(), Value::Null), turn)
                            .with_ctx(Arc::new(c))
                    });
                    let Some((eng, part_key)) = slot_ev.engine_for_event(inp.as_ref())? else {
                        return Ok(MemoryStatePatch::default());
                    };
                    match kind.as_str() {
                        EVENT_TURN_START => {
                            eng.turn_start_memory_patch_for_partition(&state, part_key.as_deref())
                        }
                        EVENT_COMPACTION_DONE => eng.compaction_done_patch(&payload),
                        _ => Ok(MemoryStatePatch::default()),
                    }
                })
                .await
                .map_err(|e| {
                    RpcError::new(
                        RpcErrorCode::InternalError,
                        format!("knowledge worker join: {e}"),
                    )
                })?
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                let patch_val = (!patch.is_empty())
                    .then(|| serde_json::to_value(&patch))
                    .transpose()
                    .map_err(|e| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            format!("encode memory state patch: {e}"),
                        )
                    })?;
                Ok(EventHandleResult { patch: patch_val, ..Default::default() })
            }
        })
        .rpc_method(METHOD_KNOWLEDGE_CREATE, move |req: CreateKnowledgeReq| {
            let slot = slot_rpc_create.clone();
            run_blocking_knowledge_rpc(move || {
                let eng = slot.engine_for_turn(req.store.as_deref(), None, StoreAccessKind::Write)?;
                eng.create(req)
            })
        })
        .rpc_method(METHOD_KNOWLEDGE_UPDATE, move |req: UpdateKnowledgeReq| {
            let slot = slot_rpc_update.clone();
            run_blocking_knowledge_rpc(move || {
                let eng = slot.engine_for_turn(req.store.as_deref(), None, StoreAccessKind::Write)?;
                eng.update(req)
            })
        })
        .rpc_method(METHOD_KNOWLEDGE_READ, move |req: ReadKnowledgeReq| {
            let slot = slot_rpc_read.clone();
            run_blocking_knowledge_rpc(move || {
                let eng = slot.engine_for_turn(req.store.as_deref(), None, StoreAccessKind::Read)?;
                eng.read(req)
            })
        })
        .rpc_method(METHOD_KNOWLEDGE_SEARCH, move |req: SearchKnowledgeReq| {
            let slot = slot_rpc_search.clone();
            run_blocking_knowledge_rpc(move || {
                let eng = slot.engine_for_turn(req.store.as_deref(), None, StoreAccessKind::Read)?;
                eng.search(req)
            })
        })
        .rpc_method(METHOD_KNOWLEDGE_DELETE, move |req: DeleteKnowledgeReq| {
            let slot = slot_rpc_delete.clone();
            run_blocking_knowledge_rpc(move || {
                let (eng, _) = slot.require_primary_host_write_engine()?;
                let id = KnowledgeId::parse(&req.id)?.as_str().to_string();
                eng.delete(req)?;
                Ok(DeleteKnowledgeResp { ok: true, id })
            })
        })
        .rpc_method(METHOD_KNOWLEDGE_DREAM_CONSOLIDATE, move |req: DreamConsolidateReq| {
            let slot = slot_rpc_dream.clone();
            run_blocking_knowledge_rpc(move || {
                let (eng, primary_alias) = slot.require_primary_host_write_engine()?;
                validate_dream_observations_for_primary(&req, &primary_alias)?;
                eng.consolidate_dream(req)
            })
        })
}

fn parse_memory_turn_state(kind: &str, state: Option<Value>) -> Result<MemoryTurnState, RpcError> {
    let raw = state.ok_or_else(|| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!(
                "{PLUGIN_NAME} '{kind}' callback requires include_state = true (missing state)"
            ),
        )
    })?;
    serde_json::from_value::<MemoryTurnState>(raw).map_err(|e| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!("{PLUGIN_NAME} '{kind}' callback received invalid agent State: {e}"),
        )
    })
}

async fn invoke_knowledge_tool(
    func: Option<Func>,
    env: ToolCallEnvelope,
    peer_slot: PluginPeerSlot,
    cancel: CancellationToken,
) -> Result<ToolCallResult, RpcError> {
    let Some(func) = func else {
        return Err(RpcError::new(
            RpcErrorCode::MethodNotFound,
            format!("{PLUGIN_NAME}: unknown tool '{}'", env.name),
        ));
    };
    let mut inp = Input::new(env.name, Event::new("tool.call", env.args), env.turn);
    if !env.trusted.is_empty() {
        let mut ctx = Context::default();
        ctx.cancel = cancel;
        ctx.set_trusted_map(Arc::new(env.trusted));
        inp = inp.with_ctx(Arc::new(ctx));
    }
    let state_fn: StateFn = Arc::new(move |key: String| {
        let peer_slot = peer_slot.clone();
        Box::pin(async move { peer_slot.state_get(key).await.map_err(|e| e.message) })
    });
    let out = func
        .invoke(inp, Some(state_fn))
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    let parts = out.parts();
    let text = match &out.value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    };
    Ok(ToolCallResult { text, parts, state_patch: out.state_patch })
}

pub fn knowledge_plugin_methods() -> Vec<MethodSpec> {
    let core_methods = core_contract_methods();
    let mut specs: Vec<MethodSpec> = [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_CONFIG_RELOAD,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        METHOD_EVENT_HANDLE,
        RPC_METHODS_METHOD,
        RPC_CANCEL_METHOD,
    ]
    .into_iter()
    .map(|m| {
        find_contract_method(&core_methods, m)
            .cloned()
            .unwrap_or_else(|| panic!("missing contract method spec: {m}"))
    })
    .collect();
    specs.extend([
        MethodSpec::rpc::<CreateKnowledgeReq, KnowledgeRecord>(METHOD_KNOWLEDGE_CREATE),
        MethodSpec::rpc::<UpdateKnowledgeReq, KnowledgeRecord>(METHOD_KNOWLEDGE_UPDATE),
        MethodSpec::rpc::<ReadKnowledgeReq, KnowledgeReadResult>(METHOD_KNOWLEDGE_READ),
        MethodSpec::rpc::<SearchKnowledgeReq, SearchResultPage>(METHOD_KNOWLEDGE_SEARCH),
        MethodSpec::rpc::<DeleteKnowledgeReq, DeleteKnowledgeResp>(METHOD_KNOWLEDGE_DELETE),
        MethodSpec::rpc::<DreamConsolidateReq, DreamConsolidateReport>(
            METHOD_KNOWLEDGE_DREAM_CONSOLIDATE,
        ),
    ]);
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}

pub fn knowledge_host_methods() -> Vec<MethodSpec> {
    Vec::new()
}

pub fn methods() -> Vec<MethodSpec> {
    let mut out = knowledge_plugin_methods();
    for spec in knowledge_host_methods() {
        if !out.iter().any(|existing| existing.method == spec.method) {
            out.push(spec);
        }
    }
    out
}

fn absolutize_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().map(|c| c.join(&p)).unwrap_or(p)
    }
}

fn resolve_bare_plugin_exe(prog: &str) -> Option<PathBuf> {
    if prog.contains('/') || prog.contains('\\') {
        return None;
    }
    let has_ext = Path::new(prog).extension().is_some();
    let check_dir = |dir: &Path| -> Option<PathBuf> {
        #[cfg(windows)]
        if !has_ext {
            let exe = dir.join(format!("{prog}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
        let _ = has_ext;
        let p = dir.join(prog);
        p.is_file().then_some(p)
    };
    if let Some(dir) =
        std::env::var_os(impromptu_core::plugin::PLUGIN_BIN_DIR_ENV).filter(|v| !v.is_empty())
    {
        if let Some(p) = check_dir(Path::new(&dir)) {
            return Some(p);
        }
    }
    let cur = std::env::current_exe().ok();
    let exe_dir = cur.as_deref().and_then(Path::parent);
    let deps_parent = exe_dir
        .filter(|d| d.file_name().is_some_and(|n| n == "deps"))
        .and_then(Path::parent);
    for dir in [exe_dir, deps_parent].into_iter().flatten() {
        if let Some(p) = check_dir(dir) {
            return Some(p);
        }
    }
    if let Some(tdir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        for profile in ["debug", "release"] {
            if let Some(p) = check_dir(&Path::new(&tdir).join(profile)) {
                return Some(p);
            }
        }
    }
    for key in ["TEST_BINARY", "CARGO_MANIFEST_DIR"] {
        if let Some(val) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            let mut cur = Path::new(&val);
            for _ in 0..5 {
                let Some(dir) = cur.parent() else { break };
                for profile in ["target/debug", "target/release"] {
                    if let Some(p) = check_dir(&dir.join(profile)) {
                        return Some(p);
                    }
                }
                cur = dir;
            }
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR").filter(|v| !v.is_empty()) {
        let base = match std::env::var_os("TEST_WORKSPACE").filter(|v| !v.is_empty()) {
            Some(w) => Path::new(&srcdir).join(w),
            None => PathBuf::from(&srcdir),
        };
        let mut seeds = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            seeds.push(exe);
        }
        if let Some(tb) = std::env::var_os("TEST_BINARY").filter(|v| !v.is_empty()) {
            let p = Path::new(&tb);
            seeds.push(if p.is_absolute() { p.to_path_buf() } else { base.join(p) });
        }
        let mut roots = Vec::new();
        for seed in seeds {
            for anc in seed.ancestors() {
                if !anc.starts_with(&base) || anc == base {
                    continue;
                }
                for rel in ["state", "agent", "packages", "plugins", "ui"] {
                    let direct = anc.join(rel);
                    if direct.is_dir() && !roots.contains(&direct) {
                        roots.push(direct);
                    }
                    if let Ok(subs) = std::fs::read_dir(anc) {
                        for sub in subs.flatten() {
                            let nested = sub.path().join(rel);
                            if nested.is_dir() && !roots.contains(&nested) {
                                roots.push(nested);
                            }
                        }
                    }
                }
            }
        }
        for root in roots {
            if let Some(p) = check_dir(&root) {
                return Some(p);
            }
            if let Ok(rd) = std::fs::read_dir(root) {
                for ent in rd.flatten() {
                    if ent.path().is_dir() {
                        if let Some(p) = check_dir(&ent.path()) {
                            return Some(p);
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn find_knowledge_bin() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("IMP_KNOWLEDGE_BIN") {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(absolutize_path(p));
        }
    }
    if let Some(p) = std::env::var_os("CARGO_BIN_EXE_impromptu-knowledge") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(absolutize_path(pb));
        }
    }
    resolve_bare_plugin_exe(KNOWLEDGE_BIN_NAME)
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder().serve_io(reader, writer).await
}

pub async fn run_plugin_io_with_env<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    build_plugin_from_slot(EngineSlot::with_env(env))
        .serve_io(reader, writer)
        .await
}

/// Runs the `knowledge` JSON-RPC plugin over `(reader, writer)` with a host-injected
/// [`PluginStoreHost`] for in-process Store opening and multi-store `turn_store` routing.
pub async fn run_plugin_io_with_env_and_host<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
    host: Arc<dyn PluginStoreHost>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let mut slot = EngineSlot::with_env(env);
    slot.store_host = Some(host);
    build_plugin_from_slot(slot).serve_io(reader, writer).await
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    plugin_builder().serve_stdio().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn is_shared_turn_store_matches_turn_classifier_fail_closed() {
        let exact_cases: Vec<(&str, Value)> = vec![
            ("empty", json!({})),
            ("null_both", json!({ "turn_store": null, "stores": null })),
            ("empty_stores_no_scope", json!({ "stores": {} })),
            ("malformed_stores_int", json!({ "stores": 42 })),
            ("malformed_turn_store_str", json!({ "turn_store": "bad" })),
            (
                "personal_scope_no_stores",
                json!({ "turn_store": { "origin_alias": "personal", "origin_profile": "personal" } }),
            ),
            (
                "personal_remote_scope_no_stores",
                json!({ "turn_store": { "origin_alias": "personal", "origin_profile": "personal", "origin_remote": true } }),
            ),
            (
                "shared_scope_no_stores",
                json!({ "turn_store": { "origin_alias": "team-a", "origin_profile": "shared" } }),
            ),
            (
                "missing_profile_scope",
                json!({ "turn_store": { "origin_alias": "personal" } }),
            ),
            (
                "invalid_profile_scope",
                json!({ "turn_store": { "origin_alias": "personal", "origin_profile": "bogus" } }),
            ),
            (
                "whitespace_alias_scope",
                json!({ "turn_store": { "origin_alias": " personal ", "origin_profile": "personal" } }),
            ),
            (
                "scope_against_empty_stores",
                json!({
                    "turn_store": { "origin_alias": "personal", "origin_profile": "personal" },
                    "stores": {}
                }),
            ),
            (
                "personal_primary_with_matching_uid",
                json!({
                    "turn_store": { "origin_alias": "personal", "origin_profile": "personal", "origin_uid": "uid-1" },
                    "stores": { "personal": { "primary": true, "profile": "personal", "store_uid": "uid-1", "remote": true } }
                }),
            ),
            (
                "personal_primary_uid_mismatch",
                json!({
                    "turn_store": { "origin_alias": "personal", "origin_profile": "personal", "origin_uid": "uid-2" },
                    "stores": { "personal": { "primary": true, "profile": "personal", "store_uid": "uid-1" } }
                }),
            ),
            (
                "personal_primary_bad_remote_type",
                json!({
                    "turn_store": { "origin_alias": "personal", "origin_profile": "personal" },
                    "stores": { "personal": { "primary": true, "profile": "personal", "remote": "yes" } }
                }),
            ),
            (
                "personal_primary_bad_uid_type",
                json!({
                    "turn_store": { "origin_alias": "personal", "origin_profile": "personal" },
                    "stores": { "personal": { "primary": true, "profile": "personal", "store_uid": 7 } }
                }),
            ),
            (
                "personal_scope_on_shared_host_entry",
                json!({
                    "turn_store": { "origin_alias": "personal", "origin_profile": "personal" },
                    "stores": { "personal": { "primary": true, "profile": "shared", "shared_execution": true } }
                }),
            ),
            (
                "personal_scope_on_secondary_entry",
                json!({
                    "turn_store": { "origin_alias": "sec", "origin_profile": "personal" },
                    "stores": {
                        "personal": { "primary": true, "profile": "personal" },
                        "sec": { "primary": false, "profile": "personal" }
                    }
                }),
            ),
            (
                "shared_scope_with_shared_execution",
                json!({
                    "turn_store": { "origin_alias": "team-a", "origin_profile": "shared" },
                    "stores": { "team-a": { "primary": true, "profile": "shared", "shared_execution": true } }
                }),
            ),
            (
                "unscoped_local_primary_default_profile",
                json!({ "stores": { "personal": { "primary": true } } }),
            ),
            (
                "unscoped_remote_primary_default_profile",
                json!({ "stores": { "personal": { "primary": true, "remote": true } } }),
            ),
            (
                "unscoped_remote_primary_explicit_personal",
                json!({ "stores": { "personal": { "primary": true, "remote": true, "profile": "personal" } } }),
            ),
            (
                "unscoped_shared_primary",
                json!({ "stores": { "team": { "primary": true, "profile": "shared" } } }),
            ),
            (
                "unscoped_primary_false",
                json!({ "stores": { "personal": { "primary": false, "profile": "personal" } } }),
            ),
            (
                "unscoped_primary_bad_alias",
                json!({ "stores": { "bad/alias": { "primary": true, "profile": "personal" } } }),
            ),
            (
                "unscoped_primary_bad_uid",
                json!({ "stores": { "personal": { "primary": true, "profile": "personal", "store_uid": [] } } }),
            ),
            (
                "unscoped_primary_bad_profile",
                json!({ "stores": { "personal": { "primary": true, "profile": "unknown" } } }),
            ),
            (
                "malformed_partition_key_type",
                json!({ "turn_store": { "origin_alias": "personal", "origin_profile": "personal", "partition_key": 99 } }),
            ),
        ];

        for (name, raw) in exact_cases {
            let map: BTreeMap<String, Value> = serde_json::from_value(raw).unwrap();
            let expected = impromptu_core::tool::classify_turn_store_trust(&map).is_shared();
            let actual = is_shared_turn_store(&map);
            assert_eq!(actual, expected, "case '{name}' diverged from classify_turn_store_trust");
        }

        // `TrustedConfig::parse_turn_store_partition` also rejects malformed sibling entries and
        // invalid `acl_hash`; verify `is_shared_turn_store` is strictly fail-closed there.
        for (name, raw) in [
            (
                "malformed_sibling_store",
                json!({
                    "turn_store": { "origin_alias": "personal", "origin_profile": "personal" },
                    "stores": {
                        "personal": { "primary": true, "profile": "personal" },
                        "other": "broken"
                    }
                }),
            ),
            (
                "invalid_acl_hash",
                json!({
                    "turn_store": { "origin_alias": "personal", "origin_profile": "personal", "acl_hash": "../bad" }
                }),
            ),
        ] {
            let map: BTreeMap<String, Value> = serde_json::from_value(raw).unwrap();
            assert!(is_shared_turn_store(&map), "case '{name}' must fail closed");
        }
    }

    #[test]
    fn memory_state_patch_and_turn_state_wire_roundtrip_with_turn() {
        let mut patch = MemoryStatePatch {
            append_system: Some("## Shared Swarm Decisions\n- Rule 1".into()),
            append_messages: vec![impromptu_core::agent::Message::user("delta")],
            plugin_state_patch: BTreeMap::from([(
                STATE_INJECTED_DECISIONS.to_string(),
                json!(["kn-1@1"]),
            )]),
        };
        let wire = serde_json::to_value(&patch).unwrap();
        assert_eq!(
            wire,
            json!({
                "append_system": "## Shared Swarm Decisions\n- Rule 1",
                "append_messages": [{ "role": "user", "content": "delta" }],
                "plugin_state_patch": {
                    STATE_INJECTED_DECISIONS: ["kn-1@1"],
                },
            })
        );
        let roundtripped: MemoryStatePatch = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(roundtripped, patch);
        assert_eq!(serde_json::to_value(&roundtripped).unwrap(), wire);

        let mut mem_state = MemoryTurnState { system_prompt: "BASE".into(), ..Default::default() };
        mem_state.apply_patch(patch.clone());
        assert_eq!(mem_state.system_prompt, "BASE\n## Shared Swarm Decisions\n- Rule 1");
        assert_eq!(
            mem_state.plugin_state,
            BTreeMap::from([(STATE_INJECTED_DECISIONS.to_string(), json!(["kn-1@1"]))])
        );
        assert_eq!(mem_state.messages, vec![impromptu_core::agent::Message::user("delta")]);

        let mut empty_state = MemoryTurnState { system_prompt: "   ".into(), ..Default::default() };
        empty_state.apply_patch(MemoryStatePatch {
            append_system: Some("  \nFIRST\n  ".into()),
            ..Default::default()
        });
        assert_eq!(empty_state.system_prompt, "FIRST");

        // Unrelated host turn-state fields (e.g. `turns`, `tool_specs`, `tainted`) are ignored.
        let decoded = parse_memory_turn_state(
            EVENT_TURN_START,
            Some(json!({
                "system_prompt": "BASE\n## Shared Swarm Decisions\n- Rule 1",
                "messages": [{ "role": "user", "content": "delta" }],
                "plugin_state": { STATE_INJECTED_DECISIONS: ["kn-1@1"] },
                "tool_specs": [],
                "turns": 1,
                "tainted": false,
            })),
        )
        .unwrap();
        assert_eq!(decoded, mem_state);

        patch = MemoryStatePatch::default();
        assert!(patch.is_empty());
        assert_eq!(serde_json::to_value(&patch).unwrap(), json!({}));
        assert_eq!(
            parse_memory_turn_state(EVENT_TURN_START, None).unwrap_err().error_code(),
            Some(RpcErrorCode::InvalidParams)
        );
        assert_eq!(
            parse_memory_turn_state(EVENT_TURN_START, Some(json!("not-an-object")))
                .unwrap_err()
                .error_code(),
            Some(RpcErrorCode::InvalidParams)
        );
    }
}
