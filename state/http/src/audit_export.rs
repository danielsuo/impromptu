//! Owner-only secret-free Store audit-log export (`GET /api/v1/audit/export`)
//! supporting deterministic JSON and NDJSON serialization with bounded `since_seq`
//! / `limit` pagination.

use crate::auth::{
    check_auth_backend_active, ct_eq, AuthContext, AuthError, Principal, DEVICE_COOKIE_NAME,
    SESSION_COOKIE_NAME,
};
use crate::config::{ApiError, DISCOVERY_PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use crate::device_auth::DeviceSummary;
use crate::etag::stamp_sync_headers;
use crate::handlers::{fetch_sync_meta, json_no_store};
use crate::invites::InviteSummary;
use crate::scoped_tokens::{
    check_store_uid_header, full_store_members_table_spec, node_has_revocation_tag, read_live_node,
    require_active_owner_or_admin, single_header_str, ScopedTokenSummary, STORE_UID_HEADER,
};
use crate::server::{run_blocking, AppState};
use axum::body::Body;
use axum::extract::{Extension, Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use impromptu_core::redact::{
    is_sensitive_key_name, normalize_sensitive_key_name, redact_secrets, REDACTED,
};
use impromptu_core::state::{
    ColSpec, ColType, EventsPageQuery, Filter, FromSqlVal, OrderBy, RowData, SqlVal, StoreBackend,
    StoreEvent, StoreRead, StoreReadResult, StoreSyncMeta, TableQuery, TableSpec,
    DEFAULT_HUMAN_PRINCIPAL,
};
use impromptu_store::policy::is_effective_multi_user_store;
use impromptu_store::{redact_uri_passwords_in_text, REDACTED_URI_PASSWORD};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Default maximum Store events returned per `GET /api/v1/audit/export` call.
pub const DEFAULT_AUDIT_EXPORT_LIMIT: usize = 500;
/// Hard ceiling on Store events returned per `GET /api/v1/audit/export` call.
pub const MAX_AUDIT_EXPORT_LIMIT: usize = 5_000;
const AUDIT_TABLE_PAGE_SIZE: usize = 500;
const MAX_AUDIT_TABLE_ROWS: usize = 10_000;

const SECRET_TOKEN_PREFIXES: &[&str] = &[
    "imps1.", "impc1.", "impr1.", "impd1.", "impi1.", "impx1.", "wt1.",
];

/// Supported output formats for `GET /api/v1/audit/export`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuditExportFormat {
    Json,
    Ndjson,
}

impl AuditExportFormat {
    fn parse(raw: &str) -> Result<Self, ApiError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "json" => Ok(Self::Json),
            "ndjson" => Ok(Self::Ndjson),
            _ => Err(ApiError::bad_request(
                "invalid format: expected 'json' or 'ndjson'",
            )),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Ndjson => "ndjson",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AuditExportParams {
    pub(crate) format: AuditExportFormat,
    pub(crate) since_seq: u64,
    pub(crate) limit: usize,
}

fn parse_audit_export_params(pairs: &[(String, String)]) -> Result<AuditExportParams, ApiError> {
    let mut format: Option<AuditExportFormat> = None;
    let mut since_seq: Option<u64> = None;
    let mut limit: Option<usize> = None;

    for (raw_key, raw_val) in pairs {
        match raw_key.as_str() {
            "format" => {
                if format.is_some() {
                    return Err(ApiError::bad_request("duplicate 'format' query parameter"));
                }
                format = Some(AuditExportFormat::parse(raw_val)?);
            }
            "since_seq" => {
                if since_seq.is_some() {
                    return Err(ApiError::bad_request(
                        "duplicate 'since_seq' query parameter",
                    ));
                }
                let val = raw_val.trim();
                if val.is_empty() {
                    return Err(ApiError::bad_request("invalid since_seq: must be an unsigned integer"));
                }
                let parsed = val
                    .parse::<u64>()
                    .map_err(|_| ApiError::bad_request("invalid since_seq"))?;
                since_seq = Some(parsed);
            }
            "limit" => {
                if limit.is_some() {
                    return Err(ApiError::bad_request("duplicate 'limit' query parameter"));
                }
                let val = raw_val.trim();
                if val.is_empty() {
                    return Err(ApiError::bad_request("invalid limit: must be >= 1"));
                }
                let parsed = val
                    .parse::<usize>()
                    .map_err(|_| ApiError::bad_request("invalid limit"))?;
                if parsed == 0 {
                    return Err(ApiError::bad_request("limit must be >= 1"));
                }
                limit = Some(parsed.min(MAX_AUDIT_EXPORT_LIMIT));
            }
            other => {
                return Err(ApiError::bad_request(format!(
                    "unsupported query parameter '{other}'"
                )));
            }
        }
    }

    Ok(AuditExportParams {
        format: format.unwrap_or(AuditExportFormat::Json),
        since_seq: since_seq.unwrap_or(0),
        limit: limit.unwrap_or(DEFAULT_AUDIT_EXPORT_LIMIT),
    })
}

/// Secret-free `store_members` record included in [`AuditExportBundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditMemberRecord {
    pub principal: String,
    pub role: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_iss: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_sub: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invited_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

/// Secret-free `channel_acls` record included in [`AuditExportBundle`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditChannelAclRecord {
    pub channel: String,
    pub read_roles: Value,
    pub write_roles: Value,
    pub allow_principals: Value,
    pub deny_principals: Value,
    pub owner_only_write: bool,
    pub updated_by: String,
}

/// Secret-free `task_leases` record included in [`AuditExportBundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditTaskLeaseRecord {
    pub task_id: String,
    pub runner_id: String,
    pub worker_principal: String,
    pub fencing_token: i64,
    pub lease_expires_at_ms: i64,
    pub status: String,
    pub updated_at_ms: i64,
}

