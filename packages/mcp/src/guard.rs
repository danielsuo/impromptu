//! Automatic UTF-8-safe output-size guards, validated inline raster image
//! pass-through, and secret redaction for MCP payloads.

use crate::config::McpInlineImageLimits;
use crate::protocol::{
    McpCallToolResult, McpContentBlock, McpGetPromptResult, McpReadResourceResult,
    McpResourceContents,
};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use impromptu_core::agent::Part;
use impromptu_core::redact::redact_secrets;
use impromptu_core::tool::OutputTurnExt;
use impromptu_core::Output;
use std::borrow::Cow;
use std::fmt;

const DEFAULT_MIME: &str = "application/octet-stream";
const MAX_MIME_LABEL_BYTES: usize = 128;
/// Fixed slack added to `2 * max_encoded_base64_len` so small line-wrapped
/// base64 payloads pass the O(1) raw-length guard while huge whitespace-padded
/// payloads are rejected before scanning or allocating.
const RAW_BASE64_WHITESPACE_SLACK: usize = 1024;

/// Guarded MCP text output paired with any validated inline raster image parts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpFormattedOutput {
    pub text: String,
    pub parts: Vec<Part>,
}

impl McpFormattedOutput {
    /// Converts this guarded MCP payload into an [`Output`], attaching validated
    /// [`Part::InlineData`] parts via [`OutputTurnExt::with_parts`].
    pub fn into_output(self) -> Output {
        let parts = self
            .parts
            .into_iter()
            .filter_map(|p| serde_json::to_value(p).ok())
            .collect();
        Output::text(self.text).with_parts(parts)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RasterImageMime {
    Png,
    Jpeg,
    Webp,
    Gif,
}

impl RasterImageMime {
    fn from_normalized(mime: &str) -> Option<Self> {
        match mime {
            "image/png" => Some(Self::Png),
            "image/jpeg" => Some(Self::Jpeg),
            "image/webp" => Some(Self::Webp),
            "image/gif" => Some(Self::Gif),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
        }
    }

    fn matches_magic(self, bytes: &[u8]) -> bool {
        match self {
            Self::Png => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            Self::Jpeg => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
            Self::Webp => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
            Self::Gif => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageOmitReason {
    ErrorResult,
    UnsupportedMime,
    Disabled,
    CountLimit { max: usize },
    PerImageLimit { max: usize },
    TotalLimit { max: usize },
    Empty,
    InvalidBase64,
    MagicMismatch,
}

impl fmt::Display for ImageOmitReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::ErrorResult => f.write_str("tool returned error"),
            Self::UnsupportedMime => f.write_str("unsupported MIME type"),
            Self::Disabled => f.write_str("inline images disabled"),
            Self::CountLimit { max } => write!(f, "exceeds max_inline_images ({max})"),
            Self::PerImageLimit { max } => write!(f, "exceeds max_inline_image_bytes ({max})"),
            Self::TotalLimit { max } => {
                write!(f, "exceeds max_inline_image_total_bytes ({max})")
            }
            Self::Empty => f.write_str("empty payload"),
            Self::InvalidBase64 => f.write_str("invalid base64"),
            Self::MagicMismatch => f.write_str("magic bytes do not match declared MIME"),
        }
    }
}

struct InlineImageBudget {
    limits: McpInlineImageLimits,
    used_bytes: usize,
    parts: Vec<Part>,
}

impl InlineImageBudget {
    fn new(limits: McpInlineImageLimits) -> Self {
        Self {
            limits: limits.clamped(),
            used_bytes: 0,
            parts: Vec::new(),
        }
    }

    fn try_attach(&mut self, mime: RasterImageMime, raw_b64: &str) -> Result<usize, ImageOmitReason> {
        if self.limits.max_images == 0 {
            return Err(ImageOmitReason::Disabled);
        }
        if self.parts.len() >= self.limits.max_images {
            return Err(ImageOmitReason::CountLimit {
                max: self.limits.max_images,
            });
        }
        if raw_b64.is_empty() {
            return Err(ImageOmitReason::Empty);
        }
        if self.limits.max_image_bytes == 0 {
            return Err(ImageOmitReason::PerImageLimit { max: 0 });
        }
        let remaining = self.limits.max_total_bytes.saturating_sub(self.used_bytes);
        if remaining == 0 {
            return Err(ImageOmitReason::TotalLimit {
                max: self.limits.max_total_bytes,
            });
        }

        let (canonical_b64, decoded_len) = decode_and_validate_image(
            mime,
            raw_b64,
            self.limits.max_image_bytes,
            remaining,
            self.limits.max_total_bytes,
        )?;
        self.used_bytes = self.used_bytes.saturating_add(decoded_len);
        self.parts.push(Part::InlineData {
            mime_type: mime.as_str().to_string(),
            data_base64: canonical_b64,
        });
        Ok(decoded_len)
    }
}

enum ImageMode<'a> {
    Attach(&'a mut InlineImageBudget),
    ErrorResult,
}

fn max_encoded_base64_len(max_decoded_bytes: usize) -> usize {
    max_decoded_bytes.div_ceil(3).saturating_mul(4)
}

fn max_raw_base64_len(max_encoded_bytes: usize) -> usize {
    max_encoded_bytes
        .saturating_mul(2)
        .saturating_add(RAW_BASE64_WHITESPACE_SLACK)
}

/// Validates base64 bounds before allocating or decoding, strips harmless ASCII
/// whitespace, decodes strictly canonical RFC 4648 standard base64, and checks
/// that the decoded magic header matches `mime`.
fn decode_and_validate_image(
    mime: RasterImageMime,
    raw_b64: &str,
    max_image_bytes: usize,
    remaining_bytes: usize,
    max_total_bytes: usize,
) -> Result<(String, usize), ImageOmitReason> {
    let max_b64_image = max_encoded_base64_len(max_image_bytes);
    let max_b64_remaining = max_encoded_base64_len(remaining_bytes);
    if raw_b64.len() > max_raw_base64_len(max_b64_image) {
        return Err(ImageOmitReason::PerImageLimit {
            max: max_image_bytes,
        });
    }
    if raw_b64.len() > max_raw_base64_len(max_b64_remaining) {
        return Err(ImageOmitReason::TotalLimit {
            max: max_total_bytes,
        });
    }

    // Zero-allocation scan: reject oversized encoded payloads before stripping
    // whitespace or allocating a decode buffer.
    let mut non_ws = 0usize;
    let mut has_ws = false;
    let mut all_ascii = true;
    let mut prev_non_ws = 0u8;
    let mut last_non_ws = 0u8;
    for &b in raw_b64.as_bytes() {
        if b.is_ascii_whitespace() {
            has_ws = true;
            continue;
        }
        non_ws += 1;
        if non_ws > max_b64_image {
            return Err(ImageOmitReason::PerImageLimit {
                max: max_image_bytes,
            });
        }
        if non_ws > max_b64_remaining {
            return Err(ImageOmitReason::TotalLimit {
                max: max_total_bytes,
            });
        }
        all_ascii &= b.is_ascii();
        prev_non_ws = last_non_ws;
        last_non_ws = b;
    }

    if non_ws == 0 {
        return Err(ImageOmitReason::Empty);
    }
    if !non_ws.is_multiple_of(4) {
        return Err(ImageOmitReason::InvalidBase64);
    }
    let pad = if last_non_ws == b'=' {
        if prev_non_ws == b'=' {
            2
        } else {
            1
        }
    } else {
        0
    };
    let expected_decoded = (non_ws / 4).saturating_mul(3).saturating_sub(pad);
    if expected_decoded > max_image_bytes {
        return Err(ImageOmitReason::PerImageLimit {
            max: max_image_bytes,
        });
    }
    if expected_decoded > remaining_bytes {
        return Err(ImageOmitReason::TotalLimit {
            max: max_total_bytes,
        });
    }
    if !all_ascii {
        return Err(ImageOmitReason::InvalidBase64);
    }

    let cleaned: Cow<'_, str> = if has_ws {
        let mut buf = String::with_capacity(non_ws);
        for &b in raw_b64.as_bytes() {
            if !b.is_ascii_whitespace() {
                buf.push(b as char);
            }
        }
        Cow::Owned(buf)
    } else {
        Cow::Borrowed(raw_b64)
    };

    // `STANDARD` enforces canonical padding and rejects non-zero trailing bits,
    // so `cleaned` is already canonical RFC 4648 base64 once decoding succeeds.
    let decoded = B64
        .decode(cleaned.as_bytes())
        .map_err(|_| ImageOmitReason::InvalidBase64)?;
    if decoded.is_empty() {
        return Err(ImageOmitReason::Empty);
    }
    if decoded.len() > max_image_bytes {
        return Err(ImageOmitReason::PerImageLimit {
            max: max_image_bytes,
        });
    }
    if decoded.len() > remaining_bytes {
        return Err(ImageOmitReason::TotalLimit {
            max: max_total_bytes,
        });
    }
    if !mime.matches_magic(&decoded) {
        return Err(ImageOmitReason::MagicMismatch);
    }
    Ok((cleaned.into_owned(), decoded.len()))
}

fn normalize_mime(raw: Option<&str>) -> String {
    let base = raw
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    if base.is_empty() || base.len() > MAX_MIME_LABEL_BYTES {
        return DEFAULT_MIME.to_string();
    }
    let valid = base.split_once('/').is_some_and(|(ty, sub)| {
        !ty.is_empty()
            && !sub.is_empty()
            && ty.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && sub
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'+'))
    });
    if valid {
        base.to_ascii_lowercase()
    } else {
        DEFAULT_MIME.to_string()
    }
}

