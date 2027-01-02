//! Pure, zero-I/O Store extension traits, target/URI helpers, schema/validator hooks, and
//! host reverse-RPC bridge contracts (`store/{read,try_read_table,commit,ensure_table,open_sibling}`).
//!
//! Keeps `StoreBackend` itself unchanged so backend conformance matrices remain exact, and carries
//! zero `std::{env,fs,net,process}`, zero `tokio::{fs,net,process,io}`, and zero
//! `agent`/`protocol`/`pkg` imports.

use super::backend::{
    is_valid_store_uid, validate_sibling_filename, validate_snapshot_reads, StoreBackend,
};
use super::events::{AgentCommandError, AgentCommandNode};
use super::orm::{
    is_builtin_store_table, ColSpec, ColType, EdgeSchema, Filter, IndexSpec, NodeSchema, OrderBy,
    SqlVal, TableQuery, TableSchema, TableSpec, TypedEdge, TypedNode, TOPIC_TAG_PREFIX,
};
use super::wire::{
    is_human_principal, opt_trimmed, Caller, CommitCallerAuth, CommitError, CommitMeta, CommitOp,
    CommitPrivilege, CommitProvenance, CommitResult, Handle, Precondition, StoreEvent,
    StoreRead, StoreReadResult, StoreSubscription, DEFAULT_HUMAN_PRINCIPAL,
};
use crate::rpc::{RpcError, RpcErrorCode};
use crate::tool::trust::TRUSTED_STORES_KEY;
use crate::tool::DoorClass;
use crate::{Context, Input, StateFn};
use ::core::net::{IpAddr, Ipv6Addr};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, OnceLock, RwLock};

// ── Shared constants & environment variable names ─────────────────────────────────────────────

/// Canonical error prefix marking Store permission-denied failures.
pub const PERMISSION_DENIED_PREFIX: &str = "permission denied: ";

/// Environment variable pointing to a shared `impromptu-store` Unix-domain socket.
pub const STORE_SOCKET_ENV: &str = "IMP_STORE_SOCKET";

/// Optional backend identifier naming the Store backend served by [`STORE_SOCKET_ENV`]
/// (for example `"postgres"`). When unset, [`STORE_SOCKET_ENV`] applies strictly to SQLite
/// targets so remote/plugin stores and local SQLite stores never cross-dial each other.
pub const STORE_SOCKET_BACKEND_ENV: &str = "IMP_STORE_SOCKET_BACKEND";

/// Environment override selecting the standalone `impromptu-store` executable path.
pub const STORE_BIN_ENV: &str = "IMP_STORE_BIN";

/// Environment variable naming the active Store target path or URI.
pub const STORE_BACKEND_ENV_TARGET: &str = "IMP_STORE_TARGET";

/// Reserved delimiter separating `<owner>` from `<name>` on user-owned agent principals.
pub const OWNER_HANDLE_DELIM: &str = "--";

/// Store metadata graph node (legacy tenancy keys are stripped on boot migration; ADR 0001 §4.1).
pub const STORE_META_NODE_ID: &str = "store:meta";

/// Canonical membership table name.
pub const STORE_MEMBERS_TABLE: &str = "store_members";

/// `store_meta` key recording completion of the one-shot ADR 0001 Phase 1 tenancy migration.
pub const TENANCY_MIGRATION_VERSION_KEY: &str = "tenancy_migration_version";

/// Current `store_meta['tenancy_migration_version']` marker value.
pub const TENANCY_MIGRATION_VERSION_V1: &str = "1";

/// `store_meta` key recording completion of the one-shot ADR 0001 §5.4 store-wide
/// `state:human:owner:*` key migration (and post-1a `store:meta`/`policy:rbac` strip).
pub const STORE_WIDE_STATE_MIGRATION_VERSION_KEY: &str = "store_wide_state_migration_version";

/// Current `store_meta['store_wide_state_migration_version']` marker value.
pub const STORE_WIDE_STATE_MIGRATION_VERSION_V1: &str = "1";

/// Legacy `store:meta` tag marking a shared / multi-user Store (stripped by tenancy migration).
pub const LEGACY_MULTI_USER_META_TAG: &str = "mode:multi-user";

/// Legacy `store:meta` body keys stripped by the one-shot tenancy migration (ADR 0001 §5.5).
pub const LEGACY_STORE_META_TENANCY_KEYS: [&str; 3] = ["profile", "tenancy", "multi_user"];

/// Trusted-context key carrying the host-derived per-turn [`TurnStoreScope`].
pub const TRUSTED_TURN_STORE: &str = "turn_store";

/// Replacement placeholder used for redacted passwords inside Store URIs.
pub const REDACTED_URI_PASSWORD: &str = "<redacted>";

/// Returns `true` when `err` reports an unregistered dynamic table and is not a permission error.
pub fn is_unregistered_table_err(err: &str) -> bool {
    err.contains("is not registered")
        && !err.to_ascii_lowercase().contains(PERMISSION_DENIED_PREFIX)
}

// ── Pure Store target classification & URI redaction ───────────────────────────────────────────

/// Returns `true` for in-process null-sink `"noop"` targets (`noop`, `noop://`, `:noop:`).
pub fn is_noop_target(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "noop" | "noop://" | ":noop:")
}

/// Returns `true` for in-memory Store targets (`memory`, `memory://`, `:memory:`).
pub fn is_memory_target(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "memory" | "memory://" | ":memory:")
}

/// Splits a non-`file`, non-`memory` `<scheme>://<rest>` Store URI into `(scheme, rest)`.
pub fn parse_store_uri_scheme(raw: &str) -> Option<(&str, &str)> {
    let trimmed = raw.trim();
    let idx = trimmed.find("://")?;
    let scheme = &trimmed[..idx];
    if scheme.is_empty()
        || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'))
        || scheme.eq_ignore_ascii_case("file")
        || scheme.eq_ignore_ascii_case("memory")
    {
        return None;
    }
    Some((scheme, &trimmed[idx + 3..]))
}

/// Returns `true` when `raw` parses as a `<scheme>://...` Store URI (excluding `file`/`memory`).
pub fn is_remote_store_target(raw: &str) -> bool {
    parse_store_uri_scheme(raw).is_some()
}

/// Returns `true` when `raw` names a non-local Store URI (excluding local filesystem paths,
/// `sqlite://`, `memory`, and `noop` targets).
pub fn is_remote_origin_target(raw: &str) -> bool {
    let trimmed = raw.trim();
    is_remote_store_target(trimmed)
        && !trimmed.to_ascii_lowercase().starts_with("sqlite://")
        && !is_memory_target(trimmed)
        && !is_noop_target(trimmed)
}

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

/// Replaces embedded URI passwords (`scheme://user:pw@host`, `?password=pw`, and credentialed
/// `?direct_url=...`) with `<redacted>` while leaving local filesystem paths and passwordless
/// URIs untouched. Idempotent.
pub fn redact_store_uri(raw: &str) -> String {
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

/// Redacts embedded URI passwords in a displayable store [`Path`] (leaving local paths intact).
pub fn redact_store_path(path: &Path) -> String {
    redact_store_uri(&path.to_string_lossy())
}

/// Scans arbitrary text (errors, logs, diagnostics, JSON strings) and redacts passwords inside
/// every embedded `scheme://...` URI to `<redacted>`.
pub fn redact_uri_passwords_in_text(raw: &str) -> String {
    if !raw.contains("://") {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find("://") {
        let sep = cursor + rel;
        let mut s_start = sep;
        while s_start > cursor {
            let b = bytes[s_start - 1];
            if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_') {
                s_start -= 1;
            } else {
                break;
            }
        }
        if !is_uri_scheme_str(&raw[s_start..sep]) {
            out.push_str(&raw[cursor..sep + 3]);
            cursor = sep + 3;
            continue;
        }
        out.push_str(&raw[cursor..s_start]);
        let mut end = sep + 3;
        let mut bracket_depth = 0usize;
        while end < bytes.len() {
            if bytes[end..].starts_with(REDACTED_URI_PASSWORD.as_bytes()) {
                end += REDACTED_URI_PASSWORD.len();
                continue;
            }
            let b = bytes[end];
            if b == b'[' {
                bracket_depth += 1;
                end += 1;
                continue;
            }
            if b == b']' && bracket_depth > 0 {
                bracket_depth -= 1;
                end += 1;
                continue;
            }
            if b.is_ascii_whitespace()
                || matches!(
                    b,
                    b'"' | b'\'' | b'`' | b'<' | b'>' | b')' | b']' | b',' | b';' | b'\\'
                )
            {
                break;
            }
            end += 1;
        }
        out.push_str(&redact_store_uri(&raw[s_start..end]));
        cursor = end;
    }
    out.push_str(&raw[cursor..]);
    out
}

/// Recursively redacts embedded URI passwords inside JSON string values in place,
/// skipping allocations for strings that cannot contain a credentialed URI.
pub fn redact_json_uri_passwords_in_place(val: &mut Value) {
    match val {
        Value::String(s) => {
            if s.contains("://") && (s.contains('@') || s.contains('?')) {
                let scrubbed = redact_uri_passwords_in_text(s);
                if scrubbed != *s {
                    *s = scrubbed;
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_json_uri_passwords_in_place(item);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                redact_json_uri_passwords_in_place(v);
            }
        }
        _ => {}
    }
}

/// Returns a canonicalized path string for local SQLite stores (resolving the parent directory
/// through the caller-supplied `canonicalize_dir` hook so `core::state` stays zero-I/O), preserves
/// in-memory targets verbatim, and returns a password-redacted URI string for remote store targets.
pub fn canonical_store_path_str_with(
    store_path: &Path,
    canonicalize_dir: impl FnOnce(&Path) -> Option<PathBuf>,
) -> String {
    let raw = store_path.to_string_lossy();
    if is_memory_target(&raw) {
        return raw.into_owned();
    }
    if is_remote_store_target(&raw) {
        return redact_store_uri(&raw);
    }
    let abs = match (store_path.parent(), store_path.file_name()) {
        (Some(parent), Some(name)) => {
            let dir = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
            canonicalize_dir(dir).unwrap_or_else(|| dir.to_path_buf()).join(name)
        }
        _ => store_path.to_path_buf(),
    };
    abs.to_string_lossy().into_owned()
}

/// Returns `true` when `backend` targets a remote or distributed Store rather than a local SQLite
/// file, in-memory store, or local RPC proxy over a local SQLite file.
pub fn is_remote_backend_origin(backend: &dyn StoreBackend) -> bool {
    backend
        .path()
        .is_some_and(|path| is_remote_origin_target(&path.to_string_lossy()))
        || backend.is_distributed()
}

fn percent_decode_strict(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_nibble(*bytes.get(i + 1)?)?;
            let lo = hex_nibble(*bytes.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn is_safe_unix_socket_path(path: &str) -> bool {
    path.len() > 1
        && path.starts_with('/')
        && !path.contains("//")
        && !path.contains([',', '\\'])
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|seg| seg == "..")
}

fn is_loopback_host_value(host: &str, allow_socket: bool) -> bool {
    if allow_socket && host.starts_with('/') {
        return is_safe_unix_socket_path(host);
    }
    !host.is_empty()
        && !host.contains(['[', ']', ',', '\0', '\\', '@', '/'])
        && !host.chars().any(char::is_whitespace)
        && (host.eq_ignore_ascii_case("localhost")
            || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()))
}

fn is_valid_optional_port(port: &str) -> bool {
    port.is_empty() || port.parse::<u16>().is_ok()
}

fn parse_uri_hostport(hostport: &str) -> Result<Option<String>, ()> {
    if hostport.is_empty() {
        return Ok(None);
    }
    if hostport.contains([',', '\\', '\0']) || hostport.chars().any(char::is_whitespace) {
        return Err(());
    }
    if let Some(after_open) = hostport.strip_prefix('[') {
        let (ipv6, after_close) = after_open.split_once(']').ok_or(())?;
        ipv6.parse::<Ipv6Addr>().map_err(|_| ())?;
        if let Some(port) = after_close.strip_prefix(':') {
            if !is_valid_optional_port(port) {
                return Err(());
            }
        } else if !after_close.is_empty() {
            return Err(());
        }
        return Ok(Some(ipv6.to_string()));
    }
    if hostport.contains(['[', ']']) {
        return Err(());
    }
    let (raw_host, raw_port) = match hostport.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (hostport, None),
    };
    if raw_port.is_some_and(|p| !is_valid_optional_port(p)) {
        return Err(());
    }
    if raw_host.is_empty() {
        return Ok(None);
    }
    percent_decode_strict(raw_host).map(Some).ok_or(())
}

fn query_loopback_hosts(
    query: Option<&str>,
    allow_socket: bool,
    allow_direct_url: bool,
) -> Option<bool> {
    let Some(q) = query else {
        return Some(false);
    };
    let mut saw_host = false;
    for pair in q.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match percent_decode_lossy(k).trim().to_ascii_lowercase().as_str() {
            "host" => {
                let decoded = percent_decode_strict(v)?;
                if !is_loopback_host_value(&decoded, allow_socket) {
                    return None;
                }
                saw_host = true;
            }
            "hostaddr" => {
                let decoded = percent_decode_strict(v)?;
                if !decoded.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()) {
                    return None;
                }
                saw_host = true;
            }
            "direct_url" => {
                if !allow_direct_url {
                    return None;
                }
                let decoded = percent_decode_strict(v)?;
                if !is_loopback_store_target_inner(&decoded, true) {
                    return None;
                }
            }
            _ => {}
        }
    }
    Some(saw_host)
}

