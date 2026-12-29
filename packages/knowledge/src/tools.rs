//! Typed domain contracts, `Store`-backed versioned CRUD (`<= 20` revisions, CAS updates,
//! `StoreBlob` verification), `turn.start` shared-decision injection, and LLM tools.

use crate::index::{
    is_node_owner_only, IndexedKnowledge, KnowledgeIndex, SearchFilter, SearchResultPage,
    ARTIFACT_NODE_KIND, ARTIFACT_VERSION_NODE_KIND, DEFAULT_SEARCH_LIMIT, MAX_SEARCH_LIMIT,
    VISIBILITY_BOARD_TAG, VISIBILITY_OWNER_ONLY_TAG,
};
pub use crate::memory::{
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
use crate::memory::{
    build_compaction_done_patch, build_turn_start_patch, effective_expires_at_ms_for_parts,
    is_privileged_provenance_tag, is_reserved_user_tag, MemoryContext,
};
use impromptu_core::pkg::runtime::{parse_config_str, ConfigFormat};
use impromptu_core::state::{
    canonical_human_principal, is_human_principal, is_known_node_kind_tag, is_multi_user_backend,
    is_store_principal, normalize_tag, normalize_tags, resolve_store_members_caller_auth,
    validate_store_relative_path, Caller, CommitError, CommitOp, CommitPrivilege, CommitProvenance,
    Node, NodeQuery, Precondition, StoreAccessKind, StoreBackend, StoreBackendExt,
    DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR, TOPIC_TAG_PREFIX,
};
use impromptu_core::tool::{DoorClass, FuncToolExt};
use impromptu_core::{lock_or_recover, Func, Input, Output};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

pub const MAX_BODY_BYTES: usize = 256 * 1024;
pub const MAX_TITLE_CHARS: usize = 512;
pub const MAX_SUMMARY_CHARS: usize = 1024;

pub(crate) fn load_config_json(path: &Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Value::Object(serde_json::Map::new()));
        }
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    let fmt = ConfigFormat::from_path(path);
    parse_config_str(Some(fmt.as_str()), &raw).map_err(|err| {
        for prefix in ["invalid TOML: ", "invalid JSON5: "] {
            if let Some(rest) = err.strip_prefix(prefix) {
                let kind = prefix.trim_end_matches(": ");
                return format!("{kind} in {}: {rest}", path.display());
            }
        }
        if err == "config root must be a table/object" {
            return format!("config root in {} must be a table/object", path.display());
        }
        format!("{}: {err}", path.display())
    })
}

pub const MAX_REVISIONS: usize = 20;
pub const DEFAULT_READ_MAX_CHARS: usize = 4000;
pub const MAX_READ_MAX_CHARS: usize = 64_000;

const BLOB_DIR_PREFIX: &str = "blobs";
const BLOB_NODE_PREFIX: &str = "blob:";
const BLOB_REF_TAG: &str = "blob_ref";

/// Supported `kind` values for `Knowledge` items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeKind {
    Doc,
    Report,
    Plot,
    Dataset,
    Snapshot,
    Decision,
    Runbook,
    Note,
    Artifact,
}

impl KnowledgeKind {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "doc" => Ok(Self::Doc),
            "report" => Ok(Self::Report),
            "plot" => Ok(Self::Plot),
            "dataset" => Ok(Self::Dataset),
            "snapshot" => Ok(Self::Snapshot),
            "decision" => Ok(Self::Decision),
            "runbook" => Ok(Self::Runbook),
            "note" => Ok(Self::Note),
            "artifact" => Ok(Self::Artifact),
            other => Err(format!(
                "invalid knowledge kind '{other}': expected one of doc, report, plot, dataset, snapshot, decision, runbook, note, artifact"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Doc => "doc",
            Self::Report => "report",
            Self::Plot => "plot",
            Self::Dataset => "dataset",
            Self::Snapshot => "snapshot",
            Self::Decision => "decision",
            Self::Runbook => "runbook",
            Self::Note => "note",
            Self::Artifact => "artifact",
        }
    }
}

/// Supported `format` values for `Knowledge` items.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum KnowledgeFormat {
    #[default]
    Markdown,
    PlotJson,
    Html,
    Json,
    Text,
}

impl KnowledgeFormat {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "markdown" | "md" => Ok(Self::Markdown),
            "plot-json" | "plot_json" | "plot" => Ok(Self::PlotJson),
            "html" => Ok(Self::Html),
            "json" => Ok(Self::Json),
            "text" | "plain" => Ok(Self::Text),
            other => Err(format!(
                "invalid knowledge format '{other}': expected markdown, plot-json, html, json, or text"
            )),
        }
    }

    pub const fn default_for(kind: KnowledgeKind) -> Self {
        match kind {
            KnowledgeKind::Plot => Self::PlotJson,
            KnowledgeKind::Dataset | KnowledgeKind::Snapshot => Self::Json,
            _ => Self::Markdown,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::PlotJson => "plot-json",
            Self::Html => "html",
            Self::Json => "json",
            Self::Text => "text",
        }
    }
}

/// Validated artifact identifier (`kn-NNNNNN` or `[A-Za-z0-9_-]{1..64}`; accepts `aux://` prefix).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct KnowledgeId(String);

