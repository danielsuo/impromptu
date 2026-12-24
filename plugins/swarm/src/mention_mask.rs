//! Linear `O(n)` Markdown code, suppressed HTML/embed tag, and URL boundary helpers for `@mention` extraction.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

const SUPPRESSED_HTML_TAGS: [&[u8]; 5] =
    [b"code", b"pre", b"script", b"html-inline", b"html-widget"];
const SCRIPT_TAG_IDX: usize = 2;
pub(crate) const MAX_PROSE_MENTION_LEN: usize = 96;

#[inline]
fn is_html_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

#[inline]
fn is_line_blank_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r')
}

fn mask_range_keep_newlines(buf: &mut [u8], range: Range<usize>) {
    for b in &mut buf[range] {
        if *b != b'\n' {
            *b = b' ';
        }
    }
}

fn strip_blockquote_markers(
    bytes: &[u8],
    line_start: usize,
    line_end: usize,
    max_depth: usize,
) -> (usize, usize) {
    let mut pos = line_start;
    let mut depth = 0;
    while depth < max_depth {
        let mut s = pos;
        while s < line_end && s - pos < 3 && bytes[s] == b' ' {
            s += 1;
        }
        if s < line_end && bytes[s] == b'>' {
            depth += 1;
            pos = s + 1;
            if pos < line_end && matches!(bytes[pos], b' ' | b'\t') {
                pos += 1;
            }
        } else {
            break;
        }
    }
    (pos, depth)
}

/// Matches a fenced-code opener (` ``` ` / `~~~`, optionally inside blockquotes and/or directly
/// after a single list-item marker) on `buf[ls..le]`, returning
/// `(fence_char, fence_len, bq_depth, break_pos, list_indent)` where `break_pos` is the fence char
/// offset for bare non-list fences or `ls.saturating_sub(1)` when an info string or list marker is
/// present (so an earlier unclosed mid-line ` ``` ` never swallows a subsequent fence opener).
fn match_fence_open(buf: &[u8], ls: usize, le: usize) -> Option<(u8, usize, usize, usize, usize)> {
    let (lpos, bq) = strip_blockquote_markers(buf, ls, le, usize::MAX);
    let mut sp = lpos;
    while sp < le && sp - lpos < 3 && buf[sp] == b' ' {
        sp += 1;
    }
    let mut list_indent = 0usize;
    if let Some(&first) = buf.get(sp) {
        let marker_end = if matches!(first, b'-' | b'*' | b'+') {
            Some(sp + 1)
        } else if first.is_ascii_digit() {
            let mut d = sp + 1;
            while d < le && d - sp < 9 && buf[d].is_ascii_digit() {
                d += 1;
            }
            buf.get(d).filter(|&&b| matches!(b, b'.' | b')')).map(|_| d + 1)
        } else {
            None
        };
        if let Some(me) = marker_end {
            let mut after = me;
            while after < le && after - me < 4 && buf[after] == b' ' {
                after += 1;
            }
            if after > me {
                sp = after;
                list_indent = after - lpos;
            }
        }
    }
    let &ch = buf.get(sp)?;
    if !matches!(ch, b'`' | b'~') {
        return None;
    }
    let mut fe = sp + 1;
    while fe < le && buf[fe] == ch {
        fe += 1;
    }
    let flen = fe - sp;
    if flen < 3 || (ch == b'`' && buf[fe..le].contains(&b'`')) {
        return None;
    }
    let brk = if list_indent == 0 && buf[fe..le].iter().copied().all(is_line_blank_space) {
        sp
    } else {
        ls.saturating_sub(1)
    };
    Some((ch, flen, bq, brk, list_indent))
}

