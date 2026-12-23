//! Canonical feedback domain model, `UiBlob` attachment validation, and `Store` CRUD.

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use impromptu_store::backend::{canonical_caller_principal, epoch_now_ms, next_node_id};
use impromptu_store::{
    normalize_tags, opt_trimmed_str, validate_id, Caller, CommitError, CommitOp, Node, NodePutReq,
    Precondition, Store,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::fmt;

/// Idempotently registers `plugins/feedback`'s standalone `feedback_record` [`NodeSchema`] into
/// `reg` (channel-posted feedback uses `message` with classifier tag `feedback`).
pub fn register_feedback_graph_schemas(
    reg: &mut impromptu_store::GraphSchemaRegistry,
) -> Result<(), String> {
    use impromptu_store::{FieldType, NodeKind, NodeSchema};
    let schema = NodeSchema::new(
        NodeKind::new(FEEDBACK_RECORD_NODE_KIND).expect("valid feedback_record NodeKind"),
    )
    .with_allowed_status_tags([
        FeedbackStatus::Open.tag(),
        FeedbackStatus::Triaged.tag(),
        FeedbackStatus::Resolved.tag(),
        FeedbackStatus::Archived.tag(),
        "status:in_progress",
        "status:dismissed",
    ])
    .with_field_type("title", FieldType::NonEmptyString)
    .with_field_type("body", FieldType::String)
    .with_field_type("text", FieldType::String)
    .with_field_type("status", FieldType::NonEmptyString);
    if reg.node_schema(FEEDBACK_RECORD_NODE_KIND).is_some_and(|cur| cur == &schema) {
        return Ok(());
    }
    reg.register_node(schema)
}

pub const FEEDBACK_NODE_KIND: &str = "feedback";
/// Primary [`NodeKind`] attached to standalone (non-channel) feedback items that omit `"message"`,
/// keeping `"feedback"` free as a shared classifier tag on channel-posted feedback messages and
/// tasks under strict single-kind `GraphSchemaRegistry` enforcement.
pub const FEEDBACK_RECORD_NODE_KIND: &str = "feedback_record";
pub const FEEDBACK_MESSAGE_TAG: &str = "message";
pub const FEEDBACK_MESSAGE_EVENT: &str = "message";
const MAX_FEEDBACK_CHANNEL_LEN: usize = 64;
pub const MAX_TITLE_CHARS: usize = 16_384;
pub const MAX_BODY_CHARS: usize = 16_384;
pub const MAX_TRIAGE_NOTE_CHARS: usize = 4_096;
pub const MAX_FEEDBACK_IMAGES: usize = 4;
pub const MAX_FEEDBACK_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_FEEDBACK_LIST_LIMIT: usize = 200;
pub const MAX_FEEDBACK_LIST_LIMIT: usize = 500;
const STORE_TAG_PAGE_SIZE: usize = 500;

/// Lifecycle state of a human-noticed `feedback` node.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackStatus {
    Open,
    Triaged,
    Resolved,
    Archived,
}

impl FeedbackStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Triaged => "triaged",
            Self::Resolved => "resolved",
            Self::Archived => "archived",
        }
    }

    pub const fn tag(self) -> &'static str {
        match self {
            Self::Open => "status:open",
            Self::Triaged => "status:triaged",
            Self::Resolved => "status:resolved",
            Self::Archived => "status:archived",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "triaged" => Ok(Self::Triaged),
            "resolved" => Ok(Self::Resolved),
            "archived" => Ok(Self::Archived),
            other => Err(format!(
                "invalid feedback status '{other}': expected open|triaged|resolved|archived"
            )),
        }
    }

    pub fn from_node(node: &Node) -> Self {
        if let Some(raw) = node.body.get("status").and_then(Value::as_str) {
            if let Ok(st) = Self::parse(raw) {
                return st;
            }
        }
        for tag in &node.tags {
            if let Some(rest) = tag.strip_prefix("status:") {
                if let Ok(st) = Self::parse(rest) {
                    return st;
                }
            }
        }
        Self::Open
    }
}

impl fmt::Display for FeedbackStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Canonical `UiBlob`-backed feedback attachment metadata stored inside `body.attachments`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FeedbackAttachment {
    pub blob_id: String,
    pub url: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: usize,
}

/// Caller-supplied `UiBlob` attachment descriptor (validated at the domain boundary).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FeedbackAttachmentInput {
    pub blob_id: String,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<usize>,
}

/// Decoded data-URL image ready for `UiBlob` storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedImage {
    pub mime_type: String,
    pub filename: String,
    pub bytes: Vec<u8>,
}

/// Per-status counts across a Store's `feedback` nodes, splitting `resolved` into
/// human-submitted feedback resolutions vs automated audit clears so the two are
/// never conflated in scoreboards or metrics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FeedbackCounts {
    pub open: usize,
    pub triaged: usize,
    pub resolved: usize,
    pub archived: usize,
    pub total: usize,
    /// Subset of `resolved` originating from human feedback (`is_human_feedback`).
    #[serde(default)]
    pub human_feedback_resolved: usize,
    /// Subset of `resolved` originating from automated audits (`!is_human_feedback`).
    #[serde(default)]
    pub auto_audit_cleared: usize,
}

