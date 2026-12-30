//! Markdown → Slack `mrkdwn` conversion (via `pulldown-cmark`) and UTF-8-safe,
//! code-fence-preserving message chunking.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

const FENCE: &str = "```";
const FENCE_CLOSE_SUFFIX: &str = "\n```";
const FENCE_OPEN_PREFIX: &str = "```\n";

/// Escapes Slack `mrkdwn` control characters (`&`, `<`, `>`).
///
/// This also neutralizes broadcast tokens such as `<!channel>`, `<!everyone>`,
/// and `<!here>` when rendered from untrusted/model Markdown output.
pub fn escape_mrkdwn(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn is_safe_link_url(url: &str) -> bool {
    let trimmed = url.trim();
    let Some((scheme, rest)) = trimmed.split_once(':') else {
        return false;
    };
    if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
        rest.starts_with("//") && rest.len() > 2
    } else if scheme.eq_ignore_ascii_case("mailto") {
        !rest.is_empty()
    } else {
        false
    }
}

fn sanitize_link_url(url: &str) -> String {
    url.trim()
        .replace('&', "&amp;")
        .replace('<', "%3C")
        .replace('>', "%3E")
        .replace('|', "%7C")
}

#[derive(Debug, Clone)]
enum ListKind {
    Unordered,
    Ordered(u64),
}

#[derive(Debug)]
struct PendingLink {
    url: String,
    label: String,
}