/// Linear `O(n)` single-pass masker for fenced (` ``` ` / `~~~`, including blockquoted) and inline
/// backtick code spans (including mid-line multi-backtick spans). Replaces suppressed non-`\n`
/// bytes with `' '` while preserving UTF-8 validity and byte offsets 1:1.
fn mask_fences_and_backticks_in_place(buf: &mut [u8]) {
    if !buf.contains(&b'`') && !buf.contains(&b'~') {
        return;
    }
    let n = buf.len();
    // Pre-index `(start, raw_len, escaped_lead)` backtick runs and paragraph/fence break offsets.
    let mut runs: Vec<(usize, usize, bool)> = Vec::new();
    let mut by_len: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut run_at: HashMap<usize, usize> = HashMap::new();
    let mut breaks: Vec<usize> = Vec::new();
    let mut prev_bq = 0usize;
    let mut ls = 0;
    while ls < n {
        let nl = buf[ls..].iter().position(|&b| b == b'\n').map_or(n, |r| ls + r);
        let (p, bq) = strip_blockquote_markers(buf, ls, nl, usize::MAX);
        if buf[p..nl].iter().copied().all(is_line_blank_space) {
            breaks.push(ls);
            prev_bq = 0;
        } else {
            if bq > prev_bq {
                breaks.push(ls);
            } else if let Some((_, _, _, brk, _)) = match_fence_open(buf, ls, nl) {
                breaks.push(brk);
            }
            prev_bq = bq;
            let mut k = p;
            while k < nl {
                let Some(rel) = buf[k..nl].iter().position(|&b| b == b'`') else {
                    break;
                };
                let at = k + rel;
                let mut bs = at;
                while bs > p && buf[bs - 1] == b'\\' {
                    bs -= 1;
                }
                let mut te = at + 1;
                while te < nl && buf[te] == b'`' {
                    te += 1;
                }
                let ri = runs.len();
                let rl = te - at;
                runs.push((at, rl, (at - bs) % 2 == 1));
                run_at.insert(at, ri);
                by_len.entry(rl).or_default().push(ri);
                k = te;
            }
        }
        ls = if nl < n { nl + 1 } else { n };
    }

    let mut cursors: HashMap<usize, usize> = HashMap::with_capacity(by_len.len());
    let mut i = 0;
    let mut bol = true;
    let mut bi = 0usize;
    while i < n {
        if bol {
            let nl = buf[i..].iter().position(|&b| b == b'\n').map_or(n, |r| i + r);
            if let Some((ch, flen, bq, _, list_indent)) = match_fence_open(buf, i, nl) {
                let mut sc = if nl < n { nl + 1 } else { n };
                let mut end = n;
                while sc < n {
                    let cnl = buf[sc..].iter().position(|&b| b == b'\n').map_or(n, |r| sc + r);
                    let (cp, got_bq) = strip_blockquote_markers(buf, sc, cnl, bq);
                    if got_bq < bq {
                        end = sc;
                        break;
                    }
                    let mut cs = cp;
                    let mut col = 0usize;
                    while cs < cnl && col < list_indent + 3 {
                        if buf[cs] == b' ' {
                            col += 1;
                            cs += 1;
                        } else if list_indent > 0 && buf[cs] == b'\t' {
                            col += 4 - (col % 4);
                            cs += 1;
                        } else {
                            break;
                        }
                    }
                    if list_indent > 0
                        && col < list_indent
                        && !buf[cs..cnl].iter().copied().all(is_line_blank_space)
                    {
                        end = sc;
                        break;
                    }
                    let mut ce = cs;
                    while ce < cnl && buf[ce] == ch {
                        ce += 1;
                    }
                    if col <= list_indent + 3
                        && ce - cs >= flen
                        && buf[ce..cnl].iter().copied().all(is_line_blank_space)
                    {
                        end = if cnl < n { cnl + 1 } else { n };
                        break;
                    }
                    sc = if cnl < n { cnl + 1 } else { n };
                }
                mask_range_keep_newlines(buf, i..end);
                i = end;
                continue;
            }
        }
        if buf[i] == b'`' {
            if let Some(&ri) = run_at.get(&i) {
                let (st, rl, esc) = runs[ri];
                let (os, ol) = if esc { (st + 1, rl - 1) } else { (st, rl) };
                if ol > 0 {
                    if let Some(list) = by_len.get(&ol) {
                        let c = cursors.entry(ol).or_insert(0);
                        while *c < list.len() && list[*c] <= ri {
                            *c += 1;
                        }
                        if let Some(&ci) = list.get(*c) {
                            let cs = runs[ci].0;
                            while bi < breaks.len() && breaks[bi] <= os {
                                bi += 1;
                            }
                            if bi >= breaks.len() || breaks[bi] >= cs {
                                *c += 1;
                                mask_range_keep_newlines(buf, os..cs + ol);
                                i = cs + ol;
                                bol = false;
                                continue;
                            }
                        }
                    }
                }
                i = st + rl;
                bol = false;
                continue;
            }
        }
        bol = buf[i] == b'\n';
        i += 1;
    }
}