impl FeedbackCounts {
    pub fn record(&mut self, status: FeedbackStatus, is_human: bool) {
        self.total += 1;
        match status {
            FeedbackStatus::Open => self.open += 1,
            FeedbackStatus::Triaged => self.triaged += 1,
            FeedbackStatus::Resolved => {
                self.resolved += 1;
                if is_human {
                    self.human_feedback_resolved += 1;
                } else {
                    self.auto_audit_cleared += 1;
                }
            }
            FeedbackStatus::Archived => self.archived += 1,
        }
    }

    pub fn unrecord(&mut self, status: FeedbackStatus, is_human: bool) {
        self.total = self.total.saturating_sub(1);
        match status {
            FeedbackStatus::Open => self.open = self.open.saturating_sub(1),
            FeedbackStatus::Triaged => self.triaged = self.triaged.saturating_sub(1),
            FeedbackStatus::Resolved => {
                self.resolved = self.resolved.saturating_sub(1);
                if is_human {
                    self.human_feedback_resolved = self.human_feedback_resolved.saturating_sub(1);
                } else {
                    self.auto_audit_cleared = self.auto_audit_cleared.saturating_sub(1);
                }
            }
            FeedbackStatus::Archived => self.archived = self.archived.saturating_sub(1),
        }
    }
}

/// Projected feedback item returned by `feedback_list`, `feedback_submit`, and UI APIs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FeedbackItem {
    pub id: String,
    pub store_id: String,
    pub version: u64,
    pub status: FeedbackStatus,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triage_note: Option<String>,
    #[serde(default)]
    pub context: Value,
    #[serde(default)]
    pub attachments: Vec<FeedbackAttachment>,
    #[serde(default)]
    pub hook: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by_task: Option<String>,
    pub owner: String,
    pub tags: Vec<String>,
    pub created_ms: i64,
    pub updated_at: i64,
    pub updated_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triaged_at_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FeedbackSubmitReq {
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub context: Option<Value>,
    #[serde(default)]
    pub attachments: Vec<FeedbackAttachmentInput>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub store_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct FeedbackSubmitResp {
    pub feedback: FeedbackItem,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct FeedbackListReq {
    pub status: Option<String>,
    pub query: Option<String>,
    pub limit: Option<usize>,
    pub store_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct FeedbackListResp {
    pub store_id: String,
    pub total: usize,
    pub counts: FeedbackCounts,
    pub items: Vec<FeedbackItem>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct FeedbackStatusReq {
    pub status: String,
    pub triage_note: Option<String>,
    pub resolved_by_task: Option<String>,
    pub expected_version: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct FeedbackStatusResp {
    pub feedback: FeedbackItem,
}

fn is_automated_source_label(raw: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    matches!(low.as_str(), "auto_audit" | "auto-audit" | "audit" | "automated" | "cron")
        || low.starts_with("demo-audit")
        || low.starts_with("demo_audit")
        || low.starts_with("impromptu-demo-audit")
        || low.starts_with("impromptu_demo_audit")
}

/// Returns `true` when `node` represents human-submitted feedback rather than an automated
/// audit finding.
pub fn is_human_feedback(node: &Node) -> bool {
    if node.deleted || !node.tags.iter().any(|t| t == FEEDBACK_NODE_KIND) {
        return false;
    }
    for tag in &node.tags {
        let low = tag.trim().to_ascii_lowercase();
        let label = low.strip_prefix("source:").unwrap_or(low.as_str());
        if is_automated_source_label(label) {
            return false;
        }
    }
    if node.body.get("auto_audit").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    if node.body.get("source").and_then(Value::as_str).is_some_and(is_automated_source_label) {
        return false;
    }
    if let Some(ctx) = node.body.get("context").and_then(Value::as_object) {
        if ctx.get("check_id").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty()) {
            return false;
        }
        for key in ["source", "reporter"] {
            if ctx.get(key).and_then(Value::as_str).is_some_and(is_automated_source_label) {
                return false;
            }
        }
    }
    true
}

/// Validates a canonical `UiBlob` sha256 ID (exact 64 lowercase/hex chars, no path separators).
pub fn validate_blob_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "invalid blob_id '{trimmed}': expected 64-character hex sha256 digest"
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Canonical server URL path for a validated `UiBlob` sha256 ID (`/api/blobs/<sha256>`).
pub fn build_blob_url(store_id: &str, blob_id: &str) -> Result<String, String> {
    let bid = validate_blob_id(blob_id)?;
    let sid = store_id.trim();
    if sid.is_empty() || sid == "default" {
        Ok(format!("/api/blobs/{bid}"))
    } else {
        Ok(format!("/api/blobs/{bid}?store_id={}", encode_query_component(sid)))
    }
}

pub fn canonical_image_mime(raw: Option<&str>) -> &'static str {
    match raw.and_then(|s| opt_trimmed_str(Some(s))).map(str::to_ascii_lowercase).as_deref() {
        Some("image/jpeg" | "image/jpg") => "image/jpeg",
        Some("image/webp") => "image/webp",
        Some("image/gif") => "image/gif",
        _ => "image/png",
    }
}

pub fn mime_from_ext(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "application/octet-stream",
    }
}

pub fn sniff_image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("png");
    }
    if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        return Some("jpg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("gif");
    }
    None
}