/// Deterministic, secret-free Store audit-log export returned by
/// `GET /api/v1/audit/export?format=json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditExportBundle {
    pub ok: bool,
    pub format: String,
    pub store_uid: String,
    pub exported_at_ms: i64,
    pub exported_by: String,
    pub schema_version: u64,
    pub head_seq: u64,
    pub events_floor_seq: u64,
    pub since_seq: u64,
    pub limit: usize,
    pub next_since_seq: u64,
    pub has_more_events: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub truncated_tables: Vec<String>,
    pub store_members: Vec<AuditMemberRecord>,
    pub channel_acls: Vec<AuditChannelAclRecord>,
    pub task_leases: Vec<AuditTaskLeaseRecord>,
    pub invites: Vec<InviteSummary>,
    pub tokens: Vec<ScopedTokenSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<DeviceSummary>,
    pub events: Vec<StoreEvent>,
}

fn channel_acls_table_spec() -> TableSpec {
    TableSpec {
        name: "channel_acls".into(),
        primary_key: "channel".into(),
        columns: vec![
            ColSpec::new("channel", ColType::Text),
            ColSpec::new("read_roles", ColType::Json),
            ColSpec::new("write_roles", ColType::Json),
            ColSpec::new("allow_principals", ColType::Json),
            ColSpec::new("deny_principals", ColType::Json),
            ColSpec::new("owner_only_write", ColType::Bool),
            ColSpec::new("updated_by", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn task_leases_table_spec() -> TableSpec {
    TableSpec {
        name: "task_leases".into(),
        primary_key: "task_id".into(),
        columns: vec![
            ColSpec::new("task_id", ColType::Text),
            ColSpec::new("runner_id", ColType::Text),
            ColSpec::new("worker_principal", ColType::Text),
            ColSpec::new("fencing_token", ColType::Int),
            ColSpec::new("lease_expires_at_ms", ColType::Int),
            ColSpec::new("status", ColType::Text),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn col_req<T: FromSqlVal>(row: &RowData, col: &str) -> Result<T, ApiError> {
    row.get::<T>(col).map_err(|_| ApiError::internal())
}

fn col_req_non_empty_text(row: &RowData, col: &str) -> Result<String, ApiError> {
    let raw = col_req::<String>(row, col)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::internal());
    }
    Ok(trimmed.to_string())
}

fn col_opt_text(row: &RowData, col: &str) -> Result<Option<String>, ApiError> {
    match row.columns.get(col) {
        None | Some(SqlVal::Null) => Ok(None),
        Some(SqlVal::Text(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }
        Some(_) => Err(ApiError::internal()),
    }
}

fn col_opt_int(row: &RowData, col: &str) -> Result<Option<i64>, ApiError> {
    match row.columns.get(col) {
        None | Some(SqlVal::Null) => Ok(None),
        Some(SqlVal::Int(v)) => Ok(Some(*v)),
        Some(_) => Err(ApiError::internal()),
    }
}

fn col_json(row: &RowData, col: &str) -> Result<Value, ApiError> {
    col_req::<Value>(row, col).map(sanitize_audit_value)
}

/// Keyset-paginates `spec` by `primary_key ASC` using raw untrimmed PK cursors
/// up to `MAX_AUDIT_TABLE_ROWS` plus a 1-row overflow probe, returning
/// `(rows, truncated)` and failing closed on cursor stalls, mid-scan table
/// disappearance, or unexpected result variants.
fn read_table_rows_if_present(
    backend: &dyn StoreBackend,
    spec: &TableSpec,
) -> Result<(Vec<RowData>, bool), ApiError> {
    let mut out = Vec::new();
    let mut after: Option<String> = None;
    let mut truncated = false;
    loop {
        let remaining = MAX_AUDIT_TABLE_ROWS.saturating_sub(out.len());
        let lim = if remaining == 0 {
            1
        } else {
            remaining.min(AUDIT_TABLE_PAGE_SIZE)
        };
        let mut query = TableQuery::new()
            .order_by(OrderBy::asc(&spec.primary_key))
            .limit(lim);
        if let Some(ref cursor) = after {
            query = query.filter(Filter::gt(&spec.primary_key, SqlVal::Text(cursor.clone())));
        }
        let req = StoreRead::TableQuery {
            table: spec.name.clone(),
            query,
        };
        let rows = match backend.try_read_table_spec(spec, req) {
            Ok(None) if after.is_none() => return Ok((Vec::new(), false)),
            Ok(Some(StoreReadResult::TableRows(rows))) => rows,
            Ok(None) | Ok(Some(_)) | Err(_) => return Err(ApiError::internal()),
        };
        let count = rows.len();
        let Some(last) = rows.last() else {
            break;
        };
        let last_pk = match last.columns.get(&spec.primary_key) {
            Some(SqlVal::Text(pk)) if !pk.trim().is_empty() => pk.clone(),
            _ => return Err(ApiError::internal()),
        };
        if after
            .as_deref()
            .is_some_and(|prev| last_pk.as_str() <= prev)
        {
            return Err(ApiError::internal());
        }
        if remaining == 0 {
            truncated = true;
            break;
        }
        if count > remaining {
            out.extend(rows.into_iter().take(remaining));
            truncated = true;
            break;
        }
        out.extend(rows);
        if count < lim {
            break;
        }
        after = Some(last_pk);
    }
    Ok((out, truncated))
}

fn read_audit_members(
    backend: &dyn StoreBackend,
) -> Result<(Vec<AuditMemberRecord>, bool), ApiError> {
    let (rows, truncated) = read_table_rows_if_present(backend, &full_store_members_table_spec())?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(AuditMemberRecord {
            principal: col_req_non_empty_text(&row, "principal")?,
            role: col_req_non_empty_text(&row, "role")?,
            status: col_req_non_empty_text(&row, "status")?,
            external_iss: col_opt_text(&row, "external_iss")?.map(|s| redact_audit_string(&s)),
            external_sub: col_opt_text(&row, "external_sub")?.map(|s| redact_audit_string(&s)),
            invited_by: col_opt_text(&row, "invited_by")?.map(|s| redact_audit_string(&s)),
            joined_at_ms: col_opt_int(&row, "joined_at_ms")?,
            updated_at_ms: col_opt_int(&row, "updated_at_ms")?,
        });
    }
    out.sort_by(|a, b| a.principal.cmp(&b.principal));
    Ok((out, truncated))
}

fn read_audit_channel_acls(
    backend: &dyn StoreBackend,
) -> Result<(Vec<AuditChannelAclRecord>, bool), ApiError> {
    let (rows, truncated) = read_table_rows_if_present(backend, &channel_acls_table_spec())?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(AuditChannelAclRecord {
            channel: col_req_non_empty_text(&row, "channel")?,
            read_roles: col_json(&row, "read_roles")?,
            write_roles: col_json(&row, "write_roles")?,
            allow_principals: col_json(&row, "allow_principals")?,
            deny_principals: col_json(&row, "deny_principals")?,
            owner_only_write: col_req::<bool>(&row, "owner_only_write")?,
            updated_by: redact_audit_string(&col_req::<String>(&row, "updated_by")?),
        });
    }
    out.sort_by(|a, b| a.channel.cmp(&b.channel));
    Ok((out, truncated))
}

fn read_audit_task_leases(
    backend: &dyn StoreBackend,
) -> Result<(Vec<AuditTaskLeaseRecord>, bool), ApiError> {
    let (rows, truncated) = read_table_rows_if_present(backend, &task_leases_table_spec())?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(AuditTaskLeaseRecord {
            task_id: col_req_non_empty_text(&row, "task_id")?,
            runner_id: col_req::<String>(&row, "runner_id")?,
            worker_principal: col_req::<String>(&row, "worker_principal")?,
            fencing_token: col_req::<i64>(&row, "fencing_token")?,
            lease_expires_at_ms: col_req::<i64>(&row, "lease_expires_at_ms")?,
            status: col_req_non_empty_text(&row, "status")?,
            updated_at_ms: col_req::<i64>(&row, "updated_at_ms")?,
        });
    }
    out.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    Ok((out, truncated))
}

fn is_sensitive_audit_key(key: &str) -> bool {
    let k = normalize_sensitive_key_name(key);
    if k == "fencing_token" {
        return false;
    }
    if is_sensitive_key_name(key) {
        return true;
    }
    if matches!(
        k.as_str(),
        "token"
            | "invite_token"
            | "directive_token"
            | "wake_token"
            | "device_token"
            | "bearer"
            | "passphrase"
            | "token_hash"
            | "refresh_token_hash"
            | "retired_refresh_hashes"
            | "secret_hash"
            | "digest"
            | "bearer_digest"
            | "pairing_code"
            | "code_verifier"
            | "cookie"
            | "set_cookie"
            | "x_imp_directive_token"
            | SESSION_COOKIE_NAME
            | DEVICE_COOKIE_NAME
            | "__host_imp_ui_session"
            | "__host_imp_ui_device"
            | "pair_url"
    ) {
        return true;
    }
    k.ends_with("_secret")
        || k.ends_with("_password")
        || k.ends_with("_token_hash")
        || k.ends_with("_secret_hash")
        || k.ends_with("_bearer")
        || k.ends_with("_api_key")
        || k.ends_with("_private_key")
        || k.ends_with("_digest")
        || k.ends_with("_token")
}

fn is_uri_scheme_bytes(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes.len() <= 32
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_'))
}

/// Collapses credentialed `scheme://userinfo@host` authorities (including
/// multi-`@` tails left after `redact_secrets`, extended schemes, and
/// pre-redacted `<redacted>` passwords) to `scheme://[REDACTED]@host` while
/// leaving passwordless and already-scrubbed authorities unchanged.
fn collapse_credentialed_uri_userinfo(raw: &str) -> String {
    if !raw.contains("://") || !raw.contains('@') {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find("://") {
        let sep = cursor + rel;
        let auth_start = sep + 3;
        let mut s_start = sep;
        while s_start > cursor {
            let b = bytes[s_start - 1];
            if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_') {
                s_start -= 1;
            } else {
                break;
            }
        }
        out.push_str(&raw[cursor..auth_start]);
        if !is_uri_scheme_bytes(&bytes[s_start..sep]) {
            cursor = auth_start;
            continue;
        }
        let mut end = auth_start;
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
                    b'/' | b'?'
                        | b'#'
                        | b'"'
                        | b'\''
                        | b'`'
                        | b'<'
                        | b'>'
                        | b')'
                        | b']'
                        | b','
                        | b';'
                        | b'\\'
                )
            {
                break;
            }
            end += 1;
        }
        let authority = &raw[auth_start..end];
        if let Some((userinfo, hostport)) = authority.rsplit_once('@') {
            let credentialed = userinfo.contains(':')
                || userinfo.contains(REDACTED)
                || userinfo.contains(REDACTED_URI_PASSWORD);
            if credentialed && userinfo != REDACTED {
                out.push_str(REDACTED);
                out.push('@');
                out.push_str(hostport);
            } else {
                out.push_str(authority);
            }
        } else {
            out.push_str(authority);
        }
        cursor = end;
    }
    out.push_str(&raw[cursor..]);
    out
}

fn is_token_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace()
        || b.is_ascii_control()
        || matches!(
            b,
            b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}' | b'>' | b'<' | b'&'
        )
}

