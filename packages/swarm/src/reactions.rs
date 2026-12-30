//! Typed message reactions and pluggable reaction catalog over `impromptu_store`.
//!
//! Reactions are stored in the versioned `message_reactions` table keyed deterministically by
//! `(message_id, actor, reaction_key)` so duplicate adds and removes are idempotent and concurrent
//! toggles resolve safely via `Precondition::TableVersion` CAS retries.
//!
//! Plugins can contribute or override quick-reaction palettes and custom emoji entries by writing
//! validated rows to the generic `reaction_catalog` table without coupling `packages/swarm` or
//! `clients/web/` to any external chat provider.

use crate::edges::workflow_caller;
use impromptu_core::state::{
    canonical_caller_principal, is_human_principal, is_store_principal, validate_id, Caller,
    CommitError, CommitOp, Filter, FilterOp, OrderBy, Precondition, SqlVal, StoreRecord, TableQuery,
};
use impromptu_core::store_table;
use impromptu_core::state::{StoreBackend, StoreBackendExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const TABLE_MESSAGE_REACTIONS: &str = "message_reactions";
pub const TABLE_REACTION_CATALOG: &str = "reaction_catalog";

pub const REACTION_KIND_UNICODE: &str = "unicode";
pub const REACTION_KIND_CUSTOM: &str = "custom";
pub const REACTION_SOURCE_LOCAL: &str = "local";
pub const DEFAULT_CATALOG_PROVIDER: &str = "unicode";

/// Default 6-slot quick-reaction bar palette (standard Unicode emojis).
pub const DEFAULT_QUICK_REACTIONS: &[&str] = &["👍", "❤️", "😂", "😮", "😢", "🙏"];

pub const MAX_QUICK_REACTIONS: usize = 6;
pub const MAX_REACTION_KEY_BYTES: usize = 128;
pub const MAX_UNICODE_EMOJI_BYTES: usize = 64;
pub const MAX_UNICODE_EMOJI_SCALARS: usize = 16;
pub const MAX_REACTION_LABEL_BYTES: usize = 80;
pub const MAX_REACTION_KEYWORDS_BYTES: usize = 256;
pub const MAX_REACTION_IMAGE_URL_BYTES: usize = 2048;
pub const MAX_REACTION_DATA_URL_BYTES: usize = 65_536;
pub const MAX_REACTION_PROVIDER_LEN: usize = 32;
pub const MAX_REACTION_CUSTOM_ID_LEN: usize = 80;
pub const MAX_REACTION_EXTERNAL_ID_BYTES: usize = 256;
pub const MAX_CATALOG_ITEMS_PER_PROVIDER: usize = 500;
/// Explicit `TableQuery` limit matching Store's 5,000-row ceiling (avoids the 500-row default cap).
pub const MAX_REACTION_TABLE_QUERY_LIMIT: usize = 5_000;

const REACTION_BATCH_CHUNK: usize = 400;
const MAX_TOGGLE_CAS_RETRIES: usize = 8;
const MAX_ZWJ_SEGMENTS: usize = 6;
const SAFE_DATA_IMAGE_PREFIXES: &[&str] = &[
    "data:image/png;base64,",
    "data:image/gif;base64,",
    "data:image/webp;base64,",
    "data:image/jpeg;base64,",
];
const SAFE_RELATIVE_IMAGE_PREFIXES: &[&str] =
    &["/api/blobs/", "/api/reactions/", "/plugin-assets/"];

store_table! {
    #[derive(Default, Eq, Serialize, Deserialize)]
    pub struct MessageReaction {
        table: "message_reactions",
        pk: id,
        versioned: true,
        columns: {
            #[serde(default)] id: Text,
            #[serde(default)] message_id: Text,
            #[serde(default)] actor: Text,
            #[serde(default)] reaction_key: Text,
            #[serde(default)] label: Text,
            #[serde(default)] image_url: Text,
            #[serde(default)] source: Text,
            #[serde(default)] external_id: Text,
            #[serde(default)] created_at: Int,
        },
        indexes: [
            idx_message_reactions_msg(message_id, created_at),
            idx_message_reactions_actor(actor),
        ],
    }
}

store_table! {
    #[derive(Default, Eq, Serialize, Deserialize)]
    pub struct ReactionCatalogRow {
        table: "reaction_catalog",
        pk: id,
        versioned: false,
        columns: {
            #[serde(default)] id: Text,
            #[serde(default)] provider: Text,
            #[serde(default)] reaction_key: Text,
            #[serde(default)] kind: Text,
            #[serde(default)] shortcode: Text,
            #[serde(default)] label: Text,
            #[serde(default)] category: Text,
            #[serde(default)] keywords: Text,
            #[serde(default)] image_url: Text,
            #[serde(default)] quick_rank: Int,
            #[serde(default)] sort_order: Int,
            #[serde(default)] updated_at: Int,
        },
        indexes: [
            idx_reaction_catalog_provider(provider, sort_order),
        ],
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReactionKind {
    Unicode,
    Custom,
}

impl ReactionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unicode => REACTION_KIND_UNICODE,
            Self::Custom => REACTION_KIND_CUSTOM,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReactionAction {
    Add,
    Remove,
    #[default]
    Toggle,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReactReq {
    #[serde(default)]
    pub store: Option<String>,
    pub message_id: String,
    pub reaction: String,
    #[serde(default)]
    pub action: Option<ReactionAction>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub image_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionSummary {
    pub key: String,
    pub kind: ReactionKind,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub image_url: String,
    pub count: usize,
    pub actors: Vec<String>,
    pub first_created_at: i64,
    pub viewer_reacted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactOutcome {
    pub message_id: String,
    pub reaction_key: String,
    pub actor: String,
    pub reacted: bool,
    pub changed: bool,
    pub reactions: Vec<ReactionSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionCatalogEntry {
    pub reaction_key: String,
    pub shortcode: String,
    pub label: String,
    pub category: String,
    pub keywords: String,
    pub image_url: String,
    /// `0..MAX_QUICK_REACTIONS` when contributing to the quick-reaction bar; `None` otherwise.
    pub quick_rank: Option<u8>,
    pub sort_order: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionCatalogView {
    pub quick: Vec<String>,
    pub quick_provider: String,
    pub providers: Vec<String>,
    pub items: Vec<ReactionCatalogRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalReactionInput {
    pub actor: String,
    pub reaction_key: String,
    pub label: String,
    pub image_url: String,
    pub external_id: String,
    pub created_at: i64,
}

/// Ensures both `message_reactions` and `reaction_catalog` tables exist in `store`.
pub fn ensure_reaction_tables(store: &dyn StoreBackend) -> Result<(), String> {
    store.ensure_table(&MessageReaction::SCHEMA)?;
    store.ensure_table(&ReactionCatalogRow::SCHEMA)?;
    Ok(())
}

fn is_unregistered_table(err: &str, table: &str) -> bool {
    err == format!("table '{table}' is not registered; call ensure_table first")
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

fn hex_decode_utf8(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        out.push((hex_nibble(pair[0])? << 4) | hex_nibble(pair[1])?);
    }
    String::from_utf8(out).ok()
}

/// Deterministic, collision-free ASCII primary key for `(message_id, actor, reaction_key)`.
/// Matches the TypeScript helper `reactionRowPk` in `packages/swarm/ui/reactions.ts`.
pub fn reaction_row_pk(message_id: &str, actor: &str, reaction_key: &str) -> String {
    format!(
        "rx:{}:{message_id}:{}:{actor}:{}",
        message_id.len(),
        actor.len(),
        hex_encode(reaction_key.as_bytes())
    )
}

/// Parses a primary key produced by [`reaction_row_pk`] back into
/// `(message_id, actor, reaction_key)`.
pub fn parse_reaction_row_pk(pk: &str) -> Option<(String, String, String)> {
    let rest = pk.strip_prefix("rx:")?;
    let (msg_len_s, after_msg_len) = rest.split_once(':')?;
    let msg_len: usize = msg_len_s.parse().ok()?;
    if msg_len == 0 || !after_msg_len.is_char_boundary(msg_len) {
        return None;
    }
    let (message_id, after_msg) = after_msg_len.split_at(msg_len);
    let after_msg = after_msg.strip_prefix(':')?;
    let (actor_len_s, after_actor_len) = after_msg.split_once(':')?;
    let actor_len: usize = actor_len_s.parse().ok()?;
    if actor_len == 0 || !after_actor_len.is_char_boundary(actor_len) {
        return None;
    }
    let (actor, after_actor) = after_actor_len.split_at(actor_len);
    let key_hex = after_actor.strip_prefix(':')?;
    let reaction_key = hex_decode_utf8(key_hex)?;
    if reaction_row_pk(message_id, actor, &reaction_key) != pk {
        return None;
    }
    Some((message_id.to_string(), actor.to_string(), reaction_key))
}

/// Deterministic ASCII primary key for a `reaction_catalog` row.
pub fn catalog_row_pk(provider: &str, reaction_key: &str) -> String {
    format!("rc:{provider}:{}", hex_encode(reaction_key.as_bytes()))
}

pub fn validate_provider_id(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > MAX_REACTION_PROVIDER_LEN {
        return Err(format!(
            "reaction provider must be 1..={MAX_REACTION_PROVIDER_LEN} ASCII bytes"
        ));
    }
    let mut bytes = t.bytes();
    let first = bytes.next().unwrap();
    if !(first.is_ascii_lowercase() || first.is_ascii_digit())
        || !bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Err(format!("invalid reaction provider '{t}': expected [a-z0-9][a-z0-9_-]*"));
    }
    Ok(t.to_string())
}

fn is_regional_indicator(c: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

fn is_skin_tone_modifier(c: char) -> bool {
    ('\u{1F3FB}'..='\u{1F3FF}').contains(&c)
}

fn is_emoji_base(c: char) -> bool {
    if is_skin_tone_modifier(c) || is_regional_indicator(c) {
        return false;
    }
    matches!(
        c as u32,
        0x00A9
            | 0x00AE
            | 0x203C
            | 0x2049
            | 0x2122
            | 0x2139
            | 0x2194..=0x2199
            | 0x21A9..=0x21AA
            | 0x231A..=0x231B
            | 0x2328
            | 0x23CF
            | 0x23E9..=0x23F3
            | 0x23F8..=0x23FA
            | 0x24C2
            | 0x25AA..=0x25AB
            | 0x25B6
            | 0x25C0
            | 0x25FB..=0x25FE
            | 0x2600..=0x27BF
            | 0x2934..=0x2935
            | 0x2B05..=0x2B07
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x3030
            | 0x303D
            | 0x3297
            | 0x3299
            | 0x1F000..=0x1F02F
            | 0x1F0A0..=0x1F0FF
            | 0x1F170..=0x1F19A
            | 0x1F201..=0x1F251
            | 0x1F300..=0x1FAFF
    )
}

fn is_valid_emoji_segment(seg: &[char]) -> bool {
    let Some((&base, rest)) = seg.split_first() else {
        return false;
    };
    if !is_emoji_base(base) {
        return false;
    }
    match rest {
        [] => true,
        ['\u{FE0F}'] => true,
        [m] if is_skin_tone_modifier(*m) => true,
        [m, '\u{FE0F}'] if is_skin_tone_modifier(*m) => true,
        ['\u{FE0F}', m] if is_skin_tone_modifier(*m) => true,
        _ => false,
    }
}

/// Validates a single Unicode emoji grapheme sequence (plain emoji, `FE0F` variation selector,
/// Fitzpatrick skin-tone modifier, ZWJ sequence, keycap, regional-indicator flag pair, or
/// subdivision tag flag). Rejects plain text, control chars, bare modifiers, and multi-emoji
/// concatenations without ZWJ.
pub fn is_valid_unicode_emoji(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > MAX_UNICODE_EMOJI_BYTES {
        return false;
    }
    let chars: Vec<char> = raw.chars().collect();
    if chars.is_empty() || chars.len() > MAX_UNICODE_EMOJI_SCALARS {
        return false;
    }
    if chars.iter().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    // Keycap sequence: [0-9#*] FE0F? 20E3
    if matches!(chars[0], '0'..='9' | '#' | '*') {
        return matches!(chars.as_slice(), [_, '\u{20E3}'] | [_, '\u{FE0F}', '\u{20E3}']);
    }
    // Regional-indicator flag pair (e.g. 🇺🇸)
    if is_regional_indicator(chars[0]) {
        return chars.len() == 2 && is_regional_indicator(chars[1]);
    }
    // Subdivision tag flag sequence (e.g. 🏴󠁧󠁢󠁥󠁮󠁧󠁿)
    if chars[0] == '\u{1F3F4}' && chars.len() >= 3 && *chars.last().unwrap() == '\u{E007F}' {
        let tags = &chars[1..chars.len() - 1];
        return !tags.is_empty()
            && tags.len() <= 6
            && tags.iter().all(|c| ('\u{E0020}'..='\u{E007E}').contains(c));
    }
    // Single emoji element or ZWJ-joined sequence
    let mut count = 0usize;
    for seg in chars.split(|&c| c == '\u{200D}') {
        count += 1;
        if count > MAX_ZWJ_SEGMENTS || !is_valid_emoji_segment(seg) {
            return false;
        }
    }
    count > 0
}

/// Validates a reaction key: either a single Unicode emoji grapheme sequence or a plugin custom
/// reaction identifier `custom:<provider>:<id>`.
pub fn validate_reaction_key(raw: &str) -> Result<(String, ReactionKind), String> {
    if raw.chars().any(char::is_control) {
        return Err("reaction must not contain control characters".into());
    }
    let t = raw.trim();
    if t.is_empty() {
        return Err("reaction must not be empty".into());
    }
    if t.len() > MAX_REACTION_KEY_BYTES {
        return Err(format!("reaction must be <= {MAX_REACTION_KEY_BYTES} bytes"));
    }
    if let Some(rest) = t.strip_prefix("custom:") {
        let Some((provider_raw, id_raw)) = rest.split_once(':') else {
            return Err("custom reaction must match custom:<provider>:<id>".into());
        };
        let provider = validate_provider_id(provider_raw)?;
        if id_raw.is_empty()
            || id_raw.len() > MAX_REACTION_CUSTOM_ID_LEN
            || id_raw == "."
            || id_raw == ".."
            || !id_raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(format!(
                "invalid custom reaction id '{id_raw}': expected 1..={MAX_REACTION_CUSTOM_ID_LEN} [A-Za-z0-9._-]"
            ));
        }
        return Ok((format!("custom:{provider}:{id_raw}"), ReactionKind::Custom));
    }
    if !is_valid_unicode_emoji(t) {
        return Err("reaction must be a single valid Unicode emoji or custom:<provider>:<id>".into());
    }
    Ok((t.to_string(), ReactionKind::Unicode))
}

/// Validates and sanitizes an optional reaction label or `:shortcode:`.
pub fn sanitize_reaction_label(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("reaction label must not contain control characters".into());
    }
    let t = raw.trim();
    if t.len() > MAX_REACTION_LABEL_BYTES {
        return Err(format!("reaction label must be <= {MAX_REACTION_LABEL_BYTES} bytes"));
    }
    Ok(t.to_string())
}

fn sanitize_bounded_text(field: &str, raw: &str, max_bytes: usize) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err(format!("{field} must not contain control characters"));
    }
    let t = raw.trim();
    if t.len() > max_bytes {
        return Err(format!("{field} must be <= {max_bytes} bytes"));
    }
    Ok(t.to_string())
}

/// Fail-closed sanitizer for custom reaction image URLs.
///
/// Accepts:
/// - empty string (renders `:shortcode:` fallback),
/// - same-origin relative paths under `/api/blobs/`, `/api/reactions/`, or `/plugin-assets/`
///   (no `//`, `\`, or `..` segments),
/// - base64 raster `data:image/{png,gif,webp,jpeg};base64,...` URIs (never SVG or HTML),
/// - strict `https://` URLs with a valid hostname and no userinfo.
///
/// Rejects `javascript:`, `vbscript:`, `file:`, `http:`, `blob:`, `data:text/html`,
/// `data:image/svg+xml`, protocol-relative `//`, whitespace, backslashes, and control chars.
pub fn sanitize_reaction_image_url(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("reaction image_url must not contain control characters".into());
    }
    let t = raw.trim();
    if t.is_empty() {
        return Ok(String::new());
    }
    if t.chars().any(|c| c.is_whitespace() || c == '\\') {
        return Err("reaction image_url must not contain whitespace or backslashes".into());
    }
    if t.starts_with('/') {
        if t.starts_with("//") || t.len() > MAX_REACTION_IMAGE_URL_BYTES {
            return Err("invalid relative reaction image_url".into());
        }
        if !SAFE_RELATIVE_IMAGE_PREFIXES.iter().any(|p| t.starts_with(p)) {
            return Err("relative reaction image_url must target an allowed asset route".into());
        }
        let path_part = t.split(['?', '#']).next().unwrap_or("");
        let lower_path = path_part.to_ascii_lowercase();
        if lower_path.contains("%2e")
            || lower_path.contains("%2f")
            || lower_path.contains("%5c")
            || path_part.split('/').any(|seg| seg == ".." || seg == ".")
        {
            return Err("reaction image_url must not contain path traversal segments".into());
        }
        return Ok(t.to_string());
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("data:") {
        if t.len() > MAX_REACTION_DATA_URL_BYTES {
            return Err(format!(
                "data: reaction image_url must be <= {MAX_REACTION_DATA_URL_BYTES} bytes"
            ));
        }
        let Some(prefix) = SAFE_DATA_IMAGE_PREFIXES.iter().find(|p| lower.starts_with(*p)) else {
            return Err("unsupported data: reaction image_url MIME type".into());
        };
        let payload = &t[prefix.len()..];
        if payload.is_empty()
            || !payload
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        {
            return Err("invalid base64 payload in reaction image_url".into());
        }
        return Ok(t.to_string());
    }
    if let Some(after_scheme) = lower.strip_prefix("https://") {
        if t.len() > MAX_REACTION_IMAGE_URL_BYTES {
            return Err(format!(
                "reaction image_url must be <= {MAX_REACTION_IMAGE_URL_BYTES} bytes"
            ));
        }
        let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() || authority.contains('@') {
            return Err("invalid https reaction image_url authority".into());
        }
        let (host, port_opt) = match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        };
        if let Some(port) = port_opt {
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return Err("invalid https reaction image_url port".into());
            }
        }
        if host.is_empty()
            || !host.contains('.')
            || host.starts_with('.')
            || host.ends_with('.')
            || host.contains("..")
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            return Err("invalid https reaction image_url host".into());
        }
        return Ok(t.to_string());
    }
    Err("reaction image_url scheme is not allowed".into())
}

fn default_custom_shortcode(key: &str) -> String {
    let id = key.rsplit(':').next().unwrap_or("emoji");
    format!(":{id}:")
}

fn lookup_catalog_meta(store: &dyn StoreBackend, reaction_key: &str) -> Option<(String, String)> {
    let rows = store
        .table_query::<ReactionCatalogRow>(
            TableQuery::where_eq("reaction_key", reaction_key).limit(1),
        )
        .ok()?;
    let row = rows.into_iter().next()?;
    let label = if !row.shortcode.is_empty() { row.shortcode } else { row.label };
    let img = sanitize_reaction_image_url(&row.image_url).unwrap_or_default();
    Some((label, img))
}

fn require_live_message(store: &dyn StoreBackend, raw_id: &str) -> Result<String, CommitError> {
    let id = validate_id("message_id", raw_id).map_err(CommitError::Validation)?;
    let node = store.node_get(id).map_err(CommitError::Backend)?;
    match node {
        Some(n) if !n.deleted => Ok(n.id),
        _ => Err(CommitError::Validation(format!("message '{id}' not found"))),
    }
}

fn resolve_reaction_meta(
    store: &dyn StoreBackend,
    key: &str,
    kind: ReactionKind,
    raw_label: Option<&str>,
    raw_image_url: Option<&str>,
) -> Result<(String, String), CommitError> {
    let mut label = sanitize_reaction_label(raw_label.unwrap_or(""))
        .map_err(CommitError::Validation)?;
    let mut image_url = match kind {
        ReactionKind::Unicode => {
            if let Some(u) = raw_image_url.map(str::trim).filter(|s| !s.is_empty()) {
                sanitize_reaction_image_url(u).map_err(CommitError::Validation)?;
            }
            String::new()
        }
        ReactionKind::Custom => sanitize_reaction_image_url(raw_image_url.unwrap_or(""))
            .map_err(CommitError::Validation)?,
    };
    if kind == ReactionKind::Custom && (label.is_empty() || image_url.is_empty()) {
        if let Some((cat_label, cat_img)) = lookup_catalog_meta(store, key) {
            if label.is_empty() {
                label = cat_label;
            }
            if image_url.is_empty() {
                image_url = cat_img;
            }
        }
        if label.is_empty() {
            label = default_custom_shortcode(key);
        }
    }
    Ok((label, image_url))
}

/// Applies an idempotent `add` / `remove` or CAS-retried `toggle` reaction on a message for
/// `caller` (supports both `human:*` and `agent:*` principals; rejects reserved `store`).
pub fn apply_reaction(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: ReactReq,
) -> Result<ReactOutcome, CommitError> {
    let actor = workflow_caller(caller)?;
    apply_reaction_as_actor(store, caller, &actor, req)
}

/// Applies a reaction on behalf of an already-authorized canonical `actor` principal (e.g. a
/// resolved UI human viewer handle associated with the authenticated HTTP `caller`).
pub fn apply_reaction_as_actor(
    store: &dyn StoreBackend,
    caller: &Caller,
    actor_raw: &str,
    req: ReactReq,
) -> Result<ReactOutcome, CommitError> {
    let _ = workflow_caller(caller)?;
    let actor = canonical_caller_principal(actor_raw).map_err(CommitError::Validation)?;
    if actor.is_empty() || is_store_principal(&actor) {
        return Err(CommitError::PermissionDenied(
            "permission denied: invalid reaction actor principal".into(),
        ));
    }
    validate_id("actor", &actor).map_err(CommitError::Validation)?;
    let message_id = require_live_message(store, &req.message_id)?;
    let (key, kind) = validate_reaction_key(&req.reaction).map_err(CommitError::Validation)?;
    ensure_reaction_tables(store).map_err(CommitError::Backend)?;
    let action = req.action.unwrap_or_default();
    let (label, image_url) = if action == ReactionAction::Remove {
        (String::new(), String::new())
    } else {
        resolve_reaction_meta(store, &key, kind, req.label.as_deref(), req.image_url.as_deref())?
    };

    let pk = reaction_row_pk(&message_id, &actor, &key);
    let mut reacted = false;
    let mut changed = false;
    let mut committed = false;

    for _ in 0..MAX_TOGGLE_CAS_RETRIES {
        let existing = store
            .table_get_versioned::<MessageReaction>(pk.as_str())
            .map_err(CommitError::Backend)?;
        let want_present = match action {
            ReactionAction::Add => true,
            ReactionAction::Remove => false,
            ReactionAction::Toggle => existing.is_none(),
        };
        match (existing, want_present) {
            (Some(_), true) => {
                reacted = true;
                changed = false;
                committed = true;
                break;
            }
            (None, false) => {
                reacted = false;
                changed = false;
                committed = true;
                break;
            }
            (None, true) => {
                let row = MessageReaction {
                    id: pk.clone(),
                    message_id: message_id.clone(),
                    actor: actor.clone(),
                    reaction_key: key.clone(),
                    label: label.clone(),
                    image_url: image_url.clone(),
                    source: REACTION_SOURCE_LOCAL.into(),
                    external_id: String::new(),
                    created_at: store.now_ms(),
                };
                let pre = [Precondition::TableVersion {
                    table: TABLE_MESSAGE_REACTIONS.into(),
                    pk: SqlVal::Text(pk.clone()),
                    expected: 0,
                }];
                let op = CommitOp::table_put(&caller.principal, &row, false)
                    .map_err(CommitError::Validation)?;
                match store.commit_as(caller, &pre, &[op]) {
                    Ok(_) => {
                        reacted = true;
                        changed = true;
                        committed = true;
                        break;
                    }
                    Err(CommitError::PreconditionFailed(_)) => continue,
                    Err(other) => return Err(other),
                }
            }
            (Some(cur), false) => {
                let pre = [Precondition::TableVersion {
                    table: TABLE_MESSAGE_REACTIONS.into(),
                    pk: SqlVal::Text(pk.clone()),
                    expected: cur.version,
                }];
                let op = CommitOp::table_delete::<MessageReaction>(
                    &caller.principal,
                    pk.as_str(),
                    false,
                );
                match store.commit_as(caller, &pre, &[op]) {
                    Ok(_) => {
                        reacted = false;
                        changed = true;
                        committed = true;
                        break;
                    }
                    Err(CommitError::PreconditionFailed(_)) => continue,
                    Err(other) => return Err(other),
                }
            }
        }
    }

    if !committed {
        return Err(CommitError::PreconditionFailed(format!(
            "reaction update contended on message '{message_id}'"
        )));
    }

    let mut map = reactions_for_messages(store, std::slice::from_ref(&message_id), Some(&actor))
        .map_err(CommitError::Backend)?;
    let reactions = map.remove(&message_id).unwrap_or_default();
    Ok(ReactOutcome { message_id, reaction_key: key, actor, reacted, changed, reactions })
}

/// Groups raw `MessageReaction` rows into deterministic per-message summaries ordered by
/// `(first_created_at ASC, key ASC)`, deduplicating `(message_id, actor, reaction_key)`.
pub fn summarize_reaction_rows(
    rows: impl IntoIterator<Item = MessageReaction>,
    viewer: Option<&str>,
) -> BTreeMap<String, Vec<ReactionSummary>> {
    struct Bucket {
        kind: ReactionKind,
        label: String,
        image_url: String,
        first_created_at: i64,
        actors_seen: BTreeSet<String>,
        actors_ordered: Vec<(i64, String)>,
    }

    let viewer_norm = viewer.map(str::trim).filter(|s| !s.is_empty());
    let mut by_msg: BTreeMap<String, BTreeMap<String, Bucket>> = BTreeMap::new();

    for row in rows {
        let Ok((key, kind)) = validate_reaction_key(&row.reaction_key) else {
            continue;
        };
        if row.message_id.is_empty() || row.actor.is_empty() {
            continue;
        }
        let safe_img = if kind == ReactionKind::Custom {
            sanitize_reaction_image_url(&row.image_url).unwrap_or_default()
        } else {
            String::new()
        };
        let safe_label = sanitize_reaction_label(&row.label).unwrap_or_default();
        let msg_map = by_msg.entry(row.message_id).or_default();
        let bucket = msg_map.entry(key.clone()).or_insert_with(|| Bucket {
            kind,
            label: String::new(),
            image_url: String::new(),
            first_created_at: row.created_at,
            actors_seen: BTreeSet::new(),
            actors_ordered: Vec::new(),
        });
        if row.created_at < bucket.first_created_at {
            bucket.first_created_at = row.created_at;
        }
        if bucket.label.is_empty() && !safe_label.is_empty() {
            bucket.label = safe_label;
        }
        if bucket.image_url.is_empty() && !safe_img.is_empty() {
            bucket.image_url = safe_img;
        }
        if bucket.actors_seen.insert(row.actor.clone()) {
            bucket.actors_ordered.push((row.created_at, row.actor));
        }
    }

    let mut out = BTreeMap::new();
    for (msg_id, buckets) in by_msg {
        let mut list: Vec<ReactionSummary> = buckets
            .into_iter()
            .filter_map(|(key, mut b)| {
                if b.actors_ordered.is_empty() {
                    return None;
                }
                b.actors_ordered.sort_by(|a, c| a.0.cmp(&c.0).then_with(|| a.1.cmp(&c.1)));
                let actors: Vec<String> = b.actors_ordered.into_iter().map(|(_, a)| a).collect();
                let viewer_reacted = viewer_norm.is_some_and(|v| actors.iter().any(|a| a == v));
                let label = if b.kind == ReactionKind::Custom && b.label.is_empty() {
                    default_custom_shortcode(&key)
                } else {
                    b.label
                };
                Some(ReactionSummary {
                    key,
                    kind: b.kind,
                    label,
                    image_url: b.image_url,
                    count: actors.len(),
                    actors,
                    first_created_at: b.first_created_at,
                    viewer_reacted,
                })
            })
            .collect();
        list.sort_by(|a, b| {
            a.first_created_at.cmp(&b.first_created_at).then_with(|| a.key.cmp(&b.key))
        });
        if !list.is_empty() {
            out.insert(msg_id, list);
        }
    }
    out
}

/// Batch-loads reaction summaries for `message_ids` using chunked `FilterOp::In` queries (zero
/// N+1 queries). Returns an empty map cleanly when `message_reactions` has not been created yet.
pub fn reactions_for_messages(
    store: &dyn StoreBackend,
    message_ids: &[String],
    viewer: Option<&str>,
) -> Result<BTreeMap<String, Vec<ReactionSummary>>, String> {
    if message_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let unique: Vec<&str> = {
        let mut seen = BTreeSet::new();
        message_ids
            .iter()
            .map(String::as_str)
            .filter(|s| !s.is_empty() && seen.insert(*s))
            .collect()
    };
    if unique.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut rows = Vec::new();
    for chunk in unique.chunks(REACTION_BATCH_CHUNK) {
        if !query_reactions_chunk(store, chunk, &mut rows)? {
            return Ok(BTreeMap::new());
        }
    }
    Ok(summarize_reaction_rows(rows, viewer))
}

fn query_reactions_chunk(
    store: &dyn StoreBackend,
    chunk: &[&str],
    out: &mut Vec<MessageReaction>,
) -> Result<bool, String> {
    let vals: Vec<SqlVal> = chunk.iter().map(|id| SqlVal::Text((*id).to_string())).collect();
    let q = TableQuery::new()
        .filter(Filter { column: "message_id".into(), op: FilterOp::In(vals) })
        .order_by(OrderBy::asc("created_at"))
        .limit(MAX_REACTION_TABLE_QUERY_LIMIT);
    match store.table_query::<MessageReaction>(q) {
        Ok(mut batch) => {
            if batch.len() >= MAX_REACTION_TABLE_QUERY_LIMIT && chunk.len() > 1 {
                let mid = chunk.len() / 2;
                if !query_reactions_chunk(store, &chunk[..mid], out)? {
                    return Ok(false);
                }
                return query_reactions_chunk(store, &chunk[mid..], out);
            }
            out.append(&mut batch);
            Ok(true)
        }
        Err(e) if is_unregistered_table(&e, TABLE_MESSAGE_REACTIONS) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Reconciles reactions synced from an external provider (`source`) on a single Store message
/// without modifying local or other-provider reactions.
pub fn reconcile_external_message_reactions(
    store: &dyn StoreBackend,
    caller: &Caller,
    message_id: &str,
    source: &str,
    incoming: &[ExternalReactionInput],
) -> Result<usize, String> {
    let provider = validate_provider_id(source)?;
    if provider == REACTION_SOURCE_LOCAL {
        return Err("external reaction source cannot be 'local'".into());
    }
    let msg_id = validate_id("message_id", message_id)?;
    ensure_reaction_tables(store)?;

    let existing = store.table_query::<MessageReaction>(
        TableQuery::where_eq("message_id", msg_id.to_string())
            .limit(MAX_REACTION_TABLE_QUERY_LIMIT),
    )?;
    let existing_by_pk: BTreeMap<String, MessageReaction> =
        existing.into_iter().map(|r| (r.id.clone(), r)).collect();

    let mut desired_pks = BTreeSet::new();
    let mut ops = Vec::new();
    let now = store.now_ms();

    for item in incoming {
        let Ok(actor) = canonical_caller_principal(&item.actor) else {
            continue;
        };
        if actor.is_empty() || is_store_principal(&actor) || validate_id("actor", &actor).is_err() {
            continue;
        }
        let Ok((key, kind)) = validate_reaction_key(&item.reaction_key) else {
            continue;
        };
        let label = sanitize_reaction_label(&item.label).unwrap_or_default();
        let image_url = if kind == ReactionKind::Custom {
            sanitize_reaction_image_url(&item.image_url).unwrap_or_default()
        } else {
            String::new()
        };
        let external_id =
            sanitize_bounded_text("external_id", &item.external_id, MAX_REACTION_EXTERNAL_ID_BYTES)
                .unwrap_or_default();
        let pk = reaction_row_pk(msg_id, &actor, &key);
        if !desired_pks.insert(pk.clone()) {
            continue;
        }
        if let Some(cur) = existing_by_pk.get(&pk) {
            if cur.source != provider {
                // Never overwrite a local/other-provider reaction row.
                continue;
            }
            if cur.label == label && cur.image_url == image_url && cur.external_id == external_id {
                continue;
            }
            let updated = MessageReaction {
                id: pk,
                message_id: msg_id.to_string(),
                actor,
                reaction_key: key,
                label,
                image_url,
                source: provider.clone(),
                external_id,
                created_at: cur.created_at,
            };
            ops.push(CommitOp::table_put(&caller.principal, &updated, false)?);
        } else {
            let row = MessageReaction {
                id: pk,
                message_id: msg_id.to_string(),
                actor,
                reaction_key: key,
                label,
                image_url,
                source: provider.clone(),
                external_id,
                created_at: if item.created_at > 0 { item.created_at } else { now },
            };
            ops.push(CommitOp::table_put(&caller.principal, &row, false)?);
        }
    }

    for (pk, cur) in existing_by_pk {
        if cur.source == provider && !desired_pks.contains(&pk) {
            ops.push(CommitOp::table_delete::<MessageReaction>(
                &caller.principal,
                pk.as_str(),
                false,
            ));
        }
    }

    let count = ops.len();
    if !ops.is_empty() {
        store.commit_as(caller, &[], &ops).map_err(|e| e.to_string())?;
    }
    Ok(count)
}

/// Replaces all `reaction_catalog` entries owned by `provider` with validated `entries` (capped at
/// [`MAX_CATALOG_ITEMS_PER_PROVIDER`]), leaving other providers untouched.
pub fn replace_provider_reaction_catalog(
    store: &dyn StoreBackend,
    caller: &Caller,
    provider_raw: &str,
    entries: &[ReactionCatalogEntry],
) -> Result<usize, String> {
    let provider = validate_provider_id(provider_raw)?;
    ensure_reaction_tables(store)?;
    let existing = store.table_query::<ReactionCatalogRow>(
        TableQuery::where_eq("provider", provider.clone()).limit(MAX_REACTION_TABLE_QUERY_LIMIT),
    )?;
    let existing_by_pk: BTreeMap<String, ReactionCatalogRow> =
        existing.into_iter().map(|r| (r.id.clone(), r)).collect();

    let now = store.now_ms();
    let mut desired_pks = BTreeSet::new();
    let mut ops = Vec::new();

    for (idx, entry) in entries.iter().take(MAX_CATALOG_ITEMS_PER_PROVIDER).enumerate() {
        let (key, kind) = validate_reaction_key(&entry.reaction_key)?;
        let shortcode = sanitize_reaction_label(&entry.shortcode)?;
        let label = sanitize_reaction_label(&entry.label)?;
        let category_raw = sanitize_bounded_text("category", &entry.category, 40)?;
        let category = if category_raw.is_empty() {
            if kind == ReactionKind::Custom { "custom".into() } else { "smileys".into() }
        } else {
            category_raw.to_ascii_lowercase()
        };
        let keywords =
            sanitize_bounded_text("keywords", &entry.keywords, MAX_REACTION_KEYWORDS_BYTES)?;
        let image_url = if kind == ReactionKind::Custom {
            sanitize_reaction_image_url(&entry.image_url)?
        } else {
            String::new()
        };
        let quick_rank = match entry.quick_rank {
            Some(r) if (r as usize) < MAX_QUICK_REACTIONS => i64::from(r),
            _ => -1,
        };
        let sort_order = if entry.sort_order != 0 { entry.sort_order } else { idx as i64 };
        let pk = catalog_row_pk(&provider, &key);
        if !desired_pks.insert(pk.clone()) {
            continue;
        }
        if let Some(cur) = existing_by_pk.get(&pk) {
            if cur.kind == kind.as_str()
                && cur.shortcode == shortcode
                && cur.label == label
                && cur.category == category
                && cur.keywords == keywords
                && cur.image_url == image_url
                && cur.quick_rank == quick_rank
                && cur.sort_order == sort_order
            {
                continue;
            }
        }
        let row = ReactionCatalogRow {
            id: pk,
            provider: provider.clone(),
            reaction_key: key,
            kind: kind.as_str().into(),
            shortcode,
            label,
            category,
            keywords,
            image_url,
            quick_rank,
            sort_order,
            updated_at: now,
        };
        ops.push(CommitOp::table_put(&caller.principal, &row, false)?);
    }

    for pk in existing_by_pk.keys() {
        if !desired_pks.contains(pk) {
            ops.push(CommitOp::table_delete::<ReactionCatalogRow>(
                &caller.principal,
                pk.as_str(),
                false,
            ));
        }
    }

    let changed = ops.len();
    if !ops.is_empty() {
        store.commit_as(caller, &[], &ops).map_err(|e| e.to_string())?;
    }
    Ok(changed)
}

/// Lists the merged reaction catalog: default standard Unicode quick reactions (overridden when a
/// plugin registers `quick_rank >= 0` rows) plus all sanitized plugin-contributed catalog items.
pub fn list_reaction_catalog(store: &dyn StoreBackend) -> Result<ReactionCatalogView, String> {
    let raw_rows = match store.table_query::<ReactionCatalogRow>(
        TableQuery::new()
            .order_by(OrderBy::asc("sort_order"))
            .limit(MAX_REACTION_TABLE_QUERY_LIMIT),
    ) {
        Ok(rows) => rows,
        Err(e) if is_unregistered_table(&e, TABLE_REACTION_CATALOG) => Vec::new(),
        Err(e) => return Err(e),
    };

    let mut providers_set = BTreeSet::new();
    let mut items = Vec::new();
    let mut quick_by_provider: BTreeMap<String, (i64, Vec<(i64, String)>)> = BTreeMap::new();

    for mut row in raw_rows {
        let Ok(provider) = validate_provider_id(&row.provider) else {
            continue;
        };
        let Ok((key, kind)) = validate_reaction_key(&row.reaction_key) else {
            continue;
        };
        row.provider = provider.clone();
        row.reaction_key = key.clone();
        row.kind = kind.as_str().into();
        row.image_url = if kind == ReactionKind::Custom {
            sanitize_reaction_image_url(&row.image_url).unwrap_or_default()
        } else {
            String::new()
        };
        row.shortcode = sanitize_reaction_label(&row.shortcode).unwrap_or_default();
        row.label = sanitize_reaction_label(&row.label).unwrap_or_default();
        if (0..MAX_QUICK_REACTIONS as i64).contains(&row.quick_rank) {
            let slot = quick_by_provider.entry(provider.clone()).or_insert((0, Vec::new()));
            slot.0 = slot.0.max(row.updated_at);
            slot.1.push((row.quick_rank, key));
        }
        providers_set.insert(provider);
        items.push(row);
    }

    items.sort_by(|a, b| {
        a.provider
            .cmp(&b.provider)
            .then_with(|| a.sort_order.cmp(&b.sort_order))
            .then_with(|| a.shortcode.cmp(&b.shortcode))
            .then_with(|| a.reaction_key.cmp(&b.reaction_key))
    });

    let mut quick_provider = DEFAULT_CATALOG_PROVIDER.to_string();
    let mut quick: Vec<String> = Vec::with_capacity(MAX_QUICK_REACTIONS);
    if let Some((prov, (_, mut ranked))) = quick_by_provider
        .into_iter()
        .max_by(|a, b| a.1 .0.cmp(&b.1 .0).then_with(|| b.0.cmp(&a.0)))
    {
        ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, key) in ranked {
            if quick.len() >= MAX_QUICK_REACTIONS {
                break;
            }
            if !quick.contains(&key) {
                quick.push(key);
            }
        }
        if !quick.is_empty() {
            quick_provider = prov;
        }
    }
    for &fallback in DEFAULT_QUICK_REACTIONS {
        if quick.len() >= MAX_QUICK_REACTIONS {
            break;
        }
        if !quick.iter().any(|k| k == fallback) {
            quick.push(fallback.to_string());
        }
    }

    Ok(ReactionCatalogView {
        quick,
        quick_provider,
        providers: providers_set.into_iter().collect(),
        items,
    })
}

fn sql_text<'a>(map: &'a BTreeMap<String, SqlVal>, col: &str) -> Result<Option<&'a str>, CommitError> {
    match map.get(col) {
        None | Some(SqlVal::Null) => Ok(None),
        Some(SqlVal::Text(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(CommitError::Validation(format!("column '{col}' must be text"))),
    }
}

fn sql_int(map: &BTreeMap<String, SqlVal>, col: &str) -> Result<Option<i64>, CommitError> {
    match map.get(col) {
        None | Some(SqlVal::Null) => Ok(None),
        Some(SqlVal::Int(n)) => Ok(Some(*n)),
        Some(_) => Err(CommitError::Validation(format!("column '{col}' must be integer"))),
    }
}

/// Returns `true` if any op in `ops` targets `message_reactions` or `reaction_catalog`.
pub fn ops_touch_reactions(ops: &[CommitOp]) -> bool {
    ops.iter().any(|op| match op {
        CommitOp::TablePut { table, .. }
        | CommitOp::TablePatch { table, .. }
        | CommitOp::TableDelete { table, .. } => {
            let t = table.trim();
            t.eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS)
                || t.eq_ignore_ascii_case(TABLE_REACTION_CATALOG)
        }
        _ => false,
    })
}

fn normalize_reaction_catalog_put(
    pk: &SqlVal,
    values: &mut BTreeMap<String, SqlVal>,
    now: i64,
) -> Result<(), CommitError> {
    let provider = validate_provider_id(sql_text(values, "provider")?.unwrap_or(""))
        .map_err(CommitError::Validation)?;
    let (key, kind) = validate_reaction_key(sql_text(values, "reaction_key")?.unwrap_or(""))
        .map_err(CommitError::Validation)?;
    let expected_pk = catalog_row_pk(&provider, &key);
    if !matches!(pk, SqlVal::Text(s) if s == &expected_pk) {
        return Err(CommitError::Validation(
            "reaction_catalog pk does not match (provider, reaction_key)".into(),
        ));
    }
    let shortcode = sanitize_reaction_label(sql_text(values, "shortcode")?.unwrap_or(""))
        .map_err(CommitError::Validation)?;
    let label = sanitize_reaction_label(sql_text(values, "label")?.unwrap_or(""))
        .map_err(CommitError::Validation)?;
    let cat_raw = sanitize_bounded_text("category", sql_text(values, "category")?.unwrap_or(""), 40)
        .map_err(CommitError::Validation)?;
    let category = if cat_raw.is_empty() {
        if kind == ReactionKind::Custom { "custom".into() } else { "smileys".into() }
    } else {
        cat_raw.to_ascii_lowercase()
    };
    let keywords = sanitize_bounded_text(
        "keywords",
        sql_text(values, "keywords")?.unwrap_or(""),
        MAX_REACTION_KEYWORDS_BYTES,
    )
    .map_err(CommitError::Validation)?;
    let image_url = if kind == ReactionKind::Custom {
        sanitize_reaction_image_url(sql_text(values, "image_url")?.unwrap_or(""))
            .map_err(CommitError::Validation)?
    } else {
        String::new()
    };
    let quick_rank = sql_int(values, "quick_rank")?
        .filter(|&r| (0..MAX_QUICK_REACTIONS as i64).contains(&r))
        .unwrap_or(-1);
    let sort_order = sql_int(values, "sort_order")?.unwrap_or(0);
    values.clear();
    values.insert("id".into(), SqlVal::Text(expected_pk));
    values.insert("provider".into(), SqlVal::Text(provider));
    values.insert("reaction_key".into(), SqlVal::Text(key));
    values.insert("kind".into(), SqlVal::Text(kind.as_str().into()));
    values.insert("shortcode".into(), SqlVal::Text(shortcode));
    values.insert("label".into(), SqlVal::Text(label));
    values.insert("category".into(), SqlVal::Text(category));
    values.insert("keywords".into(), SqlVal::Text(keywords));
    values.insert("image_url".into(), SqlVal::Text(image_url));
    values.insert("quick_rank".into(), SqlVal::Int(quick_rank));
    values.insert("sort_order".into(), SqlVal::Int(sort_order));
    values.insert("updated_at".into(), SqlVal::Int(now));
    Ok(())
}

/// Validates and normalizes `message_reactions` and `reaction_catalog` ops submitted through
/// `/api/commit`, enforcing caller ownership, emoji/custom-key validity, fail-closed image URLs,
/// deterministic PKs, and idempotent `created_at` preservation.
pub fn validate_and_normalize_reaction_commit_ops(
    store: &dyn StoreBackend,
    caller: &Caller,
    allowed_actors: &[String],
    ops: &mut [CommitOp],
) -> Result<(), CommitError> {
    if !ops_touch_reactions(ops) {
        return Ok(());
    }
    ensure_reaction_tables(store).map_err(CommitError::Backend)?;
    let is_allowed_actor = |candidate: &str| {
        let Ok(norm) = canonical_caller_principal(candidate) else {
            return false;
        };
        !norm.is_empty()
            && !is_store_principal(&norm)
            && allowed_actors
                .iter()
                .any(|a| canonical_caller_principal(a).is_ok_and(|an| an == norm))
    };
    let now = store.now_ms();

    for op in ops.iter_mut() {
        match op {
            CommitOp::TablePatch { table, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS) =>
            {
                return Err(CommitError::Validation(
                    "message_reactions rows are immutable; use TablePut or TableDelete".into(),
                ));
            }
            CommitOp::TablePatch { table, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_REACTION_CATALOG) =>
            {
                return Err(CommitError::Validation(
                    "reaction_catalog rows must be replaced via TablePut or TableDelete".into(),
                ));
            }
            CommitOp::TablePut { table, pk, values, silent, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS) =>
            {
                *table = TABLE_MESSAGE_REACTIONS.into();
                let raw_msg = sql_text(values, "message_id")?
                    .ok_or_else(|| CommitError::Validation("message_id is required".into()))?;
                let message_id = require_live_message(store, raw_msg)?;
                let raw_actor = sql_text(values, "actor")?.unwrap_or(&caller.principal);
                let actor =
                    canonical_caller_principal(raw_actor).map_err(CommitError::Validation)?;
                if !is_allowed_actor(&actor) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' cannot react as '{actor}'",
                        caller.principal
                    )));
                }
                let raw_key = sql_text(values, "reaction_key")?
                    .ok_or_else(|| CommitError::Validation("reaction_key is required".into()))?;
                let (key, kind) =
                    validate_reaction_key(raw_key).map_err(CommitError::Validation)?;
                let (label, image_url) = resolve_reaction_meta(
                    store,
                    &key,
                    kind,
                    sql_text(values, "label")?,
                    sql_text(values, "image_url")?,
                )?;
                let expected_pk = reaction_row_pk(&message_id, &actor, &key);
                let SqlVal::Text(pk_str) = pk else {
                    return Err(CommitError::Validation(
                        "message_reactions pk must be text".into(),
                    ));
                };
                if pk_str != &expected_pk {
                    return Err(CommitError::Validation(
                        "message_reactions pk does not match (message_id, actor, reaction_key)"
                            .into(),
                    ));
                }
                let existing = store
                    .table_get::<MessageReaction>(expected_pk.as_str())
                    .map_err(CommitError::Backend)?;
                // Preserve original `created_at` on idempotent re-put; always stamp server `now`
                // on new rows so clients cannot spoof `first_created_at` chip ordering.
                let created_at = existing.as_ref().map_or(now, |r| r.created_at);
                values.clear();
                values.insert("id".into(), SqlVal::Text(expected_pk));
                values.insert("message_id".into(), SqlVal::Text(message_id));
                values.insert("actor".into(), SqlVal::Text(actor));
                values.insert("reaction_key".into(), SqlVal::Text(key));
                values.insert("label".into(), SqlVal::Text(label));
                values.insert("image_url".into(), SqlVal::Text(image_url));
                values.insert("source".into(), SqlVal::Text(REACTION_SOURCE_LOCAL.into()));
                values.insert("external_id".into(), SqlVal::Text(String::new()));
                values.insert("created_at".into(), SqlVal::Int(created_at));
                *silent = false;
            }
            CommitOp::TableDelete { table, pk, silent, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS) =>
            {
                *table = TABLE_MESSAGE_REACTIONS.into();
                let SqlVal::Text(pk_str) = pk else {
                    return Err(CommitError::Validation(
                        "message_reactions pk must be text".into(),
                    ));
                };
                let row_actor = if let Some((_, actor, _)) = parse_reaction_row_pk(pk_str) {
                    actor
                } else if let Some(row) = store
                    .table_get::<MessageReaction>(pk_str.as_str())
                    .map_err(CommitError::Backend)?
                {
                    row.actor
                } else {
                    return Err(CommitError::Validation(
                        "invalid message_reactions pk".into(),
                    ));
                };
                if !is_allowed_actor(&row_actor) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' cannot remove reaction owned by '{row_actor}'",
                        caller.principal
                    )));
                }
                *silent = false;
            }
            CommitOp::TablePut { table, pk, values, silent, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_REACTION_CATALOG) =>
            {
                if !caller.is_human() && !is_store_principal(&caller.principal) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' cannot modify reaction_catalog",
                        caller.principal
                    )));
                }
                *table = TABLE_REACTION_CATALOG.into();
                *silent = false;
                normalize_reaction_catalog_put(pk, values, now)?;
            }
            CommitOp::TableDelete { table, silent, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_REACTION_CATALOG) =>
            {
                if !caller.is_human() && !is_store_principal(&caller.principal) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' cannot modify reaction_catalog",
                        caller.principal
                    )));
                }
                *table = TABLE_REACTION_CATALOG.into();
                *silent = false;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Pure `store.commit.before` guard enforcing reaction table invariants on all Store commit paths