fn is_already_safe_image_filename(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed.starts_with('.')
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        return false;
    }
    if !trimmed.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        return false;
    }
    let Some((stem, ext)) = trimmed.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif")
}

pub fn sanitize_image_filename(raw: Option<&str>, idx: usize, ext: &str) -> String {
    if let Some(name) = raw.and_then(|s| opt_trimmed_str(Some(s))) {
        if is_already_safe_image_filename(name) {
            return name.to_string();
        }
    }
    let stem = raw
        .and_then(|n| {
            let clean: String = n
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or("")
                .split('.')
                .next()
                .unwrap_or("")
                .chars()
                .take(32)
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
                .collect();
            let trimmed = clean.trim_matches('_');
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        })
        .unwrap_or_else(|| "screenshot".to_string());
    format!("{stem}-{:02}.{ext}", idx + 1)
}

/// Decodes and validates a base64 `data:image/...;base64,...` image payload, rejecting mismatched
/// MIME declarations and payloads above 8 MiB.
pub fn decode_image_data_url(
    data_url: &str,
    raw_name: Option<&str>,
    idx: usize,
) -> Result<DecodedImage, String> {
    let Some(rest) = data_url.trim().strip_prefix("data:image/") else {
        return Err("image attachment must be a data:image/* base64 URL".into());
    };
    let Some((mime_part, b64_part)) = rest.split_once(";base64,") else {
        return Err("image attachment must use base64 data URL encoding".into());
    };
    let expected = match mime_part.trim().to_ascii_lowercase().as_str() {
        "png" => "png",
        "jpeg" | "jpg" => "jpg",
        "webp" => "webp",
        "gif" => "gif",
        other => {
            return Err(format!(
                "unsupported image format '{other}' (expected png, jpeg, gif, or webp)"
            ));
        }
    };
    let b64_clean: String = b64_part.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if b64_clean.len() > MAX_FEEDBACK_IMAGE_BYTES.div_ceil(3) * 4 + 16 {
        return Err("image attachment exceeds 8 MiB limit".into());
    }
    let bytes = BASE64_STANDARD
        .decode(b64_clean.as_bytes())
        .map_err(|e| format!("invalid base64 image payload: {e}"))?;
    if bytes.is_empty() {
        return Err("image payload is empty".into());
    }
    if bytes.len() > MAX_FEEDBACK_IMAGE_BYTES {
        return Err("image attachment exceeds 8 MiB limit".into());
    }
    let Some(sniffed) = sniff_image_ext(&bytes) else {
        return Err("invalid image bytes (expected PNG, JPEG, GIF, or WebP)".into());
    };
    if sniffed != expected {
        return Err(format!("image data URL declared {expected} but payload bytes are {sniffed}"));
    }
    let canonical_mime = mime_from_ext(sniffed).to_string();
    let filename = sanitize_image_filename(raw_name, idx, sniffed);
    Ok(DecodedImage { mime_type: canonical_mime, filename, bytes })
}

/// Validates and normalizes `UiBlob` attachment descriptors at the domain boundary.
pub fn sanitize_attachment_inputs(
    store_id: &str,
    inputs: &[FeedbackAttachmentInput],
) -> Result<Vec<FeedbackAttachment>, String> {
    if inputs.len() > MAX_FEEDBACK_IMAGES {
        return Err(format!("at most {MAX_FEEDBACK_IMAGES} attachments are allowed"));
    }
    let mut out = Vec::with_capacity(inputs.len());
    let mut seen = BTreeSet::new();
    for (idx, item) in inputs.iter().enumerate() {
        let blob_id = validate_blob_id(&item.blob_id)?;
        if !seen.insert(blob_id.clone()) {
            continue;
        }
        let mime_type = match item
            .mime_type
            .as_deref()
            .and_then(|s| opt_trimmed_str(Some(s)))
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            None | Some("image/png") => "image/png".to_string(),
            Some("image/jpeg" | "image/jpg") => "image/jpeg".to_string(),
            Some("image/webp") => "image/webp".to_string(),
            Some("image/gif") => "image/gif".to_string(),
            Some(other) => return Err(format!("unsupported attachment mime_type '{other}'")),
        };
        let ext = match mime_type.as_str() {
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            _ => "png",
        };
        let filename = sanitize_image_filename(item.filename.as_deref(), idx, ext);
        let size_bytes = item.size_bytes.unwrap_or(0);
        if size_bytes > MAX_FEEDBACK_IMAGE_BYTES {
            return Err(format!(
                "attachment '{filename}' exceeds {} MiB limit",
                MAX_FEEDBACK_IMAGE_BYTES / (1024 * 1024)
            ));
        }
        let url = build_blob_url(store_id, &blob_id)?;
        out.push(FeedbackAttachment { blob_id, url, filename, mime_type, size_bytes });
    }
    Ok(out)
}

