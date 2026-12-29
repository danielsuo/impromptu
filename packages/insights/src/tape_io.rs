//! Pure, zero-SQLite, zero-`impromptu_tape` trace/tape/partition readers and `tape/*` RPC client
//! for `impromptu_insights`.

use crate::local_io::{
    resolve_bare_plugin_exe, scrub_std_child_env, sibling_db_path_for_store, state_dir,
    ScopedProcessGroup, INPROC_DUPLEX_BUFFER_BYTES,
};
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::{
    has_builtin_plugin, lookup_builtin_for_spec, validate_rpc_version, HelloParams, HelloReply,
    InprocLaunch, PluginSpec, ShutdownParams, CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::redact::redact_secrets;
use impromptu_core::rpc::{RpcError, RpcPeer, RpcRegistry};
use impromptu_core::tool::TrustedConfig;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader as TokioBufReader};
use tokio::task::JoinHandle;

const BLOB_KEY: &str = "$blob";
const REDACTED_URI_PASSWORD: &str = "<redacted>";
const TAPE_RPC_TIMEOUT: Duration = Duration::from_secs(10);
const TAPE_HANDSHAKE_TIMEOUT_MS: u64 = 15_000;
const STDERR_TAIL_LINES: usize = 16;
const STDERR_FLUSH_GRACE: Duration = Duration::from_millis(200);
const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_millis(500);
const DEFAULT_TERM_GRACE: Duration = Duration::from_millis(1_000);

pub const METHOD_TAPE_SINCE_SEQ: &str = "tape/since_seq";
pub const METHOD_TAPE_SKILL_USAGE: &str = "tape/skill_usage";
pub const METHOD_TAPE_SKILL_TELEMETRY_TRACES: &str = "tape/skill_telemetry_traces";

pub(crate) fn non_empty(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn truncate_utf8_bytes(s: &str, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s.into(), false);
    }
    let end = (0..=max).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0);
    (s[..end].into(), true)
}

// ---------------------------------------------------------------------------
// URI-safe traces.db sidecar resolution (1:1 parity with `impromptu_tape`)
// ---------------------------------------------------------------------------

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_uri_scheme_str(scheme: &str) -> bool {
    let bytes = scheme.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_'))
}

pub(crate) fn is_remote_store_target(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some(idx) = trimmed.find("://") else {
        return false;
    };
    let scheme = &trimmed[..idx];
    !scheme.is_empty()
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'))
        && !scheme.eq_ignore_ascii_case("file")
        && !scheme.eq_ignore_ascii_case("memory")
}

fn percent_decode_lossy(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn redact_uri_query(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    for (idx, pair) in query.split('&').enumerate() {
        if idx > 0 {
            out.push('&');
        }
        let Some((k, v)) = pair.split_once('=') else {
            out.push_str(pair);
            continue;
        };
        let key_low = percent_decode_lossy(k).trim().to_ascii_lowercase();
        out.push_str(k);
        out.push('=');
        if matches!(key_low.as_str(), "password" | "passwd") {
            if !v.is_empty() {
                out.push_str(REDACTED_URI_PASSWORD);
            }
        } else if key_low == "direct_url" {
            let decoded = percent_decode_lossy(v);
            let dec_red = redact_store_uri(&decoded);
            if dec_red != decoded {
                if v.contains("://") && !v.contains('%') {
                    out.push_str(&dec_red);
                } else {
                    out.push_str(REDACTED_URI_PASSWORD);
                }
            } else {
                out.push_str(v);
            }
        } else {
            out.push_str(v);
        }
    }
    out
}

pub(crate) fn redact_store_uri(raw: &str) -> String {
    let trimmed_start = raw.len() - raw.trim_start().len();
    let trimmed_end = raw.trim_end().len();
    if trimmed_start >= trimmed_end {
        return raw.to_string();
    }
    let trimmed = &raw[trimmed_start..trimmed_end];
    let Some(idx) = trimmed.find("://") else {
        return raw.to_string();
    };
    let scheme = &trimmed[..idx];
    if !is_uri_scheme_str(scheme) {
        return raw.to_string();
    }
    let rest = &trimmed[idx + 3..];
    let (before_frag, frag) = match rest.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (rest, None),
    };
    let (auth_and_path, query) = match before_frag.split_once('?') {
        Some((ap, q)) => (ap, Some(q)),
        None => (before_frag, None),
    };
    let (authority, path) = match auth_and_path.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (auth_and_path, None),
    };
    let mut out = String::with_capacity(raw.len());
    out.push_str(&raw[..trimmed_start]);
    out.push_str(scheme);
    out.push_str("://");
    if let Some((userinfo, hostport)) = authority.rsplit_once('@') {
        if let Some((user, _pw)) = userinfo.split_once(':') {
            out.push_str(user);
            out.push(':');
            out.push_str(REDACTED_URI_PASSWORD);
            out.push('@');
            out.push_str(hostport);
        } else {
            out.push_str(authority);
        }
    } else {
        out.push_str(authority);
    }
    if let Some(p) = path {
        out.push('/');
        out.push_str(p);
    }
    if let Some(q) = query {
        out.push('?');
        out.push_str(&redact_uri_query(q));
    }
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    out.push_str(&raw[trimmed_end..]);
    out
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

pub fn traces_db_path_for_store(store_path: &Path) -> PathBuf {
    let raw = store_path.to_string_lossy();
    let trimmed = raw.trim();
    if is_remote_store_target(trimmed) {
        let redacted = redact_store_uri(trimmed);
        let hash = fnv1a_64(redacted.as_bytes());
        let base = std::env::var("IMP_STATE_DIR")
            .ok()
            .and_then(|v| non_empty(&v).map(PathBuf::from))
            .unwrap_or_else(state_dir);
        return base.join("remote-stores").join(format!("{hash:016x}")).join("traces.db");
    }
    sibling_db_path_for_store(store_path, "traces.db")
}

pub fn resolve_traces_db_path(store_or_traces: &str) -> PathBuf {
    let p = Path::new(store_or_traces);
    if !is_remote_store_target(store_or_traces) && p.file_name().is_some_and(|n| n == "traces.db") {
        p.to_path_buf()
    } else {
        traces_db_path_for_store(p)
    }
}

// ---------------------------------------------------------------------------
// Partition routing helpers (fail-closed via `core::tool::TrustedConfig`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InsightsPartition {
    pub store_alias: String,
    pub trust_tier: String,
    pub acl_hash: String,
}