struct OpenTagMemo {
    no_gt_from: usize,
    no_dquote_from: usize,
    no_squote_from: usize,
    /// Quote-open offsets entered from `Space`/`BeforeVal` whose suffix failed to close an open
    /// tag. Because parsing after entering a quote depends strictly on `bytes[quote_pos..]` and
    /// succeeding calls advance the caller past `open_end`, each quote is scanned at most once.
    failed_quotes: HashSet<usize>,
}

impl Default for OpenTagMemo {
    fn default() -> Self {
        Self {
            no_gt_from: usize::MAX,
            no_dquote_from: usize::MAX,
            no_squote_from: usize::MAX,
            failed_quotes: HashSet::new(),
        }
    }
}

impl OpenTagMemo {
    fn skip_quoted(
        &mut self,
        bytes: &[u8],
        quote: u8,
        quote_pos: usize,
        visited: &mut Vec<usize>,
    ) -> Option<usize> {
        if self.failed_quotes.contains(&quote_pos) {
            return None;
        }
        let q_start = quote_pos + 1;
        let limit = if quote == b'"' { &mut self.no_dquote_from } else { &mut self.no_squote_from };
        if q_start >= *limit {
            return None;
        }
        visited.push(quote_pos);
        if let Some(rel) = bytes[q_start..].iter().position(|&b| b == quote) {
            Some(q_start + rel + 1)
        } else {
            *limit = q_start;
            None
        }
    }
}

#[derive(Clone, Copy)]
enum HtmlAttrState {
    Space,
    Name,
    AfterName,
    BeforeVal,
    Unquoted,
    SelfClose,
}

/// Parses `<code|pre|script|html-inline|html-widget ...>` or `<tag .../>` at `pos`, handling
/// case-insensitive names, strict tag-name boundaries, and quoted `>`/`<` inside attributes.
fn parse_suppressed_open_tag(
    bytes: &[u8],
    pos: usize,
    memo: &mut OpenTagMemo,
) -> Option<(usize, usize, bool)> {
    if bytes.get(pos) != Some(&b'<') {
        return None;
    }
    let mut matched = None;
    for (idx, tag) in SUPPRESSED_HTML_TAGS.iter().enumerate() {
        let after = pos + 1 + tag.len();
        if after >= bytes.len() || !bytes[pos + 1..after].eq_ignore_ascii_case(tag) {
            continue;
        }
        match bytes[after] {
            b'>' => return Some((idx, after + 1, false)),
            b'/' => return (bytes.get(after + 1) == Some(&b'>')).then_some((idx, after + 2, true)),
            b if is_html_space(b) => {
                matched = Some((idx, after + 1));
                break;
            }
            _ => continue,
        }
    }
    let (tag_idx, j) = matched?;
    if j >= memo.no_gt_from {
        return None;
    }
    let mut visited = Vec::new();
    let res = scan_open_tag_attrs(bytes, j, memo, &mut visited);
    if res.is_none() && !visited.is_empty() {
        memo.failed_quotes.extend(visited);
    }
    res.map(|(open_end, self_closing)| (tag_idx, open_end, self_closing))
}