/// Converts CommonMark/GFM Markdown into Slack `mrkdwn`.
///
/// - Fenced and indented code blocks are preserved verbatim inside ```` ``` ````
///   (with Slack `&`/`<`/`>` escaping and no inner bold/italic/link rewriting).
/// - Inline code is preserved inside single backticks.
/// - Safe `http://`, `https://`, and `mailto:` links become `<url|label>`;
///   unsafe schemes (e.g. `javascript:`, `data:`) render only their label text.
/// - Headings and `**bold**` become `*...*`, `*italic*` becomes `_..._`,
///   `~~strike~~` becomes `~...~`, blockquotes get `> ` prefixes, and lists
///   render with `• ` or `1. `.
pub fn markdown_to_mrkdwn(markdown: &str) -> String {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);

    let mut out = String::with_capacity(markdown.len());
    let mut in_code_block = false;
    let mut code_buf = String::new();
    let mut quote_depth: usize = 0;
    let mut list_stack: Vec<ListKind> = Vec::new();
    let mut link_stack: Vec<PendingLink> = Vec::new();
    let mut at_line_start = true;
    let mut in_heading = false;

    let push_text = |out: &mut String,
                     link_stack: &mut [PendingLink],
                     quote_depth: usize,
                     at_line_start: &mut bool,
                     s: &str| {
        if let Some(link) = link_stack.last_mut() {
            link.label.push_str(s);
            return;
        }
        for (idx, part) in s.split('\n').enumerate() {
            if idx > 0 {
                out.push('\n');
                *at_line_start = true;
            }
            if !part.is_empty() {
                if *at_line_start && quote_depth > 0 {
                    for _ in 0..quote_depth {
                        out.push_str("> ");
                    }
                }
                out.push_str(part);
                *at_line_start = false;
            }
        }
    };

    let ensure_newlines = |out: &mut String, at_line_start: &mut bool, count: usize| {
        if out.is_empty() {
            return;
        }
        let existing = out.bytes().rev().take_while(|&b| b == b'\n').count();
        for _ in existing..count {
            out.push('\n');
        }
        if count > 0 {
            *at_line_start = true;
        }
    };

    for event in Parser::new_ext(markdown, opts) {
        match event {
            Event::Start(Tag::CodeBlock(_)) => {
                in_code_block = true;
                code_buf.clear();
                ensure_newlines(&mut out, &mut at_line_start, if list_stack.is_empty() { 2 } else { 1 });
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code_block = false;
                let escaped = escape_mrkdwn(&code_buf);
                let body = escaped.strip_suffix('\n').unwrap_or(&escaped);
                out.push_str(FENCE_OPEN_PREFIX);
                out.push_str(body);
                out.push_str(FENCE_CLOSE_SUFFIX);
                out.push('\n');
                at_line_start = true;
                code_buf.clear();
            }
            Event::Start(Tag::Heading { .. }) => {
                ensure_newlines(&mut out, &mut at_line_start, 2);
                in_heading = true;
                push_text(&mut out, &mut link_stack, quote_depth, &mut at_line_start, "*");
            }
            Event::End(TagEnd::Heading(_)) => {
                if in_heading {
                    push_text(&mut out, &mut link_stack, quote_depth, &mut at_line_start, "*");
                    in_heading = false;
                }
                ensure_newlines(&mut out, &mut at_line_start, 1);
            }
            Event::Start(Tag::Paragraph) => {
                if list_stack.is_empty() {
                    ensure_newlines(&mut out, &mut at_line_start, 2);
                } else if at_line_start {
                    // Already positioned on a fresh line inside a list item.
                } else if !out.ends_with("• ") && !out.ends_with(". ") {
                    ensure_newlines(&mut out, &mut at_line_start, 1);
                }
            }
            Event::End(TagEnd::Paragraph) => {
                ensure_newlines(&mut out, &mut at_line_start, 1);
            }
            Event::Start(Tag::BlockQuote(_)) => {
                ensure_newlines(&mut out, &mut at_line_start, 2);
                quote_depth += 1;
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                quote_depth = quote_depth.saturating_sub(1);
                ensure_newlines(&mut out, &mut at_line_start, 1);
            }
            Event::Start(Tag::List(start)) => {
                let gap = if list_stack.is_empty() { 2 } else { 1 };
                ensure_newlines(&mut out, &mut at_line_start, gap);
                list_stack.push(match start {
                    Some(n) => ListKind::Ordered(n),
                    None => ListKind::Unordered,
                });
            }
            Event::End(TagEnd::List(_)) => {
                list_stack.pop();
                ensure_newlines(&mut out, &mut at_line_start, 1);
            }
            Event::Start(Tag::Item) => {
                ensure_newlines(&mut out, &mut at_line_start, 1);
                let indent = "  ".repeat(list_stack.len().saturating_sub(1));
                let marker = match list_stack.last_mut() {
                    Some(ListKind::Ordered(n)) => {
                        let cur = *n;
                        *n = n.saturating_add(1);
                        format!("{indent}{cur}. ")
                    }
                    _ => format!("{indent}• "),
                };
                push_text(
                    &mut out,
                    &mut link_stack,
                    quote_depth,
                    &mut at_line_start,
                    &marker,
                );
            }
            Event::End(TagEnd::Item) => {
                ensure_newlines(&mut out, &mut at_line_start, 1);
            }
            Event::Start(Tag::Strong) | Event::End(TagEnd::Strong) => {
                if !in_heading {
                    push_text(&mut out, &mut link_stack, quote_depth, &mut at_line_start, "*");
                }
            }
            Event::Start(Tag::Emphasis) | Event::End(TagEnd::Emphasis) => {
                push_text(&mut out, &mut link_stack, quote_depth, &mut at_line_start, "_");
            }
            Event::Start(Tag::Strikethrough) | Event::End(TagEnd::Strikethrough) => {
                push_text(&mut out, &mut link_stack, quote_depth, &mut at_line_start, "~");
            }
            Event::Start(Tag::Link { dest_url, .. })
            | Event::Start(Tag::Image { dest_url, .. }) => {
                link_stack.push(PendingLink {
                    url: dest_url.into_string(),
                    label: String::new(),
                });
            }
            Event::End(TagEnd::Link) | Event::End(TagEnd::Image) => {
                if let Some(link) = link_stack.pop() {
                    let rendered = if link_stack.is_empty() {
                        format_slack_link(&link.url, &link.label)
                    } else {
                        link.label
                    };
                    push_text(
                        &mut out,
                        &mut link_stack,
                        quote_depth,
                        &mut at_line_start,
                        &rendered,
                    );
                }
            }
            Event::Text(t) => {
                if in_code_block {
                    code_buf.push_str(&t);
                } else {
                    let esc = escape_mrkdwn(&t);
                    push_text(&mut out, &mut link_stack, quote_depth, &mut at_line_start, &esc);
                }
            }
            Event::Code(c) => {
                let esc = escape_mrkdwn(&c);
                let span = format!("`{esc}`");
                push_text(
                    &mut out,
                    &mut link_stack,
                    quote_depth,
                    &mut at_line_start,
                    &span,
                );
            }
            Event::Html(h) | Event::InlineHtml(h) => {
                if in_code_block {
                    code_buf.push_str(&h);
                } else {
                    let esc = escape_mrkdwn(&h);
                    push_text(&mut out, &mut link_stack, quote_depth, &mut at_line_start, &esc);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                push_text(&mut out, &mut link_stack, quote_depth, &mut at_line_start, "\n");
            }
            Event::Rule => {
                ensure_newlines(&mut out, &mut at_line_start, 2);
                push_text(
                    &mut out,
                    &mut link_stack,
                    quote_depth,
                    &mut at_line_start,
                    "───",
                );
                ensure_newlines(&mut out, &mut at_line_start, 1);
            }
            Event::TaskListMarker(checked) => {
                let glyph = if checked { "[x] " } else { "[ ] " };
                push_text(
                    &mut out,
                    &mut link_stack,
                    quote_depth,
                    &mut at_line_start,
                    glyph,
                );
            }
            _ => {}
        }
    }

    out.trim().to_string()
}