impl InsightsPartition {
    pub fn new(store_alias: &str, trust_tier: &str, acl_hash: &str) -> Result<Self, String> {
        TrustedConfig::validate_partition(store_alias, trust_tier, acl_hash).map(
            |(store_alias, trust_tier, acl_hash)| Self {
                store_alias,
                trust_tier: trust_tier.to_string(),
                acl_hash,
            },
        )
    }

    pub fn from_optional_fields(
        store_alias: Option<&str>,
        trust_tier: Option<&str>,
        acl_hash: Option<&str>,
    ) -> Result<Option<Self>, String> {
        let Some(alias) = store_alias else {
            if trust_tier.is_some() || acl_hash.is_some() {
                return Err(
                    "permission denied: trust_tier and acl_hash require store_alias".into(),
                );
            }
            return Ok(None);
        };
        let tier = trust_tier.unwrap_or(TrustedConfig::TRUST_TIER_SHARED);
        let acl = acl_hash.unwrap_or("");
        Self::new(alias, tier, acl).map(Some)
    }

    pub fn from_trusted_non_default(
        trusted: &BTreeMap<String, Value>,
    ) -> Result<Option<Self>, String> {
        let raw_scope = trusted.get("turn_store");
        let host_stores = trusted.get("stores");
        if raw_scope.is_some_and(|v| !v.is_null()) {
            if let Some(Value::Object(map)) = host_stores {
                for entry_val in map.values() {
                    let Some(entry) = entry_val.as_object() else {
                        return Err("permission denied: malformed trusted store entry".into());
                    };
                    if entry.get("primary").is_some_and(|v| !v.is_null() && !v.is_boolean()) {
                        return Err("permission denied: malformed trusted store entry".into());
                    }
                }
            }
        }
        Ok(TrustedConfig::non_default_turn_partition_with_stores(raw_scope, host_stores)?.map(
            |(store_alias, trust_tier, acl_hash)| Self {
                store_alias,
                trust_tier: trust_tier.to_string(),
                acl_hash,
            },
        ))
    }

    pub fn key(&self) -> String {
        format!("{}/{}/{}", self.store_alias, self.trust_tier, self.acl_hash)
    }

    pub fn dir(&self, root: &Path) -> Result<PathBuf, String> {
        TrustedConfig::partition_dir(root, &self.store_alias, &self.trust_tier, &self.acl_hash)
    }

    pub fn tape_path(&self, root: &Path) -> Result<PathBuf, String> {
        Ok(self.dir(root)?.join("tape.jsonl"))
    }

    pub fn relative_tape_path(&self) -> String {
        format!("partitions/{}/tape.jsonl", self.key())
    }

    pub fn traces_db_path(&self, root: &Path) -> Result<PathBuf, String> {
        Ok(self.dir(root)?.join("traces.db"))
    }
}

pub fn infer_partition_root(
    explicit_state_dir: Option<&Path>,
    tape_path: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = explicit_state_dir.filter(|d| !d.as_os_str().is_empty()) {
        return Some(dir.to_path_buf());
    }
    let path = tape_path?;
    let par = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Some(
        par.parent()
            .filter(|gd| gd.ends_with("trajectories"))
            .and_then(Path::parent)
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(par)
            .to_path_buf(),
    )
}

