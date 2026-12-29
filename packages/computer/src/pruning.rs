//! Rolling in-turn screenshot pruning (`keep_last_screenshots`, default `3`).
//!
//! Replaces older `Part::InlineData` entries attached to `computer_*` tool
//! results with compact `Part::Text` frame receipts while:
//! - preserving every `Message`, `ToolCall`, and `ToolResult` (1:1 pairing),
//! - preserving `ToolResult::output` text metadata intact,
//! - keeping the newest `keep_last_screenshots` inline screenshots untouched,
//! - never touching `Message::parts` (user-uploaded images) or non-`computer_*`
//!   tool results (such as `read_file` or MCP image outputs).

use impromptu_core::agent::{Message, Part, ToolResult};
use serde_json::Value;

/// Canonical tool names whose inline screenshot `Part::InlineData` payloads
/// participate in the rolling `keep_last_screenshots` window.
pub const SCREENSHOT_TOOL_NAMES: &[&str] = &[
    "computer_screenshot",
    "computer_zoom",
    "computer_act",
    "computer_navigate",
    "computer_snapshot",
    "computer_session",
    "computer_host_open",
];

/// Returns `true` when `tool_name` is a `computer_*` tool subject to rolling
/// inline screenshot pruning.
pub fn is_computer_screenshot_tool(tool_name: &str) -> bool {
    SCREENSHOT_TOOL_NAMES.contains(&tool_name)
}

/// Summary returned by [`prune_computer_screenshots`].
#[derive(Debug, Clone, PartialEq)]
pub struct PruneOutcome {
    /// Updated message slice when at least one inline frame was replaced.
    pub messages: Option<Vec<Message>>,
    /// Number of `Part::InlineData` frames replaced with compact text receipts.
    pub pruned_count: usize,
    /// Number of inline `computer_*` frames remaining after pruning.
    pub remaining_count: usize,
}

/// Counts inline `Part::InlineData` frames currently stored on `computer_*`
/// [`ToolResult`]s across `messages`.
pub fn count_computer_inline_frames(messages: &[Message]) -> usize {
    messages
        .iter()
        .flat_map(|m| m.results.iter())
        .filter(|r| is_computer_screenshot_tool(&r.name))
        .flat_map(|r| r.parts.iter())
        .filter(|p| matches!(p, Part::InlineData { .. }))
        .count()
}

/// Counts inline `Part::InlineData` entries inside a serialized `tool.done`
/// payload's `result.parts` array.
pub fn count_inline_parts_in_tool_done(payload: &Value) -> usize {
    let Some(parts) = payload
        .get("result")
        .and_then(|r| r.get("parts"))
        .and_then(Value::as_array)
    else {
        return 0;
    };
    parts
        .iter()
        .filter(|p| p.get("type").and_then(Value::as_str) == Some("inline_data"))
        .count()
}

/// Prunes older `Part::InlineData` frames on `computer_*` tool results past
/// `keep_last`, replacing each evicted image part with a compact `Part::Text`
/// receipt referencing its tool, optional `frame_id`, MIME type, and approx
/// decoded byte count.
pub fn prune_computer_screenshots(messages: &[Message], keep_last: usize) -> PruneOutcome {
    let mut positions: Vec<(usize, usize, usize)> = Vec::new();
    for (mi, msg) in messages.iter().enumerate() {
        for (ri, res) in msg.results.iter().enumerate() {
            if !is_computer_screenshot_tool(&res.name) {
                continue;
            }
            for (pi, part) in res.parts.iter().enumerate() {
                if matches!(part, Part::InlineData { .. }) {
                    positions.push((mi, ri, pi));
                }
            }
        }
    }

    let total = positions.len();
    if total <= keep_last {
        return PruneOutcome {
            messages: None,
            pruned_count: 0,
            remaining_count: total,
        };
    }

    let evict_count = total - keep_last;
    let mut next = messages.to_vec();
    for &(mi, ri, pi) in &positions[..evict_count] {
        let res = &mut next[mi].results[ri];
        let frame_hint = extract_frame_hint(res);
        let receipt = match &res.parts[pi] {
            Part::InlineData {
                mime_type,
                data_base64,
            } => {
                let approx_bytes = approx_decoded_b64_len(data_base64);
                format_pruned_receipt(&res.name, frame_hint.as_deref(), mime_type, approx_bytes)
            }
            _ => continue,
        };
        res.parts[pi] = Part::Text { text: receipt };
    }

    PruneOutcome {
        messages: Some(next),
        pruned_count: evict_count,
        remaining_count: keep_last,
    }
}

fn format_pruned_receipt(
    tool_name: &str,
    frame_hint: Option<&str>,
    mime_type: &str,
    approx_bytes: usize,
) -> String {
    match frame_hint {
        Some(hint) => format!(
            "[computer frame pruned: tool={tool_name} {hint} mime={mime_type} bytes={approx_bytes}; text receipt retained]"
        ),
        None => format!(
            "[computer frame pruned: tool={tool_name} mime={mime_type} bytes={approx_bytes}; text receipt retained]"
        ),
    }
}

fn extract_frame_hint(res: &ToolResult) -> Option<String> {
    let text = res.output.as_ref().ok()?;
    let val: Value = serde_json::from_str(text).ok()?;
    let frame_id = val
        .get("frame_id")
        .and_then(Value::as_str)
        .filter(|s| is_safe_token(s))?;
    let mut hint = format!("frame_id={frame_id}");
    if let Some(zoom_id) = val
        .get("zoom_id")
        .and_then(Value::as_str)
        .filter(|s| is_safe_token(s))
    {
        hint.push_str(&format!(" zoom_id={zoom_id}"));
    }
    if let Some(sha) = val
        .get("sha256")
        .and_then(Value::as_str)
        .filter(|s| s.len() >= 12 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        hint.push_str(&format!(" sha256={}", &sha[..12]));
    }
    Some(hint)
}

fn is_safe_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
}

fn approx_decoded_b64_len(b64: &str) -> usize {
    let len = b64.len();
    let pad = if b64.ends_with("==") {
        2
    } else if b64.ends_with('=') {
        1
    } else {
        0
    };
    (len / 4)
        .saturating_mul(3)
        .saturating_add((len % 4).saturating_mul(3) / 4)
        .saturating_sub(pad)
}