impl KnowledgeId {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let stripped = raw.trim().strip_prefix("aux://").unwrap_or(raw.trim());
        if stripped.is_empty() || stripped.len() > 64 {
            return Err(format!("invalid knowledge id '{raw}': expected 1..=64 chars"));
        }
        if !stripped
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(format!(
                "invalid knowledge id '{raw}': expected [A-Za-z0-9_-]{{1..64}}"
            ));
        }
        Ok(Self(stripped.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn aux_ref(&self) -> String {
        format!("aux://{}", self.0)
    }

    pub fn rev_node_id(&self, version: u64) -> String {
        format!("{}:v{version}", self.0)
    }
}

/// Validated visibility/routing scope (`shared`, `board`, or `<agent>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct KnowledgeScope(String);

impl KnowledgeScope {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim().to_ascii_lowercase();
        if s.is_empty() || s.len() > 64 {
            return Err(format!("invalid scope '{raw}': must be 1..=64 chars"));
        }
        if !s
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-' | b':'))
        {
            return Err(format!("invalid scope '{raw}': disallowed characters"));
        }
        Ok(Self(s))
    }

    pub fn default_for(kind: KnowledgeKind) -> Self {
        match kind {
            KnowledgeKind::Decision => Self("shared".to_string()),
            _ => Self("board".to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct KnowledgeLinks {
    pub threads: Vec<String>,
    pub tasks: Vec<String>,
    pub cls: Vec<String>,
    pub blobs: Vec<String>,
    pub goals: Vec<String>,
}

impl KnowledgeLinks {
    pub fn validate_and_normalize(&self) -> Result<Self, String> {
        let norm_vec = |xs: &[String]| -> Vec<String> {
            let mut seen = BTreeSet::new();
            let mut out = Vec::new();
            for x in xs {
                let t = x.trim();
                if !t.is_empty() && seen.insert(t.to_string()) {
                    out.push(t.to_string());
                }
            }
            out
        };
        let blobs = norm_vec(&self.blobs)
            .into_iter()
            .map(|b| validate_sha256_hex(&b))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            threads: norm_vec(&self.threads),
            tasks: norm_vec(&self.tasks),
            cls: norm_vec(&self.cls),
            blobs,
            goals: norm_vec(&self.goals),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct KnowledgeRevisionMeta {
    pub version: u64,
    pub title: String,
    pub summary: String,
    pub format: String,
    pub author: String,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub body_len: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct KnowledgeHeader {
    pub id: String,
    pub aux_ref: String,
    pub kind: String,
    pub format: String,
    pub scope: String,
    pub title: String,
    pub summary: String,
    pub version: u64,
    pub node_version: u64,
    pub author: String,
    pub tags: Vec<String>,
    pub links: KnowledgeLinks,
    pub blob_id: Option<String>,
    pub user_facing: bool,
    pub created_ms: i64,
    pub updated_ms: i64,
    #[serde(default)]
    pub expires_at_ms: Option<i64>,
    #[serde(default)]
    pub expired: bool,
    pub revisions: Vec<KnowledgeRevisionMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct KnowledgeRecord {
    #[serde(flatten)]
    pub header: KnowledgeHeader,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct KnowledgeReadResult {
    #[serde(flatten)]
    pub header: KnowledgeHeader,
    pub requested_version: u64,
    pub body: String,
    pub offset_chars: usize,
    pub max_chars: usize,
    pub total_chars: usize,
    pub has_more: bool,
    pub next_offset_chars: Option<usize>,
}

/// Plugin runtime configuration parsed from `[plugins.knowledge]` / `HelloParams.config`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct KnowledgeConfig {
    pub default_author: Option<String>,
    pub inject_shared_decisions: bool,
    pub max_decisions_injected: usize,
    /// Trusted instruction-provenance mode (`single_user` or `multi_user`), falling back to
    /// `[plugins.rbac.tenancy]` in the host config when unset.
    pub provenance_mode: Option<ProvenanceMode>,
    /// Trusted human owner principals (`human:<id>` or `<id>`) authorized for directives and
    /// `visibility:owner_only` knowledge items.
    pub owners: Vec<String>,
    /// Trusted fallback agent role used for K4 KB role caps when `HelloParams.host.role` is unset.
    pub role: Option<String>,
    /// Trusted agent profile/specialty tags used for K4 KB tag matching (merged with the caller's
    /// Store agent node tags when present).
    pub agent_tags: Vec<String>,
    /// Explicit K4 Knowledge Base byte budget (`0..=MAX_KB_BUDGET_BYTES`) for hydrating profiles.
    /// When unset, defaults to `0` under `pull_only`, `16384` for `coordinator`/`lead`, and `8192`
    /// otherwise (`pull_only` always enforces `0`).
    pub kb_budget_bytes: Option<usize>,
    /// Explicit memory hydration profile. When unset, defaults to `pull_only` for
    /// `worker`/`reviewer` roles and non-fork `ephemeral` agents, `coordinator` for `lead`, and
    /// `default` for `cos` and other standing agents.
    pub hydration_profile: Option<HydrationProfile>,
}

impl Default for KnowledgeConfig {
    fn default() -> Self {
        Self {
            default_author: None,
            inject_shared_decisions: true,
            max_decisions_injected: MAX_DECISIONS_INJECTED,
            provenance_mode: None,
            owners: Vec::new(),
            role: None,
            agent_tags: Vec::new(),
            kb_budget_bytes: None,
            hydration_profile: None,
        }
    }
}

impl KnowledgeConfig {
    pub fn from_plugin_value(val: &Value) -> Result<Self, String> {
        if val.is_null() {
            return Ok(Self::default());
        }
        let cfg: Self = serde_json::from_value(val.clone())
            .map_err(|e| format!("invalid knowledge config: {e}"))?;
        cfg.validated()
    }

    pub fn validated(mut self) -> Result<Self, String> {
        let mut seen = BTreeSet::new();
        let mut norm_owners = Vec::with_capacity(self.owners.len());
        for raw in &self.owners {
            let canon = canonical_human_principal(raw)
                .map_err(|e| format!("invalid knowledge config owner '{raw}': {e}"))?;
            if seen.insert(canon.clone()) {
                norm_owners.push(canon);
            }
        }
        if self.provenance_mode == Some(ProvenanceMode::SingleUser) && norm_owners.len() > 1 {
            return Err(format!(
                "invalid knowledge config: provenance_mode 'single_user' allows at most 1 owner (got {})",
                norm_owners.len()
            ));
        }
        self.owners = norm_owners;
        self.role = match self.role.take() {
            Some(raw) => Some(validate_trusted_role(&raw)?),
            None => None,
        };
        if !self.agent_tags.is_empty() {
            self.agent_tags = normalize_tags(&self.agent_tags)
                .map_err(|e| format!("invalid knowledge config agent_tags: {e}"))?;
        }
        if let Some(budget) = self.kb_budget_bytes {
            if budget > MAX_KB_BUDGET_BYTES {
                return Err(format!(
                    "invalid knowledge config kb_budget_bytes {budget}: must be <= {MAX_KB_BUDGET_BYTES}"
                ));
            }
        }
        Ok(self)
    }
}

pub(crate) fn validate_trusted_role(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let bare = trimmed.strip_prefix("role:").unwrap_or(&trimmed);
    if bare.is_empty() || bare.len() > 123 {
        return Err(format!("invalid knowledge config role '{raw}': expected 1..=123 chars"));
    }
    if bare.contains('/')
        && bare.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(format!(
            "invalid knowledge config role '{raw}': empty or traversal '/' segment"
        ));
    }
    if !bare
        .bytes()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-' | b':' | b'/'))
    {
        return Err(format!(
            "invalid knowledge config role '{raw}': disallowed characters"
        ));
    }
    Ok(bare.to_string())
}

/// Loads optional trusted `(ProvenanceMode, owners)` from `[plugins.rbac.tenancy]` (including
/// store-scoped `[stores.<alias>.plugins.rbac.tenancy]`) in `config_path`.
pub(crate) fn load_trusted_tenancy(
    config_path: &Path,
    store_alias: Option<&str>,
) -> Result<Option<(ProvenanceMode, Vec<String>)>, String> {
    load_trusted_tenancy_inner(config_path, store_alias, true)
}

/// Loads optional trusted `(ProvenanceMode, owners)` strictly from
/// `[stores.<alias>.plugins.rbac.tenancy]`, never inheriting global/primary `[plugins.rbac.tenancy]`.
pub(crate) fn load_store_scoped_tenancy(
    config_path: &Path,
    store_alias: &str,
) -> Result<Option<(ProvenanceMode, Vec<String>)>, String> {
    load_trusted_tenancy_inner(config_path, Some(store_alias), false)
}

fn load_trusted_tenancy_inner(
    config_path: &Path,
    store_alias: Option<&str>,
    allow_global: bool,
) -> Result<Option<(ProvenanceMode, Vec<String>)>, String> {
    if !config_path.exists() {
        return Ok(None);
    }
    let root = load_config_json(config_path)?;
    let scoped_root;
    let root_obj = if allow_global {
        root.as_object()
    } else {
        scoped_root = root.as_object().map(|obj| {
            let mut filtered = obj.clone();
            if let Some(plugins_obj) = filtered.get("plugins").and_then(Value::as_object) {
                let mut only_disabled = serde_json::Map::new();
                if let Some(disabled) = plugins_obj.get("disabled") {
                    only_disabled.insert("disabled".into(), disabled.clone());
                }
                filtered.insert("plugins".into(), Value::Object(only_disabled));
            }
            filtered
        });
        scoped_root.as_ref()
    };
    let entry = impromptu_core::plugin::resolve_named_plugin_group(
        root_obj,
        "store",
        "rbac",
        true,
        None,
        store_alias,
    )?;
    if !entry.enabled || entry.config.is_null() {
        return Ok(None);
    }
    let Some(tenancy) = entry.config.get("tenancy").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let obj = tenancy.as_object().ok_or_else(|| {
        format!(
            "invalid [plugins.rbac.tenancy] in {}: expected table",
            config_path.display()
        )
    })?;
    match obj.get("mode").and_then(Value::as_str) {
        Some("single_user") => {
            let owner_raw = obj.get("owner").and_then(Value::as_str).ok_or_else(|| {
                format!(
                    "invalid [plugins.rbac.tenancy] in {}: single_user requires string 'owner'",
                    config_path.display()
                )
            })?;
            let owner = canonical_human_principal(owner_raw).map_err(|e| {
                format!(
                    "invalid [plugins.rbac.tenancy].owner in {}: {e}",
                    config_path.display()
                )
            })?;
            Ok(Some((ProvenanceMode::SingleUser, vec![owner])))
        }
        Some("multi_user") => {
            let arr = obj.get("owners").and_then(Value::as_array).ok_or_else(|| {
                format!(
                    "invalid [plugins.rbac.tenancy] in {}: multi_user requires array 'owners'",
                    config_path.display()
                )
            })?;
            let mut seen = BTreeSet::new();
            let mut owners = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    format!(
                        "invalid [plugins.rbac.tenancy].owners in {}: expected strings",
                        config_path.display()
                    )
                })?;
                let canon = canonical_human_principal(s).map_err(|e| {
                    format!(
                        "invalid [plugins.rbac.tenancy].owners in {}: {e}",
                        config_path.display()
                    )
                })?;
                if seen.insert(canon.clone()) {
                    owners.push(canon);
                }
            }
            Ok(Some((ProvenanceMode::MultiUser, owners)))
        }
        Some(other) => Err(format!(
            "invalid [plugins.rbac.tenancy].mode '{other}' in {}: expected 'single_user' or 'multi_user'",
            config_path.display()
        )),
        None => Err(format!(
            "invalid [plugins.rbac.tenancy] in {}: missing 'mode'",
            config_path.display()
        )),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct CreateKnowledgeReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    pub title: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub body: Option<Value>,
    #[serde(default)]
    pub body_from_blob: Option<String>,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub links: Option<KnowledgeLinks>,
    #[serde(default)]
    pub blob_id: Option<String>,
    #[serde(default)]
    pub user_facing: Option<bool>,
    #[serde(default)]
    pub expires_at_ms: Option<i64>,
    #[serde(default)]
    pub author: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct UpdateKnowledgeReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub id: String,
    #[serde(default)]
    pub expected_version: Option<u64>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub body: Option<Value>,
    #[serde(default)]
    pub body_from_blob: Option<String>,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub links: Option<KnowledgeLinks>,
    #[serde(default)]
    pub blob_id: Option<String>,
    #[serde(default)]
    pub user_facing: Option<bool>,
    #[serde(default)]
    pub expires_at_ms: Option<i64>,
    #[serde(default)]
    pub clear_expires_at: Option<bool>,
    #[serde(default)]
    pub author: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ReadKnowledgeReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub id: String,
    #[serde(default)]
    pub version: Option<u64>,
    #[serde(default)]
    pub offset_chars: Option<usize>,
    #[serde(default)]
    pub max_chars: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SearchKnowledgeReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub query: Option<String>,
    pub kind: Option<String>,
    pub tag: Option<String>,
    pub scope: Option<String>,
    pub author: Option<String>,
    #[serde(alias = "since_ms")]
    pub since: Option<Value>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteKnowledgeReq {
    pub id: String,
    #[serde(default)]
    pub expected_version: Option<u64>,
    #[serde(default)]
    pub author: Option<String>,
}

const REVOKED_NODE_TAGS: [&str; 4] =
    ["disabled", "status:suspended", "role:revoked", "rbac:denied"];

fn node_is_revoked(node: &Node) -> bool {
    !node.deleted && REVOKED_NODE_TAGS.iter().any(|t| node.has_tag(t))
}

/// Core Store-backed `Knowledge` engine shared by `PluginBuilder` tools, RPCs, and `turn.start`.
pub struct KnowledgeEngine {
    store: Arc<dyn StoreBackend>,
    pub(crate) index: Mutex<KnowledgeIndex>,
    config: KnowledgeConfig,
    caller: Caller,
    /// Optional capability-scoped Store commit identity (`agent:plugin.knowledge`) used when the
    /// standalone OOP plugin accesses the host's Store over the reverse-RPC `store/*` bridge.
    bridge_commit_caller: Option<Caller>,
}

impl KnowledgeEngine {
    pub fn new(store: Arc<dyn StoreBackend>, config: KnowledgeConfig) -> Self {
        Self::with_caller(store, config, Caller::default())
    }

    pub fn with_caller(
        store: Arc<dyn StoreBackend>,
        config: KnowledgeConfig,
        caller: Caller,
    ) -> Self {
        Self::with_optional_bridge_caller(store, config, caller, None)
    }

    pub(crate) fn with_optional_bridge_caller(
        store: Arc<dyn StoreBackend>,
        config: KnowledgeConfig,
        caller: Caller,
        bridge_commit_caller: Option<Caller>,
    ) -> Self {
        Self {
            store,
            index: Mutex::new(KnowledgeIndex::new()),
            config,
            caller,
            bridge_commit_caller,
        }
    }

    pub fn store(&self) -> &dyn StoreBackend {
        self.store.as_ref()
    }

    pub(crate) fn store_arc(&self) -> &Arc<dyn StoreBackend> {
        &self.store
    }

    pub fn caller(&self) -> &Caller {
        &self.caller
    }

    pub(crate) fn bridge_commit_caller(&self) -> Option<&Caller> {
        self.bridge_commit_caller.as_ref()
    }

    pub(crate) fn commit_caller(&self) -> &Caller {
        self.bridge_commit_caller.as_ref().unwrap_or(&self.caller)
    }

    pub fn create(&self, req: CreateKnowledgeReq) -> Result<KnowledgeRecord, String> {
        self.create_with_system_tags(req, &[])
    }

    pub(crate) fn create_with_system_tags(
        &self,
        req: CreateKnowledgeReq,
        system_tags: &[String],
    ) -> Result<KnowledgeRecord, String> {
        let kind = match req.kind.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(k) => KnowledgeKind::parse(k)?,
            None => KnowledgeKind::Doc,
        };
        let title = validate_bounded_text("title", &req.title, MAX_TITLE_CHARS, true)?;
        let summary = validate_bounded_text(
            "summary",
            req.summary.as_deref().unwrap_or(""),
            MAX_SUMMARY_CHARS,
            false,
        )?;
        let format = match req.format.as_deref() {
            Some(f) if !f.trim().is_empty() => KnowledgeFormat::parse(f)?,
            _ => KnowledgeFormat::default_for(kind),
        };
        let custom_id = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(KnowledgeId::parse)
            .transpose()?;
        let scope = match req.scope.as_deref() {
            Some(s) if !s.trim().is_empty() => KnowledgeScope::parse(s)?,
            _ => KnowledgeScope::default_for(kind),
        };
        let author = resolve_display_author(req.author.as_deref(), &self.config, &self.caller)?;
        let mut links = req.links.unwrap_or_default().validate_and_normalize()?;
        let body_str = extract_body_string(req.body)?;

        let (body, resolved_blob_id) = resolve_body_and_blob(
            self.store.as_ref(),
            body_str,
            req.body_from_blob.as_deref(),
            req.blob_id.as_deref(),
            true,
        )?;
        if let Some(ref b) = resolved_blob_id {
            if !links.blobs.contains(b) {
                links.blobs.push(b.clone());
            }
        }

        let mut user_tags = normalize_user_tags(&req.tags)?;
        append_system_provenance_tags(&mut user_tags, system_tags)?;
        let user_tags = enforce_lesson_generalization_gate(user_tags);
        let node_tags = build_node_tags(kind, &scope, &user_tags)?;
        let now_ms = self.store.now_ms();
        let user_facing = req.user_facing.unwrap_or(true);
        let expires_at_ms = match req.expires_at_ms {
            Some(ms) => Some(validate_expires_at_ms(ms)?),
            None if uses_default_provisional_ttl(
                kind.as_str(),
                user_facing,
                node_tags.iter().map(String::as_str),
            ) =>
            {
                Some(now_ms.saturating_add(DEFAULT_PROVISIONAL_TTL_MS))
            }
            None => None,
        };
        let expired = expires_at_ms.is_some_and(|exp| now_ms >= exp);

        let rev_meta = KnowledgeRevisionMeta {
            version: 1,
            title: title.clone(),
            summary: summary.clone(),
            format: format.as_str().to_string(),
            author: author.clone(),
            created_ms: now_ms,
            updated_ms: now_ms,
            body_len: body.len(),
        };

        let header = KnowledgeHeader {
            id: String::new(),
            aux_ref: String::new(),
            kind: kind.as_str().to_string(),
            format: format.as_str().to_string(),
            scope: scope.as_str().to_string(),
            title,
            summary,
            version: 1,
            node_version: 1,
            author,
            tags: user_tags,
            links,
            blob_id: resolved_blob_id,
            user_facing,
            created_ms: now_ms,
            updated_ms: now_ms,
            expires_at_ms,
            expired,
            revisions: vec![rev_meta],
        };

        let commit_caller = self.commit_caller();
        let (kid, node) = match custom_id {
            Some(kid) => commit_custom_knowledge(
                self.store.as_ref(),
                commit_caller,
                &kid,
                &node_tags,
                &header,
                &body,
            )?,
            None => commit_fresh_knowledge(
                self.store.as_ref(),
                commit_caller,
                &node_tags,
                &header,
                &body,
            )?,
        };
        let mut final_header = header;
        final_header.id = kid.as_str().to_string();
        final_header.aux_ref = kid.aux_ref();
        final_header.node_version = node.version;

        {
            let mut idx = lock_or_recover(&self.index);
            if idx.sync(self.store.as_ref()).is_ok() {
                idx.upsert_direct(IndexedKnowledge::from_parts(&node, body.clone()));
            }
        }

        Ok(KnowledgeRecord {
            header: final_header,
            body,
        })
    }

    pub fn update(&self, req: UpdateKnowledgeReq) -> Result<KnowledgeRecord, String> {
        self.update_with_system_tags(req, &[])
    }

    pub(crate) fn update_with_system_tags(
        &self,
        req: UpdateKnowledgeReq,
        system_tags: &[String],
    ) -> Result<KnowledgeRecord, String> {
        let kid = KnowledgeId::parse(&req.id)?;
        let cur_node = self
            .store
            .node_get(kid.as_str())?
            .filter(|n| !n.deleted && n.has_tag(ARTIFACT_NODE_KIND))
            .ok_or_else(|| format!("knowledge item '{}' not found", kid.as_str()))?;
        self.ensure_node_visible(&cur_node, &kid)?;

        if let Some(exp) = req.expected_version {
            let cur_art_ver = cur_node
                .body
                .get("artifact_version")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            if exp != cur_art_ver {
                return Err(format!(
                    "version conflict for '{}': expected version {exp}, current version is {cur_art_ver}",
                    kid.as_str(),
                ));
            }
        }

        let now_ms = self.store.now_ms();
        let mut header = parse_header_from_node(&cur_node, now_ms)?;
        let was_provisional_ttl = uses_default_provisional_ttl(
            &header.kind,
            header.user_facing,
            cur_node
                .tags
                .iter()
                .chain(header.tags.iter())
                .map(String::as_str),
        );
        let cur_body = load_revision_body(self.store.as_ref(), &kid, header.version)?
            .unwrap_or_else(|| {
                cur_node
                    .body
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            });

        let mut kind = KnowledgeKind::parse(&header.kind)?;
        if let Some(ref k) = req.kind {
            if !k.trim().is_empty() {
                kind = KnowledgeKind::parse(k)?;
            }
        }
        let mut format = KnowledgeFormat::parse(&header.format)?;
        if let Some(ref f) = req.format {
            if !f.trim().is_empty() {
                format = KnowledgeFormat::parse(f)?;
            }
        }
        let mut scope = KnowledgeScope::parse(&header.scope)?;
        if let Some(ref s) = req.scope {
            if !s.trim().is_empty() {
                scope = KnowledgeScope::parse(s)?;
            }
        }
        if let Some(ref t) = req.title {
            header.title = validate_bounded_text("title", t, MAX_TITLE_CHARS, true)?;
        }
        if let Some(ref s) = req.summary {
            header.summary = validate_bounded_text("summary", s, MAX_SUMMARY_CHARS, false)?;
        }
        if let Some(tags) = req.tags {
            let mut next_tags = normalize_user_tags(&tags)?;
            append_system_provenance_tags(&mut next_tags, system_tags)?;
            header.tags = enforce_lesson_generalization_gate(next_tags);
        } else {
            if is_node_owner_only(&cur_node) {
                // Preserve owner-only visibility encoded via `body.visibility` or `node.tags` so an
                // update omitting `tags` cannot silently downgrade v2 to board-visible.
                header
                    .tags
                    .retain(|t| !t.trim().eq_ignore_ascii_case(VISIBILITY_BOARD_TAG));
                if !header
                    .tags
                    .iter()
                    .any(|t| t.trim().eq_ignore_ascii_case(VISIBILITY_OWNER_ONLY_TAG))
                {
                    header.tags.push(VISIBILITY_OWNER_ONLY_TAG.to_string());
                }
            }
            append_system_provenance_tags(&mut header.tags, system_tags)?;
            header.tags = enforce_lesson_generalization_gate(header.tags);
        }
        if let Some(links) = req.links {
            header.links = links.validate_and_normalize()?;
        }
        if let Some(uf) = req.user_facing {
            header.user_facing = uf;
        }

        let blob_override = match req.blob_id.as_deref() {
            Some(raw) if raw.trim().is_empty() => Some(None),
            Some(raw) => {
                let sha = validate_sha256_hex(raw)?;
                ensure_blob_exists(self.store.as_ref(), &sha)?;
                Some(Some(sha))
            }
            None => None,
        };
        let body_str = extract_body_string(req.body)?;

        let (next_body, resolved_blob_id) = match (body_str, req.body_from_blob.as_deref()) {
            (None, None) => (
                cur_body,
                blob_override.unwrap_or_else(|| header.blob_id.clone()),
            ),
            (body_opt, blob_opt) => {
                let explicit_blob = match blob_override.as_ref() {
                    Some(Some(sha)) => Some(sha.as_str()),
                    Some(None) => None,
                    None => header.blob_id.as_deref(),
                };
                resolve_body_and_blob(
                    self.store.as_ref(),
                    body_opt,
                    blob_opt,
                    explicit_blob,
                    false,
                )?
            }
        };
        if let Some(ref b) = resolved_blob_id {
            if !header.links.blobs.contains(b) {
                header.links.blobs.push(b.clone());
            }
        }

        let author = resolve_display_author(req.author.as_deref(), &self.config, &self.caller)?;
        let next_ver = header.version + 1;
        let node_tags = build_node_tags(kind, &scope, &header.tags)?;
        let now_provisional_ttl = uses_default_provisional_ttl(
            kind.as_str(),
            header.user_facing,
            node_tags.iter().map(String::as_str),
        );
        let next_expires_at_ms = match (req.expires_at_ms, req.clear_expires_at.unwrap_or(false)) {
            (Some(_), true) => {
                return Err(
                    "'expires_at_ms' and 'clear_expires_at = true' are mutually exclusive".into(),
                );
            }
            (Some(ms), false) => Some(validate_expires_at_ms(ms)?),
            (None, true) => None,
            (None, false) if was_provisional_ttl && !now_provisional_ttl => None,
            (None, false)
                if !was_provisional_ttl
                    && now_provisional_ttl
                    && header.expires_at_ms.is_none() =>
            {
                Some(now_ms.saturating_add(DEFAULT_PROVISIONAL_TTL_MS))
            }
            (None, false) => header.expires_at_ms,
        };

        header.kind = kind.as_str().to_string();
        header.version = next_ver;
        header.format = format.as_str().to_string();
        header.scope = scope.as_str().to_string();
        header.author = author.clone();
        header.blob_id = resolved_blob_id;
        header.updated_ms = now_ms;
        header.expires_at_ms = next_expires_at_ms;
        header.expired = next_expires_at_ms.is_some_and(|exp| now_ms >= exp);
        header.revisions.push(KnowledgeRevisionMeta {
            version: next_ver,
            title: header.title.clone(),
            summary: header.summary.clone(),
            format: header.format.clone(),
            author: author.clone(),
            created_ms: now_ms,
            updated_ms: now_ms,
            body_len: next_body.len(),
        });
        if header.revisions.len() > MAX_REVISIONS {
            let drain_count = header.revisions.len() - MAX_REVISIONS;
            header.revisions.drain(..drain_count);
        }

        let header_body = header_to_node_body(&header);
        let caller = self.commit_caller();
        // Pass `OMITTED_ACTOR` on cross-owner updates of live `cur_node` (fenced by `cur_node.version`
        // CAS below) so original ownership is preserved while satisfying `ops_claim_reserved_store`
        // and the Store bridge anti-spoofing guard.
        let put_owner = if cur_node.owner != caller.principal {
            OMITTED_ACTOR.to_string()
        } else {
            cur_node.owner.clone()
        };

        let mut ops = vec![
            CommitOp::PutNode {
                id: Some(kid.as_str().to_string()),
                tags: node_tags,
                owner: put_owner,
                body: header_body,
            },
            CommitOp::PutNode {
                id: Some(kid.rev_node_id(next_ver)),
                tags: vec![
                    ARTIFACT_VERSION_NODE_KIND.into(),
                    format!("parent:{}", kid.as_str()),
                ],
                owner: caller.principal.clone(),
                body: json!({
                    "artifact_id": kid.as_str(),
                    "parent_id": kid.as_str(),
                    "version": next_ver,
                    "title": header.title,
                    "summary": header.summary,
                    "format": header.format,
                    "body": next_body,
                    "blob_id": header.blob_id,
                    "author": author,
                    "created_ms": now_ms,
                    "updated_ms": now_ms,
                }),
            },
        ];

        if next_ver > MAX_REVISIONS as u64 {
            let min_keep = header.revisions.first().map_or(next_ver, |r| r.version);
            let rev_nodes = self.store.node_query(NodeQuery {
                tags: vec![
                    ARTIFACT_VERSION_NODE_KIND.into(),
                    format!("parent:{}", kid.as_str()),
                ],
                limit: None,
                ..Default::default()
            })?;
            for old_node in rev_nodes {
                if old_node.deleted {
                    continue;
                }
                let ver = old_node
                    .body
                    .get("version")
                    .and_then(Value::as_u64)
                    .or_else(|| {
                        old_node
                            .id
                            .rsplit_once(":v")
                            .and_then(|(_, v)| v.parse::<u64>().ok())
                    });
                if let Some(v) = ver {
                    if v < min_keep
                        && (is_human_principal(&caller.principal)
                            || old_node.owner == caller.principal)
                    {
                        ops.push(CommitOp::DeleteNode {
                            id: old_node.id,
                            actor: caller.principal.clone(),
                        });
                    }
                }
            }
        }

        let pre = [Precondition::NodeVersion {
            id: kid.as_str().to_string(),
            expected: cur_node.version,
        }];
        let res = self
            .store
            .commit_as(caller, &pre, &ops)
            .map_err(|e| match e {
                CommitError::PreconditionFailed(msg) => format!(
                    "version conflict for '{}': {msg}",
                    kid.as_str()
                ),
                other => other.to_string(),
            })?;

        let updated_node = res
            .nodes
            .iter()
            .find(|n| n.id == kid.as_str())
            .cloned()
            .or_else(|| self.store.node_get(kid.as_str()).ok().flatten())
            .ok_or_else(|| format!("updated node '{}' missing after commit", kid.as_str()))?;
        header.node_version = updated_node.version;

        {
            let mut idx = lock_or_recover(&self.index);
            if idx.sync(self.store.as_ref()).is_ok() {
                idx.upsert_direct(IndexedKnowledge::from_parts(&updated_node, next_body.clone()));
            }
        }

        Ok(KnowledgeRecord {
            header,
            body: next_body,
        })
    }

    pub fn read(&self, req: ReadKnowledgeReq) -> Result<KnowledgeReadResult, String> {
        let kid = KnowledgeId::parse(&req.id)?;
        let node = self
            .store
            .node_get(kid.as_str())?
            .filter(|n| !n.deleted && n.has_tag(ARTIFACT_NODE_KIND))
            .ok_or_else(|| format!("knowledge item '{}' not found", kid.as_str()))?;
        self.ensure_node_visible(&node, &kid)?;
        let header = parse_header_from_node(&node, self.store.now_ms())?;
        let target_ver = req.version.unwrap_or(header.version);
        if target_ver == 0 || target_ver > header.version {
            return Err(format!(
                "revision v{target_ver} out of range for '{}' (latest v{})",
                kid.as_str(),
                header.version
            ));
        }
        if !header.revisions.is_empty() && !header.revisions.iter().any(|r| r.version == target_ver) {
            return Err(format!(
                "revision v{target_ver} of '{}' is no longer retained (retains last {MAX_REVISIONS} revisions)",
                kid.as_str()
            ));
        }

        let full_body = load_revision_body(self.store.as_ref(), &kid, target_ver)?.ok_or_else(|| {
            format!(
                "revision v{target_ver} of '{}' is no longer retained (retains last {MAX_REVISIONS} revisions)",
                kid.as_str()
            )
        })?;

        let offset_chars = req.offset_chars.unwrap_or(0);
        let max_chars = req
            .max_chars
            .unwrap_or(DEFAULT_READ_MAX_CHARS)
            .clamp(1, MAX_READ_MAX_CHARS);
        let (sliced, total_chars, has_more, next_offset_chars) =
            slice_chars(&full_body, offset_chars, max_chars);

        Ok(KnowledgeReadResult {
            header,
            requested_version: target_ver,
            body: sliced,
            offset_chars,
            max_chars,
            total_chars,
            has_more,
            next_offset_chars,
        })
    }

    pub fn delete(&self, req: DeleteKnowledgeReq) -> Result<(), String> {
        let kid = KnowledgeId::parse(&req.id)?;
        let cur_node = self
            .store
            .node_get(kid.as_str())?
            .filter(|n| !n.deleted && n.has_tag(ARTIFACT_NODE_KIND))
            .ok_or_else(|| format!("knowledge item '{}' not found", kid.as_str()))?;
        self.ensure_node_visible(&cur_node, &kid)?;

        if let Some(exp) = req.expected_version {
            let cur_art_ver = cur_node
                .body
                .get("artifact_version")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            if exp != cur_art_ver {
                return Err(format!(
                    "version conflict for '{}': expected version {exp}, current version is {cur_art_ver}",
                    kid.as_str()
                ));
            }
        }

        let rev_nodes = self.store.node_query(NodeQuery {
            tags: vec![
                ARTIFACT_VERSION_NODE_KIND.into(),
                format!("parent:{}", kid.as_str()),
            ],
            limit: None,
            ..Default::default()
        })?;

        let _ = resolve_display_author(req.author.as_deref(), &self.config, &self.caller)?;
        let caller = self.commit_caller();

        let mut ops = Vec::with_capacity(rev_nodes.len() + 1);
        ops.push(CommitOp::DeleteNode {
            id: kid.as_str().to_string(),
            actor: caller.principal.clone(),
        });
        for rn in rev_nodes {
            if !rn.deleted
                && (is_human_principal(&caller.principal) || rn.owner == caller.principal)
            {
                ops.push(CommitOp::DeleteNode {
                    id: rn.id,
                    actor: caller.principal.clone(),
                });
            }
        }
        self.store
            .commit_as(
                caller,
                &[Precondition::NodeVersion {
                    id: kid.as_str().to_string(),
                    expected: cur_node.version,
                }],
                &ops,
            )
            .map_err(|e| e.to_string())?;

        let mut idx = lock_or_recover(&self.index);
        let _ = idx.sync(self.store.as_ref());
        Ok(())
    }

    pub fn search(&self, req: SearchKnowledgeReq) -> Result<SearchResultPage, String> {
        let kinds = parse_kinds_filter(req.kind.as_deref())?;
        let tag = req
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let scope = match req.scope.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some("all") => None,
            Some(s) => Some(KnowledgeScope::parse(s)?.as_str().to_string()),
            None => None,
        };
        let author = req
            .author
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let since_ms = parse_since_ms(req.since.as_ref())?;
        let limit = req
            .limit
            .unwrap_or(DEFAULT_SEARCH_LIMIT)
            .clamp(1, MAX_SEARCH_LIMIT);
        let offset = req.offset.unwrap_or(0);

        let include_owner_only = self.is_owner_caller()?;
        let filter = SearchFilter {
            query: req.query,
            kinds,
            tag,
            scope,
            author,
            since_ms,
            now_ms: Some(self.store.now_ms()),
            include_owner_only,
            limit,
            offset,
        };

        let mut idx = lock_or_recover(&self.index);
        idx.ensure_synced(self.store.as_ref())?;
        Ok(idx.search(&filter))
    }

    /// Returns `true` iff the effective Store caller is an authorized human owner principal.
    /// Fail-closed (`false`) when bridged as `agent:plugin.knowledge`.
    pub fn is_owner_caller(&self) -> Result<bool, String> {
        let p = self.commit_caller().principal.trim();
        if !is_human_principal(p) {
            return Ok(false);
        }
        let is_default_human = p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL);
        if let Some(auth) = resolve_store_members_caller_auth(self.store.as_ref(), p)? {
            let is_active_owner = auth.multi_user
                && !is_default_human
                && auth.privilege == CommitPrivilege::Owner
                && auth.provenance == Some(CommitProvenance::Directive);
            if !is_active_owner {
                return Ok(false);
            }
            return Ok(!self.store.node_get(p)?.as_ref().is_some_and(node_is_revoked));
        }
        if is_default_human
            && (self.config.provenance_mode == Some(ProvenanceMode::MultiUser)
                || is_multi_user_backend(self.store.as_ref()).map_err(String::from)?)
        {
            return Ok(false);
        }
        if !self.config.owners.is_empty() {
            let listed = self
                .config
                .owners
                .iter()
                .any(|o| canonical_human_principal(o).is_ok_and(|co| co == p));
            if !listed {
                return Ok(false);
            }
            return Ok(!self.store.node_get(p)?.as_ref().is_some_and(node_is_revoked));
        }
        let caller_node = self.store.node_get(p)?.filter(|n| !n.deleted);
        if caller_node
            .as_ref()
            .is_some_and(|n| n.has_tag("role:owner") && !node_is_revoked(n))
        {
            return Ok(true);
        }
        if self.config.provenance_mode.is_some()
            || caller_node.is_some()
            || p != DEFAULT_HUMAN_PRINCIPAL
        {
            return Ok(false);
        }
        // Only allow the unconfigured `human:owner` bootstrap fallback when no active
        // (non-deleted, non-revoked) `human:*` `role:owner` principal is provisioned in Store.
        let provisioned_owners = self.store.node_query(NodeQuery {
            tags: vec!["role:owner".into()],
            exclude_tags: REVOKED_NODE_TAGS.iter().map(|&t| t.to_string()).collect(),
            limit: None,
            ..Default::default()
        })?;
        let has_active_human_owner = provisioned_owners
            .iter()
            .any(|n| !n.deleted && !node_is_revoked(n) && is_human_principal(&n.id));
        Ok(!has_active_human_owner)
    }

    fn ensure_node_visible(&self, node: &Node, kid: &KnowledgeId) -> Result<(), String> {
        if is_node_owner_only(node) && !self.is_owner_caller()? {
            return Err(format!("knowledge item '{}' not found", kid.as_str()));
        }
        Ok(())
    }

    fn resolve_role_and_tags(&self) -> Result<(Option<String>, Vec<String>), String> {
        let caller_node = self
            .store
            .node_get(self.caller.principal.trim())?
            .filter(|n| !n.deleted);
        let role = self
            .config
            .role
            .as_deref()
            .and_then(|r| validate_trusted_role(r).ok())
            .or_else(|| {
                caller_node
                    .as_ref()
                    .and_then(|n| n.tag_value("role"))
                    .map(|r| r.trim().to_ascii_lowercase())
                    .filter(|r| !r.is_empty())
            });
        let mut tags = BTreeSet::new();
        for t in &self.config.agent_tags {
            let clean = t.trim().to_ascii_lowercase();
            if !clean.is_empty() {
                tags.insert(clean);
            }
        }
        if let Some(node) = caller_node {
            if has_ephemeral_actor_meta(&node) {
                tags.insert("ephemeral".to_string());
            }
            if let Some(trunk) = node
                .body
                .pointer("/meta/fork_of")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tags.insert(format!("fork_of:{}", trunk.to_ascii_lowercase()));
            }
            for t in node.tags {
                let clean = t.trim().to_ascii_lowercase();
                if !clean.is_empty() {
                    tags.insert(clean);
                }
            }
        }
        Ok((role, tags.into_iter().collect()))
    }

    /// Hydrates KV-cache-safe startup memory once on Turn 1 (instruction-provenance banner,
    /// owner-approved `## Shared Swarm Decisions` strictly separated from `## Provisional (not
    /// owner-approved)`, `## Recent Notes`, and fenced reference-only tag-matched `## Knowledge
    /// Base`) and emits Turn 2+ shared-decision updates as a user-message tail delta without
    /// mutating `system_prompt`.
    pub fn turn_start_memory_patch(
        &self,
        own_state: &MemoryTurnState,
    ) -> Result<MemoryStatePatch, String> {
        self.turn_start_memory_patch_for_partition(own_state, None)
    }

    pub(crate) fn turn_start_memory_patch_for_partition(
        &self,
        own_state: &MemoryTurnState,
        partition_key: Option<&str>,
    ) -> Result<MemoryStatePatch, String> {
        let is_owner = self.is_owner_caller()?;
        let (role, agent_tags) = self.resolve_role_and_tags()?;
        let mem_ctx = MemoryContext {
            caller_principal: self.caller.principal.trim(),
            is_owner,
            role: role.as_deref(),
            agent_tags: &agent_tags,
            provenance_mode: self.config.provenance_mode,
            owners: &self.config.owners,
            inject_shared_decisions: self.config.inject_shared_decisions,
            max_decisions_injected: self.config.max_decisions_injected,
            kb_budget_bytes: self.config.kb_budget_bytes,
            hydration_profile: self.config.hydration_profile,
            partition_key,
            now_ms: self.store.now_ms(),
        };
        let mut idx = lock_or_recover(&self.index);
        idx.ensure_synced(self.store.as_ref())?;
        let docs: Vec<&IndexedKnowledge> = idx.docs().collect();
        build_turn_start_patch(&docs, &mem_ctx, own_state)
    }

    /// Alias for [`Self::turn_start_memory_patch`] preserving the pre-existing `turn.start` hook
    /// entrypoint.
    pub fn turn_start_decisions_patch(
        &self,
        own_state: &MemoryTurnState,
    ) -> Result<MemoryStatePatch, String> {
        self.turn_start_memory_patch(own_state)
    }

    /// Refreshes the fenced reference-only tag-matched K4 Knowledge Base block (bounded to the
    /// caller's role cap, excluding `visibility:owner_only` for non-owners) on `compaction.done`
    /// as an appended message without mutating `system_prompt`.
    pub fn compaction_done_patch(&self, payload: &Value) -> Result<MemoryStatePatch, String> {
        let is_owner = self.is_owner_caller()?;
        let (role, agent_tags) = self.resolve_role_and_tags()?;
        let mem_ctx = MemoryContext {
            caller_principal: self.caller.principal.trim(),
            is_owner,
            role: role.as_deref(),
            agent_tags: &agent_tags,
            provenance_mode: self.config.provenance_mode,
            owners: &self.config.owners,
            inject_shared_decisions: self.config.inject_shared_decisions,
            max_decisions_injected: self.config.max_decisions_injected,
            kb_budget_bytes: self.config.kb_budget_bytes,
            hydration_profile: self.config.hydration_profile,
            partition_key: None,
            now_ms: self.store.now_ms(),
        };
        let mut idx = lock_or_recover(&self.index);
        idx.ensure_synced(self.store.as_ref())?;
        let docs: Vec<&IndexedKnowledge> = idx.docs().collect();
        Ok(build_compaction_done_patch(&docs, &mem_ctx, payload))
    }

    /// Builds the 4 `Func` tools (`knowledge_create`, `knowledge_update`, `knowledge_read`,
    /// `knowledge_search`) using a lazy, turn-scoped engine resolver.
    pub(crate) fn tools_with<F>(resolve: F) -> Vec<Func>
    where
        F: Fn(Option<&str>, Option<&Input>, StoreAccessKind) -> Result<Arc<Self>, String>
            + Clone
            + Send
            + Sync
            + 'static,
    {
        let r_create = resolve.clone();
        let t_create = Func::tool_typed_with_door(
            "knowledge_create",
            "Create a versioned Knowledge artifact (doc, report, plot, dataset, snapshot, decision, runbook, note, or artifact) in Store.",
            DoorClass::TwoWay,
            move |req: CreateKnowledgeReq, inp: Input| {
                let r = r_create.clone();
                run_blocking_knowledge_tool(move || {
                    let eng = r(
                        req.store.as_deref(),
                        Some(&inp),
                        crate::knowledge_tool_access_kind("knowledge_create"),
                    )?;
                    let rec = eng.create(req)?;
                    Ok(Output {
                        value: serde_json::to_value(&rec).map_err(|e| format!("encode record: {e}"))?,
                        ..Output::default()
                    })
                })
            },
        );

        let r_update = resolve.clone();
        let t_update = Func::tool_typed_with_door(
            "knowledge_update",
            "Update an existing Knowledge item (`kn-NNNNNN` or `aux://kn-NNNNNN`) with a new revision (retains last 20) and optional CAS `expected_version`.",
            DoorClass::TwoWay,
            move |req: UpdateKnowledgeReq, inp: Input| {
                let r = r_update.clone();
                run_blocking_knowledge_tool(move || {
                    let eng = r(
                        req.store.as_deref(),
                        Some(&inp),
                        crate::knowledge_tool_access_kind("knowledge_update"),
                    )?;
                    let rec = eng.update(req)?;
                    Ok(Output {
                        value: serde_json::to_value(&rec).map_err(|e| format!("encode record: {e}"))?,
                        ..Output::default()
                    })
                })
            },
        );

        let r_read = resolve.clone();
        let t_read = Func::tool_typed_with_door(
            "knowledge_read",
            "Read a Knowledge item (`kn-NNNNNN` or `aux://kn-NNNNNN`) by ID and optional revision with char-offset pagination.",
            DoorClass::Read,
            move |req: ReadKnowledgeReq, inp: Input| {
                let r = r_read.clone();
                run_blocking_knowledge_tool(move || {
                    let eng = r(
                        req.store.as_deref(),
                        Some(&inp),
                        crate::knowledge_tool_access_kind("knowledge_read"),
                    )?;
                    let res = eng.read(req)?;
                    Ok(Output {
                        value: serde_json::to_value(&res).map_err(|e| format!("encode read: {e}"))?,
                        ..Output::default()
                    })
                })
            },
        );

        let r_search = resolve;
        let t_search = Func::tool_typed_with_door(
            "knowledge_search",
            "Search and filter Knowledge items using hybrid BM25 + Damerau-Levenshtein + character-trigram ranking with highlighted <=160-char snippets.",
            DoorClass::Read,
            move |req: SearchKnowledgeReq, inp: Input| {
                let r = r_search.clone();
                run_blocking_knowledge_tool(move || {
                    let eng = r(
                        req.store.as_deref(),
                        Some(&inp),
                        crate::knowledge_tool_access_kind("knowledge_search"),
                    )?;
                    let page = eng.search(req)?;
                    Ok(Output {
                        value: serde_json::to_value(&page).map_err(|e| format!("encode search: {e}"))?,
                        ..Output::default()
                    })
                })
            },
        );

        vec![t_create, t_update, t_read, t_search]
    }

    /// Builds the 4 `Func` tools (`knowledge_create`, `knowledge_update`, `knowledge_read`,
    /// `knowledge_search`) backed by this engine.
    pub fn tools(engine: Arc<Self>) -> Vec<Func> {
        let cfg = engine.config.clone();
        crate::tools_for_preconfigured_engine(engine, cfg)
    }
}

async fn run_blocking_knowledge_tool<F>(f: F) -> Result<Output, String>
where
    F: FnOnce() -> Result<Output, String> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("knowledge worker join: {e}"))?
}