// ---------------------------------------------------------------------------
// Trace / skill-usage wire DTOs (wire-identical with `tape/*` RPC)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TraceEntry {
    pub seq: i64,
    pub agent_id: String,
    pub turn: u64,
    pub step: u32,
    pub kind: String,
    pub payload: Value,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillUsageItem {
    pub skill_name: String,
    pub origin: String,
    pub source: String,
    pub path: Option<String>,
    pub via: Option<String>,
    pub mode: String,
    pub trigger: String,
    pub matched: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillUsageRecord {
    pub seq: i64,
    pub agent_id: String,
    pub turn: u64,
    pub skill_name: String,
    #[serde(default)]
    pub origin: String,
    pub source: String,
    pub path: Option<String>,
    #[serde(default)]
    pub via: Option<String>,
    pub mode: String,
    #[serde(default)]
    pub trigger: String,
    #[serde(default)]
    pub matched: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillUsageSummary {
    pub skill_name: String,
    pub uses: u64,
    pub agents: Vec<String>,
    #[serde(default)]
    pub origins: Vec<String>,
    #[serde(default)]
    pub triggers: Vec<String>,
    pub last_turn: u64,
    pub last_used_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct ExtractedSkillsUsage {
    pub items: Vec<SkillUsageItem>,
    pub loaded: Vec<String>,
}

pub fn extract_skills_usage_from_state(val: &Value) -> ExtractedSkillsUsage {
    let mut items = Vec::new();
    if let Some(arr) = val["turn_usage"].as_array() {
        for u in arr {
            let Some(name) = u["name"].as_str().and_then(non_empty) else {
                continue;
            };
            items.push(SkillUsageItem {
                skill_name: name.into(),
                origin: u["origin"].as_str().unwrap_or("").into(),
                source: u["source"].as_str().unwrap_or("").into(),
                path: u["path"].as_str().and_then(non_empty).map(Into::into),
                via: u["via"].as_str().and_then(non_empty).map(Into::into),
                mode: u["mode"].as_str().and_then(non_empty).unwrap_or("injected").into(),
                trigger: u["trigger"].as_str().unwrap_or("").into(),
                matched: u["matched"].as_str().and_then(non_empty).map(Into::into),
            });
        }
    } else if let Some(arr) = val["injected_skills"].as_array() {
        let avail = val["available"].as_array();
        for n in arr.iter().filter_map(Value::as_str).filter_map(non_empty) {
            let meta = avail.and_then(|v| v.iter().find(|e| e["name"].as_str() == Some(n)));
            items.push(SkillUsageItem {
                skill_name: n.into(),
                origin: String::new(),
                source: meta.and_then(|m| m["source"].as_str()).unwrap_or("").into(),
                path: meta.and_then(|m| m["path"].as_str()).and_then(non_empty).map(Into::into),
                via: None,
                mode: "injected".into(),
                trigger: "turn_match".into(),
                matched: None,
            });
        }
    }
    let loaded = val["available"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|e| e["name"].as_str().and_then(non_empty).map(Into::into))
                .collect()
        })
        .unwrap_or_default();
    ExtractedSkillsUsage { items, loaded }
}

// ---------------------------------------------------------------------------
// Trace query facade over `tape/*` RPC (zero `rusqlite` dependency)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct SinceSeqReply {
    entries: Vec<TraceEntry>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct SkillUsageReply {
    usage: Vec<SkillUsageRecord>,
    summary: Vec<SkillUsageSummary>,
}

pub type SkillsByAgent = BTreeMap<String, Vec<SkillUsageSummary>>;
pub type DreamTraceSnapshot = (Vec<TraceEntry>, SkillsByAgent);

/// Abstract read-only trace source implemented via `impromptu-tape` JSON-RPC (`tape/since_seq`,
/// `tape/skill_usage`, `tape/skill_telemetry_traces`) or in-memory test snapshots.
pub trait TraceSource {
    fn since_seq(
        &self,
        after_seq: i64,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<TraceEntry>, String>;

    fn tail(&self, agent_id: Option<&str>, limit: usize) -> Result<Vec<TraceEntry>, String>;

    fn skill_usage(
        &self,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<SkillUsageRecord>, Vec<SkillUsageSummary>), String>;

    fn skill_telemetry_traces(
        &self,
        after_seq: i64,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<TraceEntry>, String>;

    /// Fetches `(since_seq(after_seq, agent_id, limit), per_agent_skill_usage_summary)` in one
    /// logical session so RPC-backed implementations avoid `1 + N` spawns.
    fn dream_snapshot(
        &self,
        after_seq: i64,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Result<DreamTraceSnapshot, String> {
        let entries = self.since_seq(after_seq, agent_id, limit)?;
        let agents: std::collections::BTreeSet<String> =
            entries.iter().map(|e| e.agent_id.clone()).collect();
        let mut by_agent: BTreeMap<String, Vec<SkillUsageSummary>> = BTreeMap::new();
        for aid in agents {
            let (_, skills) = self.skill_usage(Some(&aid), 100)?;
            by_agent.insert(aid, skills);
        }
        Ok((entries, by_agent))
    }
}

fn find_tape_exe_in_runfiles(dir: &Path, depth: usize) -> Option<PathBuf> {
    let cand = dir.join("packages/tape/impromptu-tape");
    if cand.is_file() {
        return Some(cand);
    }
    let direct = dir.join("impromptu-tape");
    if direct.is_file() {
        return Some(direct);
    }
    if depth == 0 {
        return None;
    }
    for ent in fs::read_dir(dir).ok()?.flatten() {
        let p = ent.path();
        if p.is_dir() {
            if let Some(found) = find_tape_exe_in_runfiles(&p, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn resolve_tape_plugin_cmd() -> String {
    if has_builtin_plugin("tape") {
        return "impromptu-tape".to_string();
    }
    if let Ok(explicit) = std::env::var("IMP_TAPE_BIN") {
        if let Some(s) = non_empty(&explicit) {
            return s.to_string();
        }
    }
    if let Some(exe) = resolve_bare_plugin_exe("impromptu-tape") {
        return exe.display().to_string();
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR") {
        if let Some(found) = find_tape_exe_in_runfiles(&PathBuf::from(srcdir), 5) {
            return found.display().to_string();
        }
    }
    "impromptu-tape".to_string()
}

fn resolve_tape_program(prog: &str) -> PathBuf {
    let raw = Path::new(prog);
    if raw.is_absolute() || prog.contains('/') || prog.contains('\\') {
        return raw.to_path_buf();
    }
    resolve_bare_plugin_exe(prog).unwrap_or_else(|| raw.to_path_buf())
}

fn push_stderr_line(pname: &str, tail: &Mutex<VecDeque<String>>, raw: &str) {
    let t = raw.trim();
    if t.is_empty() {
        return;
    }
    let clean = redact_secrets(t);
    eprintln!("[plugin:{pname}] {clean}");
    let mut g = lock_or_recover(tail);
    if g.len() >= STDERR_TAIL_LINES {
        g.pop_front();
    }
    g.push_back(clean);
}

/// Short-lived in-process or out-of-process `impromptu-tape` RPC session.
struct TapeRpcSession {
    plugin_name: String,
    is_inproc: bool,
    peer: RpcPeer,
    group: Mutex<Option<ScopedProcessGroup>>,
    inproc_task: Mutex<Option<JoinHandle<()>>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_task: Mutex<Option<JoinHandle<()>>>,
}

impl TapeRpcSession {
    async fn spawn(spec: &PluginSpec, agent_id: &str) -> Result<Arc<Self>, String> {
        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL_LINES)));
        let (session, hello_spec) = if let Some(entry) = lookup_builtin_for_spec(spec) {
            let mut launch_spec = spec.clone();
            launch_spec.env.entry("IMP_PLUGIN_NAME".into()).or_insert_with(|| spec.name.clone());
            launch_spec.env.entry("IMP_AGENT_ID".into()).or_insert_with(|| agent_id.to_string());
            let (host_io, plugin_io) = tokio::io::duplex(INPROC_DUPLEX_BUFFER_BYTES);
            let (hr, hw) = tokio::io::split(host_io);
            let (pr, pw) = tokio::io::split(plugin_io);
            let tail = Arc::clone(&stderr_tail);
            let pname = launch_spec.name.clone();
            let launch = InprocLaunch { spec: launch_spec.clone(), agent_id: agent_id.to_string() };
            let factory = entry.factory;
            let inproc_task = tokio::spawn(async move {
                if let Err(e) = factory(launch, pr, pw).await {
                    push_stderr_line(&pname, &tail, &e);
                }
            });
            let peer = RpcPeer::spawn(TokioBufReader::new(hr), hw, RpcRegistry::new());
            (
                Arc::new(Self {
                    plugin_name: launch_spec.name.clone(),
                    is_inproc: true,
                    peer,
                    group: Mutex::new(None),
                    inproc_task: Mutex::new(Some(inproc_task)),
                    stderr_tail,
                    stderr_task: Mutex::new(None),
                }),
                launch_spec,
            )
        } else {
            let cmd0 = spec
                .cmd
                .first()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| format!("plugin '{}' missing command", spec.name))?;
            let prog = resolve_tape_program(cmd0);
            let mut cmd = StdCommand::new(&prog);
            cmd.args(&spec.cmd[1..]);
            scrub_std_child_env(&mut cmd);
            cmd.envs(&spec.env);
            cmd.env("IMP_DIE_WITH_PARENT", "1");
            cmd.env("IMP_PLUGIN_NAME", &spec.name);
            cmd.env("IMP_AGENT_ID", agent_id);
            cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut group = tokio::task::spawn_blocking(move || ScopedProcessGroup::spawn(cmd))
                .await
                .map_err(|e| format!("plugin '{}' spawn task failed: {e}", spec.name))?
                .map_err(|e| format!("plugin '{}' spawn failed: {e}", spec.name))?;
            let (stdin, stdout, stderr) = group
                .take_tokio_pipes()
                .map_err(|e| format!("plugin '{}' stdio pipes failed: {e}", spec.name))?;
            let stdin =
                stdin.ok_or_else(|| format!("plugin '{}' missing stdin pipe", spec.name))?;
            let stdout =
                stdout.ok_or_else(|| format!("plugin '{}' missing stdout pipe", spec.name))?;
            let stderr_task = stderr.map(|err| {
                let tail = Arc::clone(&stderr_tail);
                let pname = spec.name.clone();
                tokio::spawn(async move {
                    let mut lines = TokioBufReader::new(err).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        push_stderr_line(&pname, &tail, &line);
                    }
                })
            });
            let peer = RpcPeer::spawn(TokioBufReader::new(stdout), stdin, RpcRegistry::new());
            (
                Arc::new(Self {
                    plugin_name: spec.name.clone(),
                    is_inproc: false,
                    peer,
                    group: Mutex::new(Some(group)),
                    inproc_task: Mutex::new(None),
                    stderr_tail,
                    stderr_task: Mutex::new(stderr_task),
                }),
                spec.clone(),
            )
        };

        let timeout = Duration::from_millis(
            hello_spec.handshake_timeout_ms.unwrap_or(TAPE_HANDSHAKE_TIMEOUT_MS).max(1),
        );
        let hello = HelloParams {
            rpc_version: CORE_PLUGIN_RPC_VERSION,
            agent_id: agent_id.to_string(),
            runtime_id: 0,
            granted: hello_spec.allowed.as_strings(),
            host: hello_spec.host,
            config: hello_spec.config,
            group_configs: hello_spec.group_configs,
            auth_token: None,
        };
        let reply = match session
            .peer
            .call_typed::<HelloParams, HelloReply>(
                METHOD_PLUGIN_HELLO,
                &hello,
                Some(timeout),
                None,
            )
            .await
        {
            Ok(r) => r,
            Err(e) => {
                session.abort_and_reap().await;
                let tail = session.stderr_summary();
                let suffix =
                    if tail.is_empty() { String::new() } else { format!(" (stderr: {tail})") };
                return Err(format!(
                    "plugin '{}' plugin/hello handshake failed: {e}{suffix}",
                    session.plugin_name
                ));
            }
        };
        if let Err(e) = validate_rpc_version(&session.plugin_name, reply.rpc_version) {
            session.abort_and_reap().await;
            return Err(e);
        }
        Ok(session)
    }

    fn stderr_summary(&self) -> String {
        lock_or_recover(&self.stderr_tail).iter().cloned().collect::<Vec<_>>().join(" | ")
    }

    async fn request(
        &self,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, RpcError> {
        self.peer.call_typed(method, params, Some(timeout), None).await
    }

    async fn abort_and_reap(&self) {
        self.peer.close();
        let group = lock_or_recover(&self.group).take();
        if let Some(g) = group {
            g.kill_and_reap().await;
        }
        let inproc_task = lock_or_recover(&self.inproc_task).take();
        if let Some(mut t) = inproc_task {
            if tokio::time::timeout(STDERR_FLUSH_GRACE, &mut t).await.is_err() {
                t.abort();
            }
        }
        let stderr_task = lock_or_recover(&self.stderr_task).take();
        if let Some(mut t) = stderr_task {
            if tokio::time::timeout(STDERR_FLUSH_GRACE, &mut t).await.is_err() {
                t.abort();
            }
        }
    }

    async fn shutdown(&self) {
        self.shutdown_with_timeouts(DEFAULT_SHUTDOWN_GRACE, DEFAULT_TERM_GRACE).await;
    }

    async fn shutdown_with_timeouts(&self, shutdown_grace: Duration, term_grace: Duration) {
        if let Ok(v) = serde_json::to_value(ShutdownParams { reason: "shutdown".to_string() }) {
            let _ = tokio::time::timeout(shutdown_grace, self.peer.notify(METHOD_PLUGIN_SHUTDOWN, v))
                .await;
        }
        if tokio::time::timeout(shutdown_grace, self.peer.wait_closed()).await.is_err() {
            if self.is_inproc {
                self.peer.close();
            } else if let Some(ref g) = *lock_or_recover(&self.group) {
                g.signal_term();
            }
            let _ = tokio::time::timeout(term_grace, self.peer.wait_closed()).await;
        }
        self.peer.close();
        let group = lock_or_recover(&self.group).take();
        if let Some(g) = group {
            g.kill_and_reap().await;
        }
        let inproc_task = lock_or_recover(&self.inproc_task).take();
        if let Some(mut t) = inproc_task {
            if tokio::time::timeout(term_grace, &mut t).await.is_err() {
                t.abort();
            }
        }
        if let Some(t) = lock_or_recover(&self.stderr_task).take() {
            t.abort();
        }
    }

    fn kill_now(&self) {
        self.peer.close();
        if let Some(mut g) = lock_or_recover(&self.group).take() {
            g.kill_group();
        }
        if let Some(t) = lock_or_recover(&self.inproc_task).take() {
            t.abort();
        }
        if let Some(t) = lock_or_recover(&self.stderr_task).take() {
            t.abort();
        }
    }
}

impl Drop for TapeRpcSession {
    fn drop(&mut self) {
        self.kill_now();
    }
}

async fn with_tape_rpc<T, F, Fut>(traces_db_path: &Path, op: F) -> Result<T, String>
where
    F: FnOnce(Arc<TapeRpcSession>, String) -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let db_str = traces_db_path.to_string_lossy().into_owned();
    let mut env = BTreeMap::new();
    env.insert("IMP_TAPE_DISABLED".into(), "1".into());
    let spec = PluginSpec {
        name: "tape".into(),
        cmd: vec![resolve_tape_plugin_cmd()],
        env,
        handshake: Some(true),
        handshake_timeout_ms: Some(TAPE_HANDSHAKE_TIMEOUT_MS),
        ..Default::default()
    };
    let sup = TapeRpcSession::spawn(&spec, "insights-query").await?;
    let res = op(Arc::clone(&sup), db_str).await;
    sup.shutdown().await;
    res
}

fn run_tape_rpc_blocking<T, F, Fut>(traces_db_path: PathBuf, op: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(Arc<TapeRpcSession>, String) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<T, String>> + Send + 'static,
{
    let work = move || -> Result<T, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("insights tape-rpc runtime: {e}"))?;
        rt.block_on(with_tape_rpc(&traces_db_path, op))
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::Builder::new()
            .name("insights-tape-rpc".into())
            .spawn(work)
            .map_err(|e| format!("insights tape-rpc thread: {e}"))?
            .join()
            .map_err(|_| "insights tape-rpc thread panicked".to_string())?
    } else {
        work()
    }
}

/// RPC-backed [`TraceSource`] querying a `traces.db` sidecar strictly through `impromptu-tape`
/// (`tape/since_seq`, `tape/skill_usage`, `tape/skill_telemetry_traces`) with zero `rusqlite`.
#[derive(Debug, Clone)]
pub struct TapeRpcTraceClient {
    traces_db_path: PathBuf,
}

impl TapeRpcTraceClient {
    pub fn open_if_exists(store_or_traces: &str) -> Option<Self> {
        let path = resolve_traces_db_path(store_or_traces);
        path.is_file().then_some(Self { traces_db_path: path })
    }

    pub fn for_traces_db(path: PathBuf) -> Option<Self> {
        path.is_file().then_some(Self { traces_db_path: path })
    }

    pub fn traces_db_path(&self) -> &Path {
        &self.traces_db_path
    }

    /// Fetches both `(entries, skill_summary)` in a single `impromptu-tape` RPC session.
    pub async fn fetch_friction_snapshot(
        &self,
        after_seq: i64,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<TraceEntry>, Vec<SkillUsageSummary>), String> {
        let agent = agent_id.map(str::to_owned);
        let tail = after_seq <= 0;
        let since = after_seq.max(0);
        with_tape_rpc(&self.traces_db_path, move |sup, sp| async move {
            let entries_val = sup
                .request(
                    METHOD_TAPE_SINCE_SEQ,
                    &json!({
                        "store_path": sp,
                        "since_seq": since,
                        "agent_id": agent,
                        "limit": limit,
                        "tail": tail,
                    }),
                    TAPE_RPC_TIMEOUT,
                )
                .await
                .map_err(|e| e.to_string())?;
            let entries: SinceSeqReply =
                serde_json::from_value(entries_val).map_err(|e| e.to_string())?;
            let usage_val = sup
                .request(
                    METHOD_TAPE_SKILL_USAGE,
                    &json!({
                        "store_path": sp,
                        "agent_id": agent,
                        "limit": 100usize,
                    }),
                    TAPE_RPC_TIMEOUT,
                )
                .await
                .map_err(|e| e.to_string())?;
            let usage: SkillUsageReply =
                serde_json::from_value(usage_val).map_err(|e| e.to_string())?;
            Ok((entries.entries, usage.summary))
        })
        .await
    }

    /// Fetches `(entries, per_agent_skill_summary)` for dream-observation distillation in a
    /// single `impromptu-tape` RPC session (`1` process spawn instead of `1 + N` per agent).
    pub async fn fetch_dream_snapshot(
        &self,
        after_seq: i64,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Result<DreamTraceSnapshot, String> {
        let agent = agent_id.map(str::to_owned);
        let since = after_seq.max(0);
        with_tape_rpc(&self.traces_db_path, move |sup, sp| async move {
            let entries_val = sup
                .request(
                    METHOD_TAPE_SINCE_SEQ,
                    &json!({
                        "store_path": sp,
                        "since_seq": since,
                        "agent_id": agent,
                        "limit": limit,
                        "tail": false,
                    }),
                    TAPE_RPC_TIMEOUT,
                )
                .await
                .map_err(|e| e.to_string())?;
            let entries: SinceSeqReply =
                serde_json::from_value(entries_val).map_err(|e| e.to_string())?;
            let distinct_agents: std::collections::BTreeSet<String> =
                entries.entries.iter().map(|e| e.agent_id.clone()).collect();
            let mut skills_by_agent: BTreeMap<String, Vec<SkillUsageSummary>> = BTreeMap::new();
            for aid in distinct_agents {
                let usage_val = sup
                    .request(
                        METHOD_TAPE_SKILL_USAGE,
                        &json!({
                            "store_path": sp,
                            "agent_id": &aid,
                            "limit": 100usize,
                        }),
                        TAPE_RPC_TIMEOUT,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                let usage: SkillUsageReply =
                    serde_json::from_value(usage_val).map_err(|e| e.to_string())?;
                skills_by_agent.insert(aid, usage.summary);
            }
            Ok((entries.entries, skills_by_agent))
        })
        .await
    }

    /// Fetches `(skill_telemetry_traces, skill_usage)` in a single `impromptu-tape` RPC session.
    pub async fn fetch_skill_telemetry_snapshot(
        &self,
        after_seq: i64,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<TraceEntry>, Vec<SkillUsageRecord>), String> {
        let agent = agent_id.map(str::to_owned);
        with_tape_rpc(&self.traces_db_path, move |sup, sp| async move {
            let entries_val = sup
                .request(
                    METHOD_TAPE_SKILL_TELEMETRY_TRACES,
                    &json!({
                        "store_path": sp,
                        "since_seq": after_seq,
                        "agent_id": agent,
                        "limit": limit,
                        "tail": after_seq <= 0,
                    }),
                    TAPE_RPC_TIMEOUT,
                )
                .await
                .map_err(|e| e.to_string())?;
            let entries: SinceSeqReply =
                serde_json::from_value(entries_val).map_err(|e| e.to_string())?;
            let usage_val = sup
                .request(
                    METHOD_TAPE_SKILL_USAGE,
                    &json!({
                        "store_path": sp,
                        "agent_id": agent,
                        "limit": limit,
                    }),
                    TAPE_RPC_TIMEOUT,
                )
                .await
                .map_err(|e| e.to_string())?;
            let usage: SkillUsageReply =
                serde_json::from_value(usage_val).map_err(|e| e.to_string())?;
            Ok((entries.entries, usage.usage))
        })
        .await
    }
}

impl TraceSource for TapeRpcTraceClient {
    fn dream_snapshot(
        &self,
        after_seq: i64,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Result<DreamTraceSnapshot, String> {
        let this = self.clone();
        let agent = agent_id.map(str::to_owned);
        let work = move || -> Result<_, String> {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("insights tape-rpc runtime: {e}"))?;
            rt.block_on(this.fetch_dream_snapshot(after_seq, agent.as_deref(), limit))
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::Builder::new()
                .name("insights-tape-rpc".into())
                .spawn(work)
                .map_err(|e| format!("insights tape-rpc thread: {e}"))?
                .join()
                .map_err(|_| "insights tape-rpc thread panicked".to_string())?
        } else {
            work()
        }
    }

    fn since_seq(
        &self,
        after_seq: i64,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<TraceEntry>, String> {
        let agent = agent_id.map(str::to_owned);
        let since = after_seq.max(0);
        run_tape_rpc_blocking(self.traces_db_path.clone(), move |sup, sp| async move {
            let val = sup
                .request(
                    METHOD_TAPE_SINCE_SEQ,
                    &json!({
                        "store_path": sp,
                        "since_seq": since,
                        "agent_id": agent,
                        "limit": limit,
                        "tail": false,
                    }),
                    TAPE_RPC_TIMEOUT,
                )
                .await
                .map_err(|e| e.to_string())?;
            serde_json::from_value::<SinceSeqReply>(val)
                .map(|r| r.entries)
                .map_err(|e| e.to_string())
        })
    }

    fn tail(&self, agent_id: Option<&str>, limit: usize) -> Result<Vec<TraceEntry>, String> {
        let agent = agent_id.map(str::to_owned);
        run_tape_rpc_blocking(self.traces_db_path.clone(), move |sup, sp| async move {
            let val = sup
                .request(
                    METHOD_TAPE_SINCE_SEQ,
                    &json!({
                        "store_path": sp,
                        "since_seq": 0i64,
                        "agent_id": agent,
                        "limit": limit,
                        "tail": true,
                    }),
                    TAPE_RPC_TIMEOUT,
                )
                .await
                .map_err(|e| e.to_string())?;
            serde_json::from_value::<SinceSeqReply>(val)
                .map(|r| r.entries)
                .map_err(|e| e.to_string())
        })
    }

    fn skill_usage(
        &self,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<SkillUsageRecord>, Vec<SkillUsageSummary>), String> {
        let agent = agent_id.map(str::to_owned);
        run_tape_rpc_blocking(self.traces_db_path.clone(), move |sup, sp| async move {
            let val = sup
                .request(
                    METHOD_TAPE_SKILL_USAGE,
                    &json!({
                        "store_path": sp,
                        "agent_id": agent,
                        "limit": limit,
                    }),
                    TAPE_RPC_TIMEOUT,
                )
                .await
                .map_err(|e| e.to_string())?;
            serde_json::from_value::<SkillUsageReply>(val)
                .map(|r| (r.usage, r.summary))
                .map_err(|e| e.to_string())
        })
    }

    fn skill_telemetry_traces(
        &self,
        after_seq: i64,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<TraceEntry>, String> {
        let agent = agent_id.map(str::to_owned);
        run_tape_rpc_blocking(self.traces_db_path.clone(), move |sup, sp| async move {
            let val = sup
                .request(
                    METHOD_TAPE_SKILL_TELEMETRY_TRACES,
                    &json!({
                        "store_path": sp,
                        "since_seq": after_seq,
                        "agent_id": agent,
                        "limit": limit,
                        "tail": after_seq <= 0,
                    }),
                    TAPE_RPC_TIMEOUT,
                )
                .await
                .map_err(|e| e.to_string())?;
            serde_json::from_value::<SinceSeqReply>(val)
                .map(|r| r.entries)
                .map_err(|e| e.to_string())
        })
    }
}

// ---------------------------------------------------------------------------
// Standalone JSONL tape log reader (blob-slot & prefix-delta aware)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TapeHeader {
    pub session_id: Option<String>,
    pub trace_id: Option<String>,
    pub branch_id: Option<String>,
    pub model: Option<String>,
    pub parent_tape: Option<PathBuf>,
    pub parent_node_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TapeRecord {
    pub seq: u64,
    pub ts_ms: u64,
    pub duration_ms: u64,
    pub kind: String,
    pub input: Value,
    pub output: Value,
    pub plugin_state: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TapeNode {
    pub id: Option<String>,
    pub parent_id: Option<String>,
    #[serde(flatten)]
    pub record: TapeRecord,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TapeLog {
    pub header: TapeHeader,
    pub nodes: Vec<TapeNode>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct PluginStateDelta {
    set: BTreeMap<String, Value>,
    removed: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct MessagesPrefix {
    base: String,
    len: usize,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct WireTapeNode {
    id: Option<String>,
    parent_id: Option<String>,
    plugin_state_delta: Option<PluginStateDelta>,
    input_messages_prefix: Option<MessagesPrefix>,
    #[serde(flatten)]
    record: TapeRecord,
}

fn blobs_dir(tape: &Path) -> PathBuf {
    let par = tape.parent().unwrap_or(Path::new("."));
    par.parent()
        .filter(|gd| gd.ends_with("trajectories"))
        .and_then(Path::parent)
        .unwrap_or(par)
        .join("blobs")
}

fn blob_ref(val: &Value) -> Option<&str> {
    let obj = val.as_object()?;
    (obj.len() == 1).then(|| obj.get(BLOB_KEY)?.as_str()).flatten()
}

fn read_blob_bytes(tape: &Path, sha: &str) -> Result<(PathBuf, Vec<u8>), String> {
    let sha = non_empty(sha)
        .filter(|s| {
            s.len() == 64
                && s.bytes().all(|b| b.is_ascii_hexdigit())
                && !s.contains(['/', '\\', '\0'])
                && !s.contains("..")
        })
        .ok_or_else(|| format!("invalid tape blob sha256 '{}'", sha.trim()))?;
    let fname = format!("{}.json", sha.to_ascii_lowercase());
    let primary = blobs_dir(tape).join(&fname);
    match fs::read(&primary) {
        Ok(bytes) => Ok((primary, bytes)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound || !primary.is_file() => {
            let par = tape
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let fallback = par.join("blobs").join(&fname);
            if fallback == primary {
                Err(format!("{}: {err}", primary.display()))
            } else {
                let bytes =
                    fs::read(&fallback).map_err(|e| format!("{}: {e}", fallback.display()))?;
                Ok((fallback, bytes))
            }
        }
        Err(err) => Err(format!("{}: {err}", primary.display())),
    }
}

fn read_blob(tape: &Path, sha: &str) -> Result<Value, String> {
    let (blob_path, bytes) = read_blob_bytes(tape, sha)?;
    let expected = sha.trim().to_ascii_lowercase();
    let actual = sha256_hex(&bytes);
    if actual != expected {
        return Err(format!(
            "tape blob integrity mismatch for '{}': expected {expected}, got {actual}",
            blob_path.display()
        ));
    }
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

fn resolve_blob_slot(
    tape: &Path,
    slot: &mut Value,
    cache: &mut HashMap<String, Value>,
) -> Result<bool, String> {
    let Some(sha) = blob_ref(slot).map(str::to_owned) else {
        return Ok(false);
    };
    if let Some(cached) = cache.get(&sha) {
        *slot = cached.clone();
        return Ok(true);
    }
    let val = read_blob(tape, &sha)?;
    cache.insert(sha, val.clone());
    *slot = val;
    Ok(true)
}

fn decode_wire_node(
    path: &Path,
    wire: WireTapeNode,
    nodes: &[TapeNode],
    id_to_idx: &HashMap<String, usize>,
    blob_cache: &mut HashMap<String, Value>,
) -> Result<TapeNode, String> {
    let mut node = TapeNode { id: wire.id, parent_id: wire.parent_id, record: wire.record };
    let label = node.id.as_deref().unwrap_or("<unnamed>");

    let input_was_blob = resolve_blob_slot(path, &mut node.record.input, blob_cache)?;
    if !input_was_blob && node.record.kind == "model" {
        if let Some(obj) = node.record.input.as_object_mut() {
            if let Some(msgs) = obj.get_mut("messages").and_then(Value::as_array_mut) {
                for msg in msgs {
                    resolve_blob_slot(path, msg, blob_cache)?;
                }
            }
            if let Some(tools) = obj.get_mut("tools") {
                resolve_blob_slot(path, tools, blob_cache)?;
            }
        }
    }
    if let Some(prefix) = wire.input_messages_prefix {
        let base_idx = *id_to_idx.get(&prefix.base).ok_or_else(|| {
            format!("tape node '{label}' references missing messages base '{}'", prefix.base)
        })?;
        let base_msgs = nodes[base_idx]
            .record
            .input
            .get("messages")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                format!(
                    "tape node '{label}' messages base '{}' has no messages array",
                    prefix.base
                )
            })?;
        if prefix.len > base_msgs.len() {
            return Err(format!(
                "tape node '{label}' messages prefix len {} exceeds base '{}' len {}",
                prefix.len,
                prefix.base,
                base_msgs.len()
            ));
        }
        let suffix = node
            .record
            .input
            .get_mut("messages")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| {
                format!("tape node '{label}' has input_messages_prefix without messages array")
            })?;
        let mut full = Vec::with_capacity(prefix.len + suffix.len());
        full.extend_from_slice(&base_msgs[..prefix.len]);
        full.append(suffix);
        *suffix = full;
    }
    resolve_blob_slot(path, &mut node.record.output, blob_cache)?;
    if let Some(delta) = wire.plugin_state_delta {
        if !node.record.plugin_state.is_empty() {
            return Err(format!(
                "tape node '{label}' specifies both plugin_state and plugin_state_delta"
            ));
        }
        let pid = node.parent_id.as_deref().and_then(non_empty).ok_or_else(|| {
            format!("tape node '{label}' has plugin_state_delta without parent_id")
        })?;
        let parent_idx = *id_to_idx.get(pid).ok_or_else(|| {
            format!("tape node '{label}' plugin_state_delta references missing parent '{pid}'")
        })?;
        let mut ps = nodes[parent_idx].record.plugin_state.clone();
        for k in delta.removed {
            ps.remove(&k);
        }
        for (k, mut v) in delta.set {
            resolve_blob_slot(path, &mut v, blob_cache)?;
            ps.insert(k, v);
        }
        node.record.plugin_state = ps;
    } else {
        for v in node.record.plugin_state.values_mut() {
            resolve_blob_slot(path, v, blob_cache)?;
        }
    }
    Ok(node)
}

/// Reads a recorded JSONL tape file (including content-addressed `$blob` slots and
/// `input_messages_prefix` deltas) into a standalone [`TapeLog`].
pub fn read_tape_log(path: &Path) -> Result<TapeLog, String> {
    let mut log = TapeLog::default();
    let mut id_to_idx: HashMap<String, usize> = HashMap::new();
    let mut blob_cache: HashMap<String, Value> = HashMap::new();
    let mut reader =
        BufReader::new(File::open(path).map_err(|e| format!("{}: {e}", path.display()))?);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).map_err(|e| format!("{}: {e}", path.display()))? == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let val: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        if let Some(hdr) = val.get("header") {
            log.header = serde_json::from_value(hdr.clone()).map_err(|e| e.to_string())?;
        } else {
            let wire: WireTapeNode = serde_json::from_value(val).map_err(|e| e.to_string())?;
            let node = decode_wire_node(path, wire, &log.nodes, &id_to_idx, &mut blob_cache)?;
            if let Some(id) = node.id.as_deref().and_then(non_empty) {
                id_to_idx.insert(id.to_string(), log.nodes.len());
            }
            log.nodes.push(node);
        }
    }
    Ok(log)
}

/// Extracts the active linear branch of nodes from a [`TapeLog`].
pub fn extract_branch(log: &TapeLog, tid: Option<&str>) -> Result<Vec<TapeNode>, String> {
    let nodes = &log.nodes;
    if nodes.is_empty() {
        if let Some(t) = tid {
            return Err(format!("tape node id '{t}' not found"));
        }
        return Ok(Vec::new());
    }
    let ids: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| n.id.as_deref().and_then(non_empty).map(|id| (id, i)))
        .collect();
    let mut idx = match tid {
        Some(t) => *ids.get(t).ok_or_else(|| format!("tape node id '{t}' not found"))?,
        None if ids.is_empty() => return Ok(nodes.clone()),
        None => {
            let (mut seen, mut roots) = (HashSet::new(), 0usize);
            let br = nodes.iter().any(|n| match n.parent_id.as_deref().and_then(non_empty) {
                Some(p) if ids.contains_key(p) => !seen.insert(p),
                _ => {
                    roots += 1;
                    roots > 1
                }
            });
            if !br {
                return Ok(nodes.clone());
            }
            nodes
                .iter()
                .rposition(|n| n.record.kind == "turn.done" && n.id.is_some())
                .unwrap_or(nodes.len() - 1)
        }
    };
    let (mut rev, mut vis) = (Vec::new(), HashSet::new());
    while vis.insert(idx) {
        rev.push(idx);
        match nodes[idx].parent_id.as_deref().and_then(non_empty) {
            Some(p) if ids.contains_key(p) => idx = ids[p],
            Some(p) if log.header.parent_node_id.as_deref() != Some(p) && idx != 0 => {
                return Err(format!("missing parent_id '{p}'"));
            }
            _ => {
                rev.reverse();
                return Ok(rev.into_iter().map(|i| nodes[i].clone()).collect());
            }
        }
    }
    Err(format!(
        "cycle in tape parent_id at '{}'",
        nodes[idx].id.as_deref().unwrap_or("<unnamed>")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::plugin::{register_builtin_plugin, BuiltinEntry};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Once;

    #[tokio::test]
    async fn tape_rpc_session_inproc_env_request_and_shutdown() {
        static INIT: Once = Once::new();
        static SAW_SHUTDOWN: AtomicBool = AtomicBool::new(false);
        const NAME: &str = "insights-unit-tape-ok";
        const BIN: &str = "insights-unit-tape-ok-bin";
        INIT.call_once(|| {
            register_builtin_plugin(BuiltinEntry::new(NAME, BIN, None, |launch, r, w| async move {
                let env = launch.spec.env;
                let mut reg = RpcRegistry::new();
                reg.register_rpc(METHOD_PLUGIN_HELLO, |_: HelloParams| async move {
                    Ok(HelloReply {
                        rpc_version: CORE_PLUGIN_RPC_VERSION,
                        name: Some(NAME.to_string()),
                        ..Default::default()
                    })
                })?;
                reg.register_rpc("test/env", move |_: Value| {
                    let env = env.clone();
                    async move { Ok(json!(env)) }
                })?;
                let notify = Arc::new(tokio::sync::Notify::new());
                let notify_s = Arc::clone(&notify);
                reg.register_notify(METHOD_PLUGIN_SHUTDOWN, move |_: ShutdownParams| {
                    let notify_s = Arc::clone(&notify_s);
                    async move {
                        SAW_SHUTDOWN.store(true, Ordering::Release);
                        notify_s.notify_one();
                        Ok(())
                    }
                })?;
                let peer = RpcPeer::spawn(TokioBufReader::new(r), w, reg);
                tokio::select! {
                    _ = notify.notified() => peer.close(),
                    _ = peer.wait_closed() => {}
                }
                Ok(())
            }));
        });

        let mut env = BTreeMap::new();
        env.insert("IMP_TAPE_DISABLED".into(), "1".into());
        let spec = PluginSpec {
            name: NAME.into(),
            cmd: vec![BIN.into()],
            env,
            handshake: Some(true),
            handshake_timeout_ms: Some(2_000),
            ..Default::default()
        };
        let session = TapeRpcSession::spawn(&spec, "insights-query").await.unwrap();
        let got = session.request("test/env", &json!({}), Duration::from_secs(2)).await.unwrap();
        assert_eq!(got["IMP_TAPE_DISABLED"], "1");
        assert_eq!(got["IMP_PLUGIN_NAME"], NAME);
        assert_eq!(got["IMP_AGENT_ID"], "insights-query");
        session.shutdown_with_timeouts(Duration::from_millis(500), Duration::from_millis(200)).await;
        assert!(SAW_SHUTDOWN.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn tape_rpc_session_rejects_mismatched_rpc_version() {
        static INIT: Once = Once::new();
        const NAME: &str = "insights-unit-tape-badver";
        const BIN: &str = "insights-unit-tape-badver-bin";
        INIT.call_once(|| {
            register_builtin_plugin(BuiltinEntry::new(NAME, BIN, None, |_launch, r, w| async move {
                let mut reg = RpcRegistry::new();
                reg.register_rpc(METHOD_PLUGIN_HELLO, |_: HelloParams| async move {
                    Ok(HelloReply { rpc_version: 999, ..Default::default() })
                })?;
                let peer = RpcPeer::spawn(TokioBufReader::new(r), w, reg);
                peer.wait_closed().await;
                Ok(())
            }));
        });

        let spec = PluginSpec {
            name: NAME.into(),
            cmd: vec![BIN.into()],
            handshake: Some(true),
            handshake_timeout_ms: Some(2_000),
            ..Default::default()
        };
        let err = match TapeRpcSession::spawn(&spec, "insights-query").await {
            Ok(_) => panic!("expected rpc_version mismatch error"),
            Err(e) => e,
        };
        assert!(err.contains("rpc_version=999"), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn tape_rpc_session_oop_sets_env_redacts_stderr_and_reaps_group() {
        let tmp = tempfile::TempDir::new().unwrap();
        let fake_token = format!("{}{}", "sk-", "testfake0123456789abcdef");
        let env_file = tmp.path().join("env.txt");
        let mut env = BTreeMap::new();
        env.insert("IMP_TAPE_DISABLED".into(), "1".into());
        env.insert("TEST_STDERR_SAMPLE".into(), fake_token.clone());
        let fail_spec = PluginSpec {
            name: "insights-unit-oop-fail".into(),
            cmd: vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '%s|%s|%s|%s' \"$IMP_DIE_WITH_PARENT\" \"$IMP_PLUGIN_NAME\" \"$IMP_AGENT_ID\" \"$IMP_TAPE_DISABLED\" > \"$1\"; printf 'boom %s\\n' \"$TEST_STDERR_SAMPLE\" >&2; exit 7".into(),
                "sh".into(),
                env_file.to_string_lossy().into_owned(),
            ],
            env,
            handshake: Some(true),
            handshake_timeout_ms: Some(2_000),
            ..Default::default()
        };
        let err = match TapeRpcSession::spawn(&fail_spec, "insights-query").await {
            Ok(_) => panic!("expected handshake failure"),
            Err(e) => e,
        };
        assert!(err.contains("plugin/hello handshake failed"), "{err}");
        assert!(err.contains("boom"), "{err}");
        assert!(!err.contains(&fake_token), "stderr leaked secret: {err}");
        assert!(err.contains(impromptu_core::redact::REDACTED), "{err}");
        assert_eq!(
            fs::read_to_string(&env_file).unwrap(),
            "1|insights-unit-oop-fail|insights-query|1"
        );

        let pid_file = tmp.path().join("pids.txt");
        let stall_spec = PluginSpec {
            name: "insights-unit-oop-stall".into(),
            cmd: vec![
                "/bin/sh".into(),
                "-c".into(),
                "sleep 60 >/dev/null & printf '%s %s\\n' \"$$\" \"$!\" > \"$1\"; exec 1>&-; sleep 60".into(),
                "sh".into(),
                pid_file.to_string_lossy().into_owned(),
            ],
            handshake: Some(true),
            handshake_timeout_ms: Some(5_000),
            ..Default::default()
        };
        let stall_err = match TapeRpcSession::spawn(&stall_spec, "insights-query").await {
            Ok(_) => panic!("expected handshake failure on closed stdout"),
            Err(e) => e,
        };
        assert!(stall_err.contains("plugin/hello handshake failed"), "{stall_err}");
        let raw = fs::read_to_string(&pid_file).expect("stub must write leader and child pids");
        let pids: Vec<i32> =
            raw.split_whitespace().filter_map(|s| s.parse::<i32>().ok()).collect();
        assert_eq!(pids.len(), 2, "unexpected pid file: {raw:?}");
        let leader = nix::unistd::Pid::from_raw(pids[0]);
        assert_eq!(
            nix::sys::signal::kill(leader, None),
            Err(nix::errno::Errno::ESRCH),
            "leader pid {} was not reaped",
            pids[0]
        );
        let child = nix::unistd::Pid::from_raw(pids[1]);
        let mut gone = false;
        for _ in 0..50 {
            if nix::sys::signal::kill(child, None) == Err(nix::errno::Errno::ESRCH) {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(gone, "grandchild pid {} survived process-group kill", pids[1]);
    }
}