/// (including non-HTTP callers such as the agent `commit` tool).
///
/// - Rejects `TablePatch` on `message_reactions` and `reaction_catalog` for all callers.
/// - Validates keys, labels, fail-closed image URLs, and deterministic PKs on `TablePut`.
/// - Restricts `reaction_catalog` writes/deletes to `human:*` and `store` callers.
/// - For non-`human:*`/non-`store` callers, requires `actor == caller` and `source == "local"`
///   (with empty `external_id`) on `message_reactions` `TablePut`, and a deterministic PK owned by
///   `caller` on `TableDelete`. Privileged `human:*`/`store` callers remain able to run
///   `apply_reaction_as_actor` (viewer alias) and `reconcile_external_message_reactions`.
pub fn validate_reaction_before_commit(caller: &str, ops: &[CommitOp]) -> Result<(), CommitError> {
    let touches = ops.iter().any(|op| match op {
        CommitOp::TablePut { table, .. }
        | CommitOp::TablePatch { table, .. }
        | CommitOp::TableDelete { table, .. } => {
            let t = table.trim();
            t.eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS)
                || t.eq_ignore_ascii_case(TABLE_REACTION_CATALOG)
        }
        _ => false,
    });
    if !touches {
        return Ok(());
    }
    let caller_norm = canonical_caller_principal(caller).map_err(CommitError::PermissionDenied)?;
    let is_privileged = is_store_principal(&caller_norm) || is_human_principal(&caller_norm);

    for op in ops {
        match op {
            CommitOp::TablePatch { table, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS) =>
            {
                return Err(CommitError::Validation(
                    "message_reactions rows are immutable; use TablePut or TableDelete".into(),
                ));
            }
            CommitOp::TablePatch { table, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_REACTION_CATALOG) =>
            {
                return Err(CommitError::Validation(
                    "reaction_catalog rows must be replaced via TablePut or TableDelete".into(),
                ));
            }
            CommitOp::TablePut { table, pk, values, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS) =>
            {
                let raw_msg = sql_text(values, "message_id")?
                    .ok_or_else(|| CommitError::Validation("message_id is required".into()))?;
                let message_id =
                    validate_id("message_id", raw_msg).map_err(CommitError::Validation)?;
                if raw_msg != message_id {
                    return Err(CommitError::Validation(
                        "message_id must be canonical (no surrounding whitespace)".into(),
                    ));
                }
                let raw_actor = sql_text(values, "actor")?
                    .ok_or_else(|| CommitError::Validation("actor is required".into()))?;
                let actor =
                    canonical_caller_principal(raw_actor).map_err(CommitError::Validation)?;
                if raw_actor != actor {
                    return Err(CommitError::Validation(
                        "actor must be a canonical principal".into(),
                    ));
                }
                if is_store_principal(&actor) {
                    return Err(CommitError::Validation(
                        "message_reactions actor cannot be 'store'".into(),
                    ));
                }
                let raw_key = sql_text(values, "reaction_key")?
                    .ok_or_else(|| CommitError::Validation("reaction_key is required".into()))?;
                let (key, kind) =
                    validate_reaction_key(raw_key).map_err(CommitError::Validation)?;
                if raw_key != key {
                    return Err(CommitError::Validation(
                        "reaction_key must be canonical (no surrounding whitespace)".into(),
                    ));
                }
                let expected_pk = reaction_row_pk(message_id, &actor, &key);
                if !matches!(pk, SqlVal::Text(s) if s == &expected_pk) {
                    return Err(CommitError::Validation(
                        "message_reactions pk does not match (message_id, actor, reaction_key)"
                            .into(),
                    ));
                }
                if let Some(id_val) = sql_text(values, "id")? {
                    if id_val != expected_pk {
                        return Err(CommitError::Validation(
                            "message_reactions id must match pk".into(),
                        ));
                    }
                }
                if let Some(raw_label) = sql_text(values, "label")? {
                    sanitize_reaction_label(raw_label).map_err(CommitError::Validation)?;
                }
                if let Some(raw_img) = sql_text(values, "image_url")? {
                    if kind == ReactionKind::Custom {
                        let safe = sanitize_reaction_image_url(raw_img)
                            .map_err(CommitError::Validation)?;
                        if raw_img != safe {
                            return Err(CommitError::Validation(
                                "message_reactions image_url must be canonical".into(),
                            ));
                        }
                    } else if !raw_img.is_empty() {
                        return Err(CommitError::Validation(
                            "unicode reactions cannot set image_url".into(),
                        ));
                    }
                }
                let raw_source = sql_text(values, "source")?;
                let source = raw_source.unwrap_or(REACTION_SOURCE_LOCAL);
                let source_clean = if source.is_empty() { REACTION_SOURCE_LOCAL } else { source };
                if source_clean != REACTION_SOURCE_LOCAL {
                    let norm =
                        validate_provider_id(source_clean).map_err(CommitError::Validation)?;
                    if norm != source_clean {
                        return Err(CommitError::Validation(
                            "message_reactions source must be canonical".into(),
                        ));
                    }
                }
                let ext_id = sql_text(values, "external_id")?.unwrap_or("");
                sanitize_bounded_text("external_id", ext_id, MAX_REACTION_EXTERNAL_ID_BYTES)
                    .map_err(CommitError::Validation)?;
                if !is_privileged {
                    if actor != caller_norm {
                        return Err(CommitError::PermissionDenied(format!(
                            "permission denied: caller '{caller_norm}' cannot react as '{actor}'"
                        )));
                    }
                    if raw_source != Some(REACTION_SOURCE_LOCAL) || !ext_id.is_empty() {
                        return Err(CommitError::PermissionDenied(format!(
                            "permission denied: caller '{caller_norm}' may only write local reactions"
                        )));
                    }
                }
            }
            CommitOp::TableDelete { table, pk, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS) =>
            {
                let SqlVal::Text(pk_str) = pk else {
                    return Err(CommitError::Validation(
                        "message_reactions pk must be text".into(),
                    ));
                };
                if !is_privileged {
                    let Some((_, row_actor, _)) = parse_reaction_row_pk(pk_str) else {
                        return Err(CommitError::Validation(
                            "invalid message_reactions pk".into(),
                        ));
                    };
                    let row_norm =
                        canonical_caller_principal(&row_actor).map_err(CommitError::Validation)?;
                    if row_norm != caller_norm {
                        return Err(CommitError::PermissionDenied(format!(
                            "permission denied: caller '{caller_norm}' cannot remove reaction owned by '{row_norm}'"
                        )));
                    }
                }
            }
            CommitOp::TablePut { table, pk, values, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_REACTION_CATALOG) =>
            {
                if !is_privileged {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{caller_norm}' cannot modify reaction_catalog"
                    )));
                }
                let raw_provider = sql_text(values, "provider")?.unwrap_or("");
                let provider =
                    validate_provider_id(raw_provider).map_err(CommitError::Validation)?;
                if raw_provider != provider {
                    return Err(CommitError::Validation(
                        "reaction_catalog provider must be canonical".into(),
                    ));
                }
                let raw_key = sql_text(values, "reaction_key")?.unwrap_or("");
                let (key, kind) =
                    validate_reaction_key(raw_key).map_err(CommitError::Validation)?;
                if raw_key != key {
                    return Err(CommitError::Validation(
                        "reaction_key must be canonical (no surrounding whitespace)".into(),
                    ));
                }
                let expected_pk = catalog_row_pk(&provider, &key);
                if !matches!(pk, SqlVal::Text(s) if s == &expected_pk) {
                    return Err(CommitError::Validation(
                        "reaction_catalog pk does not match (provider, reaction_key)".into(),
                    ));
                }
                if let Some(id_val) = sql_text(values, "id")? {
                    if id_val != expected_pk {
                        return Err(CommitError::Validation(
                            "reaction_catalog id must match pk".into(),
                        ));
                    }
                }
                sanitize_reaction_label(sql_text(values, "shortcode")?.unwrap_or(""))
                    .map_err(CommitError::Validation)?;
                sanitize_reaction_label(sql_text(values, "label")?.unwrap_or(""))
                    .map_err(CommitError::Validation)?;
                sanitize_bounded_text(
                    "category",
                    sql_text(values, "category")?.unwrap_or(""),
                    40,
                )
                .map_err(CommitError::Validation)?;
                sanitize_bounded_text(
                    "keywords",
                    sql_text(values, "keywords")?.unwrap_or(""),
                    MAX_REACTION_KEYWORDS_BYTES,
                )
                .map_err(CommitError::Validation)?;
                let raw_img = sql_text(values, "image_url")?.unwrap_or("");
                if kind == ReactionKind::Custom {
                    let safe =
                        sanitize_reaction_image_url(raw_img).map_err(CommitError::Validation)?;
                    if raw_img != safe {
                        return Err(CommitError::Validation(
                            "reaction_catalog image_url must be canonical".into(),
                        ));
                    }
                } else if !raw_img.is_empty() {
                    return Err(CommitError::Validation(
                        "unicode catalog entries cannot set image_url".into(),
                    ));
                }
            }
            CommitOp::TableDelete { table, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_REACTION_CATALOG)
                    && !is_privileged =>
            {
                return Err(CommitError::PermissionDenied(format!(
                    "permission denied: caller '{caller_norm}' cannot modify reaction_catalog"
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct ExistingReactionRow {
    actor: String,
    source: String,
    created_at: i64,
}

async fn read_existing_reaction_row(
    state: &impromptu_core::StateFn,
    pk: &str,
) -> Result<Option<ExistingReactionRow>, CommitError> {
    let Some(row) =
        crate::commit_policy::read_table_row_by_pk(state, TABLE_MESSAGE_REACTIONS, pk).await?
    else {
        return Ok(None);
    };
    let actor = row
        .get("actor")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| CommitError::Backend(format!("message_reactions row '{pk}' missing actor")))?
        .to_string();
    let source = row
        .get("source")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(REACTION_SOURCE_LOCAL)
        .to_string();
    let created_at = row
        .get("created_at")
        .and_then(serde_json::Value::as_i64)
        .ok_or_else(|| {
            CommitError::Backend(format!(
                "message_reactions row '{pk}' missing integer created_at"
            ))
        })?;
    Ok(Some(ExistingReactionRow { actor, source, created_at }))
}

async fn lookup_catalog_meta_with_state(
    state: &impromptu_core::StateFn,
    reaction_key: &str,
) -> Result<Option<(String, String)>, CommitError> {
    let Some((provider, _)) = reaction_key.strip_prefix("custom:").and_then(|r| r.split_once(':'))
    else {
        return Ok(None);
    };
    let pk = catalog_row_pk(provider, reaction_key);
    let Some(row) =
        crate::commit_policy::read_table_row_by_pk(state, TABLE_REACTION_CATALOG, &pk).await?
    else {
        return Ok(None);
    };
    let shortcode = row.get("shortcode").and_then(serde_json::Value::as_str).unwrap_or("");
    let label_raw = row.get("label").and_then(serde_json::Value::as_str).unwrap_or("");
    let label = if !shortcode.is_empty() { shortcode } else { label_raw }.to_string();
    let img_raw = row.get("image_url").and_then(serde_json::Value::as_str).unwrap_or("");
    let img = sanitize_reaction_image_url(img_raw).unwrap_or_default();
    Ok(Some((label, img)))
}

async fn require_live_message_with_state(
    state: &impromptu_core::StateFn,
    staged_live: &mut BTreeMap<String, bool>,
    raw_id: &str,
) -> Result<String, CommitError> {
    let id = validate_id("message_id", raw_id).map_err(CommitError::Validation)?;
    let live = if let Some(&v) = staged_live.get(id) {
        v
    } else {
        let opt = Some(std::sync::Arc::clone(state));
        let node: Option<impromptu_core::state::Node> =
            impromptu_core::state_get_typed(&opt, &format!("node:{id}"))
                .await
                .map_err(CommitError::Backend)?;
        let v = node.is_some_and(|n| !n.deleted);
        staged_live.insert(id.to_string(), v);
        v
    };
    if live {
        Ok(id.to_string())
    } else {
        Err(CommitError::Validation(format!("message '{id}' not found")))
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ReactionAuth<'a> {
    pub caller_norm: &'a str,
    pub multi_user: bool,
    pub privilege: impromptu_core::state::CommitPrivilege,
    pub untrusted: bool,
}

impl ReactionAuth<'_> {
    fn is_store(self) -> bool {
        is_store_principal(self.caller_norm)
    }

    fn is_trusted_human(self) -> bool {
        !self.untrusted && is_human_principal(self.caller_norm)
    }

    fn can_edit_catalog(self) -> bool {
        use impromptu_core::state::CommitPrivilege;
        self.is_store()
            || (self.is_trusted_human()
                && (!self.multi_user || self.privilege >= CommitPrivilege::Admin))
    }

    fn can_reconcile_external(self) -> bool {
        use impromptu_core::state::{CommitPrivilege, DEFAULT_HUMAN_PRINCIPAL};
        self.is_store()
            || (self.is_trusted_human()
                && ((!self.multi_user && self.caller_norm == DEFAULT_HUMAN_PRINCIPAL)
                    || (self.multi_user && self.privilege >= CommitPrivilege::Admin)))
    }

    fn can_act_as(self, actor: &str, is_external: bool) -> bool {
        use impromptu_core::state::DEFAULT_HUMAN_PRINCIPAL;
        if actor.is_empty() || is_store_principal(actor) {
            return false;
        }
        if self.multi_user && actor.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return false;
        }
        if self.is_store() || (is_external && self.can_reconcile_external()) {
            return true;
        }
        if !self.multi_user
            && self.is_trusted_human()
            && self.caller_norm == DEFAULT_HUMAN_PRINCIPAL
        {
            return is_human_principal(actor);
        }
        actor == self.caller_norm
    }
}

fn track_staged_node_liveness(op: &CommitOp, staged_live: &mut BTreeMap<String, bool>) {
    match op {
        CommitOp::PutNode { id, .. } => {
            if let Some(nid) = id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                staged_live.insert(nid.to_string(), true);
            }
        }
        CommitOp::DeleteNode { id, .. } => {
            let nid = id.trim();
            if !nid.is_empty() {
                staged_live.insert(nid.to_string(), false);
            }
        }
        _ => {}
    }
}

/// Validates and normalizes `message_reactions` and `reaction_catalog` ops through a bounded
/// `StateFn` (`node:<id>`, `table:message_reactions?pk=<val>`, `table:reaction_catalog?pk=<val>`)
/// without running DDL or full-table scans.
pub(crate) async fn validate_and_normalize_reaction_ops_with_state(
    auth: ReactionAuth<'_>,
    now_ms: i64,
    state: &impromptu_core::StateFn,
    ops: &mut [CommitOp],
) -> Result<(), CommitError> {
    if !ops_touch_reactions(ops) {
        return Ok(());
    }
    let mut staged_live: BTreeMap<String, bool> = BTreeMap::new();
    let mut staged_rows: BTreeMap<String, Option<ExistingReactionRow>> = BTreeMap::new();

    for op in ops.iter_mut() {
        track_staged_node_liveness(op, &mut staged_live);
        match op {
            CommitOp::TablePatch { table, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS) =>
            {
                return Err(CommitError::Validation(
                    "message_reactions rows are immutable; use TablePut or TableDelete".into(),
                ));
            }
            CommitOp::TablePatch { table, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_REACTION_CATALOG) =>
            {
                return Err(CommitError::Validation(
                    "reaction_catalog rows must be replaced via TablePut or TableDelete".into(),
                ));
            }
            CommitOp::TablePut { table, pk, values, silent, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS) =>
            {
                *table = TABLE_MESSAGE_REACTIONS.into();
                let raw_msg = sql_text(values, "message_id")?
                    .ok_or_else(|| CommitError::Validation("message_id is required".into()))?;
                let message_id =
                    require_live_message_with_state(state, &mut staged_live, raw_msg).await?;
                let raw_actor = sql_text(values, "actor")?.unwrap_or(auth.caller_norm);
                let actor =
                    canonical_caller_principal(raw_actor).map_err(CommitError::Validation)?;
                let raw_source = sql_text(values, "source")?.unwrap_or("").trim();
                let source = if raw_source.is_empty() || raw_source == REACTION_SOURCE_LOCAL {
                    REACTION_SOURCE_LOCAL.to_string()
                } else {
                    validate_provider_id(raw_source).map_err(CommitError::Validation)?
                };
                let external_id = sanitize_bounded_text(
                    "external_id",
                    sql_text(values, "external_id")?.unwrap_or(""),
                    MAX_REACTION_EXTERNAL_ID_BYTES,
                )
                .map_err(CommitError::Validation)?;
                let is_external = source != REACTION_SOURCE_LOCAL || !external_id.is_empty();
                if is_external && !auth.can_reconcile_external() {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' may only write local reactions",
                        auth.caller_norm
                    )));
                }
                if !auth.can_act_as(&actor, source != REACTION_SOURCE_LOCAL) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' cannot react as '{actor}'",
                        auth.caller_norm
                    )));
                }
                let raw_key = sql_text(values, "reaction_key")?
                    .ok_or_else(|| CommitError::Validation("reaction_key is required".into()))?;
                let (key, kind) =
                    validate_reaction_key(raw_key).map_err(CommitError::Validation)?;
                let mut label = sanitize_reaction_label(sql_text(values, "label")?.unwrap_or(""))
                    .map_err(CommitError::Validation)?;
                let mut image_url = match kind {
                    ReactionKind::Unicode => {
                        if let Some(u) =
                            sql_text(values, "image_url")?.map(str::trim).filter(|s| !s.is_empty())
                        {
                            sanitize_reaction_image_url(u).map_err(CommitError::Validation)?;
                        }
                        String::new()
                    }
                    ReactionKind::Custom => {
                        sanitize_reaction_image_url(sql_text(values, "image_url")?.unwrap_or(""))
                            .map_err(CommitError::Validation)?
                    }
                };
                if kind == ReactionKind::Custom && (label.is_empty() || image_url.is_empty()) {
                    if let Some((cat_label, cat_img)) =
                        lookup_catalog_meta_with_state(state, &key).await?
                    {
                        if label.is_empty() {
                            label = cat_label;
                        }
                        if image_url.is_empty() {
                            image_url = cat_img;
                        }
                    }
                    if label.is_empty() {
                        label = default_custom_shortcode(&key);
                    }
                }
                let expected_pk = reaction_row_pk(&message_id, &actor, &key);
                let SqlVal::Text(pk_str) = pk else {
                    return Err(CommitError::Validation(
                        "message_reactions pk must be text".into(),
                    ));
                };
                if pk_str != &expected_pk {
                    return Err(CommitError::Validation(
                        "message_reactions pk does not match (message_id, actor, reaction_key)"
                            .into(),
                    ));
                }
                let existing = if let Some(cached) = staged_rows.get(&expected_pk) {
                    cached.clone()
                } else {
                    read_existing_reaction_row(state, &expected_pk).await?
                };
                if source != REACTION_SOURCE_LOCAL
                    && !auth.is_store()
                    && existing.as_ref().is_some_and(|r| r.source != source)
                {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' cannot overwrite reaction '{expected_pk}' from another source",
                        auth.caller_norm
                    )));
                }
                let incoming_created = sql_int(values, "created_at")?;
                let created_at = match existing {
                    Some(ref row) => row.created_at,
                    None if source != REACTION_SOURCE_LOCAL => {
                        incoming_created.filter(|&ts| ts > 0).unwrap_or(now_ms)
                    }
                    None => now_ms,
                };
                staged_rows.insert(
                    expected_pk.clone(),
                    Some(ExistingReactionRow {
                        actor: actor.clone(),
                        source: source.clone(),
                        created_at,
                    }),
                );
                values.clear();
                values.insert("id".into(), SqlVal::Text(expected_pk));
                values.insert("message_id".into(), SqlVal::Text(message_id));
                values.insert("actor".into(), SqlVal::Text(actor));
                values.insert("reaction_key".into(), SqlVal::Text(key));
                values.insert("label".into(), SqlVal::Text(label));
                values.insert("image_url".into(), SqlVal::Text(image_url));
                values.insert("source".into(), SqlVal::Text(source));
                values.insert("external_id".into(), SqlVal::Text(external_id));
                values.insert("created_at".into(), SqlVal::Int(created_at));
                *silent = false;
            }
            CommitOp::TableDelete { table, pk, silent, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS) =>
            {
                *table = TABLE_MESSAGE_REACTIONS.into();
                let SqlVal::Text(pk_str) = pk else {
                    return Err(CommitError::Validation(
                        "message_reactions pk must be text".into(),
                    ));
                };
                let existing = if let Some(cached) = staged_rows.get(pk_str) {
                    cached.clone()
                } else {
                    read_existing_reaction_row(state, pk_str).await?
                };
                let row_actor = if let Some((_, actor, _)) = parse_reaction_row_pk(pk_str) {
                    actor
                } else if let Some(ref row) = existing {
                    row.actor.clone()
                } else {
                    return Err(CommitError::Validation(
                        "invalid message_reactions pk".into(),
                    ));
                };
                let row_norm =
                    canonical_caller_principal(&row_actor).map_err(CommitError::Validation)?;
                let is_external = existing
                    .as_ref()
                    .is_some_and(|r| r.source != REACTION_SOURCE_LOCAL);
                if !auth.can_act_as(&row_norm, is_external) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' cannot remove reaction owned by '{row_norm}'",
                        auth.caller_norm
                    )));
                }
                staged_rows.insert(pk_str.clone(), None);
                *silent = false;
            }
            CommitOp::TablePut { table, pk, values, silent, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_REACTION_CATALOG) =>
            {
                if !auth.can_edit_catalog() {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' cannot modify reaction_catalog",
                        auth.caller_norm
                    )));
                }
                *table = TABLE_REACTION_CATALOG.into();
                *silent = false;
                normalize_reaction_catalog_put(pk, values, now_ms)?;
            }
            CommitOp::TableDelete { table, silent, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_REACTION_CATALOG) =>
            {
                if !auth.can_edit_catalog() {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' cannot modify reaction_catalog",
                        auth.caller_norm
                    )));
                }
                *table = TABLE_REACTION_CATALOG.into();
                *silent = false;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Read-only `CommitValidator` check for `message_reactions` and `reaction_catalog` enforcing