fn format_image_omitted(mime: &str, uri: Option<&str>, reason: ImageOmitReason) -> String {
    match uri {
        Some(u) => format!("[image omitted: {mime} from {u}, {reason}]"),
        None => format!("[image omitted: {mime}, {reason}]"),
    }
}

fn render_image(
    mime: &str,
    uri: Option<&str>,
    raw_b64: &str,
    mode: &mut ImageMode<'_>,
) -> String {
    let budget = match mode {
        ImageMode::ErrorResult => {
            return format_image_omitted(mime, uri, ImageOmitReason::ErrorResult);
        }
        ImageMode::Attach(budget) => budget,
    };
    let Some(raster) = RasterImageMime::from_normalized(mime) else {
        return format_image_omitted(mime, uri, ImageOmitReason::UnsupportedMime);
    };
    match budget.try_attach(raster, raw_b64) {
        Ok(decoded_len) => match uri {
            Some(u) => format!(
                "[image attached: {} from {u}, {decoded_len} bytes]",
                raster.as_str()
            ),
            None => format!("[image attached: {}, {decoded_len} bytes]", raster.as_str()),
        },
        Err(reason) => format_image_omitted(raster.as_str(), uri, reason),
    }
}

pub fn truncate_utf8(input: &str, max_bytes: usize) -> (String, bool) {
    let total = input.len();
    if total <= max_bytes {
        return (input.to_string(), false);
    }
    let cap = max_bytes.min(total);
    let mut end = cap;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    let probe_suffix = format!("\n\n[mcp output truncated: showed {end} of {total} bytes]");
    let budget = max_bytes.saturating_sub(probe_suffix.len());
    let mut cut = budget.min(end);
    while cut > 0 && !input.is_char_boundary(cut) {
        cut -= 1;
    }
    let suffix = format!("\n\n[mcp output truncated: showed {cut} of {total} bytes]");
    if suffix.len() > max_bytes {
        return (input[..end].to_string(), true);
    }
    let mut out = String::with_capacity(cut + suffix.len());
    out.push_str(&input[..cut]);
    out.push_str(&suffix);
    (out, true)
}

