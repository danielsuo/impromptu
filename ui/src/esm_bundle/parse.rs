//! ES2022 lexer, top-level ESM declaration parser, and mutation scanner for
//! [`super`] coarse chunk packing.

use super::BundleError;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TokKind {
    Ident,
    PrivateIdent,
    Num,
    Str,
    Tpl,
    TplHead,
    TplMid,
    TplEnd,
    Regex,
    Punct,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Token {
    pub(super) kind: TokKind,
    start: usize,
    end: usize,
    pub(super) nl_before: bool,
}

impl Token {
    pub(super) fn text<'a>(&self, src: &'a str) -> &'a str {
        &src[self.start..self.end]
    }

    fn is_ident(&self, src: &str, kw: &str) -> bool {
        self.kind == TokKind::Ident && self.text(src) == kw
    }

    fn is_punct(&self, src: &str, p: &str) -> bool {
        self.kind == TokKind::Punct && self.text(src) == p
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BraceKind {
    Block,
    Expr,
}

fn is_js_newline(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_js_horiz_ws(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t'
            | '\x0b' | '\x0c' | '\u{00a0}' | '\u{feff}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
            | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

fn is_ascii_id_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

pub(super) fn is_ascii_id_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn is_regex_prev_kw(kw: &str) -> bool {
    matches!(
        kw,
        "return"
            | "throw" | "case" | "default" | "delete" | "void" | "typeof"
            | "in" | "instanceof" | "new" | "yield" | "await" | "of"
            | "else" | "do"
    )
}

fn is_expr_brace_prev_kw(kw: &str) -> bool {
    matches!(
        kw,
        "return"
            | "throw" | "case" | "default" | "delete" | "void" | "typeof"
            | "in" | "instanceof" | "new" | "yield" | "await" | "of"
    )
}

fn is_regex_prev_punct(p: &str) -> bool {
    matches!(
        p,
        "(" | "["
            | "{" | "," | ";" | ":" | "?" | "="
            | "+=" | "-=" | "*=" | "/=" | "%=" | "**="
            | "<<=" | ">>=" | ">>>=" | "&=" | "^=" | "|="
            | "&&=" | "||=" | "??=" | "==" | "!=" | "==="
            | "!==" | "<" | "<=" | ">" | ">=" | "+"
            | "-" | "*" | "/" | "%" | "**" | "<<"
            | ">>" | ">>>" | "&" | "|" | "^" | "!"
            | "~" | "&&" | "||" | "??" | "=>" | "..."
    )
}

fn is_assign_op(p: &str) -> bool {
    matches!(
        p,
        "=" | "+="
            | "-=" | "*=" | "/=" | "%=" | "**=" | "<<="
            | ">>=" | ">>>=" | "&=" | "^=" | "|=" | "&&="
            | "||=" | "??="
    )
}

fn is_reserved_word(s: &str) -> bool {
    matches!(
        s,
        "await"
            | "break" | "case" | "catch" | "class" | "const" | "continue"
            | "debugger" | "default" | "delete" | "do" | "else" | "enum"
            | "export" | "extends" | "false" | "finally" | "for" | "function"
            | "if" | "import" | "in" | "instanceof" | "new" | "null"
            | "return" | "super" | "switch" | "this" | "throw" | "true"
            | "try" | "typeof" | "var" | "void" | "while" | "with"
            | "yield" | "let" | "static" | "implements" | "interface" | "package"
            | "private" | "protected" | "public"
    )
}

fn is_valid_binding_ident(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && is_ascii_id_start(bytes[0])
        && bytes[1..].iter().copied().all(is_ascii_id_cont)
        && !is_reserved_word(s)
        && s != "eval"
        && s != "arguments"
}

fn is_valid_export_ident(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && is_ascii_id_start(bytes[0])
        && bytes[1..].iter().copied().all(is_ascii_id_cont)
}

pub(super) fn is_clean_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !seg.starts_with('.')
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Resolves a relative POSIX module specifier against a logical module path.
pub(crate) fn resolve_relative_posix(base_path: &str, rel: &str) -> Option<String> {
    if !rel.starts_with("./") && !rel.starts_with("../") {
        return None;
    }
    let dir = base_path.rsplit_once('/').map_or("", |(d, _)| d);
    let mut stack: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            s if is_clean_segment(s) => stack.push(s),
            _ => return None,
        }
    }
    (!stack.is_empty()).then(|| stack.join("/"))
}

/// Computes a `./` or `../` POSIX relative specifier from `from_file` to `to_file`.
pub(crate) fn relative_posix(from_file: &str, to_file: &str) -> String {
    let from_dir = from_file.rsplit_once('/').map_or("", |(d, _)| d);
    let from_parts: Vec<&str> = from_dir.split('/').filter(|s| !s.is_empty()).collect();
    let to_parts: Vec<&str> = to_file.split('/').filter(|s| !s.is_empty()).collect();
    let mut common = 0usize;
    while common < from_parts.len()
        && common + 1 < to_parts.len()
        && from_parts[common] == to_parts[common]
    {
        common += 1;
    }
    let mut out = vec![".."; from_parts.len() - common];
    for part in &to_parts[common..] {
        out.push(part);
    }
    if out.first().copied() == Some("..") {
        out.join("/")
    } else {
        format!("./{}", out.join("/"))
    }
}

fn next_char_len(src: &str, i: usize) -> usize {
    src[i..].chars().next().map_or(0, char::len_utf8)
}

fn scan_string(src: &str, start: usize, quote: u8) -> Result<usize, &'static str> {
    let b = src.as_bytes();
    let mut i = start + 1;
    while i < b.len() {
        let c = b[i];
        if c == b'\\' {
            i += 1;
            if i >= b.len() {
                return Err("unterminated string escape");
            }
            if b[i] == b'\r' && i + 1 < b.len() && b[i + 1] == b'\n' {
                i += 2;
            } else {
                i += next_char_len(src, i);
            }
        } else if c == quote {
            return Ok(i + 1);
        } else if c == b'\n' || c == b'\r' {
            return Err("unterminated string literal");
        } else if c < 0x80 {
            i += 1;
        } else {
            i += next_char_len(src, i);
        }
    }
    Err("unterminated string literal")
}

fn scan_template(src: &str, mut i: usize) -> Result<(usize, bool), &'static str> {
    let b = src.as_bytes();
    while i < b.len() {
        let c = b[i];
        if c == b'\\' {
            i += 1;
            if i >= b.len() {
                return Err("unterminated template escape");
            }
            i += next_char_len(src, i);
        } else if c == b'`' {
            return Ok((i + 1, false));
        } else if c == b'$' && i + 1 < b.len() && b[i + 1] == b'{' {
            return Ok((i + 2, true));
        } else if c < 0x80 {
            i += 1;
        } else {
            i += next_char_len(src, i);
        }
    }
    Err("unterminated template literal")
}

fn scan_regex(src: &str, start: usize) -> Result<usize, &'static str> {
    let b = src.as_bytes();
    let mut i = start + 1;
    let mut in_class = false;
    while i < b.len() {
        let c = b[i];
        if c == b'\\' {
            i += 1;
            if i >= b.len() {
                return Err("unterminated regex escape");
            }
            let ch = src[i..].chars().next().ok_or("unterminated regex escape")?;
            if is_js_newline(ch) {
                return Err("newline in regex literal");
            }
            i += ch.len_utf8();
        } else if c == b'[' {
            in_class = true;
            i += 1;
        } else if c == b']' {
            in_class = false;
            i += 1;
        } else if c == b'/' && !in_class {
            i += 1;
            while i < b.len() && is_ascii_id_cont(b[i]) {
                if b[i] == b'v' {
                    return Err("unsupported regex v flag");
                }
                i += 1;
            }
            return Ok(i);
        } else if c < 0x80 {
            if c == b'\n' || c == b'\r' {
                return Err("unterminated regex literal");
            }
            i += 1;
        } else {
            let ch = src[i..].chars().next().ok_or("unterminated regex literal")?;
            if is_js_newline(ch) {
                return Err("unterminated regex literal");
            }
            i += ch.len_utf8();
        }
    }
    Err("unterminated regex literal")
}

fn scan_number(src: &str, start: usize) -> usize {
    let b = src.as_bytes();
    let is_hex = start + 1 < b.len() && b[start] == b'0' && matches!(b[start + 1], b'x' | b'X');
    let mut i = start + 1;
    let mut seen_dot = b[start] == b'.';
    while i < b.len() {
        let c = b[i];
        if !is_hex && matches!(c, b'e' | b'E') && i + 1 < b.len() && matches!(b[i + 1], b'+' | b'-')
        {
            i += 2;
        } else if c == b'.' && !seen_dot && !is_hex {
            seen_dot = true;
            i += 1;
        } else if c.is_ascii_alphanumeric() || c == b'_' {
            i += 1;
        } else {
            break;
        }
    }
    i
}