fn is_loopback_store_target_inner(raw: &str, nested_direct_url: bool) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return false;
    }
    if !nested_direct_url && (is_memory_target(trimmed) || is_noop_target(trimmed)) {
        return true;
    }
    let Some((scheme, rest)) = trimmed.split_once("://").filter(|(s, _)| {
        !s.is_empty()
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_'))
    }) else {
        return !nested_direct_url;
    };
    if scheme.eq_ignore_ascii_case("sqlite") {
        return !nested_direct_url;
    }
    let before_frag = rest.split_once('#').map_or(rest, |(b, _)| b);
    let (auth_and_path, query) = match before_frag.split_once('?') {
        Some((ap, q)) => (ap, Some(q)),
        None => (before_frag, None),
    };
    let (authority, path) = match auth_and_path.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (auth_and_path, None),
    };
    if authority.contains('\\') {
        return false;
    }
    if scheme.eq_ignore_ascii_case("file") {
        return !nested_direct_url
            && (authority.is_empty() || is_loopback_host_value(authority, false));
    }
    if scheme.eq_ignore_ascii_case("unix") {
        let Some(raw_path) = path else {
            return false;
        };
        let Some(decoded) = percent_decode_strict(raw_path) else {
            return false;
        };
        return !nested_direct_url
            && authority.is_empty()
            && is_safe_unix_socket_path(&format!("/{decoded}"))
            && query_loopback_hosts(query, false, false).is_some();
    }
    let is_pg =
        scheme.eq_ignore_ascii_case("postgres") || scheme.eq_ignore_ascii_case("postgresql");
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let Ok(auth_host) = parse_uri_hostport(hostport) else {
        return false;
    };
    if let Some(ref host) = auth_host {
        if !is_loopback_host_value(host, is_pg) {
            return false;
        }
    }
    let Some(saw_query_host) = query_loopback_hosts(query, is_pg, !nested_direct_url) else {
        return false;
    };
    auth_host.is_some() || (is_pg && saw_query_host)
}

/// Returns `true` when `raw` names a local path, `sqlite://`, `memory`, `noop`, `unix:///` socket,
/// or a URI whose authority (and any `host`/`hostaddr`/`direct_url` query parameter) resolves
/// strictly to a loopback host or safe PostgreSQL Unix-socket directory.
pub fn is_loopback_store_target(raw: &str) -> bool {
    is_loopback_store_target_inner(raw, false)
}

// ── StoreAccessMode, StoreProfile, StoreTarget, StoreBackendOpener & TurnStoreResolver ─────────

/// Access mode for a Store attachment (`specs/multi-user.md`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreAccessMode {
    Ro,
    #[default]
    Rw,
}

impl StoreAccessMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ro => "ro",
            Self::Rw => "rw",
        }
    }

    pub const fn is_read_only(self) -> bool {
        matches!(self, Self::Ro)
    }
}

/// Tenancy and trust profile for a Store attachment (`specs/multi-user.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreProfile {
    Personal,
    Shared,
}

impl StoreProfile {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Shared => "shared",
        }
    }

    pub const fn is_personal(self) -> bool {
        matches!(self, Self::Personal)
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "personal" => Some(Self::Personal),
            "shared" => Some(Self::Shared),
            _ => None,
        }
    }
}

/// Resolves whether a Store attachment runs in `client_only` mode (suppressing singleton
/// background loops such as scheduled cron firing).
///
/// Read-only attachments always resolve to `true`. Otherwise, an explicit `configured` boolean is
/// honored, and omitted values default to `false` only for writable `Personal` primaries and
/// `true` for non-primary or `Shared` attachments.
pub const fn resolve_client_only(
    primary: bool,
    mode: StoreAccessMode,
    profile: StoreProfile,
    configured: Option<bool>,
) -> bool {
    if mode.is_read_only() {
        return true;
    }
    match configured {
        Some(v) => v,
        None => !primary || !profile.is_personal(),
    }
}

/// Pure parsed Store target (SQLite path, in-memory store, or `<scheme>://...` URI).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum StoreTarget {
    Sqlite(PathBuf),
    Memory,
    Uri(String),
}

impl StoreTarget {
    /// Parses `raw` without consulting the filesystem or environment variables.
    pub fn parse(raw: &str) -> Result<Self, String> {
        Self::parse_with(raw, |p| PathBuf::from(p))
    }

    /// Parses `raw`, resolving local SQLite paths through the caller-supplied `resolve_path` hook.
    pub fn parse_with(
        raw: &str,
        resolve_path: impl FnOnce(&str) -> PathBuf,
    ) -> Result<Self, String> {
        let t = raw.trim();
        if t.is_empty() {
            return Err("store target must not be empty".into());
        }
        if t.eq_ignore_ascii_case("memory") || t.eq_ignore_ascii_case("memory://") {
            return Ok(Self::Memory);
        }
        if let Some((scheme, rest)) = t.split_once("://") {
            if !scheme.is_empty()
                && scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
            {
                if scheme.eq_ignore_ascii_case("sqlite") {
                    let p = rest.trim();
                    if p.is_empty() {
                        return Err("sqlite:// target requires a file path".into());
                    }
                    return Ok(Self::Sqlite(resolve_path(p)));
                }
                return Ok(Self::Uri(t.to_string()));
            }
        }
        Ok(Self::Sqlite(resolve_path(t)))
    }
}

/// Host-injected opener returning a hook-preserving [`StoreBackend`] for a [`StoreTarget`].
pub trait StoreBackendOpener: Send + Sync {
    fn open_backend(&self, target: &StoreTarget) -> Result<Arc<dyn StoreBackend>, String>;
}

/// Read vs write classification for Store-routed tool calls enforced against [`TurnStoreScope`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreAccessKind {
    Read,
    Write,
}

impl StoreAccessKind {
    pub const fn from_door(door: DoorClass) -> Self {
        match door {
            DoorClass::Read => Self::Read,
            DoorClass::TwoWay | DoorClass::OneWay => Self::Write,
        }
    }
}

/// Host-derived per-turn Store scope installed at `ctx.trusted()["turn_store"]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TurnStoreScope {
    pub origin_alias: String,
    pub origin_uid: String,
    pub origin_profile: String,
    pub origin_remote: bool,
    pub acl_hash: String,
    pub allowed_read: Vec<String>,
    pub allowed_write: Vec<String>,
    pub initiating_principal: String,
    pub provenance: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition_key: Option<String>,
}

/// Resolved hook-preserving Store binding returned by [`TurnStoreResolver`].
#[derive(Clone)]
pub struct ResolvedTurnStore {
    pub alias: String,
    pub backend: Arc<dyn StoreBackend>,
    pub default_caller: Caller,
    pub primary: bool,
}

/// Host-injected multi-store router contract shared across `Context::extensions` and the host
/// reverse-RPC Store bridge without coupling plugins to the concrete store crate.
pub trait TurnStoreResolver: Send + Sync {
    fn resolve_turn_store(
        &self,
        store_arg: Option<&str>,
        trusted: Option<&BTreeMap<String, Value>>,
        access: StoreAccessKind,
    ) -> Result<ResolvedTurnStore, String>;
}

/// Validates a trimmed Store identifier (`1..=64` ASCII bytes matching `[A-Za-z0-9_-]+`).
pub fn validate_store_identifier(field: &str, raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > 64 {
        let m = if t.is_empty() { "must not be empty" } else { "must be <= 64 characters" };
        return Err(format!("{field} {m}"));
    }
    t.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        .then(|| t.into())
        .ok_or_else(|| format!("{field} '{t}' must match [A-Za-z0-9_-]+"))
}

/// Reads `trusted["stores"][alias]["mode"]` fail-closed: absent/`null`/`"rw"` returns `Ok(false)`,
/// `"ro"` returns `Ok(true)`, and any other value returns a `permission denied` error.
pub fn trusted_store_is_read_only(
    t: &BTreeMap<String, Value>,
    alias: &str,
) -> Result<bool, String> {
    let mode_val = opt_trimmed(Some(alias)).and_then(|a| {
        t.get(TRUSTED_STORES_KEY)
            .and_then(Value::as_object)
            .and_then(|m| m.get(&a))
            .and_then(Value::as_object)
            .and_then(|e| e.get("mode"))
    });
    let Some(mode_val) = mode_val else {
        return Ok(false);
    };
    match mode_val {
        Value::Null => Ok(false),
        Value::String(m) if m.eq_ignore_ascii_case("rw") => Ok(false),
        Value::String(m) if m.eq_ignore_ascii_case("ro") => Ok(true),
        other => Err(format!(
            "permission denied: store '{alias}' has invalid trusted mode {other}"
        )),
    }
}

/// Parses `ctx.trusted()["turn_store"]` fail-closed: returns `Ok(None)` when absent, `Err` when
/// present but malformed or missing `origin_alias`.
pub fn turn_store_scope_from_trusted(
    trusted: &BTreeMap<String, Value>,
) -> Result<Option<TurnStoreScope>, String> {
    let Some(raw) = trusted.get(TRUSTED_TURN_STORE) else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let scope: TurnStoreScope = serde_json::from_value(raw.clone()).map_err(|e| {
        let scrubbed = redact_uri_passwords_in_text(&e.to_string());
        format!("permission denied: malformed trusted turn_store scope: {scrubbed}")
    })?;
    if scope.origin_alias.trim().is_empty() {
        return Err("permission denied: trusted turn_store scope missing origin_alias".into());
    }
    if scope.origin_alias != scope.origin_alias.trim()
        || validate_store_identifier("store alias", &scope.origin_alias).is_err()
    {
        let scrubbed = redact_uri_passwords_in_text(&scope.origin_alias);
        return Err(format!(
            "permission denied: trusted turn_store scope has invalid origin_alias '{scrubbed}'"
        ));
    }
    Ok(Some(scope))
}

/// Normalizes and strictly validates an agent-supplied `store` alias argument (stripping an
/// optional `store:` prefix), rejecting empty strings, raw filesystem paths, and URIs with
/// `permission denied` and redacted URI passwords.
pub fn normalize_store_arg(raw: &str) -> Result<&str, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("permission denied: store alias must not be empty".into());
    }
    let alias = t.strip_prefix("store:").unwrap_or(t);
    if alias != alias.trim() || validate_store_identifier("store alias", alias).is_err() {
        let scrubbed = redact_uri_passwords_in_text(raw);
        return Err(format!("permission denied: invalid store alias '{scrubbed}'"));
    }
    Ok(alias)
}