fn redact_and_truncate(raw: &str, max_bytes: usize) -> String {
    let redacted = redact_secrets(raw);
    truncate_utf8(&redacted, max_bytes).0
}

fn render_block(block: &McpContentBlock, mode: &mut ImageMode<'_>) -> String {
    match block.kind.as_str() {
        "text" => block.text.clone().unwrap_or_default(),
        "resource" => block
            .resource
            .as_ref()
            .map(|rc| render_resource_contents(rc, mode))
            .unwrap_or_else(|| serde_json::to_string(block).unwrap_or_default()),
        "image" => {
            let mime = normalize_mime(block.mime_type.as_deref());
            render_image(&mime, None, block.data.as_deref().unwrap_or(""), mode)
        }
        "audio" => {
            let mime = normalize_mime(block.mime_type.as_deref());
            let bytes = block.data.as_deref().map(str::len).unwrap_or(0);
            format!("[audio content: {mime}, {bytes} base64 chars]")
        }
        "resource_link" => {
            let uri = block.uri.as_deref().unwrap_or("<unknown>");
            format!("[resource_link: {uri}]")
        }
        _ => serde_json::to_string(block).unwrap_or_default(),
    }
}

fn render_resource_contents(rc: &McpResourceContents, mode: &mut ImageMode<'_>) -> String {
    if let Some(text) = &rc.text {
        text.clone()
    } else if let Some(blob) = &rc.blob {
        let mime = normalize_mime(rc.mime_type.as_deref());
        if mime.starts_with("image/") {
            render_image(&mime, Some(&rc.uri), blob, mode)
        } else {
            format!("[resource {} ({mime}): {} base64 chars]", rc.uri, blob.len())
        }
    } else {
        format!("[empty resource: {}]", rc.uri)
    }
}