fn scan_open_tag_attrs(
    bytes: &[u8],
    mut j: usize,
    memo: &mut OpenTagMemo,
    visited: &mut Vec<usize>,
) -> Option<(usize, bool)> {
    let mut unquoted_from = j;
    let mut state = HtmlAttrState::Space;
    while j < bytes.len() {
        let c = bytes[j];
        match state {
            HtmlAttrState::Space => match c {
                b'>' => return Some((j + 1, false)),
                b'/' => {
                    state = HtmlAttrState::SelfClose;
                    j += 1;
                }
                b'<' => return None,
                b'"' | b'\'' => {
                    j = memo.skip_quoted(bytes, c, j, visited)?;
                    unquoted_from = j;
                    if j >= memo.no_gt_from {
                        return None;
                    }
                }
                b if is_html_space(b) => j += 1,
                _ => {
                    state = HtmlAttrState::Name;
                    j += 1;
                }
            },
            HtmlAttrState::Name => match c {
                b'>' => return Some((j + 1, false)),
                b'=' => {
                    state = HtmlAttrState::BeforeVal;
                    j += 1;
                }
                b'/' => {
                    state = HtmlAttrState::SelfClose;
                    j += 1;
                }
                b'<' => return None,
                b if is_html_space(b) => {
                    state = HtmlAttrState::AfterName;
                    j += 1;
                }
                _ => j += 1,
            },
            HtmlAttrState::AfterName => match c {
                b'>' => return Some((j + 1, false)),
                b'=' => {
                    state = HtmlAttrState::BeforeVal;
                    j += 1;
                }
                b'/' => {
                    state = HtmlAttrState::SelfClose;
                    j += 1;
                }
                b'<' => return None,
                b if is_html_space(b) => j += 1,
                _ => {
                    state = HtmlAttrState::Name;
                    j += 1;
                }
            },
            HtmlAttrState::BeforeVal => match c {
                b'>' => return Some((j + 1, false)),
                b'<' => return None,
                b'"' | b'\'' => {
                    j = memo.skip_quoted(bytes, c, j, visited)?;
                    unquoted_from = j;
                    state = HtmlAttrState::Space;
                    if j >= memo.no_gt_from {
                        return None;
                    }
                }
                b if is_html_space(b) => j += 1,
                _ => {
                    state = HtmlAttrState::Unquoted;
                    j += 1;
                }
            },
            HtmlAttrState::Unquoted => match c {
                b'>' => return Some((j + 1, false)),
                b'<' => return None,
                b if is_html_space(b) => {
                    state = HtmlAttrState::Space;
                    j += 1;
                }
                _ => j += 1,
            },
            HtmlAttrState::SelfClose => {
                return (c == b'>').then_some((j + 1, true));
            }
        }
    }
    memo.no_gt_from = memo.no_gt_from.min(unquoted_from);
    None
}

fn parse_suppressed_close_tag(bytes: &[u8], pos: usize, tag: &[u8]) -> Option<usize> {
    if bytes.get(pos) != Some(&b'<') || bytes.get(pos + 1) != Some(&b'/') {
        return None;
    }
    let mut j = pos + 2;
    while j < bytes.len() && is_html_space(bytes[j]) {
        j += 1;
    }
    let name_end = j.checked_add(tag.len())?;
    if name_end >= bytes.len() || !bytes[j..name_end].eq_ignore_ascii_case(tag) {
        return None;
    }
    j = name_end;
    while j < bytes.len() && is_html_space(bytes[j]) {
        j += 1;
    }
    (bytes.get(j) == Some(&b'>')).then_some(j + 1)
}

#[derive(Default)]
struct ScriptCloseScanner {
    exhausted: bool,
    cached: Option<(usize, usize)>,
}