fn commit_fresh_knowledge(
    store: &dyn StoreBackend,
    caller: &Caller,
    node_tags: &[String],
    header: &KnowledgeHeader,
    body: &str,
) -> Result<(KnowledgeId, Node), String> {
    let existing = store.node_query(NodeQuery {
        tags: vec![ARTIFACT_NODE_KIND.into()],
        limit: None,
        ..Default::default()
    })?;
    let mut seq = existing
        .iter()
        .filter_map(|n| n.id.strip_prefix("kn-"))
        .filter_map(|s| s.parse::<u64>().ok())
        .max()
        .unwrap_or(0)
        + 1;

    const MAX_CREATE_ATTEMPTS: usize = 1024;
    for _ in 0..MAX_CREATE_ATTEMPTS {
        let id_str = format!("kn-{seq:06}");
        let kid = KnowledgeId::parse(&id_str)?;
        match commit_custom_knowledge(store, caller, &kid, node_tags, header, body) {
            Ok(pair) => return Ok(pair),
            Err(e) if e.starts_with("id conflict:") => seq += 1,
            Err(e) => return Err(e),
        }
    }
    Err(format!(
        "failed to allocate fresh knowledge id after {MAX_CREATE_ATTEMPTS} attempts"
    ))
}

fn commit_custom_knowledge(
    store: &dyn StoreBackend,
    caller: &Caller,
    kid: &KnowledgeId,
    node_tags: &[String],
    header: &KnowledgeHeader,
    body: &str,
) -> Result<(KnowledgeId, Node), String> {
    let id_str = kid.as_str().to_string();
    if store.node_get(&id_str)?.is_some() {
        return Err(format!("id conflict: knowledge item '{id_str}' already exists"));
    }
    let mut h = header.clone();
    h.id = id_str.clone();
    h.aux_ref = kid.aux_ref();
    let header_body = header_to_node_body(&h);
    let ops = vec![
        CommitOp::PutNode {
            id: Some(id_str.clone()),
            tags: node_tags.to_vec(),
            owner: caller.principal.clone(),
            body: header_body,
        },
        CommitOp::PutNode {
            id: Some(kid.rev_node_id(1)),
            tags: vec![
                ARTIFACT_VERSION_NODE_KIND.into(),
                format!("parent:{id_str}"),
            ],
            owner: caller.principal.clone(),
            body: json!({
                "artifact_id": id_str,
                "parent_id": id_str,
                "version": 1,
                "title": h.title,
                "summary": h.summary,
                "format": h.format,
                "body": body,
                "blob_id": h.blob_id,
                "author": h.author,
                "created_ms": h.created_ms,
                "updated_ms": h.updated_ms,
            }),
        },
    ];
    let pre = [Precondition::NodeVersion {
        id: id_str.clone(),
        expected: 0,
    }];
    match store.commit_as(caller, &pre, &ops) {
        Ok(res) => {
            let node = res
                .nodes
                .into_iter()
                .find(|n| n.id == id_str)
                .or_else(|| store.node_get(&id_str).ok().flatten())
                .ok_or_else(|| format!("created node '{id_str}' missing after commit"))?;
            Ok((kid.clone(), node))
        }
        Err(CommitError::PreconditionFailed(msg)) => {
            Err(format!("id conflict: knowledge item '{id_str}' already exists ({msg})"))
        }
        Err(CommitError::PermissionDenied(_))
            if store.node_get(&id_str).ok().flatten().is_some() =>
        {
            Err(format!("id conflict: knowledge item '{id_str}' already exists"))
        }
        Err(e) => Err(e.to_string()),
    }
}