pub fn sanitize_feedback_attachments(
    store_id: &str,
    attachments: Vec<FeedbackAttachment>,
) -> Result<Vec<FeedbackAttachment>, String> {
    let inputs: Vec<FeedbackAttachmentInput> = attachments
        .into_iter()
        .map(|a| FeedbackAttachmentInput {
            blob_id: a.blob_id,
            filename: Some(a.filename),
            mime_type: Some(a.mime_type),
            size_bytes: Some(a.size_bytes),
        })
        .collect();
    sanitize_attachment_inputs(store_id, &inputs)
}

pub fn validate_bounded_text(label: &str, raw: &str, max_chars: usize) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} cannot be empty"));
    }
    if trimmed.chars().count() > max_chars {
        return Err(format!("{label} exceeds {max_chars} character limit"));
    }
    Ok(trimmed.to_string())
}

pub fn validate_optional_bounded_text(
    label: &str,
    raw: Option<&str>,
    max_chars: usize,
) -> Result<String, String> {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.chars().count() > max_chars {
        return Err(format!("{label} exceeds {max_chars} character limit"));
    }
    Ok(trimmed.to_string())
}

/// Formats human-readable feedback text (`**Feedback: {title}**`, body, and `_Context:_` line).
pub fn format_feedback_text(title: &str, body: &str, context: &Value) -> String {
    let mut out = format!("**Feedback: {title}**");
    let body_t = body.trim();
    if !body_t.is_empty() {
        out.push_str("\n\n");
        out.push_str(body_t);
    }
    if let Some(obj) = context.as_object() {
        if !obj.is_empty() {
            let mut parts: Vec<String> = Vec::new();
            fn str_field<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
                m.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
            }
            if let Some(pane) = obj.get("pane").and_then(Value::as_object) {
                if let Some(pid) = str_field(pane, "pane_id").or_else(|| str_field(pane, "id")) {
                    parts.push(format!("pane={pid}"));
                }
                if let Some(widget) = str_field(pane, "widget") {
                    parts.push(format!("widget={widget}"));
                }
                if let Some(ptitle) = str_field(pane, "title") {
                    parts.push(format!("pane_title={ptitle}"));
                }
                if let Some(plugin) = str_field(pane, "plugin_id") {
                    parts.push(format!("plugin={plugin}"));
                }
            }
            if let Some(url) = str_field(obj, "url") {
                parts.push(format!("url={url}"));
            }
            if let Some(store) = str_field(obj, "store_id") {
                parts.push(format!("store={store}"));
            }
            if let Some(win) = str_field(obj, "window").or_else(|| {
                obj.get("pane")
                    .and_then(Value::as_object)
                    .and_then(|p| str_field(p, "window").or_else(|| str_field(p, "window_id")))
            }) {
                parts.push(format!("window={win}"));
            }
            if let Some(vp) = str_field(obj, "viewport") {
                parts.push(format!("viewport={vp}"));
            } else if let Some(vp) = obj.get("viewport").and_then(Value::as_object) {
                if let (Some(w), Some(h)) = (
                    vp.get("width").and_then(Value::as_i64),
                    vp.get("height").and_then(Value::as_i64),
                ) {
                    parts.push(format!("viewport={w}x{h}"));
                }
            }
            if let Some(thread) = str_field(obj, "thread_id") {
                parts.push(format!("thread={thread}"));
            }
            if let Some(errs) = obj.get("errors").and_then(Value::as_array) {
                if !errs.is_empty() {
                    parts.push(format!("console_errors={}", errs.len()));
                }
            }
            if !parts.is_empty() {
                out.push_str("\n\n_Context:_ ");
                out.push_str(&parts.join(" · "));
            }
        }
    }
    out
}

/// Validates and sanitizes an optional context JSON object (preserving existing keys, injecting
/// explicit `file_scopes` if provided).
pub fn normalize_feedback_context(raw: Option<Value>, scopes: &[String]) -> Result<Value, String> {
    let mut map = match raw {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m,
        Some(_) => return Err("feedback context must be a JSON object".into()),
    };
    if !scopes.is_empty() {
        let clean_scopes = validate_scope_tokens(scopes)?;
        if !clean_scopes.is_empty() {
            map.insert(
                "file_scopes".into(),
                Value::Array(clean_scopes.into_iter().map(Value::String).collect()),
            );
        }
    }
    Ok(Value::Object(map))
}