/// Enforces [`TurnStoreScope`] `allowed_read` / `allowed_write` and `mode = "ro"` (from both
/// `local_read_only` and `trusted["stores"][alias]["mode"]`) fail-closed with redacted errors.
pub fn check_turn_store_access(
    alias: &str,
    scope: Option<&TurnStoreScope>,
    trusted: Option<&BTreeMap<String, Value>>,
    local_read_only: bool,
    access: StoreAccessKind,
) -> Result<(), String> {
    if trusted
        .and_then(|t| t.get(TRUSTED_STORES_KEY))
        .is_some_and(|v| !v.is_null() && !v.is_object())
    {
        return Err("permission denied: malformed trusted stores map".into());
    }
    match access {
        StoreAccessKind::Read => {
            if let Some(sc) = scope {
                if !sc.allowed_read.iter().any(|a| a == alias) {
                    return Err(format!(
                        "permission denied: read from store '{alias}' is outside turn_store.allowed_read (origin='{}')",
                        sc.origin_alias
                    ));
                }
            }
        }
        StoreAccessKind::Write => {
            if let Some(sc) = scope {
                if alias != sc.origin_alias && !sc.allowed_write.iter().any(|a| a == alias) {
                    return Err(format!(
                        "permission denied: write to store '{alias}' is outside turn_store.allowed_write (origin='{}')",
                        sc.origin_alias
                    ));
                }
            }
            let trusted_ro = match trusted {
                Some(t) => trusted_store_is_read_only(t, alias)
                    .map_err(|e| redact_uri_passwords_in_text(&e))?,
                None => false,
            };
            if local_read_only || trusted_ro {
                return Err(format!(
                    "permission denied: store '{alias}' is mounted read-only (mode=ro)"
                ));
            }
            if let Some(sc) = scope {
                if !sc.allowed_write.iter().any(|a| a == alias) {
                    return Err(format!(
                        "permission denied: write to store '{alias}' is outside turn_store.allowed_write (origin='{}')",
                        sc.origin_alias
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Validated canonical entry parsed from `trusted["stores"][alias]`.
#[derive(Clone)]
pub struct TrustedStoreEntry {
    pub path: Option<String>,
    pub socket: Option<PathBuf>,
    pub auth_token: Option<String>,
    pub principal: Option<String>,
    pub role: Option<String>,
    pub store_uid: Option<String>,
    pub scope: Option<String>,
    pub primary: bool,
    pub read_only: bool,
}

impl fmt::Debug for TrustedStoreEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrustedStoreEntry")
            .field("path", &self.path.as_deref().map(redact_store_uri))
            .field("socket", &self.socket)
            .field("has_auth_token", &self.auth_token.is_some())
            .field("principal", &self.principal)
            .field("role", &self.role)
            .field("store_uid", &self.store_uid.as_deref().map(redact_uri_passwords_in_text))
            .field("scope", &self.scope)
            .field("primary", &self.primary)
            .field("read_only", &self.read_only)
            .finish()
    }
}

/// Parses `trusted["stores"]` fail-closed. When `has_scope` is `true`, an explicit empty `{}` map
/// is preserved as `Some(map)` so stamped turns fail closed instead of falling back to defaults.
pub fn parse_trusted_stores_map(
    trusted: Option<&BTreeMap<String, Value>>,
    has_scope: bool,
) -> Result<Option<&Map<String, Value>>, String> {
    match trusted.and_then(|t| t.get(TRUSTED_STORES_KEY)) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(m)) if !m.is_empty() || has_scope => Ok(Some(m)),
        Some(Value::Object(_)) => Ok(None),
        Some(_) => Err("permission denied: malformed trusted stores map".into()),
    }
}

/// Reads an optional trimmed non-empty string field from a `trusted["stores"][alias]` entry,
/// failing closed on non-string, non-null values.
pub fn trusted_entry_opt_str(
    entry: &Map<String, Value>,
    alias: &str,
    key: &str,
) -> Result<Option<String>, String> {
    match entry.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(opt_trimmed(Some(s))),
        Some(_) => Err(format!(
            "permission denied: trusted store '{alias}' field '{key}' must be a string"
        )),
    }
}

fn trusted_entry_primary_flag(entry: &Map<String, Value>, alias: &str) -> Result<bool, String> {
    match entry.get("primary") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!(
            "permission denied: trusted store '{}' field 'primary' must be a boolean",
            redact_uri_passwords_in_text(alias)
        )),
    }
}

/// Finds the unique `primary = true` alias in `trusted["stores"]`, rejecting non-boolean `primary`
/// flags and multiple primary entries.
pub fn trusted_stores_primary_alias(map: &Map<String, Value>) -> Result<Option<&str>, String> {
    let mut primary_alias: Option<&str> = None;
    for (k, v) in map {
        if let Some(obj) = v.as_object() {
            if trusted_entry_primary_flag(obj, k)?
                && primary_alias.replace(k.as_str()).is_some()
            {
                return Err("permission denied: multiple primary entries in trusted stores".into());
            }
        }
    }
    Ok(primary_alias)
}

/// Parses one canonical `trusted["stores"][alias]` object (accepting `path`/`target`, `socket`,
/// `auth_token`, `principal`, `role`, `store_uid`, `scope`, `primary`, and `mode`), treating blank
/// `store_uid` as unpinned and rejecting malformed field types or `mode` values.
pub fn parse_trusted_store_entry(
    trusted: &BTreeMap<String, Value>,
    alias: &str,
    raw_entry: &Value,
) -> Result<TrustedStoreEntry, String> {
    let entry = raw_entry.as_object().ok_or_else(|| {
        format!("permission denied: malformed trusted store entry for '{alias}'")
    })?;
    let primary = trusted_entry_primary_flag(entry, alias)?;
    let read_only =
        trusted_store_is_read_only(trusted, alias).map_err(|e| redact_uri_passwords_in_text(&e))?;
    let path = trusted_entry_opt_str(entry, alias, "path")?;
    let target = trusted_entry_opt_str(entry, alias, "target")?;
    Ok(TrustedStoreEntry {
        path: path.or(target),
        socket: trusted_entry_opt_str(entry, alias, "socket")?.map(PathBuf::from),
        auth_token: trusted_entry_opt_str(entry, alias, "auth_token")?,
        principal: trusted_entry_opt_str(entry, alias, "principal")?,
        role: trusted_entry_opt_str(entry, alias, "role")?,
        store_uid: trusted_entry_opt_str(entry, alias, "store_uid")?,
        scope: trusted_entry_opt_str(entry, alias, "scope")?,
        primary,
        read_only,
    })
}

/// Configured primary Store metadata loaded from `[store]` / `[[stores]]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrimaryStoreConfigMeta {
    pub alias: String,
    pub profile: Option<StoreProfile>,
    pub client_only: Option<bool>,
    pub read_only: bool,
    pub pinned_store_uid: Option<String>,
}

/// Effective primary alias and read-only attachment alias set loaded from `[store]` / `stores`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreAttachmentModes {
    pub primary_alias: Option<String>,
    pub read_only_aliases: BTreeSet<String>,
}

/// Host routing inputs passed to [`PluginStoreHost::resolve_turn_store`].
#[derive(Clone)]
pub struct TurnRouteRequest<'a> {
    pub label: &'a str,
    pub cfg_path: Option<&'a Path>,
    pub primary_target: Option<&'a StoreTarget>,
    pub primary_socket: Option<&'a Path>,
    pub cfg_store_id: Option<&'a str>,
    pub preconfigured: bool,
    pub fallback_caller: &'a Caller,
}

/// Routing outcome returned by [`PluginStoreHost::resolve_turn_store`].
#[derive(Clone)]
pub enum ResolvedTurnChoice {
    Primary {
        alias: String,
        caller: Caller,
        pinned_uid: Option<String>,
        role: Option<String>,
        write_deny: Option<String>,
    },
    HostDirect {
        raw: String,
        caller: Caller,
    },
    Opened {
        backend: Arc<dyn StoreBackend>,
        caller: Caller,
        is_primary: bool,
        role: Option<String>,
        write_deny: Option<String>,
    },
}

/// Host-injected runtime Store seam for in-process plugins that need ephemeral in-memory Stores,
/// config-backed [`StoreTarget`] opening, primary attachment metadata, and full multi-store
/// `turn_store` routing without a normal dependency on the concrete store crate.
pub trait PluginStoreHost: Send + Sync {
    fn in_memory_backend(&self) -> Arc<dyn StoreBackend>;

    fn open_from_config(
        &self,
        target: &StoreTarget,
        cfg_path: Option<&Path>,
    ) -> Result<Arc<dyn StoreBackend>, String>;

    /// Opens `target` using `cfg_path` and an optional explicit shared Store socket override
    /// (typically sourced from [`STORE_SOCKET_ENV`]).
    ///
    /// Fails closed when `store_socket` is `Some(_)` unless the host overrides this method, so an
    /// explicit socket override is never silently ignored.
    fn open_from_config_with_socket(
        &self,
        target: &StoreTarget,
        cfg_path: Option<&Path>,
        store_socket: Option<&Path>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        if store_socket.is_some() {
            return Err("PluginStoreHost does not support explicit store_socket override".into());
        }
        self.open_from_config(target, cfg_path)
            .map_err(|e| redact_uri_passwords_in_text(&e))
    }

    /// Opens the primary `target` strictly read-only for `alias` using `opts`.
    ///
    /// Fails closed by default (without echoing `target`, `alias`, or `opts`) so a host never
    /// silently falls back to a read-write open when read-only access was requested.
    fn open_primary_read_only(
        &self,
        _alias: &str,
        _target: &StoreTarget,
        _opts: &TurnRouteRequest<'_>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        Err("PluginStoreHost does not support read-only Store opens".into())
    }

    fn load_primary_store_config(
        &self,
        cfg_path: Option<&Path>,
        primary_target: Option<&StoreTarget>,
    ) -> Result<PrimaryStoreConfigMeta, String>;

    /// Loads the effective primary alias and full set of `mode = "ro"` attachment aliases from
    /// `cfg_path`.
    ///
    /// Fails closed when `cfg_path` is `Some(_)` unless overridden (without echoing `cfg_path` or
    /// `primary_target`), so non-primary read-only attachments are never silently dropped.
    fn load_store_attachment_modes(
        &self,
        cfg_path: Option<&Path>,
        _primary_target: Option<&StoreTarget>,
    ) -> Result<StoreAttachmentModes, String> {
        if cfg_path.is_some() {
            return Err(
                "PluginStoreHost does not support loading Store attachment modes from config"
                    .into(),
            );
        }
        Ok(StoreAttachmentModes::default())
    }

    fn has_scoped_router(&self, ctx: &Context) -> bool;

    /// Returns the alias of any host-attached Store extension bound on `ctx`.
    fn attached_store_alias(&self, _ctx: &Context) -> Option<String> {
        None
    }

    /// Returns `true` when `ctx`'s scoped Store router mounts `alias` read-only.
    ///
    /// Defaults to `self.has_scoped_router(ctx)` so a host exposing a scoped router that omits an
    /// override fails closed on writes while router-less hosts return `false`.
    fn router_store_is_read_only(&self, ctx: &Context, _alias: &str) -> bool {
        self.has_scoped_router(ctx)
    }

    fn resolve_turn_store(
        &self,
        requested_store: Option<&str>,
        inp: Option<&Input>,
        access: StoreAccessKind,
        opts: &TurnRouteRequest<'_>,
    ) -> Result<ResolvedTurnChoice, String>;
}

// ── Schema sink, known node kinds, commit validator & one-way approval ─────────────────────────

/// Object-safe registration sink for declarative [`NodeSchema`]s and [`EdgeSchema`]s.
pub trait GraphSchemaSink {
    fn register_node(&mut self, schema: NodeSchema) -> Result<(), String>;
    fn register_edge(&mut self, schema: EdgeSchema) -> Result<(), String>;
    fn node_schema(&self, kind: &str) -> Option<&NodeSchema>;
    fn edge_schema(&self, kind: &str) -> Option<&EdgeSchema>;

    fn has_node_kind(&self, kind: &str) -> bool {
        self.node_schema(kind).is_some()
    }
}

/// Registers `T::schema()` for a [`TypedNode`] into `sink`, verifying `T::KIND == schema.kind`.
pub fn register_typed_node_into<T: TypedNode>(
    sink: &mut dyn GraphSchemaSink,
) -> Result<(), String> {
    let kind = T::kind()?;
    let schema = T::schema();
    if schema.kind != kind {
        return Err(format!(
            "typed node KIND '{}' mismatches schema kind '{}'",
            kind, schema.kind
        ));
    }
    sink.register_node(schema)
}