fn resolve_display_author(
    raw: Option<&str>,
    cfg: &KnowledgeConfig,
    caller: &Caller,
) -> Result<String, String> {
    let chosen = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            cfg.default_author
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| caller.principal.clone());
    if is_store_principal(&chosen) {
        return Err("permission denied: reserved principal 'store' is forbidden".into());
    }
    Ok(chosen)
}

fn extract_body_string(raw: Option<Value>) -> Result<Option<String>, String> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(other) => serde_json::to_string_pretty(&other)
            .map(Some)
            .map_err(|e| format!("serialize 'body': {e}")),
    }
}

fn parse_since_ms(raw: Option<&Value>) -> Result<Option<i64>, String> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .map(Some)
            .ok_or_else(|| format!("invalid 'since' integer timestamp '{n}'")),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                return Ok(None);
            }
            if let Ok(ms) = t.parse::<i64>() {
                return Ok(Some(ms));
            }
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(t) {
                return Ok(Some(dt.timestamp_millis()));
            }
            if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S") {
                return Ok(Some(ndt.and_utc().timestamp_millis()));
            }
            if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S") {
                return Ok(Some(ndt.and_utc().timestamp_millis()));
            }
            if let Ok(nd) = chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d") {
                let ndt = nd
                    .and_hms_opt(0, 0, 0)
                    .ok_or_else(|| format!("invalid 'since' date '{t}'"))?;
                return Ok(Some(ndt.and_utc().timestamp_millis()));
            }
            Err(format!(
                "invalid 'since' timestamp '{t}': expected epoch ms or UTC/RFC3339 timestamp"
            ))
        }
        Some(other) => Err(format!(
            "invalid 'since' value '{other}': expected integer epoch ms or timestamp string"
        )),
    }
}