fn format_slack_link(url: &str, escaped_label: &str) -> String {
    let label = escaped_label.trim();
    if !is_safe_link_url(url) {
        return label.to_string();
    }
    let safe_url = sanitize_link_url(url);
    // Replace '|' inside label so it cannot split Slack's `<url|label>` syntax.
    let safe_label = label.replace('|', "¦").replace('\n', " ");
    if safe_label.is_empty() || safe_label == safe_url {
        format!("<{safe_url}>")
    } else {
        format!("<{safe_url}|{safe_label}>")
    }
}

/// Splits `text` into UTF-8-safe chunks, each containing at most `max_chars`
/// Unicode scalar values.
///
/// Prefers breaking at paragraph (`\n\n`), line (`\n`), then space boundaries,
/// and closes/reopens open ```` ``` ```` code fences across chunk boundaries so
/// Slack never renders the rest of a long message as broken monospace.
pub fn chunk_mrkdwn(text: &str, max_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    // Guarantee enough room to carry both an opening and closing fence if tiny
    // limits are passed directly in callers; still enforce `<= max_chars`.
    let limit = max_chars.max(1);
    if trimmed.chars().count() <= limit {
        return vec![trimmed.to_string()];
    }
    let fence_overhead = FENCE_OPEN_PREFIX.len() + FENCE_CLOSE_SUFFIX.len();
    let preserve_fences = limit > fence_overhead + 4;

    let mut chunks = Vec::new();
    let mut remaining = trimmed;
    let mut in_fence = false;

    while !remaining.is_empty() {
        let prefix = if preserve_fences && in_fence {
            FENCE_OPEN_PREFIX
        } else {
            ""
        };
        let prefix_chars = prefix.len();
        let rem_chars = remaining.chars().count();
        if prefix_chars + rem_chars <= limit {
            let mut chunk = String::with_capacity(prefix.len() + remaining.len());
            chunk.push_str(prefix);
            chunk.push_str(remaining);
            chunks.push(chunk);
            break;
        }

        let reserve_close = if preserve_fences {
            FENCE_CLOSE_SUFFIX.len()
        } else {
            0
        };
        let body_budget = limit.saturating_sub(prefix_chars + reserve_close).max(1);
        let window_end = byte_index_at_char(remaining, body_budget);
        let window = &remaining[..window_end];
        let (split_end, next_start) = pick_split_point(window, body_budget);
        let slice = &remaining[..split_end];
        let ends_in_fence = if preserve_fences {
            fence_state_after(in_fence, slice)
        } else {
            false
        };

        let mut chunk = String::with_capacity(prefix.len() + slice.len() + reserve_close);
        chunk.push_str(prefix);
        chunk.push_str(slice);
        if ends_in_fence {
            if !chunk.ends_with('\n') {
                chunk.push('\n');
            }
            chunk.push_str(FENCE);
        }
        chunks.push(chunk);

        in_fence = ends_in_fence;
        remaining = &remaining[next_start..];
        if in_fence {
            // If we split immediately before the original closing fence line,
            // consume it instead of emitting an empty ` ```\n``` ` chunk.
            let stripped = remaining.trim_start_matches([' ', '\t']);
            if let Some(after) = stripped.strip_prefix(FENCE) {
                if after.is_empty() || after.starts_with('\n') {
                    in_fence = false;
                    remaining = after.trim_start_matches('\n');
                }
            }
        } else {
            remaining = remaining.trim_start_matches('\n');
        }
    }

    chunks
}

fn byte_index_at_char(s: &str, max_chars: usize) -> usize {
    s.char_indices()
        .nth(max_chars)
        .map_or(s.len(), |(idx, _)| idx)
}

fn pick_split_point(window: &str, body_budget: usize) -> (usize, usize) {
    let min_byte = byte_index_at_char(window, body_budget / 3);
    if let Some(pos) = window.rfind("\n\n") {
        if pos >= min_byte {
            return (pos, pos + 2);
        }
    }
    if let Some(pos) = window.rfind('\n') {
        if pos >= min_byte {
            return (pos, pos + 1);
        }
    }
    if let Some(pos) = window.rfind(' ') {
        if pos >= min_byte {
            return (pos, pos + 1);
        }
    }
    // Avoid splitting right inside a ` ``` ` fence token when possible.
    if window.len() > 3 && window.ends_with('`') {
        let trimmed = window.trim_end_matches('`');
        if !trimmed.is_empty() && window.len() - trimmed.len() < 3 {
            return (trimmed.len(), trimmed.len());
        }
    }
    (window.len(), window.len())
}

fn fence_state_after(mut in_fence: bool, slice: &str) -> bool {
    for line in slice.split('\n') {
        if line.trim_start().starts_with(FENCE) {
            in_fence = !in_fence;
        }
    }
    in_fence
}