/// Validates file/component scope tokens at the domain boundary, rejecting traversal (`..`),
/// leading `/`, NUL bytes, or empty tokens.
pub fn validate_scope_tokens(raw: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for item in raw {
        for part in item.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.contains('\0') {
                return Err("scope token cannot contain NUL byte".into());
            }
            if trimmed.starts_with('/') || trimmed.contains('\\') {
                return Err(format!("invalid scope token '{trimmed}': must be repo-relative"));
            }
            if trimmed.split('/').any(|seg| seg == "..") {
                return Err(format!("invalid scope token '{trimmed}': cannot contain '..'"));
            }
            let mut norm = trimmed;
            while let Some(rest) = norm.strip_prefix("./") {
                norm = rest;
            }
            if norm.is_empty() || norm == "." || norm.starts_with('/') {
                return Err(format!(
                    "invalid scope token '{trimmed}': must be a non-empty repo-relative path"
                ));
            }
            let norm = norm.to_string();
            if !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    Ok(out)
}

/// Extracts `FeedbackAttachment` list from a `feedback` node, enforcing `UiBlob` ID hygiene.
pub fn parse_node_attachments(store_id: &str, node: &Node) -> Vec<FeedbackAttachment> {
    let Some(arr) = node.body.get("attachments").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        let Some(blob_id) =
            item.get("blob_id").and_then(Value::as_str).and_then(|s| validate_blob_id(s).ok())
        else {
            continue;
        };
        let mime_type =
            canonical_image_mime(item.get("mime_type").and_then(Value::as_str)).to_string();
        let ext = match mime_type.as_str() {
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            _ => "png",
        };
        let filename =
            sanitize_image_filename(item.get("filename").and_then(Value::as_str), idx, ext);
        let size_bytes = item.get("size_bytes").and_then(Value::as_u64).unwrap_or(0) as usize;
        let Ok(url) = build_blob_url(store_id, &blob_id) else {
            continue;
        };
        out.push(FeedbackAttachment { blob_id, url, filename, mime_type, size_bytes });
    }
    out
}

pub fn feedback_node_to_item(store_id: &str, node: &Node) -> FeedbackItem {
    let title = opt_trimmed_str(node.body.get("title").and_then(Value::as_str))
        .map(str::to_string)
        .or_else(|| {
            opt_trimmed_str(node.body.get("text").and_then(Value::as_str))
                .and_then(|t| t.lines().next())
                .map(|l| l.chars().take(MAX_TITLE_CHARS).collect())
        })
        .unwrap_or_else(|| node.id.clone());
    let body =
        node.body.get("body").and_then(Value::as_str).map(str::to_string).unwrap_or_default();
    let text =
        node.body.get("text").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| {
            format_feedback_text(&title, &body, node.body.get("context").unwrap_or(&Value::Null))
        });
    let triage_note =
        opt_trimmed_str(node.body.get("triage_note").and_then(Value::as_str)).map(str::to_string);
    let context = node.body.get("context").cloned().unwrap_or_else(|| json!({}));
    let attachments = parse_node_attachments(store_id, node);
    let hook = node.body.get("hook").cloned().unwrap_or(Value::Null);
    let promoted_task_id =
        opt_trimmed_str(node.body.get("promoted_task_id").and_then(Value::as_str))
            .map(str::to_string);
    let resolved_by_task =
        opt_trimmed_str(node.body.get("resolved_by_task").and_then(Value::as_str))
            .map(str::to_string);
    let created_ms = node.body.get("created_ms").and_then(Value::as_i64).unwrap_or(node.updated_at);
    let updated_ms = node.body.get("updated_ms").and_then(Value::as_i64).unwrap_or(node.updated_at);
    let triaged_at_ms = node.body.get("triaged_at_ms").and_then(Value::as_i64);
    FeedbackItem {
        id: node.id.clone(),
        store_id: store_id.to_string(),
        version: node.version,
        status: FeedbackStatus::from_node(node),
        title,
        body,
        text,
        triage_note,
        context,
        attachments,
        hook,
        promoted_task_id,
        resolved_by_task,
        owner: node.owner.clone(),
        tags: node.tags.clone(),
        created_ms,
        updated_at: node.updated_at,
        updated_ms,
        triaged_at_ms,
    }
}

/// Loads all non-deleted `feedback` nodes in `store`, paginating past `Store`'s 500-row cap.
pub fn load_all_feedback_nodes(store: &Store) -> Result<Vec<Node>, String> {
    let mut nodes = Vec::new();
    let mut before_ts: Option<i64> = None;
    let mut before_id: Option<String> = None;
    loop {
        let page = store
            .tag_entries_page(
                FEEDBACK_NODE_KIND,
                before_ts,
                before_id.as_deref(),
                Some(STORE_TAG_PAGE_SIZE),
            )
            .map_err(|e| e.to_string())?;
        let page_len = page.len();
        if let Some(last) = page.last() {
            before_ts = Some(last.created_at);
            before_id = Some(last.node_id.clone());
        }
        for entry in page {
            if let Some(node) = store.node_get(&entry.node_id).map_err(|e| e.to_string())? {
                if !node.deleted {
                    nodes.push(node);
                }
            }
        }
        if page_len < STORE_TAG_PAGE_SIZE {
            break;
        }
    }
    Ok(nodes)
}

/// Structured input for [`submit_feedback_with_attachments`].
#[derive(Clone, Debug, Default)]
pub struct NewFeedback<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub context: Value,
    pub attachments: Vec<FeedbackAttachment>,
    pub scopes: &'a [String],
    pub hook: Option<Value>,
    /// Optional target channel name (e.g. `main` or `imp::<plugin>`). When set, the feedback node
    /// is persisted as a first-class root `message` in `channel:<name>` and emits a `message` event.
    pub channel: Option<&'a str>,
    /// Optional canonical author principal (e.g. `human:<handle>`) recorded on `body.author` when
    /// `channel` is set; defaults to the canonical caller principal.
    pub author: Option<&'a str>,
}