fn match_punct(rest: &[u8]) -> Option<usize> {
    if rest.len() >= 4 && &rest[..4] == b">>>=" {
        return Some(4);
    }
    if rest.len() >= 3
        && matches!(
            &rest[..3],
            b"===" | b"!==" | b">>>" | b"<<=" | b">>=" | b"**=" | b"&&=" | b"||=" | b"??=" | b"..."
        )
    {
        return Some(3);
    }
    if rest.len() >= 2 {
        if &rest[..2] == b"?." && !(rest.len() >= 3 && rest[2].is_ascii_digit()) {
            return Some(2);
        }
        if matches!(
            &rest[..2],
            b"=>"
                | b"=="
                | b"!="
                | b"<="
                | b">="
                | b"<<"
                | b">>"
                | b"**"
                | b"&&"
                | b"||"
                | b"??"
                | b"++"
                | b"--"
                | b"+="
                | b"-="
                | b"*="
                | b"/="
                | b"%="
                | b"&="
                | b"|="
                | b"^="
        ) {
            return Some(2);
        }
    }
    let c = *rest.first()?;
    matches!(
        c,
        b'(' | b')'
            | b'[' | b']' | b'{' | b'}' | b',' | b';'
            | b':' | b'.' | b'?' | b'=' | b'<' | b'>'
            | b'+' | b'-' | b'*' | b'/' | b'%' | b'&'
            | b'|' | b'^' | b'!' | b'~'
    )
    .then_some(1)
}

fn tokenize(module: &str, src: &str) -> Result<Vec<Token>, BundleError> {
    let b = src.as_bytes();
    let mut i = if src.starts_with('\u{feff}') { 3 } else { 0 };
    if b[i..].starts_with(b"#!") {
        return Err(BundleError::new(module, "unsupported hashbang"));
    }
    let mut toks = Vec::with_capacity(src.len() / 6 + 16);
    let mut tpl_braces: Vec<usize> = Vec::new();
    let mut brace_stack: Vec<BraceKind> = Vec::new();
    let mut cond_parens: Vec<bool> = Vec::new();
    let mut bracket_depth: usize = 0;
    let mut prev_kind: Option<TokKind> = None;
    let mut prev_text: &str = "";
    let mut after_prop_dot = false;
    let mut can_regex = true;
    let mut nl = false;

    while i < b.len() {
        let c = b[i];
        if matches!(c, b' ' | b'\t' | b'\x0b' | b'\x0c') {
            i += 1;
            continue;
        }
        if c == b'\n' || c == b'\r' {
            nl = true;
            i += 1;
            continue;
        }
        if c >= 0x80 {
            let ch = src[i..]
                .chars()
                .next()
                .ok_or_else(|| BundleError::new(module, "invalid utf-8"))?;
            if is_js_newline(ch) {
                nl = true;
                i += ch.len_utf8();
                continue;
            }
            if is_js_horiz_ws(ch) {
                i += ch.len_utf8();
                continue;
            }
            return Err(BundleError::new(module, "unsupported non-ASCII token"));
        }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
            i += 2;
            while i < b.len() {
                if b[i] == b'\n' || b[i] == b'\r' {
                    break;
                }
                if b[i] < 0x80 {
                    i += 1;
                } else {
                    let ch = src[i..]
                        .chars()
                        .next()
                        .ok_or_else(|| BundleError::new(module, "invalid utf-8"))?;
                    if is_js_newline(ch) {
                        break;
                    }
                    i += ch.len_utf8();
                }
            }
            continue;
        }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            let Some(rel_end) = src[i + 2..].find("*/") else {
                return Err(BundleError::new(module, "unterminated block comment"));
            };
            let body = &src[i + 2..i + 2 + rel_end];
            if body.chars().any(is_js_newline) {
                nl = true;
            }
            i += 2 + rel_end + 2;
            continue;
        }

        let start = i;
        let (kind, end) = if c == b'\'' || c == b'"' {
            (
                TokKind::Str,
                scan_string(src, i, c).map_err(|r| BundleError::new(module, r))?,
            )
        } else if c == b'`' {
            let (e, has_expr) =
                scan_template(src, i + 1).map_err(|r| BundleError::new(module, r))?;
            if has_expr {
                tpl_braces.push(0);
                (TokKind::TplHead, e)
            } else {
                (TokKind::Tpl, e)
            }
        } else if c == b'}' && tpl_braces.last().copied() == Some(0) {
            tpl_braces.pop();
            let (e, has_expr) =
                scan_template(src, i + 1).map_err(|r| BundleError::new(module, r))?;
            if has_expr {
                tpl_braces.push(0);
                (TokKind::TplMid, e)
            } else {
                (TokKind::TplEnd, e)
            }
        } else if c == b'/' && can_regex {
            (
                TokKind::Regex,
                scan_regex(src, i).map_err(|r| BundleError::new(module, r))?,
            )
        } else if c.is_ascii_digit() || (c == b'.' && i + 1 < b.len() && b[i + 1].is_ascii_digit())
        {
            (TokKind::Num, scan_number(src, i))
        } else if c == b'#' && i + 1 < b.len() && is_ascii_id_start(b[i + 1]) {
            let mut j = i + 2;
            while j < b.len() && is_ascii_id_cont(b[j]) {
                j += 1;
            }
            if j < b.len() && b[j] == b'\\' {
                return Err(BundleError::new(module, "unsupported identifier escape"));
            }
            (TokKind::PrivateIdent, j)
        } else if is_ascii_id_start(c) {
            let mut j = i + 1;
            while j < b.len() && is_ascii_id_cont(b[j]) {
                j += 1;
            }
            if j < b.len() && b[j] == b'\\' {
                return Err(BundleError::new(module, "unsupported identifier escape"));
            }
            (TokKind::Ident, j)
        } else if let Some(plen) = match_punct(&b[i..]) {
            (TokKind::Punct, i + plen)
        } else {
            return Err(BundleError::new(
                module,
                format!("unsupported token byte 0x{c:02x}"),
            ));
        };

        let text = &src[start..end];
        let was_can_regex = can_regex;
        let mut next_can_regex = match kind {
            TokKind::TplHead | TokKind::TplMid => true,
            TokKind::Ident => {
                let is_prop = prev_kind == Some(TokKind::Punct) && matches!(prev_text, "." | "?.");
                !is_prop && is_regex_prev_kw(text)
            }
            TokKind::Punct => match text {
                "++" | "--" => was_can_regex || nl,
                _ => is_regex_prev_punct(text),
            },
            _ => false,
        };

        if kind == TokKind::Punct {
            match text {
                "(" => {
                    let is_cond = prev_kind == Some(TokKind::Ident)
                        && !after_prop_dot
                        && matches!(prev_text, "if" | "while" | "for" | "with");
                    cond_parens.push(is_cond);
                }
                ")" => {
                    let Some(is_cond) = cond_parens.pop() else {
                        return Err(BundleError::new(module, "unbalanced ')'"));
                    };
                    next_can_regex = is_cond;
                }
                "[" => bracket_depth += 1,
                "]" => {
                    if bracket_depth == 0 {
                        return Err(BundleError::new(module, "unbalanced ']'"));
                    }
                    bracket_depth -= 1;
                }
                "{" => {
                    let is_expr = match prev_kind {
                        Some(TokKind::TplHead | TokKind::TplMid) => true,
                        Some(TokKind::Ident) => !after_prop_dot && is_expr_brace_prev_kw(prev_text),
                        Some(TokKind::Punct) => {
                            is_regex_prev_punct(prev_text)
                                && !matches!(prev_text, "{" | ";" | "=>")
                        }
                        _ => false,
                    };
                    brace_stack.push(if is_expr {
                        BraceKind::Expr
                    } else {
                        BraceKind::Block
                    });
                    if let Some(top) = tpl_braces.last_mut() {
                        *top += 1;
                    }
                }
                "}" => {
                    let Some(bk) = brace_stack.pop() else {
                        return Err(BundleError::new(module, "unbalanced '}'"));
                    };
                    if let Some(top) = tpl_braces.last_mut() {
                        if *top == 0 {
                            return Err(BundleError::new(module, "unbalanced template '}'"));
                        }
                        *top -= 1;
                    }
                    next_can_regex = bk == BraceKind::Block;
                }
                _ => {}
            }
        }

        after_prop_dot = matches!(kind, TokKind::Ident | TokKind::PrivateIdent)
            && prev_kind == Some(TokKind::Punct)
            && matches!(prev_text, "." | "?.");
        toks.push(Token {
            kind,
            start,
            end,
            nl_before: nl,
        });
        prev_kind = Some(kind);
        prev_text = text;
        can_regex = next_can_regex;
        nl = false;
        i = end;
    }

    if !tpl_braces.is_empty()
        || !brace_stack.is_empty()
        || !cond_parens.is_empty()
        || bracket_depth != 0
    {
        return Err(BundleError::new(module, "unclosed delimiter"));
    }
    Ok(toks)
}

fn parse_specifier_literal(module: &str, raw: &str) -> Result<String, BundleError> {
    if raw.len() < 2 {
        return Err(BundleError::new(module, "invalid module specifier"));
    }
    let inner = &raw[1..raw.len() - 1];
    if inner.is_empty()
        || inner.contains('\\')
        || inner.contains('\r')
        || inner.contains('\n')
        || inner.contains('\0')
    {
        return Err(BundleError::new(module, "unsupported module specifier"));
    }
    Ok(inner.to_string())
}