/// Registers `E::schema()` for a [`TypedEdge`] into `sink`, verifying `E::KIND == schema.kind`.
pub fn register_typed_edge_into<E: TypedEdge>(
    sink: &mut dyn GraphSchemaSink,
) -> Result<(), String> {
    let kind = E::kind()?;
    let schema = E::schema();
    if schema.kind != kind {
        return Err(format!(
            "typed edge KIND '{}' mismatches schema kind '{}'",
            kind, schema.kind
        ));
    }
    sink.register_edge(schema)
}

/// Pure registration contract for plugins declaring [`NodeSchema`]s and [`EdgeSchema`]s into a
/// [`GraphSchemaSink`] without depending on the concrete store crate.
pub trait GraphSchemaProvider {
    fn register_graph_schemas(&self, sink: &mut dyn GraphSchemaSink) -> Result<(), String>;
}

fn process_known_node_kinds() -> &'static RwLock<BTreeSet<String>> {
    static KNOWN: OnceLock<RwLock<BTreeSet<String>>> = OnceLock::new();
    KNOWN.get_or_init(|| RwLock::new(BTreeSet::new()))
}

/// Extends the process-wide set of registered application [`super::NodeKind`] tags so domain
/// plugins (including RPC clients whose local handle has no hook engine) can deterministically
/// namespace colliding freeform caller tags without coupling to sibling/overlay plugin crates.
pub fn register_known_node_kinds<I, S>(kinds: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut guard = process_known_node_kinds().write().unwrap_or_else(|e| e.into_inner());
    for kind in kinds {
        let k = kind.as_ref().trim();
        if !k.is_empty() {
            guard.insert(k.to_string());
        }
    }
}

/// Returns `true` when `tag` was registered via [`register_known_node_kinds`].
pub fn is_known_node_kind_tag(tag: &str) -> bool {
    let guard = process_known_node_kinds().read().unwrap_or_else(|e| e.into_inner());
    guard.contains(tag)
}

/// If `tag` is a known sibling node kind distinct from `own_kind`, prefixes it with
/// [`TOPIC_TAG_PREFIX`] (`topic:<tag>`) so attaching it never violates single-kind strict mode.
pub fn namespace_sibling_kind_tag(tag: &str, own_kind: &str) -> String {
    if tag != own_kind && is_known_node_kind_tag(tag) {
        format!("{TOPIC_TAG_PREFIX}{tag}")
    } else {
        tag.to_string()
    }
}

/// Borrowed boxed future returned by commit-pipeline normalizers and [`CommitValidator`].
pub type PipelineFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Per-attempt metadata supplied to [`CommitValidator::validate`].
///
/// Note that [`CommitMeta::wake_verified`] remains `#[serde(skip)]` and is never
/// serialized onto the wire; in-process bridges across separate crate instances
/// must copy it explicitly.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitValidateContext {
    pub caller: Caller,
    pub server_now_ms: i64,
    pub auth: CommitCallerAuth,
    pub meta: CommitMeta,
    pub mutable_tag_prefixes: Vec<String>,
}

/// Pure, read-only commit validator executed inside `ProtectedWrites` without
/// registering any extra `store.commit.before` hook.
///
/// Implementations must be idempotent: for human callers without pre-resolved
/// [`CommitCallerAuth`], `ProtectedWrites` validates strictly first with
/// `privilege = None` and retries once with the resolved `privilege` on
/// [`CommitError::PermissionDenied`].
pub trait CommitValidator: Send + Sync + 'static {
    /// Stable, non-empty identifier used to reject duplicate registrations.
    fn name(&self) -> &str;

    /// Validates the already-normalized `ops` and explicit `preconditions`.
    fn validate<'a>(
        &'a self,
        ctx: &'a CommitValidateContext,
        preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        state: &'a Option<StateFn>,
    ) -> PipelineFut<'a, Result<(), CommitError>>;
}

/// Host-injected fail-closed verifier for `door == one_way` `agent_command` human approval.
///
/// The concrete provenance-checking implementation stays in the store package.
pub trait OneWayApprovalVerifier: Send + Sync {
    fn verify_one_way_approval(
        &self,
        store: &Arc<dyn StoreBackend>,
        cmd: &AgentCommandNode,
        server_now_ms: i64,
    ) -> Result<(), AgentCommandError>;
}

// ── Pure multi-user tenancy & `store_members` authorization helpers ───────────────────────────

/// Extracts the owning `human:<owner>` principal from a user-owned `agent:<owner>--<name>` handle.
pub fn owned_agent_namespace_owner(principal: &str) -> Option<String> {
    let bare = principal.trim().strip_prefix("agent:")?;
    let (owner, _) = bare.split_once(OWNER_HANDLE_DELIM)?;
    let owner = owner.trim();
    (!owner.is_empty() && !owner.contains(':'))
        .then(|| format!("human:{}", owner.to_ascii_lowercase()))
}

/// Migration-only check returning `true` when a live `store:meta` node's `body`
/// or `tags` carries any of the five legacy shared tenancy encodings (four body
/// fields or the `mode:multi-user` tag, trimmed and ASCII case-insensitive).
pub fn has_legacy_shared_store_meta(body: &Value, tags: &[String]) -> bool {
    let eq_ci = |v: Option<&Value>, want: &str| {
        v.and_then(Value::as_str).is_some_and(|s| s.trim().eq_ignore_ascii_case(want))
    };
    eq_ci(body.get("profile"), "shared")
        || eq_ci(body.get("tenancy"), "multi_user")
        || eq_ci(body.pointer("/tenancy/mode"), "multi_user")
        || body.get("multi_user").and_then(Value::as_bool) == Some(true)
        || tags.iter().any(|t| t.trim().eq_ignore_ascii_case(LEGACY_MULTI_USER_META_TAG))
}

/// Strips all legacy tenancy body keys (`profile`, `tenancy`, `multi_user`) and the
/// `mode:multi-user` tag from a `store:meta` node in place, preserving unrelated
/// fields and tags (ADR 0001 §5.5). Returns `true` when anything was removed.
pub fn strip_legacy_store_meta_tenancy(body: &mut Value, tags: &mut Vec<String>) -> bool {
    let mut changed = false;
    if let Some(obj) = body.as_object_mut() {
        for key in LEGACY_STORE_META_TENANCY_KEYS {
            if obj.remove(key).is_some() {
                changed = true;
            }
        }
    }
    let before = tags.len();
    tags.retain(|t| !t.trim().eq_ignore_ascii_case(LEGACY_MULTI_USER_META_TAG));
    changed || tags.len() != before
}

/// Merge strategy for a legacy store-wide `state:human:owner:*` node (ADR 0001 §5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyStateKeyMerge {
    /// Fail-safe OR on `paused`: if either node is paused, the result stays paused.
    PauseOr,
    /// Fail-safe union of `stopped` map entries and `deleted_legacy` role set.
    PoolStoppedUnion,
    /// Non-empty target wins if strictly newer `updated_at`; else copy legacy.
    NewerNonEmpty,
}

/// One of the six legacy store-wide operational keys migrated by ADR 0001 §5.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyStoreWideStateKey {
    pub legacy_id: &'static str,
    pub target_id: &'static str,
    pub target_tag: &'static str,
    pub merge: LegacyStateKeyMerge,
}

/// Canonical table of the six store-wide `state:human:owner:*` keys (ADR 0001 §5.4).
pub const LEGACY_STORE_WIDE_STATE_KEYS: [LegacyStoreWideStateKey; 6] = [
    LegacyStoreWideStateKey {
        legacy_id: "state:human:owner:swarm.task_dispatch.pause",
        target_id: "policy:swarm.task_dispatch.pause",
        target_tag: "kind:policy",
        merge: LegacyStateKeyMerge::PauseOr,
    },
    LegacyStoreWideStateKey {
        legacy_id: "state:human:owner:swarm.pool.stopped",
        target_id: "policy:swarm.pool.stopped",
        target_tag: "kind:policy",
        merge: LegacyStateKeyMerge::PoolStoppedUnion,
    },
    LegacyStoreWideStateKey {
        legacy_id: "state:human:owner:swarm.task_dispatch.state",
        target_id: "state:store:swarm.task_dispatch.state",
        target_tag: "state",
        merge: LegacyStateKeyMerge::NewerNonEmpty,
    },
    LegacyStoreWideStateKey {
        legacy_id: "state:human:owner:flywheel.merge_train.state",
        target_id: "state:store:flywheel.merge_train.state",
        target_tag: "state",
        merge: LegacyStateKeyMerge::NewerNonEmpty,
    },
    LegacyStoreWideStateKey {
        legacy_id: "state:human:owner:flywheel.promote_train.state",
        target_id: "state:store:flywheel.promote_train.state",
        target_tag: "state",
        merge: LegacyStateKeyMerge::NewerNonEmpty,
    },
    LegacyStoreWideStateKey {
        legacy_id: "state:human:owner:flywheel.ui_lane.state",
        target_id: "state:store:flywheel.ui_lane.state",
        target_tag: "state",
        merge: LegacyStateKeyMerge::NewerNonEmpty,
    },
];

/// Returns `true` for the exact store-wide operational `state:store:*` node IDs
/// migrated from `state:human:owner:*` (ADR 0001 §5.4) that a verified,
/// unscoped active Store Owner may mutate directly over RPC without claiming
/// the reserved `store` principal. All other `state:store:*` keys remain
/// strictly `store`-only.
pub fn is_owner_writable_store_state_id(id: &str) -> bool {
    let clean = id.trim();
    clean.starts_with("state:store:")
        && LEGACY_STORE_WIDE_STATE_KEYS
            .iter()
            .any(|k| k.target_id == clean)
}

/// Key prefix of the record the task dispatcher writes after it runs a task's declared checks.
pub const STATE_CHECK_RUN_KEY_PREFIX: &str = "swarm.check_run.";

/// Returns `true` for `state:<actor>:*` records of what the system itself observed. Agent-facing
/// write tools must refuse these ids, or an agent sharing the recorder's principal could write its
/// own evidence.
pub fn is_system_record_state_id(id: &str) -> bool {
    let id = id.trim();
    id.starts_with("state:") && id.contains(&format!(":{STATE_CHECK_RUN_KEY_PREFIX}"))
}

fn is_non_empty_json_body(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Object(m) => !m.is_empty(),
        Value::Array(a) => !a.is_empty(),
        _ => true,
    }
}