fn scrub_prefixed_tokens(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        let rest = &raw[i..];
        let matched = SECRET_TOKEN_PREFIXES
            .iter()
            .find(|&&pfx| rest.starts_with(pfx));
        if let Some(&pfx) = matched {
            let after_pfx = &rest[pfx.len()..];
            let token_tail_len = after_pfx
                .as_bytes()
                .iter()
                .position(|&b| is_token_delimiter(b))
                .unwrap_or(after_pfx.len());
            if token_tail_len >= 8 {
                out.push_str(REDACTED);
                i += pfx.len() + token_tail_len;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Runs `redact_secrets` before URI-password scrubbing so registered secret
/// literals match intact before `<redacted>` markers are inserted, collapses
/// remaining multi-`@` userinfo tails, scrubs URI query passwords, and strips
/// prefixed opaque tokens.
fn redact_audit_string(raw: &str) -> String {
    let core_scrubbed = redact_secrets(raw);
    let userinfo_scrubbed = collapse_credentialed_uri_userinfo(&core_scrubbed);
    let uri_scrubbed = redact_uri_passwords_in_text(&userinfo_scrubbed);
    scrub_prefixed_tokens(&uri_scrubbed)
}

fn sanitize_audit_value(val: Value) -> Value {
    match val {
        Value::String(s) => Value::String(redact_audit_string(&s)),
        Value::Array(arr) => Value::Array(arr.into_iter().map(sanitize_audit_value).collect()),
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            let mut scrubbed_entries: Vec<(String, String, Value)> = Vec::new();
            for (k, v) in map {
                let sanitized = if is_sensitive_audit_key(&k) {
                    Value::String(REDACTED.to_string())
                } else {
                    sanitize_audit_value(v)
                };
                let clean_key = redact_audit_string(&k);
                if clean_key == k {
                    out.insert(k, sanitized);
                } else {
                    scrubbed_entries.push((k, clean_key, sanitized));
                }
            }
            scrubbed_entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (_orig, base_key, sanitized) in scrubbed_entries {
                let key = if !out.contains_key(&base_key) {
                    base_key
                } else {
                    let mut suffix = 2usize;
                    loop {
                        let candidate = format!("{base_key}#{suffix}");
                        if !out.contains_key(&candidate) {
                            break candidate;
                        }
                        suffix += 1;
                    }
                };
                out.insert(key, sanitized);
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn sanitize_audit_event(mut ev: StoreEvent) -> StoreEvent {
    ev.actor = redact_audit_string(&ev.actor);
    ev.target = redact_audit_string(&ev.target);
    ev.payload = sanitize_audit_value(ev.payload);
    ev.client_op_id = ev.client_op_id.map(|c| redact_audit_string(&c));
    ev
}

fn sanitize_invite_summary(invite: &mut InviteSummary) {
    invite.label = invite.label.take().map(|s| redact_audit_string(&s));
}

fn sanitize_device_summary(device: &mut DeviceSummary) {
    device.label = redact_audit_string(&device.label);
    device.platform = device.platform.take().map(|s| redact_audit_string(&s));
    device.app_version = device.app_version.take().map(|s| redact_audit_string(&s));
    device.revoke_reason = device.revoke_reason.take().map(|s| redact_audit_string(&s));
}

fn authorize_owner_headers(
    auth: &AuthContext,
    headers: &HeaderMap,
    live_uid: &str,
) -> Result<(), ApiError> {
    auth.require_owner()?;
    if auth.identity.has_peer_or_ro_ceiling() {
        return Err(ApiError::forbidden_reason(
            "read-only or peer-scoped credentials cannot export audit logs",
        ));
    }
    check_store_uid_header(headers, live_uid)?;
    if let Some(ref pinned) = auth.identity.pinned_store_uid {
        if pinned.is_empty() || !ct_eq(pinned.as_bytes(), live_uid.as_bytes()) {
            return Err(ApiError::forbidden_reason("store_uid mismatch"));
        }
        if single_header_str(headers, STORE_UID_HEADER)?.is_none() {
            return Err(ApiError::forbidden_reason(
                "x-imp-store-uid header is required for pinned credentials",
            ));
        }
    }
    Ok(())
}

fn render_ndjson(bundle: &AuditExportBundle) -> Result<String, ApiError> {
    let mut lines = Vec::with_capacity(
        1 + bundle.store_members.len()
            + bundle.channel_acls.len()
            + bundle.task_leases.len()
            + bundle.invites.len()
            + bundle.tokens.len()
            + bundle.devices.len()
            + bundle.events.len(),
    );
    let push_line = |lines: &mut Vec<String>, val: Value| -> Result<(), ApiError> {
        let s = serde_json::to_string(&val).map_err(|_| ApiError::internal())?;
        lines.push(s);
        Ok(())
    };

    let mut metadata = json!({
        "record_type": "metadata",
        "store_uid": bundle.store_uid,
        "exported_at_ms": bundle.exported_at_ms,
        "exported_by": bundle.exported_by,
        "schema_version": bundle.schema_version,
        "head_seq": bundle.head_seq,
        "events_floor_seq": bundle.events_floor_seq,
        "since_seq": bundle.since_seq,
        "limit": bundle.limit,
        "next_since_seq": bundle.next_since_seq,
        "has_more_events": bundle.has_more_events,
        "counts": {
            "store_members": bundle.store_members.len(),
            "channel_acls": bundle.channel_acls.len(),
            "task_leases": bundle.task_leases.len(),
            "invites": bundle.invites.len(),
            "tokens": bundle.tokens.len(),
            "devices": bundle.devices.len(),
            "events": bundle.events.len(),
        }
    });
    if !bundle.truncated_tables.is_empty() {
        metadata["truncated_tables"] = json!(bundle.truncated_tables);
    }
    push_line(&mut lines, metadata)?;

    for member in &bundle.store_members {
        push_line(
            &mut lines,
            json!({
                "record_type": "store_member",
                "store_uid": bundle.store_uid,
                "member": member,
            }),
        )?;
    }
    for acl in &bundle.channel_acls {
        push_line(
            &mut lines,
            json!({
                "record_type": "channel_acl",
                "store_uid": bundle.store_uid,
                "acl": acl,
            }),
        )?;
    }
    for lease in &bundle.task_leases {
        push_line(
            &mut lines,
            json!({
                "record_type": "task_lease",
                "store_uid": bundle.store_uid,
                "lease": lease,
            }),
        )?;
    }
    for invite in &bundle.invites {
        push_line(
            &mut lines,
            json!({
                "record_type": "invite",
                "store_uid": bundle.store_uid,
                "invite": invite,
            }),
        )?;
    }
    for token in &bundle.tokens {
        push_line(
            &mut lines,
            json!({
                "record_type": "token",
                "store_uid": bundle.store_uid,
                "token": token,
            }),
        )?;
    }
    for device in &bundle.devices {
        push_line(
            &mut lines,
            json!({
                "record_type": "device",
                "store_uid": bundle.store_uid,
                "device": device,
            }),
        )?;
    }
    for event in &bundle.events {
        push_line(
            &mut lines,
            json!({
                "record_type": "event",
                "store_uid": bundle.store_uid,
                "event": event,
            }),
        )?;
    }

    let mut body = lines.join("\n");
    body.push('\n');
    Ok(body)
}

/// `GET /api/v1/audit/export` — Owner-only deterministic, secret-free Store
/// audit-log export (`?format=json|ndjson&since_seq=<u64>&limit=<usize>`).
pub(crate) async fn handle_audit_export(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(pairs): Query<Vec<(String, String)>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    auth.require_unscoped()?;
    auth.require_owner()?;
    match check_auth_backend_active(
        state.auth_backend.as_ref(),
        &auth.identity,
        state.store.backend().now_ms(),
    )
    .await
    {
        Ok(true) => {}
        Err(AuthError::Internal(_)) => return Err(ApiError::internal()),
        Ok(false) | Err(_) => return Err(ApiError::forbidden()),
    }

    let meta: StoreSyncMeta = fetch_sync_meta(&state).await?;
    authorize_owner_headers(&auth, &headers, &meta.store_uid)?;
    let params = parse_audit_export_params(&pairs)?;

    let Principal::Human(ref human_id) = auth.identity.principal else {
        return Err(ApiError::forbidden());
    };
    let caller_human = human_id.clone();
    let caller_identity = auth.identity.clone();
    let server_multi_user = state.server_auth.is_multi_user();
    let store = state.store.clone();
    let invites_store = state.invites.clone();
    let scoped_tokens = state.scoped_tokens.clone();
    let device_auth = state.device_auth.clone();
    let live_uid = meta.store_uid.clone();

    let bundle = run_blocking(move || {
        let backend = store.backend().as_ref();
        let is_default_human = caller_human
            .trim()
            .eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL);
        let is_multi_user =
            is_effective_multi_user_store(&store).map_err(|_| ApiError::internal())?;
        if is_multi_user && is_default_human {
            return Err(ApiError::forbidden_reason(
                "principal is not permitted in MultiUser mode",
            ));
        }
        let (role, has_members) = require_active_owner_or_admin(
            backend,
            server_multi_user,
            &caller_identity,
            "audit export requires active Owner role",
            Some("audit export requires active Owner role"),
        )?;
        if has_members && is_default_human {
            return Err(ApiError::forbidden_reason(
                "principal is not permitted in MultiUser mode",
            ));
        }
        if role != "owner" {
            return Err(ApiError::forbidden_reason(
                "audit export requires active Owner role",
            ));
        }
        let caller_lower = caller_human.to_ascii_lowercase();
        if caller_lower != caller_human
            && read_live_node(backend, &caller_lower)?.is_some_and(|n| node_has_revocation_tag(&n))
        {
            return Err(ApiError::forbidden_reason("member_revoked"));
        }

        let exported_at_ms = backend.now_ms();
        let mut truncated_tables = Vec::new();
        let (store_members, members_truncated) = read_audit_members(backend)?;
        if members_truncated {
            truncated_tables.push("store_members".to_string());
        }
        let (channel_acls, acls_truncated) = read_audit_channel_acls(backend)?;
        if acls_truncated {
            truncated_tables.push("channel_acls".to_string());
        }
        let (task_leases, leases_truncated) = read_audit_task_leases(backend)?;
        if leases_truncated {
            truncated_tables.push("task_leases".to_string());
        }
        truncated_tables.sort();

        let mut invites = invites_store.list_invites()?;
        invites.iter_mut().for_each(sanitize_invite_summary);
        invites.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.invite_id.cmp(&b.invite_id))
        });

        let mut tokens = scoped_tokens.list_token_summaries(None)?;
        tokens.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.token_id.cmp(&b.token_id))
        });

        let mut devices = match device_auth.as_ref() {
            Some(dev) => dev.list_devices(None).map_err(|_| ApiError::internal())?,
            None => Vec::new(),
        };
        devices.iter_mut().for_each(sanitize_device_summary);
        devices.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.device_id.cmp(&b.device_id))
        });

        let page = backend
            .query_events_page(&EventsPageQuery {
                since_seq: params.since_seq,
                max_seq: Some(meta.head_seq),
                limit: Some(params.limit),
                ..Default::default()
            })
            .map_err(|_| ApiError::internal())?;
        let next_since_seq = page
            .next_seq
            .or_else(|| page.events.last().map(|e| e.seq))
            .unwrap_or(params.since_seq);
        if page.has_more && next_since_seq <= params.since_seq {
            return Err(ApiError::internal());
        }
        let has_more_events = page.has_more;
        let events: Vec<StoreEvent> = page
            .events
            .into_iter()
            .map(sanitize_audit_event)
            .collect();

        Ok(AuditExportBundle {
            ok: true,
            format: params.format.as_str().to_string(),
            store_uid: live_uid,
            exported_at_ms,
            exported_by: caller_human,
            schema_version: meta.schema_version,
            head_seq: meta.head_seq,
            events_floor_seq: meta.events_floor_seq,
            since_seq: params.since_seq,
            limit: params.limit,
            next_since_seq,
            has_more_events,
            truncated_tables,
            store_members,
            channel_acls,
            task_leases,
            invites,
            tokens,
            devices,
            events,
        })
    })
    .await?;

    let mut resp = match params.format {
        AuditExportFormat::Json => json_no_store(StatusCode::OK, &bundle),
        AuditExportFormat::Ndjson => {
            let body = render_ndjson(&bundle)?;
            let mut r = Response::new(Body::from(body));
            *r.status_mut() = StatusCode::OK;
            let h = r.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
            );
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            h.insert(
                HeaderName::from_static(PROTOCOL_VERSION_HEADER),
                HeaderValue::from(DISCOVERY_PROTOCOL_VERSION),
            );
            r
        }
    };
    stamp_sync_headers(&mut resp, &meta);
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthScope, AuthTransport, AuthenticatedIdentity};
    use crate::device_auth::DeviceScope;
    use crate::scoped_tokens::TokenAccessMode;
    use impromptu_store::{StoreServerAuth, StoreSessionAuth};

    fn owner_ctx_with_device_scope(device_scope: Option<DeviceScope>) -> AuthContext {
        let mut identity = AuthenticatedIdentity::new(
            Principal::parse("human:owner1").expect("principal"),
            AuthScope::Owner,
            AuthTransport::Bearer,
        );
        identity.device_scope = device_scope;
        let session =
            StoreSessionAuth::for_principal(StoreServerAuth::default(), "human:owner1")
                .expect("session");
        AuthContext {
            identity,
            session,
            scoped_store: None,
        }
    }

    #[test]
    fn authorize_owner_headers_rejects_peer_and_readonly_device_scopes() {
        let headers = HeaderMap::new();
        let uid = "0123456789abcdef0123456789abcdef";
        for denied in [DeviceScope::Peer, DeviceScope::ReadOnly] {
            let ctx = owner_ctx_with_device_scope(Some(denied));
            let err = authorize_owner_headers(&ctx, &headers, uid)
                .expect_err("restricted device scope must fail");
            assert_eq!(err.status, StatusCode::FORBIDDEN, "scope={denied:?}");
            assert_eq!(
                err.message,
                "read-only or peer-scoped credentials cannot export audit logs",
                "scope={denied:?}"
            );
        }
        let mut ro_ctx = owner_ctx_with_device_scope(None);
        ro_ctx.identity.token_mode = Some(TokenAccessMode::Ro);
        let ro_err = authorize_owner_headers(&ro_ctx, &headers, uid)
            .expect_err("read-only token mode must fail");
        assert_eq!(ro_err.status, StatusCode::FORBIDDEN);
        assert_eq!(
            ro_err.message,
            "read-only or peer-scoped credentials cannot export audit logs"
        );
        for allowed in [None, Some(DeviceScope::Full), Some(DeviceScope::Owner)] {
            let ctx = owner_ctx_with_device_scope(allowed);
            assert!(
                authorize_owner_headers(&ctx, &headers, uid).is_ok(),
                "scope={allowed:?}"
            );
        }
    }
}