/// Formats an MCP `tools/call` result into redacted, UTF-8-bounded text plus
/// validated inline raster image [`Part::InlineData`] entries within `image_limits`.
///
/// When `res.is_error` is `true`, images are omitted without decoding and a
/// redacted, bounded `Err` message is returned.
pub fn format_tool_output(
    res: &McpCallToolResult,
    max_bytes: usize,
    image_limits: McpInlineImageLimits,
) -> Result<McpFormattedOutput, String> {
    let mut budget = InlineImageBudget::new(image_limits);
    let mut mode = if res.is_error {
        ImageMode::ErrorResult
    } else {
        ImageMode::Attach(&mut budget)
    };
    let mut segments: Vec<String> = res
        .content
        .iter()
        .map(|block| render_block(block, &mut mode))
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(sc) = &res.structured_content {
        if let Ok(pretty) = serde_json::to_string_pretty(sc) {
            segments.push(pretty);
        }
    }
    let raw = if segments.is_empty() {
        String::new()
    } else {
        segments.join("\n")
    };
    let text = redact_and_truncate(&raw, max_bytes);
    if res.is_error {
        let msg = if text.trim().is_empty() {
            "MCP tool returned isError=true".to_string()
        } else {
            text
        };
        Err(msg)
    } else {
        Ok(McpFormattedOutput {
            text,
            parts: budget.parts,
        })
    }
}

/// Text-only wrapper around [`format_tool_output`] with inline image attachment disabled.
pub fn format_tool_result(res: &McpCallToolResult, max_bytes: usize) -> Result<String, String> {
    format_tool_output(res, max_bytes, McpInlineImageLimits::DISABLED).map(|out| out.text)
}

/// Formats an MCP `resources/read` result into redacted, UTF-8-bounded text plus
/// validated inline raster image [`Part::InlineData`] entries within `image_limits`.
pub fn format_resource_output(
    res: &McpReadResourceResult,
    max_bytes: usize,
    image_limits: McpInlineImageLimits,
) -> McpFormattedOutput {
    let mut budget = InlineImageBudget::new(image_limits);
    let mut mode = ImageMode::Attach(&mut budget);
    let mut segments = Vec::with_capacity(res.contents.len());
    for item in &res.contents {
        let body = render_resource_contents(item, &mut mode);
        if res.contents.len() > 1 {
            segments.push(format!("--- {} ---\n{body}", item.uri));
        } else {
            segments.push(body);
        }
    }
    McpFormattedOutput {
        text: redact_and_truncate(&segments.join("\n\n"), max_bytes),
        parts: budget.parts,
    }
}

/// Text-only wrapper around [`format_resource_output`] with inline image attachment disabled.
pub fn format_resource_result(res: &McpReadResourceResult, max_bytes: usize) -> String {
    format_resource_output(res, max_bytes, McpInlineImageLimits::DISABLED).text
}

pub fn format_prompt_result(res: &McpGetPromptResult, max_bytes: usize) -> String {
    let mut lines = Vec::new();
    if let Some(desc) = res.description.as_deref().filter(|s| !s.trim().is_empty()) {
        lines.push(desc.to_string());
    }
    for m in &res.messages {
        let body = match m.content.get("text").and_then(|v| v.as_str()) {
            Some(t) => t.to_string(),
            None => serde_json::to_string(&m.content).unwrap_or_default(),
        };
        lines.push(format!("[{}] {body}", m.role));
    }
    truncate_utf8(&lines.join("\n"), max_bytes).0
}
