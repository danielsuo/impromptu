//! Automatic UTF-8-safe output-size guards and secret redaction for MCP payloads.

use crate::protocol::{
    McpCallToolResult, McpContentBlock, McpGetPromptResult, McpReadResourceResult,
    McpResourceContents,
};
use impromptu_host::config::redact::redact_secrets;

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
    let mut out = String::with_capacity(cut + suffix.len());
    out.push_str(&input[..cut]);
    out.push_str(&suffix);
    (out, true)
}

fn render_block(block: &McpContentBlock) -> String {
    match block.kind.as_str() {
        "text" => block.text.clone().unwrap_or_default(),
        "resource" => block
            .resource
            .as_ref()
            .map(render_resource_contents)
            .unwrap_or_else(|| serde_json::to_string(block).unwrap_or_default()),
        "image" | "audio" => {
            let mime = block
                .mime_type
                .as_deref()
                .unwrap_or("application/octet-stream");
            let bytes = block.data.as_deref().map(str::len).unwrap_or(0);
            format!("[{} content: {mime}, {bytes} base64 chars]", block.kind)
        }
        "resource_link" => {
            let uri = block.uri.as_deref().unwrap_or("<unknown>");
            format!("[resource_link: {uri}]")
        }
        _ => serde_json::to_string(block).unwrap_or_default(),
    }
}

fn render_resource_contents(rc: &McpResourceContents) -> String {
    if let Some(text) = &rc.text {
        text.clone()
    } else if let Some(blob) = &rc.blob {
        let mime = rc
            .mime_type
            .as_deref()
            .unwrap_or("application/octet-stream");
        format!(
            "[resource {} ({mime}): {} base64 chars]",
            rc.uri,
            blob.len()
        )
    } else {
        format!("[empty resource: {}]", rc.uri)
    }
}

pub fn format_tool_result(res: &McpCallToolResult, max_bytes: usize) -> Result<String, String> {
    let mut parts: Vec<String> = res
        .content
        .iter()
        .map(render_block)
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(sc) = &res.structured_content {
        if let Ok(pretty) = serde_json::to_string_pretty(sc) {
            parts.push(pretty);
        }
    }
    let raw = if parts.is_empty() {
        String::new()
    } else {
        parts.join("\n")
    };
    let (bounded, _) = truncate_utf8(&raw, max_bytes);
    if res.is_error {
        let msg = if bounded.trim().is_empty() {
            "MCP tool returned isError=true".to_string()
        } else {
            redact_secrets(&bounded)
        };
        Err(msg)
    } else {
        Ok(bounded)
    }
}

pub fn format_resource_result(res: &McpReadResourceResult, max_bytes: usize) -> String {
    let mut parts = Vec::with_capacity(res.contents.len());
    for item in &res.contents {
        let body = render_resource_contents(item);
        if res.contents.len() > 1 {
            parts.push(format!("--- {} ---\n{body}", item.uri));
        } else {
            parts.push(body);
        }
    }
    truncate_utf8(&parts.join("\n\n"), max_bytes).0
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