/// strict caller ownership, `MultiUser` catalog privilege, `silent = false`, live target messages,
/// and `created_at` preservation via bounded `table:message_reactions?pk=<val>` lookups.
pub(crate) async fn validate_reaction_ops_with_state(
    auth: ReactionAuth<'_>,
    state: &impromptu_core::StateFn,
    ops: &[CommitOp],
) -> Result<(), CommitError> {
    if !ops_touch_reactions(ops) {
        return Ok(());
    }
    validate_reaction_before_commit(auth.caller_norm, ops)?;
    let mut staged_live: BTreeMap<String, bool> = BTreeMap::new();
    let mut staged_rows: BTreeMap<String, Option<ExistingReactionRow>> = BTreeMap::new();
    for op in ops {
        track_staged_node_liveness(op, &mut staged_live);
        match op {
            CommitOp::TablePut { table, pk, values, silent, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS) =>
            {
                if *silent {
                    return Err(CommitError::Validation(
                        "message_reactions writes must set silent = false".into(),
                    ));
                }
                let raw_msg = sql_text(values, "message_id")?
                    .ok_or_else(|| CommitError::Validation("message_id is required".into()))?;
                require_live_message_with_state(state, &mut staged_live, raw_msg).await?;
                let actor = sql_text(values, "actor")?
                    .ok_or_else(|| CommitError::Validation("actor is required".into()))?;
                let raw_source = sql_text(values, "source")?;
                let source = raw_source
                    .filter(|s| !s.is_empty())
                    .unwrap_or(REACTION_SOURCE_LOCAL);
                let ext_id = sql_text(values, "external_id")?.unwrap_or("");
                let is_external = raw_source != Some(REACTION_SOURCE_LOCAL) || !ext_id.is_empty();
                if is_external && !auth.can_reconcile_external() {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' may only write local reactions",
                        auth.caller_norm
                    )));
                }
                if !auth.can_act_as(actor, source != REACTION_SOURCE_LOCAL) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' cannot react as '{actor}'",
                        auth.caller_norm
                    )));
                }
                let SqlVal::Text(pk_str) = pk else {
                    return Err(CommitError::Validation(
                        "message_reactions pk must be text".into(),
                    ));
                };
                let created_at = sql_int(values, "created_at")?
                    .ok_or_else(|| CommitError::Validation("created_at is required".into()))?;
                if created_at < 0 {
                    return Err(CommitError::Validation("created_at must be >= 0".into()));
                }
                let existing = if let Some(cached) = staged_rows.get(pk_str) {
                    cached.clone()
                } else {
                    read_existing_reaction_row(state, pk_str).await?
                };
                if let Some(ref row) = existing {
                    if source != REACTION_SOURCE_LOCAL && !auth.is_store() && row.source != source {
                        return Err(CommitError::PermissionDenied(format!(
                            "permission denied: caller '{}' cannot overwrite reaction '{pk_str}' from another source",
                            auth.caller_norm
                        )));
                    }
                    if created_at != row.created_at {
                        return Err(CommitError::PreconditionFailed(format!(
                            "message_reactions '{pk_str}' must preserve created_at={}, got {created_at}",
                            row.created_at
                        )));
                    }
                }
                staged_rows.insert(
                    pk_str.clone(),
                    Some(ExistingReactionRow {
                        actor: actor.to_string(),
                        source: source.to_string(),
                        created_at,
                    }),
                );
            }
            CommitOp::TableDelete { table, pk, silent, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_MESSAGE_REACTIONS) =>
            {
                if *silent {
                    return Err(CommitError::Validation(
                        "message_reactions deletes must set silent = false".into(),
                    ));
                }
                let SqlVal::Text(pk_str) = pk else {
                    return Err(CommitError::Validation(
                        "message_reactions pk must be text".into(),
                    ));
                };
                let existing = if let Some(cached) = staged_rows.get(pk_str) {
                    cached.clone()
                } else {
                    read_existing_reaction_row(state, pk_str).await?
                };
                let row_actor = if let Some((_, actor, _)) = parse_reaction_row_pk(pk_str) {
                    actor
                } else if let Some(ref row) = existing {
                    row.actor.clone()
                } else {
                    return Err(CommitError::Validation(
                        "invalid message_reactions pk".into(),
                    ));
                };
                let row_norm =
                    canonical_caller_principal(&row_actor).map_err(CommitError::Validation)?;
                let is_external = existing
                    .as_ref()
                    .is_some_and(|r| r.source != REACTION_SOURCE_LOCAL);
                if !auth.can_act_as(&row_norm, is_external) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' cannot remove reaction owned by '{row_norm}'",
                        auth.caller_norm
                    )));
                }
                staged_rows.insert(pk_str.clone(), None);
            }
            CommitOp::TablePut { table, silent, .. }
            | CommitOp::TableDelete { table, silent, .. }
                if table.trim().eq_ignore_ascii_case(TABLE_REACTION_CATALOG) =>
            {
                if !auth.can_edit_catalog() {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' cannot modify reaction_catalog",
                        auth.caller_norm
                    )));
                }
                if *silent {
                    return Err(CommitError::Validation(
                        "reaction_catalog writes must set silent = false".into(),
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(())
}