pub(super) fn js_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ImportKind {
    Named(String),
    Namespace,
}

#[derive(Debug, Clone)]
pub(super) struct ImportBinding {
    pub(super) local: String,
    pub(super) spec: String,
    pub(super) kind: ImportKind,
}

#[derive(Debug, Clone)]
pub(super) enum ExportItem {
    Local {
        export_name: String,
        local_name: String,
    },
    Reexport {
        export_name: String,
        spec: String,
        remote_name: String,
    },
    ReexportNs {
        export_name: String,
        spec: String,
    },
    Star {
        spec: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclKind {
    Const,
    Let,
    Var,
    Function,
    Class,
}

#[derive(Debug, Clone)]
pub(super) struct TopDecl {
    kind: DeclKind,
    pub(super) hoisted: bool,
    decl_toks: Vec<usize>,
    /// Token index immediately after the declaration (where publish runs).
    pub(super) publish_after: Vec<usize>,
}

#[derive(Debug, Clone)]
pub(super) enum DynImportArg {
    Literal(String),
    Expr { start: usize, end: usize },
}

#[derive(Debug, Clone)]
pub(super) struct DynImport {
    /// Index of `import` token.
    pub(super) start: usize,
    /// Index immediately after closing `)` token.
    pub(super) end: usize,
    pub(super) arg: DynImportArg,
}

#[derive(Debug, Clone)]
pub(super) enum DefaultAnonKind {
    Function { prefix: &'static str },
    Class,
    Expr,
}

#[derive(Debug, Clone)]
pub(super) struct DefaultAnon {
    /// Token range `[start, end)` replaced with declaration header using synthetic name.
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) kind: DefaultAnonKind,
}

#[derive(Debug, Clone)]
pub(super) struct ParsedModule {
    pub(super) path: String,
    pub(super) src: String,
    pub(super) toks: Vec<Token>,
    /// Static dependency specifiers in exact first-seen source order.
    pub(super) deps: Vec<String>,
    pub(super) imports: Vec<ImportBinding>,
    pub(super) import_by_local: HashMap<String, usize>,
    pub(super) exports: Vec<ExportItem>,
    pub(super) decls: BTreeMap<String, TopDecl>,
    /// Token ranges `[start, end)` to drop (static imports, `export` keywords, `export {...}`).
    pub(super) drop_ranges: Vec<(usize, usize)>,
    pub(super) default_anon: Option<DefaultAnon>,
    /// Token indices of `import` in `import.meta` (spans 3 tokens).
    pub(super) import_metas: Vec<usize>,
    pub(super) dyn_imports: Vec<DynImport>,
    /// Present if this module contains strictly one `export * from '<spec>'` and nothing else.
    pub(super) pure_star_facade: Option<String>,
}

pub(super) const ANON_DEFAULT_KEY: &str = "\0default";

pub(super) fn is_after_dot(src: &str, toks: &[Token], idx: usize) -> bool {
    idx > 0
        && toks[idx - 1].kind == TokKind::Punct
        && matches!(toks[idx - 1].text(src), "." | "?.")
}

fn step_depth(src: &str, tok: &Token, depth: &mut usize) {
    match tok.kind {
        TokKind::TplHead => *depth += 1,
        TokKind::TplEnd => *depth = depth.saturating_sub(1),
        TokKind::Punct => match tok.text(src) {
            "(" | "[" | "{" => *depth += 1,
            ")" | "]" | "}" => *depth = depth.saturating_sub(1),
            _ => {}
        },
        _ => {}
    }
}

/// Given `toks[open]` is `(`, `[`, or `{`, returns the index of its matching closer.
fn find_matching(
    module: &str,
    src: &str,
    toks: &[Token],
    open: usize,
) -> Result<usize, BundleError> {
    let mut depth = 0usize;
    for (idx, tok) in toks.iter().enumerate().skip(open) {
        step_depth(src, tok, &mut depth);
        if depth == 0 {
            return Ok(idx);
        }
    }
    Err(BundleError::new(module, "unmatched delimiter"))
}

fn can_end_stmt(src: &str, toks: &[Token], idx: usize) -> bool {
    let t = &toks[idx];
    match t.kind {
        TokKind::Num | TokKind::Str | TokKind::Tpl | TokKind::TplEnd | TokKind::Regex => true,
        TokKind::PrivateIdent => true,
        TokKind::Ident => {
            let kw = t.text(src);
            is_after_dot(src, toks, idx)
                || (!is_regex_prev_kw(kw)
                    && !matches!(kw, "class" | "function" | "extends" | "const" | "let" | "var"))
        }
        TokKind::Punct => matches!(t.text(src), ")" | "]" | "}" | "++" | "--"),
        TokKind::TplHead | TokKind::TplMid => false,
    }
}

fn is_cont_kw(s: &str) -> bool {
    matches!(
        s,
        "in" | "instanceof"
            | "of" | "as" | "from" | "else" | "catch" | "finally"
            | "while" | "extends"
    )
}

fn can_start_asi_stmt(src: &str, tok: &Token) -> bool {
    match tok.kind {
        TokKind::Num | TokKind::Str | TokKind::Regex => true,
        TokKind::Ident => !is_cont_kw(tok.text(src)),
        TokKind::Punct => matches!(tok.text(src), "{" | "!" | "~" | "++" | "--"),
        _ => false,
    }
}

/// Scans an `AssignmentExpression` starting at `start`, returning the index of the
/// stopping token (`,`, `;`, `)`, `]`, `}`, `TplMid`, `TplEnd`, unmatched `:`, ASI
/// boundary, or `toks.len()`).
fn scan_assign_expr_end(src: &str, toks: &[Token], start: usize) -> (usize, bool) {
    let mut i = start;
    let mut depth = 0usize;
    let mut ternary = 0usize;
    while i < toks.len() {
        let t = &toks[i];
        if depth == 0 {
            if matches!(t.kind, TokKind::TplMid | TokKind::TplEnd) {
                return (i, false);
            }
            if t.kind == TokKind::Punct {
                match t.text(src) {
                    "," | ";" | ")" | "]" | "}" => return (i, false),
                    "?" => {
                        ternary += 1;
                        i += 1;
                        continue;
                    }
                    ":" => {
                        if ternary == 0 {
                            return (i, false);
                        }
                        ternary -= 1;
                        i += 1;
                        continue;
                    }
                    _ => {}
                }
            }
            if i > start
                && t.nl_before
                && ternary == 0
                && can_end_stmt(src, toks, i - 1)
                && can_start_asi_stmt(src, t)
            {
                return (i, true);
            }
        }
        step_depth(src, t, &mut depth);
        i += 1;
    }
    (toks.len(), true)
}

fn consume_import_stmt_end(
    module: &str,
    src: &str,
    toks: &[Token],
    idx: usize,
) -> Result<usize, BundleError> {
    if idx < toks.len() && toks[idx].is_punct(src, ";") {
        return Ok(idx + 1);
    }
    if idx < toks.len()
        && !toks[idx].nl_before
        && (toks[idx].is_ident(src, "with") || toks[idx].is_ident(src, "assert"))
    {
        return Err(BundleError::new(module, "unsupported import attributes"));
    }
    if idx == toks.len() || toks[idx].nl_before {
        return Ok(idx);
    }
    Err(BundleError::new(
        module,
        "unexpected token after module specifier",
    ))
}

fn parse_named_specifiers(
    module: &str,
    src: &str,
    toks: &[Token],
    open: usize,
) -> Result<(Vec<(String, String)>, usize), BundleError> {
    if open >= toks.len() || !toks[open].is_punct(src, "{") {
        return Err(BundleError::new(module, "expected '{' in specifier list"));
    }
    let mut i = open + 1;
    let mut out = Vec::new();
    while i < toks.len() && !toks[i].is_punct(src, "}") {
        if toks[i].kind != TokKind::Ident {
            return Err(BundleError::new(module, "unsupported specifier name"));
        }
        let first = toks[i].text(src);
        if !is_valid_export_ident(first) {
            return Err(BundleError::new(module, "invalid specifier identifier"));
        }
        i += 1;
        let second = if i < toks.len() && toks[i].is_ident(src, "as") {
            i += 1;
            if i >= toks.len() || toks[i].kind != TokKind::Ident {
                return Err(BundleError::new(module, "unsupported specifier alias"));
            }
            let alias = toks[i].text(src);
            if !is_valid_export_ident(alias) {
                return Err(BundleError::new(module, "invalid specifier alias"));
            }
            i += 1;
            alias
        } else {
            first
        };
        out.push((first.to_string(), second.to_string()));
        if i < toks.len() && toks[i].is_punct(src, ",") {
            i += 1;
        } else if i < toks.len() && !toks[i].is_punct(src, "}") {
            return Err(BundleError::new(module, "expected ',' or '}' in specifiers"));
        }
    }
    if i >= toks.len() {
        return Err(BundleError::new(module, "unclosed specifier list"));
    }
    Ok((out, i + 1))
}

fn parse_binding_pattern(
    module: &str,
    src: &str,
    toks: &[Token],
    mut i: usize,
    out: &mut Vec<(String, usize)>,
) -> Result<usize, BundleError> {
    let t = toks
        .get(i)
        .ok_or_else(|| BundleError::new(module, "expected binding pattern"))?;
    if t.kind == TokKind::Ident {
        let name = t.text(src);
        if !is_valid_binding_ident(name) {
            return Err(BundleError::new(
                module,
                format!("invalid binding identifier '{name}'"),
            ));
        }
        out.push((name.to_string(), i));
        return Ok(i + 1);
    }
    if t.is_punct(src, "[") {
        i += 1;
        while i < toks.len() && !toks[i].is_punct(src, "]") {
            if toks[i].is_punct(src, ",") {
                i += 1;
                continue;
            }
            if toks[i].is_punct(src, "...") {
                i = parse_binding_pattern(module, src, toks, i + 1, out)?;
                break;
            }
            i = parse_binding_pattern(module, src, toks, i, out)?;
            if i < toks.len() && toks[i].is_punct(src, "=") {
                let (end, _) = scan_assign_expr_end(src, toks, i + 1);
                i = end;
            }
            if i < toks.len() && toks[i].is_punct(src, ",") {
                i += 1;
            } else {
                break;
            }
        }
        if i >= toks.len() || !toks[i].is_punct(src, "]") {
            return Err(BundleError::new(module, "malformed array binding pattern"));
        }
        return Ok(i + 1);
    }
    if t.is_punct(src, "{") {
        i += 1;
        while i < toks.len() && !toks[i].is_punct(src, "}") {
            if toks[i].is_punct(src, "...") {
                i = parse_binding_pattern(module, src, toks, i + 1, out)?;
                break;
            }
            if toks[i].is_punct(src, "[") {
                let close = find_matching(module, src, toks, i)?;
                i = close + 1;
                if i >= toks.len() || !toks[i].is_punct(src, ":") {
                    return Err(BundleError::new(module, "expected ':' in object pattern"));
                }
                i = parse_binding_pattern(module, src, toks, i + 1, out)?;
            } else if matches!(toks[i].kind, TokKind::Ident | TokKind::Str | TokKind::Num) {
                let key_idx = i;
                i += 1;
                if i < toks.len() && toks[i].is_punct(src, ":") {
                    i = parse_binding_pattern(module, src, toks, i + 1, out)?;
                } else {
                    if toks[key_idx].kind != TokKind::Ident {
                        return Err(BundleError::new(module, "expected ':' after literal key"));
                    }
                    let name = toks[key_idx].text(src);
                    if !is_valid_binding_ident(name) {
                        return Err(BundleError::new(module, "invalid shorthand binding"));
                    }
                    out.push((name.to_string(), key_idx));
                }
            } else {
                return Err(BundleError::new(module, "malformed object binding pattern"));
            }
            if i < toks.len() && toks[i].is_punct(src, "=") {
                let (end, _) = scan_assign_expr_end(src, toks, i + 1);
                i = end;
            }
            if i < toks.len() && toks[i].is_punct(src, ",") {
                i += 1;
            } else {
                break;
            }
        }
        if i >= toks.len() || !toks[i].is_punct(src, "}") {
            return Err(BundleError::new(module, "malformed object binding pattern"));
        }
        return Ok(i + 1);
    }
    Err(BundleError::new(module, "unsupported binding pattern"))
}

fn find_class_body_end(
    module: &str,
    src: &str,
    toks: &[Token],
    mut i: usize,
) -> Result<usize, BundleError> {
    if i < toks.len() && toks[i].is_ident(src, "extends") {
        i += 1;
        let mut depth = 0usize;
        while i < toks.len() {
            if depth == 0 && toks[i].is_punct(src, "{") {
                break;
            }
            if depth == 0 && toks[i].is_ident(src, "class") && !is_after_dot(src, toks, i) {
                i += 1;
                if i < toks.len()
                    && toks[i].kind == TokKind::Ident
                    && !toks[i].is_ident(src, "extends")
                {
                    i += 1;
                }
                i = find_class_body_end(module, src, toks, i)?;
                continue;
            }
            step_depth(src, &toks[i], &mut depth);
            i += 1;
        }
    }
    if i >= toks.len() || !toks[i].is_punct(src, "{") {
        return Err(BundleError::new(module, "expected class body '{'"));
    }
    Ok(find_matching(module, src, toks, i)? + 1)
}

fn find_fn_body_end(
    module: &str,
    src: &str,
    toks: &[Token],
    paren_idx: usize,
) -> Result<usize, BundleError> {
    if paren_idx >= toks.len() || !toks[paren_idx].is_punct(src, "(") {
        return Err(BundleError::new(module, "expected '(' in function"));
    }
    let close_paren = find_matching(module, src, toks, paren_idx)?;
    let body_open = close_paren + 1;
    if body_open >= toks.len() || !toks[body_open].is_punct(src, "{") {
        return Err(BundleError::new(module, "expected '{' in function"));
    }
    Ok(find_matching(module, src, toks, body_open)? + 1)
}

fn record_dep(deps: &mut Vec<String>, spec: &str) {
    if !deps.iter().any(|d| d == spec) {
        deps.push(spec.to_string());
    }
}

fn record_decl(
    decls: &mut BTreeMap<String, TopDecl>,
    name: String,
    kind: DeclKind,
    hoisted: bool,
    decl_tok: Option<usize>,
    publish_after: usize,
) {
    let entry = decls.entry(name).or_insert_with(|| TopDecl {
        kind,
        hoisted,
        decl_toks: Vec::new(),
        publish_after: Vec::new(),
    });
    if let Some(t) = decl_tok {
        entry.decl_toks.push(t);
    }
    if !hoisted {
        entry.publish_after.push(publish_after);
    }
}

fn parse_import_decl(
    pm: &mut ParsedModule,
    start: usize,
) -> Result<usize, BundleError> {
    let module = pm.path.as_str();
    let src = pm.src.as_str();
    let toks = pm.toks.as_slice();
    let mut i = start + 1;
    if i >= toks.len() {
        return Err(BundleError::new(module, "incomplete import"));
    }
    if toks[i].kind == TokKind::Str {
        let spec = parse_specifier_literal(module, toks[i].text(src))?;
        let end = consume_import_stmt_end(module, src, toks, i + 1)?;
        record_dep(&mut pm.deps, &spec);
        pm.drop_ranges.push((start, end));
        return Ok(end);
    }
    let mut bindings: Vec<(String, ImportKind)> = Vec::new();
    if toks[i].kind == TokKind::Ident {
        let name = toks[i].text(src);
        if !is_valid_binding_ident(name) {
            return Err(BundleError::new(module, "invalid default import binding"));
        }
        bindings.push((name.to_string(), ImportKind::Named("default".to_string())));
        i += 1;
        if i < toks.len() && toks[i].is_punct(src, ",") {
            i += 1;
            if i >= toks.len() || !(toks[i].is_punct(src, "*") || toks[i].is_punct(src, "{")) {
                return Err(BundleError::new(module, "expected '*' or '{' after ','"));
            }
        }
    }
    if i < toks.len() && toks[i].is_punct(src, "*") {
        if i + 2 >= toks.len()
            || !toks[i + 1].is_ident(src, "as")
            || toks[i + 2].kind != TokKind::Ident
        {
            return Err(BundleError::new(module, "malformed namespace import"));
        }
        let local = toks[i + 2].text(src);
        if !is_valid_binding_ident(local) {
            return Err(BundleError::new(module, "invalid namespace import binding"));
        }
        bindings.push((local.to_string(), ImportKind::Namespace));
        i += 3;
    } else if i < toks.len() && toks[i].is_punct(src, "{") {
        let (pairs, next) = parse_named_specifiers(module, src, toks, i)?;
        for (remote, local) in pairs {
            if !is_valid_binding_ident(&local) {
                return Err(BundleError::new(module, "invalid named import binding"));
            }
            bindings.push((local, ImportKind::Named(remote)));
        }
        i = next;
    }
    if i + 1 >= toks.len() || !toks[i].is_ident(src, "from") || toks[i + 1].kind != TokKind::Str {
        return Err(BundleError::new(module, "unsupported import clause"));
    }
    let spec = parse_specifier_literal(module, toks[i + 1].text(src))?;
    let end = consume_import_stmt_end(module, src, toks, i + 2)?;
    record_dep(&mut pm.deps, &spec);
    for (local, kind) in bindings {
        if pm.import_by_local.contains_key(&local) {
            return Err(BundleError::new(module, "duplicate import binding"));
        }
        let idx = pm.imports.len();
        pm.import_by_local.insert(local.clone(), idx);
        pm.imports.push(ImportBinding {
            local,
            spec: spec.clone(),
            kind,
        });
    }
    pm.drop_ranges.push((start, end));
    Ok(end)
}

fn parse_var_decl(
    pm: &mut ParsedModule,
    kw_idx: usize,
    kind: DeclKind,
    exported: bool,
) -> Result<usize, BundleError> {
    let module = pm.path.as_str();
    let src = pm.src.as_str();
    let toks = pm.toks.as_slice();
    let mut i = kw_idx + 1;
    let mut names = Vec::new();
    loop {
        i = parse_binding_pattern(module, src, toks, i, &mut names)?;
        if i < toks.len() && toks[i].is_punct(src, "=") {
            let (end, _) = scan_assign_expr_end(src, toks, i + 1);
            i = end;
        }
        if i < toks.len() && toks[i].is_punct(src, ",") {
            i += 1;
            continue;
        }
        break;
    }
    let end = if i < toks.len() && toks[i].is_punct(src, ";") {
        i + 1
    } else if i == toks.len() || toks[i].nl_before {
        i
    } else {
        return Err(BundleError::new(module, "unexpected token in declaration"));
    };
    for (name, tok_idx) in names {
        record_decl(&mut pm.decls, name.clone(), kind, false, Some(tok_idx), end);
        if exported {
            pm.exports.push(ExportItem::Local {
                export_name: name.clone(),
                local_name: name,
            });
        }
    }
    Ok(end)
}

fn parse_export_decl(pm: &mut ParsedModule, start: usize) -> Result<usize, BundleError> {
    let module = pm.path.as_str();
    let src = pm.src.as_str();
    let toks = pm.toks.as_slice();
    let i = start + 1;
    let next = toks
        .get(i)
        .ok_or_else(|| BundleError::new(module, "incomplete export"))?;

    if next.is_punct(src, "*") {
        let mut j = i + 1;
        let ns_name = if j < toks.len() && toks[j].is_ident(src, "as") {
            j += 1;
            if j >= toks.len() || toks[j].kind != TokKind::Ident {
                return Err(BundleError::new(module, "unsupported export * as alias"));
            }
            let n = toks[j].text(src).to_string();
            j += 1;
            Some(n)
        } else {
            None
        };
        if j + 1 >= toks.len()
            || !toks[j].is_ident(src, "from")
            || toks[j + 1].kind != TokKind::Str
        {
            return Err(BundleError::new(module, "malformed export *"));
        }
        let spec = parse_specifier_literal(module, toks[j + 1].text(src))?;
        let end = consume_import_stmt_end(module, src, toks, j + 2)?;
        record_dep(&mut pm.deps, &spec);
        match ns_name {
            Some(export_name) => pm.exports.push(ExportItem::ReexportNs { export_name, spec }),
            None => pm.exports.push(ExportItem::Star { spec }),
        }
        pm.drop_ranges.push((start, end));
        return Ok(end);
    }

    if next.is_punct(src, "{") {
        let (pairs, j) = parse_named_specifiers(module, src, toks, i)?;
        if j < toks.len() && toks[j].is_ident(src, "from") {
            if j + 1 >= toks.len() || toks[j + 1].kind != TokKind::Str {
                return Err(BundleError::new(module, "malformed re-export specifier"));
            }
            let spec = parse_specifier_literal(module, toks[j + 1].text(src))?;
            let end = consume_import_stmt_end(module, src, toks, j + 2)?;
            record_dep(&mut pm.deps, &spec);
            for (remote_name, export_name) in pairs {
                pm.exports.push(ExportItem::Reexport {
                    export_name,
                    spec: spec.clone(),
                    remote_name,
                });
            }
            pm.drop_ranges.push((start, end));
            return Ok(end);
        }
        let end = if j < toks.len() && toks[j].is_punct(src, ";") {
            j + 1
        } else if j == toks.len() || toks[j].nl_before {
            j
        } else {
            return Err(BundleError::new(module, "unexpected token after export list"));
        };
        for (local_name, export_name) in pairs {
            if !is_valid_binding_ident(&local_name) {
                return Err(BundleError::new(module, "invalid exported local binding"));
            }
            pm.exports.push(ExportItem::Local {
                export_name,
                local_name,
            });
        }
        pm.drop_ranges.push((start, end));
        return Ok(end);
    }

    if next.is_ident(src, "default") {
        if pm.default_anon.is_some() {
            return Err(BundleError::new(module, "duplicate default export"));
        }
        let j = i + 1;
        let Some(dt) = toks.get(j) else {
            return Err(BundleError::new(module, "incomplete export default"));
        };
        let is_async_fn = dt.is_ident(src, "async")
            && toks
                .get(j + 1)
                .is_some_and(|t| !t.nl_before && t.is_ident(src, "function"));
        if dt.is_ident(src, "function") || is_async_fn {
            let mut k = if is_async_fn { j + 2 } else { j + 1 };
            let is_gen = toks.get(k).is_some_and(|t| t.is_punct(src, "*"));
            if is_gen {
                k += 1;
            }
            if toks.get(k).is_some_and(|t| t.kind == TokKind::Ident) {
                let name = toks[k].text(src).to_string();
                if !is_valid_binding_ident(&name) {
                    return Err(BundleError::new(module, "invalid default function name"));
                }
                let end = find_fn_body_end(module, src, toks, k + 1)?;
                record_decl(&mut pm.decls, name.clone(), DeclKind::Function, true, Some(k), end);
                pm.exports.push(ExportItem::Local {
                    export_name: "default".to_string(),
                    local_name: name,
                });
                pm.drop_ranges.push((start, j));
                return Ok(end);
            }
            let end = find_fn_body_end(module, src, toks, k)?;
            let prefix = match (is_async_fn, is_gen) {
                (false, false) => "function ",
                (false, true) => "function* ",
                (true, false) => "async function ",
                (true, true) => "async function* ",
            };
            record_decl(
                &mut pm.decls,
                ANON_DEFAULT_KEY.to_string(),
                DeclKind::Function,
                true,
                None,
                end,
            );
            pm.default_anon = Some(DefaultAnon {
                start,
                end: k,
                kind: DefaultAnonKind::Function { prefix },
            });
            pm.exports.push(ExportItem::Local {
                export_name: "default".to_string(),
                local_name: ANON_DEFAULT_KEY.to_string(),
            });
            return Ok(end);
        }
        if dt.is_ident(src, "class") {
            let k = j + 1;
            if toks
                .get(k)
                .is_some_and(|t| t.kind == TokKind::Ident && !t.is_ident(src, "extends"))
            {
                let name = toks[k].text(src).to_string();
                if !is_valid_binding_ident(&name) {
                    return Err(BundleError::new(module, "invalid default class name"));
                }
                let end = find_class_body_end(module, src, toks, k + 1)?;
                record_decl(&mut pm.decls, name.clone(), DeclKind::Class, false, Some(k), end);
                pm.exports.push(ExportItem::Local {
                    export_name: "default".to_string(),
                    local_name: name,
                });
                pm.drop_ranges.push((start, j));
                return Ok(end);
            }
            let end = find_class_body_end(module, src, toks, k)?;
            record_decl(
                &mut pm.decls,
                ANON_DEFAULT_KEY.to_string(),
                DeclKind::Const,
                false,
                None,
                end,
            );
            pm.default_anon = Some(DefaultAnon {
                start,
                end: k,
                kind: DefaultAnonKind::Class,
            });
            pm.exports.push(ExportItem::Local {
                export_name: "default".to_string(),
                local_name: ANON_DEFAULT_KEY.to_string(),
            });
            return Ok(end);
        }
        let (expr_end, _) = scan_assign_expr_end(src, toks, j);
        if expr_end == j {
            return Err(BundleError::new(module, "empty export default expression"));
        }
        let end = if expr_end < toks.len() && toks[expr_end].is_punct(src, ";") {
            expr_end + 1
        } else if expr_end == toks.len() || toks[expr_end].nl_before {
            expr_end
        } else {
            return Err(BundleError::new(module, "unexpected token after export default"));
        };
        record_decl(
            &mut pm.decls,
            ANON_DEFAULT_KEY.to_string(),
            DeclKind::Const,
            false,
            None,
            end,
        );
        pm.default_anon = Some(DefaultAnon {
            start,
            end: j,
            kind: DefaultAnonKind::Expr,
        });
        pm.exports.push(ExportItem::Local {
            export_name: "default".to_string(),
            local_name: ANON_DEFAULT_KEY.to_string(),
        });
        return Ok(end);
    }

    if let Some(kind) = match next.text(src) {
        "const" if next.kind == TokKind::Ident => Some(DeclKind::Const),
        "let" if next.kind == TokKind::Ident => Some(DeclKind::Let),
        "var" if next.kind == TokKind::Ident => Some(DeclKind::Var),
        _ => None,
    } {
        pm.drop_ranges.push((start, i));
        return parse_var_decl(pm, i, kind, true);
    }

    let is_async_fn = next.is_ident(src, "async")
        && toks
            .get(i + 1)
            .is_some_and(|t| !t.nl_before && t.is_ident(src, "function"));
    if next.is_ident(src, "function") || is_async_fn {
        let mut k = if is_async_fn { i + 2 } else { i + 1 };
        if toks.get(k).is_some_and(|t| t.is_punct(src, "*")) {
            k += 1;
        }
        let Some(nt) = toks.get(k).filter(|t| t.kind == TokKind::Ident) else {
            return Err(BundleError::new(module, "expected exported function name"));
        };
        let name = nt.text(src).to_string();
        if !is_valid_binding_ident(&name) {
            return Err(BundleError::new(module, "invalid exported function name"));
        }
        let end = find_fn_body_end(module, src, toks, k + 1)?;
        record_decl(&mut pm.decls, name.clone(), DeclKind::Function, true, Some(k), end);
        pm.exports.push(ExportItem::Local {
            export_name: name.clone(),
            local_name: name,
        });
        pm.drop_ranges.push((start, i));
        return Ok(end);
    }

    if next.is_ident(src, "class") {
        let Some(nt) = toks.get(i + 1).filter(|t| t.kind == TokKind::Ident) else {
            return Err(BundleError::new(module, "expected exported class name"));
        };
        let name = nt.text(src).to_string();
        if !is_valid_binding_ident(&name) {
            return Err(BundleError::new(module, "invalid exported class name"));
        }
        let end = find_class_body_end(module, src, toks, i + 2)?;
        record_decl(&mut pm.decls, name.clone(), DeclKind::Class, false, Some(i + 1), end);
        pm.exports.push(ExportItem::Local {
            export_name: name.clone(),
            local_name: name,
        });
        pm.drop_ranges.push((start, i));
        return Ok(end);
    }

    Err(BundleError::new(module, "unsupported export declaration"))
}

/// Identifies the body span `[start, end)` of an async function/method/arrow starting at `async`.
fn detect_async_body(
    module: &str,
    src: &str,
    toks: &[Token],
    idx: usize,
) -> Result<Option<(usize, usize)>, BundleError> {
    let Some(n1) = toks.get(idx + 1) else {
        return Ok(None);
    };
    if n1.nl_before {
        return Ok(None);
    }
    if n1.is_ident(src, "function") {
        let mut k = idx + 2;
        if toks.get(k).is_some_and(|t| t.is_punct(src, "*")) {
            k += 1;
        }
        if toks.get(k).is_some_and(|t| t.kind == TokKind::Ident) {
            k += 1;
        }
        if toks.get(k).is_some_and(|t| t.is_punct(src, "(")) {
            let cp = find_matching(module, src, toks, k)?;
            if toks.get(cp + 1).is_some_and(|t| t.is_punct(src, "{")) {
                let cb = find_matching(module, src, toks, cp + 1)?;
                return Ok(Some((cp + 1, cb + 1)));
            }
        }
        return Ok(None);
    }
    if n1.is_punct(src, "(") {
        let cp = find_matching(module, src, toks, idx + 1)?;
        if toks
            .get(cp + 1)
            .is_some_and(|t| !t.nl_before && t.is_punct(src, "=>"))
        {
            return arrow_body_span(module, src, toks, cp + 2).map(Some);
        }
        return Ok(None);
    }
    if n1.kind == TokKind::Ident
        && toks
            .get(idx + 2)
            .is_some_and(|t| !t.nl_before && t.is_punct(src, "=>"))
    {
        return arrow_body_span(module, src, toks, idx + 3).map(Some);
    }
    // Async method: `async [*]? (ident | #ident | str | num | [expr]) (...) { ... }`
    let mut k = idx + 1;
    if toks[k].is_punct(src, "*") {
        k += 1;
    }
    let Some(name_tok) = toks.get(k) else {
        return Ok(None);
    };
    let after_name = if name_tok.is_punct(src, "[") {
        find_matching(module, src, toks, k)? + 1
    } else if matches!(
        name_tok.kind,
        TokKind::Ident | TokKind::PrivateIdent | TokKind::Str | TokKind::Num
    ) {
        k + 1
    } else {
        return Ok(None);
    };
    if toks.get(after_name).is_some_and(|t| t.is_punct(src, "(")) {
        let cp = find_matching(module, src, toks, after_name)?;
        if toks.get(cp + 1).is_some_and(|t| t.is_punct(src, "{")) {
            let cb = find_matching(module, src, toks, cp + 1)?;
            return Ok(Some((cp + 1, cb + 1)));
        }
    }
    Ok(None)
}

fn arrow_body_span(
    module: &str,
    src: &str,
    toks: &[Token],
    body_start: usize,
) -> Result<(usize, usize), BundleError> {
    if toks.get(body_start).is_some_and(|t| t.is_punct(src, "{")) {
        let cb = find_matching(module, src, toks, body_start)?;
        Ok((body_start, cb + 1))
    } else {
        let (end, _) = scan_assign_expr_end(src, toks, body_start);
        Ok((body_start, end))
    }
}

fn is_stmt_boundary(src: &str, toks: &[Token], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = &toks[idx - 1];
    if prev.is_punct(src, ";") || prev.is_punct(src, "}") {
        return true;
    }
    toks[idx].nl_before && can_end_stmt(src, toks, idx - 1)
}

pub(super) fn parse_module(path: &str, src: &str) -> Result<ParsedModule, BundleError> {
    let toks = tokenize(path, src)?;
    let mut pm = ParsedModule {
        path: path.to_string(),
        src: src.to_string(),
        toks,
        deps: Vec::new(),
        imports: Vec::new(),
        import_by_local: HashMap::new(),
        exports: Vec::new(),
        decls: BTreeMap::new(),
        drop_ranges: Vec::new(),
        default_anon: None,
        import_metas: Vec::new(),
        dyn_imports: Vec::new(),
        pure_star_facade: None,
    };

    // Pass 1: top-level declarations, static imports, and exports.
    let mut i = 0usize;
    let mut depth = 0usize;
    while i < pm.toks.len() {
        if depth == 0 && !is_after_dot(&pm.src, &pm.toks, i) {
            let t = pm.toks[i];
            if t.is_ident(&pm.src, "import") {
                let is_expr = pm
                    .toks
                    .get(i + 1)
                    .is_some_and(|n| n.is_punct(&pm.src, "(") || n.is_punct(&pm.src, "."));
                if !is_expr {
                    i = parse_import_decl(&mut pm, i)?;
                    continue;
                }
            } else if t.is_ident(&pm.src, "export") {
                i = parse_export_decl(&mut pm, i)?;
                continue;
            } else if is_stmt_boundary(&pm.src, &pm.toks, i) {
                if t.is_ident(&pm.src, "return") {
                    return Err(BundleError::new(path, "unsupported top-level return"));
                }
                if let Some(kind) = match t.text(&pm.src) {
                    "const" if t.kind == TokKind::Ident => Some(DeclKind::Const),
                    "let" if t.kind == TokKind::Ident => Some(DeclKind::Let),
                    "var" if t.kind == TokKind::Ident => Some(DeclKind::Var),
                    _ => None,
                } {
                    i = parse_var_decl(&mut pm, i, kind, false)?;
                    continue;
                }
                let is_async_fn = t.is_ident(&pm.src, "async")
                    && pm
                        .toks
                        .get(i + 1)
                        .is_some_and(|n| !n.nl_before && n.is_ident(&pm.src, "function"));
                if t.is_ident(&pm.src, "function") || is_async_fn {
                    let mut k = if is_async_fn { i + 2 } else { i + 1 };
                    if pm.toks.get(k).is_some_and(|n| n.is_punct(&pm.src, "*")) {
                        k += 1;
                    }
                    let Some(nt) = pm.toks.get(k).filter(|n| n.kind == TokKind::Ident) else {
                        return Err(BundleError::new(path, "expected function name"));
                    };
                    let name = nt.text(&pm.src).to_string();
                    if !is_valid_binding_ident(&name) {
                        return Err(BundleError::new(path, "invalid function name"));
                    }
                    let end = find_fn_body_end(path, &pm.src, &pm.toks, k + 1)?;
                    record_decl(&mut pm.decls, name, DeclKind::Function, true, Some(k), end);
                    i = end;
                    continue;
                }
                if t.is_ident(&pm.src, "class") {
                    let Some(nt) = pm.toks.get(i + 1).filter(|n| n.kind == TokKind::Ident) else {
                        return Err(BundleError::new(path, "expected class name"));
                    };
                    let name = nt.text(&pm.src).to_string();
                    if !is_valid_binding_ident(&name) {
                        return Err(BundleError::new(path, "invalid class name"));
                    }
                    let end = find_class_body_end(path, &pm.src, &pm.toks, i + 2)?;
                    record_decl(&mut pm.decls, name, DeclKind::Class, false, Some(i + 1), end);
                    i = end;
                    continue;
                }
            }
        }
        step_depth(&pm.src, &pm.toks[i], &mut depth);
        i += 1;
    }

    // Pass 2: validate safety (no TLA, direct eval, with, top-level new.target) and
    // collect `import.meta` and dynamic `import(...)` outside dropped import/export ranges.
    let mut async_spans: Vec<(usize, usize)> = Vec::new();
    let mut drop_cursor = 0usize;
    let mut brace_depth = 0usize;
    for idx in 0..pm.toks.len() {
        while drop_cursor < pm.drop_ranges.len() && pm.drop_ranges[drop_cursor].1 <= idx {
            drop_cursor += 1;
        }
        if drop_cursor < pm.drop_ranges.len() && idx >= pm.drop_ranges[drop_cursor].0 {
            continue;
        }
        let t = pm.toks[idx];
        if t.is_punct(&pm.src, "{") {
            brace_depth += 1;
        } else if t.is_punct(&pm.src, "}") {
            brace_depth = brace_depth.saturating_sub(1);
        }
        if t.kind != TokKind::Ident || is_after_dot(&pm.src, &pm.toks, idx) {
            continue;
        }
        let kw = t.text(&pm.src);
        match kw {
            "async" => {
                if let Some(span) = detect_async_body(path, &pm.src, &pm.toks, idx)? {
                    async_spans.push(span);
                }
            }
            "await" => {
                let is_prop_key = idx > 0
                    && (pm.toks[idx - 1].is_punct(&pm.src, "{")
                        || pm.toks[idx - 1].is_punct(&pm.src, ","))
                    && pm.toks.get(idx + 1).is_some_and(|n| n.is_punct(&pm.src, ":"));
                if !is_prop_key && !async_spans.iter().any(|&(s, e)| idx >= s && idx < e) {
                    return Err(BundleError::new(path, "unsupported top-level await"));
                }
            }
            "eval" => {
                if pm.toks.get(idx + 1).is_some_and(|n| n.is_punct(&pm.src, "(")) {
                    let cp = find_matching(path, &pm.src, &pm.toks, idx + 1)?;
                    if !pm.toks.get(cp + 1).is_some_and(|n| n.is_punct(&pm.src, "{")) {
                        return Err(BundleError::new(path, "unsupported direct eval"));
                    }
                }
            }
            "with" => {
                if pm.toks.get(idx + 1).is_some_and(|n| n.is_punct(&pm.src, "(")) {
                    return Err(BundleError::new(path, "unsupported with statement"));
                }
            }
            "new" if brace_depth == 0 => {
                if pm.toks.get(idx + 1).is_some_and(|n| n.is_punct(&pm.src, "."))
                    && pm.toks.get(idx + 2).is_some_and(|n| n.is_ident(&pm.src, "target"))
                {
                    return Err(BundleError::new(path, "unsupported top-level new.target"));
                }
            }
            "import" => {
                if pm.toks.get(idx + 1).is_some_and(|n| n.is_punct(&pm.src, "."))
                    && pm.toks.get(idx + 2).is_some_and(|n| n.is_ident(&pm.src, "meta"))
                {
                    pm.import_metas.push(idx);
                } else if pm.toks.get(idx + 1).is_some_and(|n| n.is_punct(&pm.src, "(")) {
                    let cp = find_matching(path, &pm.src, &pm.toks, idx + 1)?;
                    if pm.toks.get(cp + 1).is_some_and(|n| n.is_punct(&pm.src, "{")) {
                        continue;
                    }
                    let arg_start = idx + 2;
                    if arg_start >= cp {
                        return Err(BundleError::new(path, "empty dynamic import"));
                    }
                    let mut inner_depth = 0usize;
                    for tok in &pm.toks[arg_start..cp] {
                        if inner_depth == 0 && tok.is_punct(&pm.src, ",") {
                            return Err(BundleError::new(
                                path,
                                "unsupported dynamic import options",
                            ));
                        }
                        step_depth(&pm.src, tok, &mut inner_depth);
                    }
                    let arg = if arg_start + 1 == cp && pm.toks[arg_start].kind == TokKind::Str {
                        DynImportArg::Literal(parse_specifier_literal(
                            path,
                            pm.toks[arg_start].text(&pm.src),
                        )?)
                    } else {
                        DynImportArg::Expr {
                            start: arg_start,
                            end: cp,
                        }
                    };
                    pm.dyn_imports.push(DynImport {
                        start: idx,
                        end: cp + 1,
                        arg,
                    });
                }
            }
            _ => {}
        }
    }

    // Validate explicit exports are unique and local exports refer to known bindings.
    let mut seen_exports = HashSet::new();
    for item in &pm.exports {
        let name = match item {
            ExportItem::Local {
                export_name,
                local_name,
            } => {
                if !pm.decls.contains_key(local_name)
                    && !pm.import_by_local.contains_key(local_name)
                {
                    return Err(BundleError::new(
                        path,
                        format!("exported binding '{local_name}' has no top-level declaration"),
                    ));
                }
                Some(export_name.as_str())
            }
            ExportItem::Reexport { export_name, .. }
            | ExportItem::ReexportNs { export_name, .. } => Some(export_name.as_str()),
            ExportItem::Star { .. } => None,
        };
        if let Some(n) = name {
            if !seen_exports.insert(n) {
                return Err(BundleError::new(path, format!("duplicate export '{n}'")));
            }
        }
    }

    if pm.exports.len() == 1 && pm.drop_ranges.as_slice() == [(0, pm.toks.len())] {
        if let ExportItem::Star { spec } = &pm.exports[0] {
            pm.pure_star_facade = Some(spec.clone());
        }
    }
    Ok(pm)
}

#[derive(Debug, Clone)]
pub(super) enum MutationEdit {
    /// Wrap `[start, end)` as `{writer}(...)`.
    Wrap {
        local: String,
        start: usize,
        end: usize,
    },
    /// Wrap postfix `x++` / `x--` `[start, end)` preserving the pre-update value.
    Postfix {
        local: String,
        start: usize,
        end: usize,
    },
}

pub(super) fn in_ranges(ranges: &[(usize, usize)], idx: usize) -> bool {
    let pos = ranges.partition_point(|&(_, e)| e <= idx);
    ranges.get(pos).is_some_and(|&(s, e)| idx >= s && idx < e)
}

fn build_close_map(src: &str, toks: &[Token]) -> Vec<usize> {
    let mut close = vec![usize::MAX; toks.len()];
    let mut stack = Vec::new();
    for (idx, tok) in toks.iter().enumerate() {
        match tok.kind {
            TokKind::TplHead => stack.push(idx),
            TokKind::TplEnd => {
                if let Some(open) = stack.pop() {
                    close[open] = idx;
                }
            }
            TokKind::Punct => match tok.text(src) {
                "(" | "[" | "{" => stack.push(idx),
                ")" | "]" | "}" => {
                    if let Some(open) = stack.pop() {
                        close[open] = idx;
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    close
}

fn is_member_bracket(src: &str, toks: &[Token], idx: usize) -> bool {
    if idx == 0 {
        return false;
    }
    let prev = &toks[idx - 1];
    match prev.kind {
        TokKind::Num
        | TokKind::Str
        | TokKind::Tpl
        | TokKind::TplEnd
        | TokKind::Regex
        | TokKind::PrivateIdent => true,
        TokKind::Ident => is_after_dot(src, toks, idx - 1) || !is_regex_prev_kw(prev.text(src)),
        TokKind::Punct => matches!(prev.text(src), ")" | "]" | "?."),
        TokKind::TplHead | TokKind::TplMid => false,
    }
}

/// Single-pass mutation detector for all exported non-const local bindings in `pm`.
/// Returns exact wrap edits and the set of mutated local names, failing closed on
/// shadowed, destructured, for-head, or class-body mutations.
pub(super) fn collect_module_mutations(
    pm: &ParsedModule,
    exported_locals: &BTreeSet<String>,
) -> Result<(Vec<MutationEdit>, BTreeSet<String>), BundleError> {
    let mut targets: HashMap<&str, &TopDecl> = HashMap::new();
    for name in exported_locals {
        if name == ANON_DEFAULT_KEY {
            continue;
        }
        let Some(decl) = pm.decls.get(name) else {
            continue;
        };
        if decl.kind == DeclKind::Const {
            continue;
        }
        if decl.decl_toks.len() > 1 {
            return Err(BundleError::new(
                &pm.path,
                format!("unsupported duplicate exported declaration '{name}'"),
            ));
        }
        targets.insert(name.as_str(), decl);
    }
    if targets.is_empty() {
        return Ok((Vec::new(), BTreeSet::new()));
    }
    let src = pm.src.as_str();
    let toks = pm.toks.as_slice();
    let close_map = build_close_map(src, toks);
    let mut edits = Vec::new();
    let mut mutated = BTreeSet::new();
    let mut shadowed: HashSet<&str> = HashSet::new();
    let mut drop_cursor = 0usize;

    for (idx, tok) in toks.iter().enumerate() {
        while drop_cursor < pm.drop_ranges.len() && pm.drop_ranges[drop_cursor].1 <= idx {
            drop_cursor += 1;
        }
        if drop_cursor < pm.drop_ranges.len() && idx >= pm.drop_ranges[drop_cursor].0 {
            continue;
        }
        if (tok.is_punct(src, "[") && !is_member_bracket(src, toks, idx)) || tok.is_punct(src, "{")
        {
            let close = close_map[idx];
            let followed_by_assign = close < toks.len()
                && toks.get(close + 1).is_some_and(|n| {
                    n.is_punct(src, "=") || n.is_ident(src, "of") || n.is_ident(src, "in")
                });
            if followed_by_assign {
                let is_decl = idx > 0
                    && toks[idx - 1].kind == TokKind::Ident
                    && matches!(toks[idx - 1].text(src), "const" | "let" | "var");
                let mut bound = Vec::new();
                if parse_binding_pattern(&pm.path, src, toks, idx, &mut bound).is_ok() {
                    for (bname, bpos) in bound {
                        if let Some((&key, decl)) = targets.get_key_value(bname.as_str()) {
                            if decl.decl_toks.contains(&bpos) {
                                continue;
                            }
                            if is_decl {
                                shadowed.insert(key);
                            } else {
                                return Err(BundleError::new(
                                    &pm.path,
                                    format!("unsupported destructuring of mutable export '{key}'"),
                                ));
                            }
                        }
                    }
                } else if !is_decl {
                    for (off, t) in toks[idx + 1..close].iter().enumerate() {
                        let pos = idx + 1 + off;
                        if t.kind == TokKind::Ident && !is_after_dot(src, toks, pos) {
                            if let Some(decl) = targets.get(t.text(src)) {
                                if !decl.decl_toks.contains(&pos)
                                    && !toks.get(pos + 1).is_some_and(|n| n.is_punct(src, "("))
                                {
                                    return Err(BundleError::new(
                                        &pm.path,
                                        format!(
                                            "unsupported destructuring of mutable export '{}'",
                                            t.text(src)
                                        ),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            continue;
        }
        if tok.is_ident(src, "for") && !is_after_dot(src, toks, idx) {
            let p = if toks.get(idx + 1).is_some_and(|n| n.is_ident(src, "await")) {
                idx + 2
            } else {
                idx + 1
            };
            if toks.get(p).is_some_and(|n| n.is_punct(src, "("))
                && toks
                    .get(p + 2)
                    .is_some_and(|n| n.is_ident(src, "of") || n.is_ident(src, "in"))
            {
                if let Some(nt) = toks.get(p + 1).filter(|n| n.kind == TokKind::Ident) {
                    if targets.contains_key(nt.text(src)) {
                        return Err(BundleError::new(
                            &pm.path,
                            format!(
                                "unsupported for-loop target on mutable export '{}'",
                                nt.text(src)
                            ),
                        ));
                    }
                }
            }
            continue;
        }
        if tok.is_punct(src, "(") {
            let close = close_map[idx];
            let is_params = close < toks.len()
                && toks
                    .get(close + 1)
                    .is_some_and(|n| n.is_punct(src, "{") || n.is_punct(src, "=>"));
            if is_params {
                for t in &toks[idx + 1..close] {
                    if t.kind == TokKind::Ident {
                        if let Some((&key, _)) = targets.get_key_value(t.text(src)) {
                            shadowed.insert(key);
                        }
                    }
                }
            }
            continue;
        }
        if tok.kind != TokKind::Ident || is_after_dot(src, toks, idx) {
            continue;
        }
        let Some((&name, decl)) = targets.get_key_value(tok.text(src)) else {
            continue;
        };
        if decl.decl_toks.contains(&idx) {
            continue;
        }
        if idx > 0
            && toks[idx - 1].kind == TokKind::Ident
            && matches!(
                toks[idx - 1].text(src),
                "const" | "let" | "var" | "function" | "class"
            )
        {
            shadowed.insert(name);
        }
        if toks.get(idx + 1).is_some_and(|n| n.is_punct(src, "=>")) {
            shadowed.insert(name);
        }
        if let Some(prev) = idx.checked_sub(1).and_then(|p| toks.get(p)) {
            if prev.kind == TokKind::Punct && matches!(prev.text(src), "++" | "--") {
                mutated.insert(name.to_string());
                edits.push(MutationEdit::Wrap {
                    local: name.to_string(),
                    start: idx - 1,
                    end: idx + 1,
                });
                continue;
            }
        }
        if let Some(next) = toks.get(idx + 1) {
            if !next.nl_before
                && next.kind == TokKind::Punct
                && matches!(next.text(src), "++" | "--")
            {
                mutated.insert(name.to_string());
                edits.push(MutationEdit::Postfix {
                    local: name.to_string(),
                    start: idx,
                    end: idx + 2,
                });
                continue;
            }
            if next.kind == TokKind::Punct && is_assign_op(next.text(src)) {
                let (rhs_end, ended_by_asi) = scan_assign_expr_end(src, toks, idx + 2);
                if rhs_end == idx + 2 || ended_by_asi {
                    return Err(BundleError::new(
                        &pm.path,
                        format!("ambiguous assignment to mutable export '{name}'"),
                    ));
                }
                mutated.insert(name.to_string());
                edits.push(MutationEdit::Wrap {
                    local: name.to_string(),
                    start: idx,
                    end: rhs_end,
                });
            }
        }
    }

    if !mutated.is_empty() {
        for (idx, tok) in toks.iter().enumerate() {
            if tok.kind != TokKind::Ident
                || is_after_dot(src, toks, idx)
                || !matches!(tok.text(src), "const" | "let" | "var")
            {
                continue;
            }
            let mut j = idx + 1;
            let mut bound = Vec::new();
            while j < toks.len() {
                let Ok(next) = parse_binding_pattern(&pm.path, src, toks, j, &mut bound) else {
                    break;
                };
                j = next;
                if j < toks.len() && toks[j].is_punct(src, "=") {
                    let (end, _) = scan_assign_expr_end(src, toks, j + 1);
                    j = end;
                }
                if j < toks.len() && toks[j].is_punct(src, ",") {
                    j += 1;
                } else {
                    break;
                }
            }
            for (bname, bpos) in bound {
                if let Some((&key, decl)) = targets.get_key_value(bname.as_str()) {
                    if !decl.decl_toks.contains(&bpos) {
                        shadowed.insert(key);
                    }
                }
            }
        }
    }
    for name in &mutated {
        if shadowed.contains(name.as_str()) {
            return Err(BundleError::new(
                &pm.path,
                format!("unsupported shadowed mutable export '{name}'"),
            ));
        }
    }
    if !edits.is_empty() {
        for (i, t) in toks.iter().enumerate() {
            if t.is_ident(src, "class") && !is_after_dot(src, toks, i) {
                let mut k = i + 1;
                if toks
                    .get(k)
                    .is_some_and(|n| n.kind == TokKind::Ident && !n.is_ident(src, "extends"))
                {
                    k += 1;
                }
                let end = find_class_body_end(&pm.path, src, toks, k)?;
                if let Some(MutationEdit::Wrap { local, .. }) = edits.iter().find(|e| match e {
                    MutationEdit::Wrap { start, .. } => *start > i && *start < end,
                    MutationEdit::Postfix { .. } => false,
                }) {
                    return Err(BundleError::new(
                        &pm.path,
                        format!("unsupported mutable export '{local}' assigned inside class"),
                    ));
                }
            }
        }
    }
    Ok((edits, mutated))
}

/// Returns true if any identifier in `names` appears at module top level outside
/// function/method/arrow bodies (used to reject eager cyclic reads that rely on
/// cross-module function hoisting or TDZ before the defining module executes).
pub(super) fn has_top_level_ref(pm: &ParsedModule, names: &HashSet<&str>) -> bool {
    if names.is_empty() {
        return false;
    }
    let src = pm.src.as_str();
    let toks = pm.toks.as_slice();
    let close_map = build_close_map(src, toks);
    let mut i = 0usize;
    while i < toks.len() {
        if in_ranges(&pm.drop_ranges, i) {
            i += 1;
            continue;
        }
        let t = &toks[i];
        let is_iife_end = |end: usize| -> bool {
            toks.get(end).is_some_and(|n| n.is_punct(src, "("))
                || (toks.get(end).is_some_and(|n| n.is_punct(src, ")"))
                    && toks.get(end + 1).is_some_and(|n| n.is_punct(src, "(")))
        };
        if t.is_ident(src, "function") && !is_after_dot(src, toks, i) {
            let mut k = i + 1;
            if toks.get(k).is_some_and(|n| n.is_punct(src, "*")) {
                k += 1;
            }
            if toks.get(k).is_some_and(|n| n.kind == TokKind::Ident) {
                k += 1;
            }
            if toks.get(k).is_some_and(|n| n.is_punct(src, "(")) {
                let cp = close_map[k];
                if cp < toks.len() && toks.get(cp + 1).is_some_and(|n| n.is_punct(src, "{")) {
                    let cb = close_map[cp + 1];
                    if cb < toks.len() && !is_iife_end(cb + 1) {
                        i = cb + 1;
                        continue;
                    }
                }
            }
        }
        if t.is_punct(src, "=>") {
            if let Ok((_, end)) = arrow_body_span(&pm.path, src, toks, i + 1) {
                if !is_iife_end(end) {
                    i = end;
                    continue;
                }
            }
        }
        if t.is_punct(src, "(") {
            let cp = close_map[i];
            let prev_is_ctrl = i > 0
                && toks[i - 1].kind == TokKind::Ident
                && matches!(
                    toks[i - 1].text(src),
                    "if" | "while" | "for" | "switch" | "catch" | "with"
                );
            if !prev_is_ctrl
                && cp < toks.len()
                && toks.get(cp + 1).is_some_and(|n| n.is_punct(src, "{"))
            {
                let cb = close_map[cp + 1];
                if cb < toks.len() {
                    i = cb + 1;
                    continue;
                }
            }
        }
        let is_obj_key = i > 0
            && (toks[i - 1].is_punct(src, "{") || toks[i - 1].is_punct(src, ","))
            && toks.get(i + 1).is_some_and(|n| n.is_punct(src, ":"));
        if t.kind == TokKind::Ident
            && !is_after_dot(src, toks, i)
            && names.contains(t.text(src))
            && !is_obj_key
        {
            return true;
        }
        i += 1;
    }
    false
}