fn validate_channel_tag(raw: &str) -> Result<(String, String), String> {
    if raw.chars().any(char::is_control) {
        return Err("feedback channel must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_FEEDBACK_CHANNEL_LEN {
        return Err(format!("feedback channel must be 1..={MAX_FEEDBACK_CHANNEL_LEN} bytes"));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("feedback channel must not contain whitespace".into());
    }
    let tag = impromptu_store::backend::normalize_tag(&format!("channel:{trimmed}"))?;
    let canonical = tag
        .strip_prefix("channel:")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("invalid feedback channel '{trimmed}'"))?
        .to_string();
    Ok((canonical, tag))
}

/// Persists a `feedback` node with pre-validated `FeedbackAttachment` entries.
pub fn submit_feedback_with_attachments(
    store: &Store,
    caller: &Caller,
    store_id: &str,
    input: NewFeedback<'_>,
) -> Result<FeedbackItem, String> {
    let title = validate_bounded_text("title", input.title, MAX_TITLE_CHARS)?;
    let body = validate_optional_bounded_text("body", Some(input.body), MAX_BODY_CHARS)?;
    let context = normalize_feedback_context(Some(input.context), input.scopes)?;
    let attachments = sanitize_feedback_attachments(store_id, input.attachments)?;
    let channel_pair = input.channel.map(validate_channel_tag).transpose()?;
    let now_ms = epoch_now_ms();
    let text = format_feedback_text(&title, &body, &context);

    let is_channel_message = channel_pair.is_some();
    let mut tags = vec![FEEDBACK_NODE_KIND.to_string(), FeedbackStatus::Open.tag().to_string()];
    if let Some((_, ref channel_tag)) = channel_pair {
        tags.push(FEEDBACK_MESSAGE_TAG.to_string());
        tags.push(channel_tag.clone());
    } else {
        tags.push(FEEDBACK_RECORD_NODE_KIND.to_string());
    }
    if !attachments.is_empty() {
        tags.push("has-attachments".into());
    }
    for s in validate_scope_tokens(input.scopes)? {
        if let Ok(tag) = impromptu_store::backend::normalize_tag(&format!("scope:{s}")) {
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }
    }
    let tags = sanitize_feedback_node_tags(Some(store), tags, is_channel_message)?;

    let mut fb_body = json!({
        "title": title,
        "body": body,
        "text": text,
        "status": FeedbackStatus::Open.as_str(),
        "context": context,
        "attachments": attachments,
        "created_ms": now_ms,
        "updated_ms": now_ms,
    });
    if let Some(m) = fb_body.as_object_mut() {
        if let Some(arr) = fb_body_scopes(&context) {
            m.insert("scopes".into(), Value::Array(arr.into_iter().map(Value::String).collect()));
        }
        if let Some(hook_val) = input.hook {
            if !hook_val.is_null() {
                m.insert("hook".into(), hook_val);
            }
        }
    }

    let node = if let Some((channel, _)) = channel_pair {
        let actor = canonical_caller_principal(&caller.principal)?;
        let author =
            opt_trimmed_str(input.author).map(str::to_string).unwrap_or_else(|| actor.clone());
        if let Some(m) = fb_body.as_object_mut() {
            m.insert("channel".into(), Value::String(channel.clone()));
            m.insert("author".into(), Value::String(author.clone()));
            m.insert("created_at".into(), json!(now_ms));
        }
        let node_id = next_node_id(store.now_ms());
        let event_payload = json!({
            "tags": tags,
            "message_id": node_id,
            "author": author,
            "body": text,
            "channel": channel,
        });
        let ops = [
            CommitOp::PutNode {
                id: Some(node_id.clone()),
                tags,
                owner: actor.clone(),
                body: fb_body,
            },
            CommitOp::EmitEvent {
                kind: FEEDBACK_MESSAGE_EVENT.into(),
                actor: actor.clone(),
                target: node_id,
                payload: event_payload,
            },
        ];
        let res = store.commit_as(&Caller::new(actor), &[], &ops).map_err(|e| e.to_string())?;
        res.nodes
            .into_iter()
            .next()
            .ok_or_else(|| "feedback node missing after commit".to_string())?
    } else {
        store
            .node_put(caller, NodePutReq { id: None, expected_version: None, tags, body: fb_body })
            .map_err(|e| e.to_string())?
    };
    Ok(feedback_node_to_item(store_id, &node))
}

fn fb_body_scopes(context: &Value) -> Option<Vec<String>> {
    let arr = context.get("file_scopes").and_then(Value::as_array)?;
    let out: Vec<String> = arr.iter().filter_map(Value::as_str).map(str::to_string).collect();
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

pub fn list_feedback_items(
    store: &Store,
    store_id: &str,
    req: &FeedbackListReq,
) -> Result<FeedbackListResp, String> {
    let status_filter = match opt_trimmed_str(req.status.as_deref()) {
        None => None,
        Some(s) if s.eq_ignore_ascii_case("all") => None,
        Some(s) => Some(FeedbackStatus::parse(s)?),
    };
    let query_lower = opt_trimmed_str(req.query.as_deref()).map(|s| s.to_ascii_lowercase());
    let limit = req.limit.unwrap_or(DEFAULT_FEEDBACK_LIST_LIMIT).clamp(1, MAX_FEEDBACK_LIST_LIMIT);

    let mut counts = FeedbackCounts::default();
    let mut items = Vec::new();
    for node in load_all_feedback_nodes(store)? {
        let item = feedback_node_to_item(store_id, &node);
        counts.record(item.status, is_human_feedback(&node));
        if status_filter.is_some_and(|want| item.status != want) {
            continue;
        }
        if let Some(ref q) = query_lower {
            let haystack = format!(
                "{}\n{}\n{}\n{}",
                item.id,
                item.title,
                item.body,
                item.triage_note.as_deref().unwrap_or("")
            )
            .to_ascii_lowercase();
            if !haystack.contains(q.as_str()) {
                continue;
            }
        }
        items.push(item);
    }
    items.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then_with(|| a.id.cmp(&b.id)));
    let total = items.len();
    items.truncate(limit);
    Ok(FeedbackListResp { store_id: store_id.to_string(), total, counts, items })
}