impl ScriptCloseScanner {
    fn find_close_end(&mut self, bytes: &[u8], open_end: usize) -> Option<usize> {
        if self.exhausted {
            return None;
        }
        if let Some((cs, ce)) = self.cached {
            if cs >= open_end {
                return Some(ce);
            }
        }
        let mut p = self.cached.map_or(open_end, |(_, ce)| ce.max(open_end));
        let script_tag = SUPPRESSED_HTML_TAGS[SCRIPT_TAG_IDX];
        while p + 2 < bytes.len() {
            let Some(rel) = bytes[p..].iter().position(|&b| b == b'<') else {
                break;
            };
            let at = p + rel;
            if let Some(ce) = parse_suppressed_close_tag(bytes, at, script_tag) {
                self.cached = Some((at, ce));
                return Some(ce);
            }
            p = at + 1;
        }
        self.exhausted = true;
        self.cached = None;
        None
    }
}

fn build_nesting_close_map(bytes: &[u8], tag_idx: usize, start: usize) -> HashMap<usize, usize> {
    let tag = SUPPRESSED_HTML_TAGS[tag_idx];
    let mut map = HashMap::new();
    let mut stack = Vec::new();
    let mut memo = OpenTagMemo::default();
    let mut script = ScriptCloseScanner::default();
    let mut p = start;
    while p < bytes.len() {
        let Some(rel) = bytes[p..].iter().position(|&b| b == b'<') else {
            break;
        };
        let at = p + rel;
        if let Some(ce) = parse_suppressed_close_tag(bytes, at, tag) {
            if let Some(open_at) = stack.pop() {
                map.insert(open_at, ce);
            }
            p = ce;
            continue;
        }
        if let Some((kind, open_end, self_closing)) = parse_suppressed_open_tag(bytes, at, &mut memo)
        {
            if kind == tag_idx && !self_closing {
                stack.push(at);
            } else if kind == SCRIPT_TAG_IDX && !self_closing {
                if let Some(ce) = script.find_close_end(bytes, open_end) {
                    p = ce;
                    continue;
                }
            }
            p = open_end;
            continue;
        }
        p = at + 1;
    }
    map
}

/// Linear `O(n)` masker for closed/self-closing `<code>`, `<pre>`, `<script>`, `<html-inline>`,
/// and `<html-widget>` elements (supporting nesting, blank lines, quoted `>` attributes, and
/// leaving unclosed elements intact so trailing valid `@mentions` are never swallowed).
fn mask_suppressed_html_in_place(buf: &mut [u8]) {
    if !buf.contains(&b'<') {
        return;
    }
    let mut close_maps: [Option<HashMap<usize, usize>>; 5] = Default::default();
    let mut memo = OpenTagMemo::default();
    let mut script = ScriptCloseScanner::default();
    let mut i = 0;
    while i < buf.len() {
        let Some(rel) = buf[i..].iter().position(|&b| b == b'<') else {
            break;
        };
        let at = i + rel;
        if let Some((kind, open_end, self_closing)) = parse_suppressed_open_tag(buf, at, &mut memo)
        {
            let close_end = if self_closing {
                Some(open_end)
            } else if kind == SCRIPT_TAG_IDX {
                script.find_close_end(buf, open_end)
            } else {
                close_maps[kind]
                    .get_or_insert_with(|| build_nesting_close_map(buf, kind, at))
                    .get(&at)
                    .copied()
            };
            if let Some(end) = close_end {
                mask_range_keep_newlines(buf, at..end);
                i = end;
                continue;
            }
            i = open_end;
            continue;
        }
        i = at + 1;
    }
}