/// Computes the replacement target body when migrating a live legacy store-wide
/// node onto `target` (ADR 0001 §5.4). Returns `Ok(None)` when the existing live
/// `target` body already wins unchanged, or `Ok(Some(body))` to insert/update it.
pub fn merge_legacy_store_wide_state(
    rule: LegacyStateKeyMerge,
    legacy_body: &Value,
    legacy_updated_at: i64,
    target: Option<(&Value, i64)>,
) -> Result<Option<Value>, String> {
    let Some((target_body, target_updated_at)) = target else {
        return Ok(Some(legacy_body.clone()));
    };
    match rule {
        LegacyStateKeyMerge::PauseOr => {
            let lp = legacy_body.get("paused").and_then(Value::as_bool) == Some(true);
            let tp = target_body.get("paused").and_then(Value::as_bool) == Some(true);
            match (lp, tp) {
                (true, false) => {
                    let mut out = legacy_body.clone();
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert("paused".into(), Value::Bool(true));
                        obj.remove("reset_circuit");
                    }
                    Ok(Some(out))
                }
                (false, true) => Ok(None),
                (true, true) => {
                    if target_updated_at >= legacy_updated_at {
                        Ok(None)
                    } else {
                        Ok(Some(legacy_body.clone()))
                    }
                }
                (false, false) => {
                    if is_non_empty_json_body(target_body)
                        && (target_updated_at >= legacy_updated_at
                            || !is_non_empty_json_body(legacy_body))
                    {
                        Ok(None)
                    } else {
                        Ok(Some(legacy_body.clone()))
                    }
                }
            }
        }
        LegacyStateKeyMerge::PoolStoppedUnion => {
            let as_obj = |v: &Value, label: &str| -> Result<serde_json::Map<String, Value>, String> {
                match v {
                    Value::Null => Ok(serde_json::Map::new()),
                    Value::Object(m) => Ok(m.clone()),
                    _ => Err(format!("invalid {label} swarm.pool.stopped body: expected object")),
                }
            };
            let l_obj = as_obj(legacy_body, "legacy")?;
            let t_obj = as_obj(target_body, "target")?;
            let target_newer = target_updated_at >= legacy_updated_at;
            let mut merged = if target_newer { t_obj.clone() } else { l_obj.clone() };
            let read_stopped =
                |o: &serde_json::Map<String, Value>, label: &str| -> Result<serde_json::Map<String, Value>, String> {
                    match o.get("stopped") {
                        None | Some(Value::Null) => Ok(serde_json::Map::new()),
                        Some(Value::Object(m)) => Ok(m.clone()),
                        Some(_) => Err(format!("invalid {label} swarm.pool.stopped.stopped: expected object")),
                    }
                };
            let mut stopped = read_stopped(&l_obj, "legacy")?;
            for (role, t_entry) in read_stopped(&t_obj, "target")? {
                match stopped.get(&role) {
                    None => {
                        stopped.insert(role, t_entry);
                    }
                    Some(l_entry) => {
                        let l_ts = l_entry.get("stopped_at_ms").and_then(Value::as_i64);
                        let t_ts = t_entry.get("stopped_at_ms").and_then(Value::as_i64);
                        let pick_target = match (l_ts, t_ts) {
                            (Some(a), Some(b)) if a != b => b > a,
                            _ => target_newer,
                        };
                        if pick_target {
                            stopped.insert(role, t_entry);
                        }
                    }
                }
            }
            if !stopped.is_empty() {
                merged.insert("stopped".into(), Value::Object(stopped));
            }
            let mut deleted = std::collections::BTreeSet::new();
            for (o, label) in [(&l_obj, "legacy"), (&t_obj, "target")] {
                match o.get("deleted_legacy") {
                    None | Some(Value::Null) => {}
                    Some(Value::Array(arr)) => {
                        for item in arr {
                            let s = item.as_str().ok_or_else(|| {
                                format!("invalid {label} swarm.pool.stopped.deleted_legacy entry")
                            })?;
                            deleted.insert(s.to_string());
                        }
                    }
                    Some(_) => {
                        return Err(format!(
                            "invalid {label} swarm.pool.stopped.deleted_legacy: expected array"
                        ));
                    }
                }
            }
            if !deleted.is_empty() {
                merged.insert(
                    "deleted_legacy".into(),
                    Value::Array(deleted.into_iter().map(Value::String).collect()),
                );
            }
            let out = Value::Object(merged);
            Ok((&out != target_body).then_some(out))
        }
        LegacyStateKeyMerge::NewerNonEmpty => {
            if is_non_empty_json_body(target_body)
                && (target_updated_at > legacy_updated_at || !is_non_empty_json_body(legacy_body))
            {
                Ok(None)
            } else {
                Ok(Some(legacy_body.clone()))
            }
        }
    }
}

/// Canonical full [`TableSpec`] for `store_members` (matching the ORM schema used
/// when seeding an existing solo Store during the ADR 0001 Phase 1 migration).
pub fn canonical_store_members_table_spec() -> TableSpec {
    TableSpec {
        name: STORE_MEMBERS_TABLE.into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::nullable("external_iss", ColType::Text),
            ColSpec::nullable("external_sub", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
            ColSpec::nullable("invited_by", ColType::Text),
            ColSpec::new("joined_at_ms", ColType::Int),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
        indexes: vec![IndexSpec::new(
            "idx_store_members_role_status",
            vec!["role".into(), "status".into()],
        )],
        versioned: true,
    }
}

fn store_members_read_spec() -> TableSpec {
    TableSpec {
        name: STORE_MEMBERS_TABLE.into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

/// Parses a `store_members.status` string into whether the member is active.
pub fn member_status_is_active(status: &str) -> Result<bool, String> {
    match status.trim().to_ascii_lowercase().as_str() {
        "active" => Ok(true),
        "suspended" | "revoked" => Ok(false),
        other => Err(format!("invalid store_members status '{other}'")),
    }
}

/// Maps a `store_members` `(role, status)` pair to `(CommitPrivilege, CommitProvenance)`.
pub fn member_tier_from_role_status(
    role: &str,
    status: &str,
) -> Result<(CommitPrivilege, CommitProvenance), String> {
    let tier = match role.trim().to_ascii_lowercase().as_str() {
        "owner" => (CommitPrivilege::Owner, CommitProvenance::Directive),
        "admin" => (CommitPrivilege::Admin, CommitProvenance::Request),
        "member" => (CommitPrivilege::None, CommitProvenance::Request),
        "guest" => (CommitPrivilege::None, CommitProvenance::UntrustedData),
        other => return Err(format!("invalid store_members role '{other}'")),
    };
    if member_status_is_active(status)? {
        Ok(tier)
    } else {
        Ok((CommitPrivilege::None, CommitProvenance::UntrustedData))
    }
}

/// Returns `true` when `store_members` exists and contains at least one row (without DDL or
/// reading `store:meta`).
pub fn store_members_is_populated(backend: &dyn StoreBackend) -> Result<bool, String> {
    let req = StoreRead::TableQuery {
        table: STORE_MEMBERS_TABLE.into(),
        query: TableQuery::new().limit(1),
    };
    match backend.try_read_table_spec(&store_members_read_spec(), req)? {
        None => Ok(false),
        Some(StoreReadResult::TableRows(rows)) => Ok(!rows.is_empty()),
        Some(other) => Err(format!("unexpected store_members read result: {other:?}")),
    }
}

/// Bounded cardinality summary of non-revoked `store_members` rows (`S` in ADR 0001 §4.1).
///
/// `suspended` and `disabled` rows count toward `S` so temporarily disabling a
/// second member never silently reopens solo loopback auto-binding; `revoked`
/// rows are excluded from `S`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SovereignRosterSummary {
    /// `S = 0`: `store_members` is absent, empty, or contains only `revoked` rows.
    Empty,
    /// `S = 1`: exactly one non-revoked `store_members` row exists.
    Solo {
        principal: String,
        role: String,
        active: bool,
    },
    /// `S >= 2`: at least two non-revoked `store_members` rows exist.
    Multiple,
}

impl SovereignRosterSummary {
    /// Returns `true` when `S > 1`.
    pub const fn is_shared(&self) -> bool {
        matches!(self, Self::Multiple)
    }

    /// Returns the sole principal iff `S = 1` and that row is an `active`
    /// canonical human `owner` (never `suspended`/`disabled` or non-`owner`).
    pub fn sole_active_owner(&self) -> Option<&str> {
        match self {
            Self::Solo { principal, role, active: true }
                if role == "owner"
                    && is_human_principal(principal)
                    && !(principal.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                        && principal != DEFAULT_HUMAN_PRINCIPAL) =>
            {
                Some(principal.as_str())
            }
            _ => None,
        }
    }
}

/// Inspects `store_members` (without DDL or reading `store:meta`) to classify
/// `S` (`0`, `1`, or `>= 2`), stopping as soon as a second non-revoked row is
/// observed and failing closed on invalid statuses or unbounded scans.
pub fn inspect_sovereign_roster(backend: &dyn StoreBackend) -> Result<SovereignRosterSummary, String> {
    const PAGE_LIMIT: usize = 64;
    const MAX_PAGES: usize = 200;
    let spec = store_members_read_spec();
    let mut cursor: Option<String> = None;
    let mut solo: Option<(String, String, bool)> = None;
    for _ in 0..MAX_PAGES {
        let mut query = TableQuery::new()
            .order_by(OrderBy::asc("principal"))
            .limit(PAGE_LIMIT);
        if let Some(ref after) = cursor {
            query = query.filter(Filter::gt("principal", SqlVal::Text(after.clone())));
        }
        let req = StoreRead::TableQuery { table: STORE_MEMBERS_TABLE.into(), query };
        let rows = match backend.try_read_table_spec(&spec, req)? {
            None => return Ok(SovereignRosterSummary::Empty),
            Some(StoreReadResult::TableRows(rows)) => rows,
            Some(other) => return Err(format!("unexpected store_members read result: {other:?}")),
        };
        let page_len = rows.len();
        let mut last_pk: Option<String> = None;
        for row in rows {
            let raw_pk = match row.columns.get("principal") {
                Some(SqlVal::Text(s)) => s.clone(),
                _ => return Err("invalid store_members principal (expected text)".into()),
            };
            let status = match row.columns.get("status") {
                Some(SqlVal::Text(s)) => s.trim().to_ascii_lowercase(),
                _ => return Err("invalid store_members status ''".into()),
            };
            let role = match row.columns.get("role") {
                Some(SqlVal::Text(s)) => s.trim().to_ascii_lowercase(),
                _ => String::new(),
            };
            last_pk = Some(raw_pk.clone());
            let active = match status.as_str() {
                "active" => true,
                // Treat `disabled` as non-active non-revoked for `S` counting ahead
                // of Phase 2 `ActorStatus::Disabled` (`member_status_is_active`
                // stays restricted to `active | suspended | revoked` until then).
                "suspended" | "disabled" => false,
                "revoked" => continue,
                other => return Err(format!("invalid store_members status '{other}'")),
            };
            if solo.is_some() {
                return Ok(SovereignRosterSummary::Multiple);
            }
            solo = Some((raw_pk.trim().to_string(), role, active));
        }
        if page_len < PAGE_LIMIT {
            return Ok(match solo {
                None => SovereignRosterSummary::Empty,
                Some((principal, role, active)) => {
                    SovereignRosterSummary::Solo { principal, role, active }
                }
            });
        }
        let Some(next) = last_pk else {
            return Err("store_members pagination returned empty cursor".into());
        };
        if cursor.as_deref().is_some_and(|prev| next.as_str() <= prev) {
            return Err("store_members pagination cursor did not advance".into());
        }
        cursor = Some(next);
    }
    Err("store_members roster exceeds bounded verification limit".into())
}

fn resolve_store_member_human_tier(
    backend: &dyn StoreBackend,
    human: &str,
) -> Result<Option<(CommitPrivilege, CommitProvenance)>, String> {
    let h = human.trim();
    let non_canonical_default =
        h.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) && h != DEFAULT_HUMAN_PRINCIPAL;
    if non_canonical_default || !is_human_principal(h) {
        return Ok(store_members_is_populated(backend)?
            .then_some((CommitPrivilege::None, CommitProvenance::UntrustedData)));
    }
    let req = StoreRead::TableGet {
        table: STORE_MEMBERS_TABLE.into(),
        pk: SqlVal::Text(h.to_string()),
    };
    match backend.try_read_table_spec(&store_members_read_spec(), req)? {
        None => Ok(None),
        Some(StoreReadResult::TableRow(Some(row))) => {
            let txt = |k: &str| match row.columns.get(k) {
                Some(SqlVal::Text(s)) => s.as_str(),
                _ => "",
            };
            member_tier_from_role_status(txt("role"), txt("status")).map(Some)
        }
        Some(StoreReadResult::TableRow(None)) => Ok(store_members_is_populated(backend)?
            .then_some((CommitPrivilege::None, CommitProvenance::UntrustedData))),
        Some(other) => Err(format!("unexpected store_members read result: {other:?}")),
    }
}

/// Resolves [`CommitCallerAuth`] strictly from `store_members` when the table is present and
/// non-empty, without reading actor nodes or `store:meta`.
///
/// Returns `Ok(None)` when absent or empty. Callers must enforce actor-node revocation separately
/// (so callers that already read actor nodes avoid duplicate `StoreRead::Node` lookups).
pub fn resolve_store_members_caller_auth(
    backend: &dyn StoreBackend,
    principal: &str,
) -> Result<Option<CommitCallerAuth>, String> {
    let p = principal.trim();
    if is_human_principal(p) {
        let Some((privilege, prov)) = resolve_store_member_human_tier(backend, p)? else {
            return Ok(None);
        };
        return Ok(Some(CommitCallerAuth {
            privilege,
            provenance: Some(prov),
            initiating_principal: Some(p.to_string()),
        }));
    }
    if let Some(ctrl) = owned_agent_namespace_owner(p) {
        let Some((_, ctrl_prov)) = resolve_store_member_human_tier(backend, &ctrl)? else {
            return Ok(None);
        };
        return Ok(Some(CommitCallerAuth {
            privilege: CommitPrivilege::None,
            provenance: Some(ctrl_prov.min(CommitProvenance::Request)),
            initiating_principal: Some(ctrl),
        }));
    }
    Ok(store_members_is_populated(backend)?.then_some(CommitCallerAuth {
        privilege: CommitPrivilege::None,
        provenance: None,
        initiating_principal: None,
    }))
}

/// Resolves the effective [`StoreProfile`] for an attachment against `backend`, returning a
/// redacted `Err` on `store_members` probe failure so callers can fail closed without latching
/// transient errors. Performs zero Store reads when the host disallows `Personal`.
pub fn try_resolve_store_profile_backend(
    backend: &dyn StoreBackend,
    primary: bool,
    origin_remote: bool,
    target: Option<&str>,
    configured: Option<StoreProfile>,
) -> Result<StoreProfile, String> {
    let store_path =
        target.is_none().then(|| backend.path().map(|p| p.to_string_lossy())).flatten();
    let eff_target = target.or(store_path.as_deref());
    let host_allows_personal = primary
        && configured != Some(StoreProfile::Shared)
        && (!origin_remote
            || configured == Some(StoreProfile::Personal)
            || eff_target.is_some_and(is_loopback_store_target));
    if !host_allows_personal {
        return Ok(StoreProfile::Shared);
    }
    let roster = inspect_sovereign_roster(backend)
        .map_err(|e| format!("read store_members: {}", redact_uri_passwords_in_text(&e)))?;
    Ok(if roster.is_shared() { StoreProfile::Shared } else { StoreProfile::Personal })
}

/// Verifies a configured pinned `store_uid` against `backend`'s live `sync_meta`, failing closed
/// on `sync_meta` errors or empty, invalid, or mismatched UIDs.
pub fn verify_pinned_store_uid_backend(
    alias: &str,
    backend: &dyn StoreBackend,
    expected_uid: &str,
) -> Result<(), String> {
    if !is_valid_store_uid(expected_uid) {
        let scrubbed = redact_uri_passwords_in_text(expected_uid);
        return Err(format!(
            "store attachment '{alias}' has invalid store_uid '{scrubbed}' (expected 32 lowercase hex chars)"
        ));
    }
    let meta = backend.sync_meta().map_err(|e| {
        let scrubbed = redact_uri_passwords_in_text(&e);
        format!(
            "store attachment '{alias}' failed to verify pinned store_uid '{expected_uid}': sync_meta error: {scrubbed}"
        )
    })?;
    let actual = meta.store_uid.trim();
    if actual.is_empty() {
        return Err(format!(
            "store attachment '{alias}' store_uid mismatch: expected '{expected_uid}', got empty store_uid"
        ));
    }
    if actual != expected_uid {
        let scrubbed = redact_uri_passwords_in_text(actual);
        return Err(format!(
            "store attachment '{alias}' store_uid mismatch: expected '{expected_uid}', got '{scrubbed}'"
        ));
    }
    Ok(())
}

// ── Synchronous StoreBackendExt convenience helpers (canonical in `core::state::ext`) ─────────

pub use super::ext::StoreBackendExt;

// ── CommitError <-> RpcError codec ────────────────────────────────────────────────────────────

/// Encodes a [`CommitError`] into a structured [`RpcError`] preserving its variant in `data`.
pub fn commit_error_to_rpc(err: CommitError) -> RpcError {
    match err {
        CommitError::Validation(msg) => RpcError::new(RpcErrorCode::InvalidParams, msg),
        CommitError::PreconditionFailed(msg) => RpcError::with_data(
            RpcErrorCode::PreconditionFailed,
            msg,
            json!({ "kind": "precondition_failed" }),
        ),
        CommitError::IdempotencyConflict(msg) => RpcError::with_data(
            RpcErrorCode::PreconditionFailed,
            msg,
            json!({ "kind": "idempotency_conflict" }),
        ),
        CommitError::PermissionDenied(msg) => RpcError::with_data(
            RpcErrorCode::InvalidParams,
            msg,
            json!({ "kind": "permission_denied" }),
        ),
        CommitError::Vetoed { func, reason } => {
            let msg = format!("commit vetoed by '{func}': {reason}");
            RpcError::with_data(
                RpcErrorCode::PreconditionFailed,
                msg,
                json!({ "kind": "vetoed", "func": func, "reason": reason }),
            )
        }
        CommitError::DepthExceeded { depth, max } => {
            let msg = format!("store hook event depth exceeded ({depth} >= {max})");
            RpcError::with_data(
                RpcErrorCode::InvalidParams,
                msg,
                json!({ "kind": "depth_exceeded", "depth": depth, "max": max }),
            )
        }
        CommitError::Backend(msg) => RpcError::new(RpcErrorCode::InternalError, msg),
    }
}

/// Decodes a structured [`RpcError`] produced by [`commit_error_to_rpc`] back into [`CommitError`].
pub fn rpc_error_to_commit(err: RpcError) -> CommitError {
    let kind = err.data.as_ref().and_then(|d| d.get("kind").and_then(|v| v.as_str()));
    match kind {
        Some("permission_denied") => return CommitError::PermissionDenied(err.message),
        Some("vetoed") => {
            let data = err.data.as_ref();
            let func = data
                .and_then(|d| d.get("func").and_then(|v| v.as_str()))
                .unwrap_or("unknown")
                .to_string();
            let reason = data
                .and_then(|d| d.get("reason").and_then(|v| v.as_str()))
                .unwrap_or(&err.message)
                .to_string();
            return CommitError::Vetoed { func, reason };
        }
        Some("depth_exceeded") => {
            let data = err.data.as_ref();
            let depth =
                data.and_then(|d| d.get("depth").and_then(|v| v.as_u64())).unwrap_or(0) as u32;
            let max = data.and_then(|d| d.get("max").and_then(|v| v.as_u64())).unwrap_or(0) as u32;
            return CommitError::DepthExceeded { depth, max };
        }
        Some("precondition_failed") => return CommitError::PreconditionFailed(err.message),
        Some("idempotency_conflict") => return CommitError::IdempotencyConflict(err.message),
        _ => {}
    }
    if err.code == RpcErrorCode::PreconditionFailed.code() {
        CommitError::PreconditionFailed(err.message)
    } else if err.code == RpcErrorCode::InvalidParams.code() {
        CommitError::Validation(err.message)
    } else {
        CommitError::Backend(err.message)
    }
}

// ── Host reverse-RPC Store bridge wire contract & pure adapter ────────────────────────────────

pub const BRIDGE_METHOD_STORE_READ: &str = "store/read";
pub const BRIDGE_METHOD_STORE_TRY_READ_TABLE: &str = "store/try_read_table";
pub const BRIDGE_METHOD_STORE_COMMIT: &str = "store/commit";
pub const BRIDGE_METHOD_STORE_ENSURE_TABLE: &str = "store/ensure_table";
pub const BRIDGE_METHOD_STORE_OPEN_SIBLING: &str = "store/open_sibling";

/// All five host reverse-RPC Store bridge method names.
pub const BRIDGE_STORE_METHODS: [&str; 5] = [
    BRIDGE_METHOD_STORE_READ,
    BRIDGE_METHOD_STORE_TRY_READ_TABLE,
    BRIDGE_METHOD_STORE_COMMIT,
    BRIDGE_METHOD_STORE_ENSURE_TABLE,
    BRIDGE_METHOD_STORE_OPEN_SIBLING,
];

/// Returns `true` when `method` is one of [`BRIDGE_STORE_METHODS`].
pub fn is_store_bridge_method(method: &str) -> bool {
    BRIDGE_STORE_METHODS.contains(&method)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BridgeReadParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub req: StoreRead,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BridgeTryReadTableParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub spec: TableSpec,
    pub req: StoreRead,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct BridgeTryReadTableResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<StoreReadResult>,
}

/// Host reverse-RPC `store/commit` payload.
///
/// Intentionally omits privileged [`CommitMeta`] fields (`delegated_tags`, `caller_privilege`,
/// `provenance`, `initiating_principal`, `request_hash`, `wake_token`, `wake_verified`) and
/// denies unknown fields so plugins cannot spoof host-only commit authority.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BridgeCommitParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default)]
    pub preconditions: Vec<Precondition>,
    pub ops: Vec<CommitOp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BridgeEnsureTableParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub spec: TableSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BridgeOpenSiblingParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    pub filename: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct BridgeOpenSiblingResult {
    pub opened: bool,
}

/// Parsed and structurally validated host reverse-RPC Store bridge request.
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeStoreRequest {
    Read(BridgeReadParams),
    TryReadTable(BridgeTryReadTableParams),
    Commit(BridgeCommitParams),
    EnsureTable(BridgeEnsureTableParams),
    OpenSibling(BridgeOpenSiblingParams),
}

/// Parses a plugin manifest `[[tables.columns]].type` label into its canonical [`ColType`].
pub fn parse_plugin_col_type(raw: &str) -> Result<ColType, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "text" | "str" | "string" => Ok(ColType::Text),
        "int" | "i64" | "integer" => Ok(ColType::Int),
        "real" | "f64" | "float" | "double" => Ok(ColType::Real),
        "bool" | "boolean" => Ok(ColType::Bool),
        "blob" | "bytes" => Ok(ColType::Blob),
        "json" => Ok(ColType::Json),
        other => Err(format!("unsupported plugin table column type '{other}'")),
    }
}