fn is_feedback_sibling_kind_tag(store: Option<&Store>, tag: &str, own_kind: &str) -> bool {
    if tag == own_kind {
        return false;
    }
    impromptu_store::is_known_node_kind_tag(tag)
        || store.is_some_and(|st| st.has_registered_node_kind(tag))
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
                | "artifact"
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

/// Ensures a feedback node carries exactly one primary `NodeKind` (`message` when channel-posted,
/// `feedback_record` when standalone) and namespaces any colliding sibling `NodeKind` tags under
/// `topic:<tag>` so commits succeed under single-kind strict `GraphSchemaRegistry` enforcement.
pub fn sanitize_feedback_node_tags(
    store: Option<&Store>,
    raw_tags: Vec<String>,
    is_channel_message: bool,
) -> Result<Vec<String>, String> {
    let own_kind =
        if is_channel_message { FEEDBACK_MESSAGE_TAG } else { FEEDBACK_RECORD_NODE_KIND };
    let mut out = Vec::with_capacity(raw_tags.len() + 2);
    let mut has_own = false;
    let mut has_feedback = false;
    for raw in raw_tags {
        let norm = impromptu_store::backend::normalize_tag(&raw)?;
        if norm == own_kind {
            has_own = true;
            out.push(norm);
        } else if norm == FEEDBACK_NODE_KIND {
            has_feedback = true;
            out.push(norm);
        } else if is_feedback_sibling_kind_tag(store, &norm, own_kind) {
            out.push(format!("{}{norm}", impromptu_store::TOPIC_TAG_PREFIX));
        } else {
            out.push(norm);
        }
    }
    if !has_feedback {
        out.push(FEEDBACK_NODE_KIND.to_string());
    }
    if !has_own {
        out.push(own_kind.to_string());
    }
    normalize_tags(out)
}

pub fn update_feedback_status_body(
    node: &Node,
    next_status: FeedbackStatus,
    triage_note: Option<&str>,
    resolved_by_task: Option<&str>,
    promoted_task_id: Option<&str>,
    now_ms: i64,
) -> Result<(Vec<String>, Value), String> {
    update_feedback_status_body_for_store(
        None,
        node,
        next_status,
        triage_note,
        resolved_by_task,
        promoted_task_id,
        now_ms,
    )
}

fn update_feedback_status_body_for_store(
    store: Option<&Store>,
    node: &Node,
    next_status: FeedbackStatus,
    triage_note: Option<&str>,
    resolved_by_task: Option<&str>,
    promoted_task_id: Option<&str>,
    now_ms: i64,
) -> Result<(Vec<String>, Value), String> {
    let mut body = node.body.as_object().cloned().unwrap_or_default();
    body.insert("status".into(), json!(next_status.as_str()));
    body.insert("updated_ms".into(), json!(now_ms));
    body.insert("triaged_at_ms".into(), json!(now_ms));
    if let Some(note_raw) = triage_note {
        let note =
            validate_optional_bounded_text("triage_note", Some(note_raw), MAX_TRIAGE_NOTE_CHARS)?;
        if note.is_empty() {
            body.remove("triage_note");
        } else {
            body.insert("triage_note".into(), json!(note));
        }
    }
    if let Some(task_id) = opt_trimmed_str(resolved_by_task) {
        body.insert("resolved_by_task".into(), json!(validate_id("task_id", task_id)?));
    }
    if let Some(task_id) = opt_trimmed_str(promoted_task_id) {
        body.insert("promoted_task_id".into(), json!(validate_id("task_id", task_id)?));
    }

    let is_channel_message = node.tags.iter().any(|t| t == FEEDBACK_MESSAGE_TAG)
        && (node.tags.iter().any(|t| t.starts_with("channel:"))
            || !node.tags.iter().any(|t| t == FEEDBACK_RECORD_NODE_KIND));
    let mut tags: Vec<String> = node
        .tags
        .iter()
        .filter(|t| {
            !(t.starts_with("status:")
                || (is_channel_message && t.as_str() == FEEDBACK_RECORD_NODE_KIND))
        })
        .cloned()
        .collect();
    tags.push(next_status.tag().to_string());
    let tags = sanitize_feedback_node_tags(store, tags, is_channel_message)?;
    Ok((tags, Value::Object(body)))
}

/// Typed status-update error for ergonomic HTTP / RPC status mapping in downstream adapters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedbackStatusError {
    BadRequest(String),
    NotFound(String),
    Conflict(String),
    Internal(String),
}