fn validate_bounded_text(
    field: &str,
    raw: &str,
    max_chars: usize,
    require_non_empty: bool,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if require_non_empty && trimmed.is_empty() {
        return Err(format!("'{field}' must not be empty"));
    }
    if trimmed.contains('\0') {
        return Err(format!("'{field}' contains disallowed NUL byte"));
    }
    let len = trimmed.chars().count();
    if len > max_chars {
        return Err(format!(
            "'{field}' exceeds {max_chars} character limit (got {len})"
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_sha256_hex(raw: &str) -> Result<String, String> {
    let norm = raw.trim().to_ascii_lowercase();
    if norm.len() != 64 || !norm.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!("invalid SHA-256 blob id '{raw}': expected 64 hex chars"));
    }
    Ok(norm)
}

fn ensure_blob_exists(store: &dyn StoreBackend, sha256: &str) -> Result<(), String> {
    let node_id = format!("{BLOB_NODE_PREFIX}{sha256}");
    if let Some(node) = store.node_get(&node_id)? {
        if !node.deleted && node.has_tag(BLOB_REF_TAG) {
            if let Some(raw_path) = node.body.get("path").and_then(Value::as_str) {
                let rel = validate_store_relative_path(raw_path)?;
                if store.file_exists(&rel)? {
                    return Ok(());
                }
            }
        }
    }
    let rel = format!("{BLOB_DIR_PREFIX}/{sha256}");
    if store.file_exists(&rel)? {
        return Ok(());
    }
    Err(format!("blob '{sha256}' not found in StoreBlob"))
}

fn read_verified_blob_text(
    store: &dyn StoreBackend,
    raw_sha256: &str,
) -> Result<(String, String), String> {
    let sha256 = validate_sha256_hex(raw_sha256)?;
    let node_id = format!("{BLOB_NODE_PREFIX}{sha256}");
    let rel_path = match store.node_get(&node_id)? {
        Some(node) if !node.deleted && node.has_tag(BLOB_REF_TAG) => {
            let p = node
                .body
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("blob_ref node '{node_id}' missing path"))?;
            let rel = validate_store_relative_path(p)?;
            let expected = format!("{BLOB_DIR_PREFIX}/{sha256}");
            if rel != expected {
                return Err(format!("blob pointer path mismatch for '{sha256}'"));
            }
            rel
        }
        _ => format!("{BLOB_DIR_PREFIX}/{sha256}"),
    };

    let bytes = store
        .file_read(&rel_path)?
        .ok_or_else(|| format!("blob '{sha256}' not found in StoreBlob"))?;
    let actual = hex::encode(Sha256::digest(&bytes));
    if actual != sha256 {
        return Err(format!(
            "corrupt blob '{sha256}': sha256 mismatch (got {actual})"
        ));
    }
    if bytes.len() > MAX_BODY_BYTES {
        return Err(format!(
            "blob '{sha256}' exceeds {} byte body limit (got {})",
            MAX_BODY_BYTES,
            bytes.len()
        ));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("blob '{sha256}' is not valid UTF-8 text"))?;
    Ok((text, sha256))
}

fn resolve_body_and_blob(
    store: &dyn StoreBackend,
    body_opt: Option<String>,
    body_from_blob: Option<&str>,
    explicit_blob_id: Option<&str>,
    is_create: bool,
) -> Result<(String, Option<String>), String> {
    let explicit_blob = match explicit_blob_id {
        Some(raw) if !raw.trim().is_empty() => {
            let sha = validate_sha256_hex(raw)?;
            ensure_blob_exists(store, &sha)?;
            Some(sha)
        }
        _ => None,
    };

    match (body_opt, body_from_blob.map(str::trim).filter(|s| !s.is_empty())) {
        (Some(_), Some(_)) => Err("'body' and 'body_from_blob' are mutually exclusive".into()),
        (None, Some(sha_raw)) => {
            let (text, sha) = read_verified_blob_text(store, sha_raw)?;
            if let Some(ref exp) = explicit_blob {
                if exp != &sha {
                    return Err(format!(
                        "explicit blob_id '{exp}' does not match body_from_blob '{sha}'"
                    ));
                }
            }
            Ok((text, Some(sha)))
        }
        (Some(body), None) => {
            if body.len() > MAX_BODY_BYTES {
                return Err(format!(
                    "'body' exceeds {MAX_BODY_BYTES} byte limit (got {})",
                    body.len()
                ));
            }
            Ok((body, explicit_blob))
        }
        (None, None) => {
            if is_create {
                Ok((String::new(), explicit_blob))
            } else {
                Err("expected 'body' or 'body_from_blob'".into())
            }
        }
    }
}

fn normalize_user_tags(raw: &[String]) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for t in raw {
        let s = t.trim().to_ascii_lowercase();
        if s.is_empty() {
            continue;
        }
        // `normalize_tag` collapses internal whitespace and trims leading/trailing `-`, so check
        // the trimmed, dash-stripped, and normalized forms before admitting a tag.
        let stripped = s.trim_matches('-');
        let norm = normalize_tag(&s).ok();
        let is_visibility = s.starts_with("visibility:")
            || stripped.starts_with("visibility:")
            || norm.as_deref().is_some_and(|n| n.starts_with("visibility:"));
        if is_visibility && s != VISIBILITY_BOARD_TAG && s != VISIBILITY_OWNER_ONLY_TAG {
            return Err(format!(
                "invalid visibility tag '{s}': expected '{VISIBILITY_BOARD_TAG}' or '{VISIBILITY_OWNER_ONLY_TAG}'"
            ));
        }
        if is_reserved_user_tag(&s)
            || is_reserved_user_tag(stripped)
            || norm.as_deref().is_some_and(is_reserved_user_tag)
        {
            continue;
        }
        if seen.insert(s.clone()) {
            out.push(s);
        }
    }
    if seen.contains(VISIBILITY_BOARD_TAG) && seen.contains(VISIBILITY_OWNER_ONLY_TAG) {
        return Err(format!(
            "conflicting visibility tags: cannot specify both '{VISIBILITY_BOARD_TAG}' and '{VISIBILITY_OWNER_ONLY_TAG}'"
        ));
    }
    Ok(out)
}