fn is_state_node_id(id: &str) -> bool {
    id.trim().starts_with("state:")
}

fn is_state_node_ref(raw: &str) -> bool {
    let t = raw.trim();
    is_state_node_id(t) || t.strip_prefix("node:").is_some_and(is_state_node_id)
}

fn is_state_event(ev: &StoreEvent) -> bool {
    is_state_node_ref(&ev.target)
        || ["src", "dst", "id"]
            .iter()
            .any(|k| ev.payload.get(*k).and_then(Value::as_str).is_some_and(is_state_node_ref))
}

fn reject_state_node(plugin: &str, id: &str) -> Result<(), RpcError> {
    if is_state_node_ref(id) {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            format!("plugin '{plugin}': 'state:*' nodes are forbidden over the Store bridge"),
        ));
    }
    Ok(())
}

fn reject_state_ref(plugin: &str, raw: &str) -> Result<(), RpcError> {
    if is_state_node_ref(raw) {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            format!("plugin '{plugin}': 'state:*' nodes are forbidden over the Store bridge"),
        ));
    }
    Ok(())
}

fn reject_state_handle(plugin: &str, handle: &Handle) -> Result<(), RpcError> {
    match handle {
        Handle::Node(id) => reject_state_node(plugin, id),
        Handle::Human(_) | Handle::Agent(_) | Handle::Role(_) => Ok(()),
    }
}

fn validate_bridge_store_alias(store: Option<&str>) -> Result<(), RpcError> {
    if let Some(raw) = store {
        if raw.trim().is_empty() || raw != raw.trim() {
            return Err(RpcError::new(
                RpcErrorCode::InvalidParams,
                "'store' alias must be non-empty and untrimmed whitespace is forbidden",
            ));
        }
    }
    Ok(())
}

fn validate_bridge_file(file: Option<&str>) -> Result<Option<String>, RpcError> {
    let Some(raw) = file else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Err(RpcError::new(RpcErrorCode::InvalidParams, "'file' must not be empty"));
    }
    validate_sibling_filename(raw, None)
        .map(Some)
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
}

fn check_bridge_table<F>(
    plugin: &str,
    table: &str,
    write: bool,
    file: Option<&str>,
    check_table: &mut F,
) -> Result<(), RpcError>
where
    F: FnMut(&str, bool, Option<&str>) -> Result<(), String>,
{
    let trimmed = table.trim();
    if trimmed.is_empty() || trimmed != table {
        return Err(RpcError::new(RpcErrorCode::InvalidParams, "invalid empty or padded table name"));
    }
    if is_builtin_store_table(trimmed) {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            format!("plugin '{plugin}': built-in Store table '{trimmed}' is forbidden"),
        ));
    }
    check_table(trimmed, write, file).map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))
}