/// Masks CommonMark inline code spans, fenced/indented code blocks (including tilde, blockquoted,
/// list-nested, and unclosed fences), autolinks, and closed HTML `<code>`, `<pre>`, `<script>`,
/// `<html-inline>`, and `<html-widget>` blocks in linear `O(n)` time before `@mention` scanning.
///
/// Uses an intentional two-phase Markdown-then-HTML pass (matching the UI scanners) so
/// backtick-quoted HTML tags stay inert; consequently, an unclosed Markdown fence nested inside a
/// raw `<pre>` still masks to EOF, and HTML comments (`<!-- ... -->`) are not stripped.
pub(crate) fn strip_markdown_code(text: &str) -> String {
    use pulldown_cmark::{CodeBlockKind, Event, LinkType, Parser, Tag};
    let raw = text.as_bytes();
    let has_md_or_html = raw.contains(&b'`') || raw.contains(&b'~') || raw.contains(&b'<');
    let has_indent = raw.contains(&b'\t') || raw.windows(4).any(|w| w == b"    ");
    if !has_md_or_html && !has_indent {
        return text.to_string();
    }
    let mut buf = raw.to_vec();
    mask_fences_and_backticks_in_place(&mut buf);
    let mut fenced_ranges: Vec<Range<usize>> = Vec::new();
    let mut autolink_and_indent_ranges: Vec<Range<usize>> = Vec::new();
    for (ev, range) in Parser::new(text).into_offset_iter() {
        match ev {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))) => {
                // Only apply if the fence opener was not already consumed as the closer of an
                // inline multi-backtick span (`hi ```\n@carol\n```\n@dave`).
                let opener_intact = buf
                    .get(range.clone())
                    .and_then(|s| s.iter().copied().find(|&b| !matches!(b, b' ' | b'\t' | b'>')))
                    .is_some_and(|b| matches!(b, b'`' | b'~'));
                if opener_intact {
                    fenced_ranges.push(range);
                }
            }
            Event::Start(Tag::Link {
                link_type: LinkType::Autolink | LinkType::Email,
                ..
            })
            | Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)) => {
                autolink_and_indent_ranges.push(range);
            }
            _ => {}
        }
    }
    for range in fenced_ranges {
        mask_range_keep_newlines(&mut buf, range);
    }
    mask_suppressed_html_in_place(&mut buf);
    for range in autolink_and_indent_ranges {
        mask_range_keep_newlines(&mut buf, range);
    }
    String::from_utf8(buf)
        .unwrap_or_else(|e| String::from_utf8_lossy(&e.into_bytes()).into_owned())
}

#[inline]
pub(crate) fn is_blocked_mention_lead(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'.' | b'_' | b'%' | b'+' | b'/' | b'=' | b':' | b'&' | b'?' | b'#' | b'@' | b'\\' | b'-'
        )
}

#[inline]
fn is_url_token_delim(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'\x0b' | b'<' | b'>' | b'"' | b'\'' | b'`')
}

fn first_url_prefix_end(token: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < token.len() {
        if i + 7 <= token.len() && token[i..i + 7].eq_ignore_ascii_case(b"mailto:") {
            return Some(i + 7);
        }
        if i + 4 <= token.len() && token[i..i + 4].eq_ignore_ascii_case(b"www.") {
            return Some(i + 4);
        }
        if i + 3 <= token.len() && &token[i..i + 3] == b"://" {
            let mut s = i;
            while s > 0
                && (token[s - 1].is_ascii_alphanumeric()
                    || matches!(token[s - 1], b'+' | b'.' | b'-'))
            {
                s -= 1;
            }
            if token[s..i].iter().any(u8::is_ascii_alphabetic) {
                return Some(i + 3);
            }
        }
        i += 1;
    }
    None
}

/// Linear `O(n)` URL-prefix check across consecutive `@` candidates using a cached token span.
pub(crate) fn is_inside_url_span(
    bytes: &[u8],
    at_start: usize,
    cache: &mut (usize, usize, Option<usize>),
) -> bool {
    if at_start < cache.0 || at_start >= cache.1 {
        let mut s = at_start;
        while s > 0 && !is_url_token_delim(bytes[s - 1]) {
            s -= 1;
        }
        let mut e = at_start + 1;
        while e < bytes.len() && !is_url_token_delim(bytes[e]) {
            e += 1;
        }
        let rel = first_url_prefix_end(&bytes[s..e]).map(|end| s + end);
        *cache = (s, e, rel);
    }
    cache.2.is_some_and(|prefix_end| prefix_end <= at_start)
}