fn append_system_provenance_tags(
    tags: &mut Vec<String>,
    system_tags: &[String],
) -> Result<(), String> {
    for raw in system_tags {
        let trimmed = raw.trim().to_ascii_lowercase();
        if trimmed.is_empty() {
            continue;
        }
        let clean = normalize_tag(&trimmed)?;
        if clean != trimmed || !is_privileged_provenance_tag(&clean) {
            return Err(format!(
                "invalid system provenance tag '{raw}': expected canonical privileged provenance tag"
            ));
        }
        if !tags.iter().any(|existing| existing == &clean) {
            tags.push(clean);
        }
    }
    Ok(())
}

/// Enforces the two-evidence generalization gate on `kb:lessons` promotions:
/// - If `kb:lessons` is requested without `>= 2` independent `evidence:<session>` tags and without
///   `provenance:owner-approved:<ref>`, holds the entry as `kb:candidate` instead of `kb:lessons`.
/// - When `kb:lessons` passes the gate, strips any stale `kb:candidate` tag.
pub fn enforce_lesson_generalization_gate(tags: Vec<String>) -> Vec<String> {
    let wants_lessons = tags.iter().any(|t| t.trim().eq_ignore_ascii_case("kb:lessons"));
    if !wants_lessons {
        return tags;
    }
    let generalized = has_generalized_lesson_evidence(tags.iter().map(String::as_str));
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(tags.len());
    for t in tags {
        let low = t.trim().to_ascii_lowercase();
        if low.is_empty() {
            continue;
        }
        if generalized && low == KB_CANDIDATE_TAG {
            continue;
        }
        let mapped = if !generalized && low == "kb:lessons" {
            KB_CANDIDATE_TAG.to_string()
        } else {
            low
        };
        if seen.insert(mapped.clone()) {
            out.push(mapped);
        }
    }
    out
}