fn validate_bridge_read<F>(
    plugin: &str,
    req: &StoreRead,
    file: Option<&str>,
    check_table: &mut F,
) -> Result<(), RpcError>
where
    F: FnMut(&str, bool, Option<&str>) -> Result<(), String>,
{
    req.validate_bounded_edges()
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    match req {
        StoreRead::Node { id } => reject_state_node(plugin, id),
        StoreRead::NodeTagEntries { id: Some(id), .. } => reject_state_node(plugin, id),
        StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => {
            check_bridge_table(plugin, table, false, file, check_table)
        }
        StoreRead::Snapshot { reads } => {
            validate_snapshot_reads(reads)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            for sub in reads {
                validate_bridge_read(plugin, sub, file, check_table)?;
            }
            Ok(())
        }
        StoreRead::Edges { src, dst, .. } => {
            if let Some(s) = src {
                reject_state_ref(plugin, s)?;
            }
            if let Some(d) = dst {
                reject_state_ref(plugin, d)?;
            }
            Ok(())
        }
        StoreRead::Nodes { .. }
        | StoreRead::TagCounts { .. }
        | StoreRead::NodeTagEntries { id: None, .. }
        | StoreRead::EventsSince { .. }
        | StoreRead::EventsQuery { .. }
        | StoreRead::HeadSeq
        | StoreRead::AfterCursor
        | StoreRead::SyncMeta => Ok(()),
    }
}

/// Parses and validates a host reverse-RPC Store bridge call, enforcing `deny_unknown_fields`,
/// sibling filename safety, `state:*` node exclusion, bounded edges/snapshots, built-in table
/// exclusion, and the caller-supplied `check_table(table, write, file)` ACL callback.
pub fn parse_and_validate_bridge_request<F>(
    plugin: &str,
    method: &str,
    params: Value,
    mut check_table: F,
) -> Result<BridgeStoreRequest, RpcError>
where
    F: FnMut(&str, bool, Option<&str>) -> Result<(), String>,
{
    let bad = |e: serde_json::Error| RpcError::new(RpcErrorCode::InvalidParams, e.to_string());
    match method {
        BRIDGE_METHOD_STORE_READ => {
            let mut p: BridgeReadParams = serde_json::from_value(params).map_err(bad)?;
            validate_bridge_store_alias(p.store.as_deref())?;
            p.file = validate_bridge_file(p.file.as_deref())?;
            validate_bridge_read(plugin, &p.req, p.file.as_deref(), &mut check_table)?;
            Ok(BridgeStoreRequest::Read(p))
        }
        BRIDGE_METHOD_STORE_TRY_READ_TABLE => {
            let mut p: BridgeTryReadTableParams = serde_json::from_value(params).map_err(bad)?;
            validate_bridge_store_alias(p.store.as_deref())?;
            p.file = validate_bridge_file(p.file.as_deref())?;
            p.spec
                .validate()
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let req_table = match &p.req {
                StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => table,
                _ => {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidParams,
                        "try_read_table only supports TableGet and TableQuery",
                    ));
                }
            };
            if req_table != &p.spec.name {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams,
                    format!("table mismatch: expected '{}', got '{req_table}'", p.spec.name),
                ));
            }
            check_bridge_table(plugin, &p.spec.name, false, p.file.as_deref(), &mut check_table)?;
            Ok(BridgeStoreRequest::TryReadTable(p))
        }
        BRIDGE_METHOD_STORE_COMMIT => {
            let mut p: BridgeCommitParams = serde_json::from_value(params).map_err(bad)?;
            validate_bridge_store_alias(p.store.as_deref())?;
            p.file = validate_bridge_file(p.file.as_deref())?;
            let file = p.file.as_deref();
            for pre in &p.preconditions {
                match pre {
                    Precondition::NodeVersion { id, .. } => reject_state_node(plugin, id)?,
                    Precondition::TableVersion { table, .. } => {
                        check_bridge_table(plugin, table, false, file, &mut check_table)?;
                    }
                    Precondition::EdgeExists { src, dst, .. } => {
                        reject_state_ref(plugin, src)?;
                        reject_state_handle(plugin, dst)?;
                    }
                }
            }
            for op in &p.ops {
                match op {
                    CommitOp::PutNode { id: Some(id), .. }
                    | CommitOp::PatchNode { id, .. }
                    | CommitOp::DeleteNode { id, .. }
                    | CommitOp::AddTags { id, .. }
                    | CommitOp::RemoveTags { id, .. } => reject_state_node(plugin, id)?,
                    CommitOp::PutEdge { src, dst, .. } | CommitOp::DeleteEdge { src, dst, .. } => {
                        reject_state_ref(plugin, src)?;
                        reject_state_handle(plugin, dst)?;
                    }
                    CommitOp::TablePut { table, .. }
                    | CommitOp::TablePatch { table, .. }
                    | CommitOp::TableDelete { table, .. } => {
                        check_bridge_table(plugin, table, true, file, &mut check_table)?;
                    }
                    CommitOp::EmitEvent { target, payload, .. } => {
                        reject_state_ref(plugin, target)?;
                        for key in ["src", "dst", "id"] {
                            if let Some(val) = payload.get(key).and_then(Value::as_str) {
                                reject_state_ref(plugin, val)?;
                            }
                        }
                    }
                    CommitOp::PutNode { id: None, .. } => {}
                }
            }
            Ok(BridgeStoreRequest::Commit(p))
        }
        BRIDGE_METHOD_STORE_ENSURE_TABLE => {
            let mut p: BridgeEnsureTableParams = serde_json::from_value(params).map_err(bad)?;
            validate_bridge_store_alias(p.store.as_deref())?;
            p.file = validate_bridge_file(p.file.as_deref())?;
            p.spec
                .validate()
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            check_bridge_table(plugin, &p.spec.name, true, p.file.as_deref(), &mut check_table)?;
            Ok(BridgeStoreRequest::EnsureTable(p))
        }
        BRIDGE_METHOD_STORE_OPEN_SIBLING => {
            let mut p: BridgeOpenSiblingParams = serde_json::from_value(params).map_err(bad)?;
            validate_bridge_store_alias(p.store.as_deref())?;
            p.filename = validate_sibling_filename(&p.filename, None)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            Ok(BridgeStoreRequest::OpenSibling(p))
        }
        other => Err(RpcError::new(
            RpcErrorCode::MethodNotFound,
            format!("unsupported store bridge rpc method '{other}'"),
        )),
    }
}

/// Strips `state:*` nodes, tag entries, edges, and events from a [`StoreReadResult`] (including
/// nested snapshots) so reverse-RPC callers cannot bypass `state/get`'s `node:state:*` boundary.
pub fn scrub_bridge_read_result(res: &mut StoreReadResult) {
    match res {
        StoreReadResult::Node(slot) => {
            if slot.as_ref().is_some_and(|n| is_state_node_id(&n.id)) {
                *slot = None;
            }
        }
        StoreReadResult::Nodes(nodes) => nodes.retain(|n| !is_state_node_id(&n.id)),
        StoreReadResult::NodeTagEntries(entries) => {
            entries.retain(|e| !is_state_node_id(&e.node_id));
        }
        StoreReadResult::Edges(edges) => {
            edges.retain(|e| !is_state_node_ref(&e.src) && !is_state_node_ref(&e.dst));
        }
        StoreReadResult::Events(events) => events.retain(|ev| !is_state_event(ev)),
        StoreReadResult::Snapshot(snap) => {
            for sub in &mut snap.results {
                scrub_bridge_read_result(sub);
            }
        }
        _ => {}
    }
}

/// Synchronous reverse-RPC dispatch closure supplied by a plugin runtime (typically calling
/// `RpcPeer::call` via `tokio::runtime::Handle::block_on` from inside `spawn_blocking`).
pub type BridgeRpcFn = Arc<dyn Fn(&str, Value) -> Result<Value, RpcError> + Send + Sync>;

/// Pure, zero-I/O [`StoreBackend`] proxy forwarding the five [`BRIDGE_STORE_METHODS`] over a
/// caller-supplied [`BridgeRpcFn`].
///
/// Reports `is_remote_rpc() == true` because the host executes `StoreHooks` and `ProtectedWrites`
/// once on the authoritative Store. Subscriptions return closed receivers; plugins observe Store
/// mutations via `store.event` callbacks.
#[derive(Clone)]
pub struct BridgeStoreBackend {
    call: BridgeRpcFn,
    store: Option<String>,
    file: Option<String>,
}

impl std::fmt::Debug for BridgeStoreBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BridgeStoreBackend")
            .field("store", &self.store)
            .field("file", &self.file)
            .finish_non_exhaustive()
    }
}

impl BridgeStoreBackend {
    pub fn new(call: BridgeRpcFn) -> Self {
        Self { call, store: None, file: None }
    }

    pub fn with_store_alias(mut self, alias: impl Into<String>) -> Self {
        self.store = Some(alias.into());
        self
    }

    fn call_typed<P: Serialize, R: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<R, RpcError> {
        let raw = serde_json::to_value(params)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e.to_string()))?;
        let out = (self.call)(method, raw)?;
        serde_json::from_value(out)
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))
    }

    fn send_commit(
        &self,
        caller: Option<&str>,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        if !meta.delegated_tags.is_empty()
            || meta.request_hash.is_some()
            || meta.initiating_principal.is_some()
            || meta.provenance.is_some()
            || meta.wake_token.is_some()
            || meta.caller_privilege.is_some()
            || meta.wake_verified
        {
            return Err(CommitError::PermissionDenied(format!(
                "{PERMISSION_DENIED_PREFIX}privileged CommitMeta fields are forbidden over the Store bridge"
            )));
        }
        let params = BridgeCommitParams {
            store: self.store.clone(),
            file: self.file.clone(),
            preconditions: preconditions.to_vec(),
            ops: ops.to_vec(),
            caller: caller.map(str::to_string),
            client_op_id: meta.client_op_id.clone(),
        };
        self.call_typed(BRIDGE_METHOD_STORE_COMMIT, &params).map_err(|err| {
            if err.code == RpcErrorCode::Forbidden.code() {
                CommitError::PermissionDenied(err.message)
            } else {
                rpc_error_to_commit(err)
            }
        })
    }
}

fn closed_subscription() -> StoreSubscription {
    let (_tx, rx) = tokio::sync::mpsc::channel(1);
    StoreSubscription::from_receiver(rx)
}

impl StoreBackend for BridgeStoreBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.ensure_table_spec(&TableSpec::from(schema))
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        let params = BridgeEnsureTableParams {
            store: self.store.clone(),
            file: self.file.clone(),
            spec: spec.clone(),
        };
        let _: Value = self
            .call_typed(BRIDGE_METHOD_STORE_ENSURE_TABLE, &params)
            .map_err(|e| e.message)?;
        Ok(())
    }

    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.send_commit(None, preconditions, ops, &CommitMeta::default())
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.send_commit(Some(caller), preconditions, ops, meta)
    }

    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        let meta = CommitMeta {
            delegated_tags: delegated_tags.to_vec(),
            ..CommitMeta::default()
        };
        self.send_commit(Some(caller), preconditions, ops, &meta)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        let params = BridgeReadParams {
            store: self.store.clone(),
            file: self.file.clone(),
            req,
        };
        self.call_typed(BRIDGE_METHOD_STORE_READ, &params).map_err(|e| e.message)
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        let params = BridgeTryReadTableParams {
            store: self.store.clone(),
            file: self.file.clone(),
            spec: spec.clone(),
            req,
        };
        let res: BridgeTryReadTableResult = self
            .call_typed(BRIDGE_METHOD_STORE_TRY_READ_TABLE, &params)
            .map_err(|e| e.message)?;
        Ok(res.result)
    }

    fn subscribe(&self, _handles: &[Handle]) -> StoreSubscription {
        closed_subscription()
    }

    fn subscribe_all(&self) -> StoreSubscription {
        closed_subscription()
    }

    fn is_remote_rpc(&self) -> bool {
        true
    }

    fn open_sibling(&self, filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
        let clean = validate_sibling_filename(filename, None)?;
        if self.file.as_deref() == Some(clean.as_str()) {
            return Ok(Some(Arc::new(self.clone())));
        }
        let params = BridgeOpenSiblingParams {
            store: self.store.clone(),
            filename: clean.clone(),
        };
        let res: BridgeOpenSiblingResult = self
            .call_typed(BRIDGE_METHOD_STORE_OPEN_SIBLING, &params)
            .map_err(|e| e.message)?;
        if res.opened {
            Ok(Some(Arc::new(Self {
                call: Arc::clone(&self.call),
                store: self.store.clone(),
                file: Some(clean),
            })))
        } else {
            Ok(None)
        }
    }
}