impl fmt::Display for FeedbackStatusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadRequest(msg)
            | Self::NotFound(msg)
            | Self::Conflict(msg)
            | Self::Internal(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for FeedbackStatusError {}

impl From<FeedbackStatusError> for String {
    fn from(err: FeedbackStatusError) -> Self {
        err.to_string()
    }
}

pub fn set_feedback_status_typed(
    store: &Store,
    caller: &Caller,
    store_id: &str,
    id: &str,
    req: &FeedbackStatusReq,
) -> Result<FeedbackStatusResp, FeedbackStatusError> {
    let fid = validate_id("feedback_id", id).map_err(FeedbackStatusError::BadRequest)?;
    let next_status =
        FeedbackStatus::parse(&req.status).map_err(FeedbackStatusError::BadRequest)?;
    for attempt in 0..4 {
        let node = store
            .node_get(fid)
            .map_err(|e| FeedbackStatusError::Internal(e.to_string()))?
            .filter(|n| !n.deleted)
            .ok_or_else(|| FeedbackStatusError::NotFound(format!("feedback '{fid}' not found")))?;
        if !node.tags.iter().any(|t| t == FEEDBACK_NODE_KIND) {
            return Err(FeedbackStatusError::NotFound(format!(
                "node '{fid}' is not a feedback item"
            )));
        }
        if let Some(exp) = req.expected_version {
            if node.version != exp {
                return Err(FeedbackStatusError::Conflict(format!(
                    "version conflict on feedback '{fid}': expected {exp}, got {}",
                    node.version
                )));
            }
        }
        let now_ms = epoch_now_ms();
        let (tags, body) = update_feedback_status_body_for_store(
            Some(store),
            &node,
            next_status,
            req.triage_note.as_deref(),
            req.resolved_by_task.as_deref(),
            None,
            now_ms,
        )
        .map_err(FeedbackStatusError::BadRequest)?;
        let pre = [Precondition::NodeVersion { id: node.id.clone(), expected: node.version }];
        let ops = [CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags,
            owner: node.owner.clone(),
            body,
        }];
        match store.commit_as(caller, &pre, &ops) {
            Ok(res) => {
                let updated = res.nodes.into_iter().next().ok_or_else(|| {
                    FeedbackStatusError::Internal(
                        "feedback status commit returned no node".to_string(),
                    )
                })?;
                return Ok(FeedbackStatusResp {
                    feedback: feedback_node_to_item(store_id, &updated),
                });
            }
            Err(CommitError::PreconditionFailed(_))
                if req.expected_version.is_none() && attempt < 3 =>
            {
                continue;
            }
            Err(CommitError::PreconditionFailed(msg)) => {
                return Err(FeedbackStatusError::Conflict(msg));
            }
            Err(e) => return Err(FeedbackStatusError::Internal(e.to_string())),
        }
    }
    Err(FeedbackStatusError::Conflict(format!(
        "feedback '{fid}' update conflicted with concurrent edits"
    )))
}

pub fn set_feedback_status(
    store: &Store,
    caller: &Caller,
    store_id: &str,
    id: &str,
    req: &FeedbackStatusReq,
) -> Result<FeedbackStatusResp, String> {
    set_feedback_status_typed(store, caller, store_id, id, req).map_err(|e| e.to_string())
}

/// Standalone domain engine wrapping `Store` feedback CRUD + validation.
#[derive(Clone)]
pub struct FeedbackEngine {
    pub store: Store,
    pub store_id: String,
}

impl FeedbackEngine {
    pub fn new(store: Store, store_id: impl Into<String>) -> Self {
        Self { store, store_id: store_id.into() }
    }

    pub fn submit(&self, caller: &Caller, req: FeedbackSubmitReq) -> Result<FeedbackItem, String> {
        let attachments = sanitize_attachment_inputs(&self.store_id, &req.attachments)?;
        let body = req.body.unwrap_or_default();
        let context = req.context.unwrap_or_else(|| json!({}));
        submit_feedback_with_attachments(
            &self.store,
            caller,
            &self.store_id,
            NewFeedback {
                title: &req.title,
                body: &body,
                context,
                attachments,
                scopes: &req.scopes,
                hook: None,
                channel: None,
                author: None,
            },
        )
    }

    pub fn list(&self, req: &FeedbackListReq) -> Result<FeedbackListResp, String> {
        list_feedback_items(&self.store, &self.store_id, req)
    }

    pub fn get(&self, id: &str) -> Result<Option<FeedbackItem>, String> {
        let fid = validate_id("feedback_id", id)?;
        let Some(node) = self.store.node_get(fid).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        if node.deleted || !node.tags.iter().any(|t| t == FEEDBACK_NODE_KIND) {
            return Ok(None);
        }
        Ok(Some(feedback_node_to_item(&self.store_id, &node)))
    }

    pub fn set_status(
        &self,
        caller: &Caller,
        id: &str,
        req: &FeedbackStatusReq,
    ) -> Result<FeedbackStatusResp, String> {
        set_feedback_status(&self.store, caller, &self.store_id, id, req)
    }
}