fn is_artifact_sibling_kind_tag(tag: &str) -> bool {
    if tag == ARTIFACT_NODE_KIND {
        return false;
    }
    is_known_node_kind_tag(tag)
        || matches!(
            tag,
            "task"
                | "review"
                | "task_proposal"
                | "task_seq"
                | "task_dag_epoch"
                | "task_migration"
                | "defect_rollup"
                | "message"
                | "branch"
                | "note"
                | "goal"
                | "actor"
                | "channel"
                | "lock"
                | "swarm_wake"
                | "fork_receipt"
                | "feedback_record"
                | "flywheel_binding"
                | "shift_left_state"
                | "flywheel_health_snapshot"
                | "media_cursor"
                | "media_item"
                | "media_cluster"
                | "media_proposal"
                | "media_budget"
                | "media_calibration"
                | "inbox"
                | "tool"
                | "blob_ref"
                | "kind:policy"
                | "kind:human"
                | "kind:agent"
                | "kind:rbac_policy"
                | "kind:plugin_policy"
                | "kind:elevation"
                | "kind:channel_acl"
                | "ui_construction"
                | "onboarding_state"
                | "artifact_version"
                | "idea"
                | "decision"
                | "cron_trigger"
                | "github_issue"
                | "github_comment"
                | "github_sync_state"
                | "github_comment_idem"
                | "github_issue_idem"
                | "reply"
        )
}

fn build_node_tags(
    kind: KnowledgeKind,
    scope: &KnowledgeScope,
    user_tags: &[String],
) -> Result<Vec<String>, String> {
    let mut raw = Vec::with_capacity(user_tags.len() + 3);
    raw.push(ARTIFACT_NODE_KIND.to_string());
    raw.push(format!("kind:{}", kind.as_str()));
    raw.push(format!("scope:{}", scope.as_str()));
    for ut in user_tags {
        let norm = normalize_tag(ut)?;
        if is_artifact_sibling_kind_tag(&norm) {
            raw.push(format!("{TOPIC_TAG_PREFIX}{norm}"));
        } else {
            raw.push(norm);
        }
    }
    normalize_tags(&raw)
}

pub(crate) fn build_dream_node_tags(
    raw_user_tags: &[String],
    system_tags: &[String],
) -> Result<Vec<String>, String> {
    let mut clean = normalize_user_tags(raw_user_tags)?;
    append_system_provenance_tags(&mut clean, system_tags)?;
    let clean = enforce_lesson_generalization_gate(clean);
    let board = KnowledgeScope::parse("board")?;
    build_node_tags(KnowledgeKind::Doc, &board, &clean)
}