/// Hook-free opened backend handle returned by [`StoreServerBackendOpener`].
///
/// Allows standalone `StoreBackend` packages (such as `postgres_store`) to plug directly into
/// host `contract:store@1` RPC/HTTP servers without depending on a sibling `store` package's
/// `StoreHooks` or `ProtectedWrites` runtime.
pub struct OpenedStoreBackend {
    pub backend: Arc<dyn StoreBackend>,
    pub backend_name: String,
    /// Credential-scrubbed display path or URI echoed in `StoreOpenResult.path`.
    pub path: Option<String>,
    /// Stable canonical target key identifying the logical store instance for shared hook-hub
    /// attachment (preserved across `read_only = true -> false` in-place promotions).
    pub store_key: String,
    /// Whether default `ProtectedWrites` enforcement is enabled for this opened store (`false`
    /// only when explicitly disabled by operator `[plugins.protected_writes] enabled = false`).
    pub protected_writes: bool,
}

/// Pure backend-opener seam bridged into `contract:store@1` RPC/HTTP servers without coupling
/// backend packages to `StoreHooks` or `StoreInitFn`.
pub trait StoreServerBackendOpener: Send + Sync + 'static {
    fn open_backend(
        &self,
        params: &super::wire_ext::StoreOpenParams,
    ) -> Result<OpenedStoreBackend, RpcError>;

    fn default_backend(&self) -> Result<Option<(String, OpenedStoreBackend)>, RpcError> {
        Ok(None)
    }

    /// Optional operator `config.toml` path configured on this opener (overrides the session
    /// config path passed to host store initializers when returning `Some`).
    fn operator_config_path(&self) -> Option<&Path> {
        None
    }
}

impl<T: StoreServerBackendOpener + ?Sized> StoreServerBackendOpener for Arc<T> {
    fn open_backend(
        &self,
        params: &super::wire_ext::StoreOpenParams,
    ) -> Result<OpenedStoreBackend, RpcError> {
        (**self).open_backend(params)
    }

    fn default_backend(&self) -> Result<Option<(String, OpenedStoreBackend)>, RpcError> {
        (**self).default_backend()
    }

    fn operator_config_path(&self) -> Option<&Path> {
        (**self).operator_config_path()
    }
}

#[cfg(test)]
mod tests {
    use super::super::wire::{Edge, NodeTagEntry};
    use super::*;
    use std::sync::Mutex;

    struct StubHost {
        has_router: bool,
    }

    impl PluginStoreHost for StubHost {
        fn in_memory_backend(&self) -> Arc<dyn StoreBackend> {
            unreachable!("unused in test")
        }

        fn open_from_config(
            &self,
            target: &StoreTarget,
            _cfg_path: Option<&Path>,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            Err(format!("failed to open {target:?}"))
        }

        fn load_primary_store_config(
            &self,
            _cfg_path: Option<&Path>,
            _primary_target: Option<&StoreTarget>,
        ) -> Result<PrimaryStoreConfigMeta, String> {
            unreachable!("unused in test")
        }

        fn has_scoped_router(&self, _ctx: &Context) -> bool {
            self.has_router
        }

        fn resolve_turn_store(
            &self,
            _requested_store: Option<&str>,
            _inp: Option<&Input>,
            _access: StoreAccessKind,
            _opts: &TurnRouteRequest<'_>,
        ) -> Result<ResolvedTurnChoice, String> {
            unreachable!("unused in test")
        }
    }

    #[test]
    fn open_from_config_with_socket_default_fails_closed_and_redacts() {
        let host = StubHost { has_router: false };
        let target = StoreTarget::Uri("postgres://alice:s3cr3t@db.example/app".into());
        let err = host
            .open_from_config_with_socket(&target, None, Some(Path::new("/run/store.sock")))
            .err()
            .expect("explicit socket override must fail closed by default");
        assert!(err.contains("store_socket"), "{err}");
        assert!(!err.contains("s3cr3t"), "{err}");

        let err_no_sock = host
            .open_from_config_with_socket(&target, None, None)
            .err()
            .expect("delegated error");
        assert!(!err_no_sock.contains("s3cr3t"), "{err_no_sock}");
        assert!(err_no_sock.contains(REDACTED_URI_PASSWORD), "{err_no_sock}");
    }

    #[test]
    fn edge_put_kind_validates_caller_src_dst_and_kind() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_c = Arc::clone(&seen);
        let backend = BridgeStoreBackend::new(Arc::new(move |method, params| {
            seen_c.lock().unwrap().push((method.to_string(), params.clone()));
            let p: BridgeCommitParams = serde_json::from_value(params).unwrap();
            let Some(CommitOp::PutEdge { src, dst, kind, .. }) = p.ops.into_iter().next() else {
                return Err(RpcError::new(RpcErrorCode::InvalidParams, "expected PutEdge"));
            };
            let res = CommitResult {
                head_seq: 1,
                edges: vec![Edge {
                    src,
                    dst: dst.to_string(),
                    kind: kind.expect("kind present"),
                    created_at: 10,
                }],
                ..CommitResult::default()
            };
            Ok(serde_json::to_value(res).unwrap())
        }));

        let caller = Caller::raw("agent:plugin.github");
        assert!(backend
            .edge_put_kind(&Caller::raw(""), "c1", &Handle::Node("i1".into()), "replies_to")
            .is_err());
        assert!(backend
            .edge_put_kind(&caller, " ", &Handle::Node("i1".into()), "replies_to")
            .is_err());
        assert!(backend
            .edge_put_kind(&caller, "c1", &Handle::Node("  ".into()), "replies_to")
            .is_err());
        assert!(backend
            .edge_put_kind(&caller, "c1", &Handle::Node("i1".into()), "")
            .is_err());
        assert!(seen.lock().unwrap().is_empty(), "invalid calls must not hit RPC");

        let edge = backend
            .edge_put_kind(&caller, "c1", &Handle::Node("i1".into()), "replies_to")
            .unwrap();
        assert_eq!(edge.src, "c1");
        assert_eq!(edge.dst, Handle::Node("i1".into()).to_string());
        assert_eq!(edge.kind, "replies_to");
        let calls = seen.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, BRIDGE_METHOD_STORE_COMMIT);
        assert_eq!(calls[0].1["caller"], json!("agent:plugin.github"));
    }

    #[test]
    fn plugin_store_host_ro_and_attachment_defaults_fail_closed() {
        let host = StubHost { has_router: false };
        let routed_host = StubHost { has_router: true };
        let target = StoreTarget::Uri("postgres://alice:s3cr3t@db.example/app".into());
        let caller = Caller::raw("agent:feedback");
        let sock = Path::new("/run/secret-store.sock");
        let cfg = Path::new("/etc/secret-config.toml");
        let opts = TurnRouteRequest {
            label: "feedback",
            cfg_path: Some(cfg),
            primary_target: Some(&target),
            primary_socket: Some(sock),
            cfg_store_id: Some("personal"),
            preconfigured: false,
            fallback_caller: &caller,
        };

        let ro_err = host
            .open_primary_read_only("personal", &target, &opts)
            .err()
            .expect("open_primary_read_only must fail closed by default");
        assert!(ro_err.contains("read-only"), "{ro_err}");
        assert!(!ro_err.contains("s3cr3t") && !ro_err.contains("secret-store.sock"), "{ro_err}");

        assert_eq!(
            host.load_store_attachment_modes(None, Some(&target)).unwrap(),
            StoreAttachmentModes::default()
        );
        let cfg_err = host
            .load_store_attachment_modes(Some(cfg), Some(&target))
            .expect_err("load_store_attachment_modes must fail closed when cfg_path is set");
        assert!(!cfg_err.contains("s3cr3t") && !cfg_err.contains("secret-config.toml"), "{cfg_err}");

        let ctx = Context::default();
        assert_eq!(host.attached_store_alias(&ctx), None);
        assert!(!host.router_store_is_read_only(&ctx, "default"));
        assert!(routed_host.router_store_is_read_only(&ctx, "default"));
    }

    #[test]
    fn tag_entries_page_forwards_cursor_and_rejects_unexpected_result() {
        let seen = Arc::new(Mutex::new(None));
        let seen_c = Arc::clone(&seen);
        let backend = BridgeStoreBackend::new(Arc::new(move |method, params| {
            assert_eq!(method, BRIDGE_METHOD_STORE_READ);
            let p: BridgeReadParams = serde_json::from_value(params).unwrap();
            *seen_c.lock().unwrap() = Some(p.req);
            Ok(serde_json::to_value(StoreReadResult::NodeTagEntries(vec![NodeTagEntry {
                node_id: "n-1".into(),
                tag: "feedback".into(),
                source: "agent:plugin.feedback".into(),
                created_at: 42,
            }]))
            .unwrap())
        }));
        let page = backend.tag_entries_page("feedback", Some(100), Some("n-2"), Some(500)).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].node_id, "n-1");
        assert!(matches!(
            seen.lock().unwrap().as_ref(),
            Some(StoreRead::NodeTagEntries {
                id: None,
                tag: Some(t),
                before_ts: Some(100),
                before_id: Some(bid),
                limit: Some(500),
            }) if t == "feedback" && bid == "n-2"
        ));

        let wrong = BridgeStoreBackend::new(Arc::new(|_, _| {
            Ok(serde_json::to_value(StoreReadResult::HeadSeq(0)).unwrap())
        }));
        assert_eq!(
            wrong.tag_entries_page("feedback", None, None, None).unwrap_err(),
            "unexpected result"
        );
    }

    #[test]
    fn lifted_turn_store_and_trusted_helpers_fail_closed_and_redact() {
        assert_eq!(validate_store_identifier("store alias", " team_a-1 ").unwrap(), "team_a-1");
        assert!(validate_store_identifier("store alias", "").is_err());
        assert!(validate_store_identifier("store alias", &"a".repeat(65)).is_err());
        assert_eq!(normalize_store_arg(" store:personal ").unwrap(), "personal");
        let bad_alias = normalize_store_arg("postgres://u:s3cr3t@h/db").unwrap_err();
        assert!(bad_alias.starts_with(PERMISSION_DENIED_PREFIX) && !bad_alias.contains("s3cr3t"));

        let mut trusted = BTreeMap::new();
        trusted.insert(
            TRUSTED_STORES_KEY.into(),
            json!({
                "personal": {
                    "primary": true,
                    "mode": "ro",
                    "path": "postgres://u:s3cr3t@h/db",
                    "auth_token": "tok-secret"
                }
            }),
        );
        trusted.insert(
            TRUSTED_TURN_STORE.into(),
            json!({
                "origin_alias": "personal",
                "allowed_read": ["personal"],
                "allowed_write": ["personal"]
            }),
        );
        let scope = turn_store_scope_from_trusted(&trusted).unwrap().unwrap();
        let map = parse_trusted_stores_map(Some(&trusted), true).unwrap().unwrap();
        assert_eq!(trusted_stores_primary_alias(map).unwrap(), Some("personal"));
        let entry = parse_trusted_store_entry(&trusted, "personal", &map["personal"]).unwrap();
        assert!(entry.read_only && entry.primary);
        let dbg = format!("{entry:?}");
        assert!(!dbg.contains("s3cr3t") && !dbg.contains("tok-secret"), "{dbg}");

        assert!(check_turn_store_access(
            "personal",
            Some(&scope),
            Some(&trusted),
            false,
            StoreAccessKind::Read
        )
        .is_ok());
        let ro_err = check_turn_store_access(
            "personal",
            Some(&scope),
            Some(&trusted),
            false,
            StoreAccessKind::Write,
        )
        .unwrap_err();
        assert!(ro_err.contains("read-only"), "{ro_err}");

        trusted.insert(
            TRUSTED_STORES_KEY.into(),
            json!({ "personal": { "mode": "postgres://u:s3cr3t@h/db" } }),
        );
        let mode_err =
            parse_trusted_store_entry(&trusted, "personal", &trusted[TRUSTED_STORES_KEY]["personal"])
                .unwrap_err();
        assert!(mode_err.starts_with(PERMISSION_DENIED_PREFIX) && !mode_err.contains("s3cr3t"));
    }
}