fn validate_expires_at_ms(ms: i64) -> Result<i64, String> {
    if ms < 0 {
        return Err(format!("invalid 'expires_at_ms' {ms}: must be >= 0"));
    }
    Ok(ms)
}

fn has_ephemeral_actor_meta(node: &Node) -> bool {
    let Some(meta) = node.body.get("meta") else {
        return false;
    };
    meta.get("ephemeral").and_then(Value::as_bool) == Some(true)
        || meta
            .get("lifecycle")
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("ephemeral"))
        || meta
            .get("ephemeral_for")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
}

fn header_to_node_body(h: &KnowledgeHeader) -> Value {
    json!({
        "artifact_kind": h.kind,
        "format": h.format,
        "scope": h.scope,
        "title": h.title,
        "summary": h.summary,
        "artifact_version": h.version,
        "author": h.author,
        "tags": h.tags,
        "links": h.links,
        "blob_id": h.blob_id,
        "user_facing": h.user_facing,
        "created_ms": h.created_ms,
        "updated_ms": h.updated_ms,
        "expires_at_ms": h.expires_at_ms,
        "versions_meta": h.revisions,
    })
}

fn parse_header_from_node(node: &Node, now_ms: i64) -> Result<KnowledgeHeader, String> {
    let kid = KnowledgeId::parse(&node.id)?;
    let b = &node.body;
    let kind = b
        .get("artifact_kind")
        .and_then(Value::as_str)
        .or_else(|| node.tag_value("kind"))
        .unwrap_or("artifact")
        .trim()
        .to_ascii_lowercase();
    let format = b
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("markdown")
        .trim()
        .to_ascii_lowercase();
    let scope = b
        .get("scope")
        .and_then(Value::as_str)
        .or_else(|| node.tag_value("scope"))
        .unwrap_or(if kind == "decision" { "shared" } else { "board" })
        .trim()
        .to_ascii_lowercase();
    let title = b
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(kid.as_str())
        .to_string();
    let summary = b
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let version = b.get("artifact_version").and_then(Value::as_u64).unwrap_or(1);
    let author = b
        .get("author")
        .and_then(Value::as_str)
        .unwrap_or(&node.owner)
        .to_string();
    let tags: Vec<String> = b
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let links: KnowledgeLinks = b
        .get("links")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let blob_id = b
        .get("blob_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let user_facing = b.get("user_facing").and_then(Value::as_bool).unwrap_or(true);
    let created_ms = b
        .get("created_ms")
        .and_then(Value::as_i64)
        .unwrap_or(node.updated_at);
    let updated_ms = b
        .get("updated_ms")
        .and_then(Value::as_i64)
        .unwrap_or(node.updated_at);
    let expires_at_ms = effective_expires_at_ms_for_parts(
        StoredExpiry::from_body(b),
        &kind,
        user_facing,
        updated_ms,
        node.tags.iter().chain(tags.iter()).map(String::as_str),
    );
    let expired = expires_at_ms.is_some_and(|exp| now_ms >= exp);
    let revisions: Vec<KnowledgeRevisionMeta> = b
        .get("versions_meta")
        .or_else(|| b.get("revisions"))
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();

    Ok(KnowledgeHeader {
        id: kid.as_str().to_string(),
        aux_ref: kid.aux_ref(),
        kind,
        format,
        scope,
        title,
        summary,
        version,
        node_version: node.version,
        author,
        tags,
        links,
        blob_id,
        user_facing,
        created_ms,
        updated_ms,
        expires_at_ms,
        expired,
        revisions,
    })
}

fn load_revision_body(
    store: &dyn StoreBackend,
    kid: &KnowledgeId,
    version: u64,
) -> Result<Option<String>, String> {
    let rev_id = kid.rev_node_id(version);
    if let Some(node) = store.node_get(&rev_id)? {
        if !node.deleted && node.has_tag(ARTIFACT_VERSION_NODE_KIND) {
            if let Some(body) = node.body.get("body").and_then(Value::as_str) {
                return Ok(Some(body.to_string()));
            }
        }
    }
    Ok(None)
}

fn parse_kinds_filter(raw: Option<&str>) -> Result<Vec<String>, String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for part in s.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            let k = KnowledgeKind::parse(trimmed)?;
            let ks = k.as_str().to_string();
            if !out.contains(&ks) {
                out.push(ks);
            }
        }
    }
    Ok(out)
}

fn slice_chars(s: &str, offset_chars: usize, max_chars: usize) -> (String, usize, bool, Option<usize>) {
    let total_chars = s.chars().count();
    if offset_chars >= total_chars {
        return (String::new(), total_chars, false, None);
    }
    let slice: String = s.chars().skip(offset_chars).take(max_chars).collect();
    let returned_chars = slice.chars().count();
    let end = offset_chars + returned_chars;
    let has_more = end < total_chars;
    let next_offset = has_more.then_some(end);
    (slice, total_chars, has_more, next_offset)
}

#[cfg(test)]
mod tag_normalization_tests {
    use super::*;
    use impromptu_store::in_memory_store;

    #[test]
    fn normalize_user_tags_strips_privileged_and_dash_padded_variants_and_guards_visibility() {
        let raw: Vec<String> = [
            "permanent",
            "  PeRmAnEnT\t",
            "-permanent-",
            "- permanent -",
            "status:permanent",
            " STATUS:PERMANENT ",
            "-status:permanent-",
            "provenance:",
            "-provenance:",
            "provenance:provisional",
            "provenance:owner-approved:msg-1",
            "  PROVENANCE:Owner-Approved:msg-2\n",
            "--provenance:owner-approved:msg-3",
            "- provenance:owner-approved:msg-4",
            "evidence:",
            "evidence:sess-1",
            "\tEVIDENCE:sess-2 ",
            "-evidence:sess-3-",
            "artifact_version",
            "-artifact_version-",
            "status:retired",
            "status:superseded",
            "status:provisional",
            "  Rust ",
            "kb:lessons",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        let got = normalize_user_tags(&raw).unwrap();
        assert_eq!(
            got,
            vec![
                "status:retired",
                "status:superseded",
                "status:provisional",
                "rust",
                "kb:lessons",
            ]
        );

        for bad_vis in [
            "visibility:evil",
            "-visibility:evil-",
            "-visibility:owner-only-",
            "-visibility:owner_only-",
            "- visibility:board",
            " -VISIBILITY:private ",
        ] {
            let err = normalize_user_tags(&[bad_vis.to_string()]).unwrap_err();
            assert!(err.contains("invalid visibility tag"), "{bad_vis}: {err}");
        }
    }

    #[test]
    fn system_tag_entrypoints_validate_promote_lessons_and_clear_provisional_ttl() {
        let store = Arc::new(in_memory_store());
        let eng = KnowledgeEngine::new(store.clone(), KnowledgeConfig::default());

        // Provisional decision -> internal promotion clears default 30d TTL; external update
        // omitting `tags` preserves it; external `tags: Some([])` demotes with a fresh TTL.
        let prov = eng
            .create(CreateKnowledgeReq {
                kind: Some("decision".into()),
                title: "Pending rule".into(),
                tags: vec!["provenance:owner-approved:forged".into(), "permanent".into()],
                ..Default::default()
            })
            .unwrap();
        assert!(prov.header.tags.is_empty());
        assert!(prov.header.expires_at_ms.is_some());

        let promoted = eng
            .update_with_system_tags(
                UpdateKnowledgeReq {
                    id: prov.header.id.clone(),
                    tags: Some(vec!["cache".into(), "permanent".into()]),
                    ..Default::default()
                },
                &["provenance:owner-approved:msg-99".into()],
            )
            .unwrap();
        assert_eq!(promoted.header.tags, vec!["cache", "provenance:owner-approved:msg-99"]);
        assert_eq!(promoted.header.expires_at_ms, None);

        let kept = eng
            .update(UpdateKnowledgeReq {
                id: prov.header.id.clone(),
                summary: Some("updated summary".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(kept.header.tags, vec!["cache", "provenance:owner-approved:msg-99"]);
        assert_eq!(kept.header.expires_at_ms, None);

        let demoted = eng
            .update(UpdateKnowledgeReq {
                id: prov.header.id.clone(),
                tags: Some(vec![]),
                ..Default::default()
            })
            .unwrap();
        assert!(demoted.header.tags.is_empty());
        assert!(demoted.header.expires_at_ms.is_some());

        // `create_with_system_tags` runs the generalization gate after merging system tags.
        let lesson = eng
            .create_with_system_tags(
                CreateKnowledgeReq {
                    kind: Some("doc".into()),
                    title: "Generalized lesson".into(),
                    tags: vec!["kb:lessons".into(), "provenance:owner-approved:forged".into()],
                    ..Default::default()
                },
                &["evidence:sess-a".into(), "evidence:sess-b".into()],
            )
            .unwrap();
        assert!(lesson.header.tags.contains(&"kb:lessons".to_string()));
        assert!(!lesson.header.tags.contains(&KB_CANDIDATE_TAG.to_string()));
        assert!(!lesson.header.tags.iter().any(|t| t.starts_with("provenance:")));
        let node = store.node_get(&lesson.header.id).unwrap().unwrap();
        assert!(node.has_tag("evidence:sess-a") && node.has_tag("evidence:sess-b"));

        // Non-canonical or non-provenance system tags are rejected.
        for bad in [
            "role:owner",
            "rust",
            "provenance:owner-approved:post 1",
            "-permanent-",
            "provenance:",
        ] {
            let err = eng
                .create_with_system_tags(
                    CreateKnowledgeReq {
                        title: "Bad system tag".into(),
                        ..Default::default()
                    },
                    &[bad.to_string()],
                )
                .unwrap_err();
            assert!(!err.is_empty(), "{bad}");
        }
    }
}

