"""Deterministic zero-dependency ES2022 & CSS comment/whitespace stripper and manifest hash.

Shared by `clients/web/scripts/build_frontend.sh` and `tools/verify/doctor.sh` (#10g).
Preserves identifier
names unmangled, preserves exact string/template/regex literal contents (including regex literals
starting `${...}` template interpolations and quoted CSS strings), and preserves ASI newlines.
"""

from __future__ import annotations

import hashlib
import re
from typing import Mapping

EXCLUDED_CORE_BUDGET_REL = frozenset({"transports/memory.js", "sw.js", "plot_math.js"})

_CSS_TOK_RE = re.compile(r'("(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\')|(/\*[\s\S]*?\*/)')

_NL_CHARS = "\n\r\u2028\u2029"
_REGEX_PREV_KW = frozenset({
    "return", "throw", "case", "default", "delete", "void", "typeof",
    "in", "instanceof", "new", "yield", "await", "of", "else", "do",
})
_REGEX_PREV_PUNCT = frozenset({
    "(", "[", "{", "}", ",", ";", ":", "?", "=", "+=", "-=", "*=", "/=", "%=",
    "**=", "<<=", ">>=", ">>>=", "&=", "^=", "|=", "&&=", "||=", "??=",
    "==", "!=", "===", "!==", "<", "<=", ">", ">=", "+", "-", "*", "/", "%",
    "**", "<<", ">>", ">>>", "&", "|", "^", "!", "~", "&&", "||", "??", "=>", "...",
})
_COND_PAREN_KW = frozenset({"if", "while", "for", "with"})
_ASI_RESTRICTED_KW = frozenset({"return", "throw", "break", "continue", "yield", "async"})
_CONT_KW = frozenset({"in", "instanceof", "of", "as", "from", "else", "catch", "finally", "while"})
_MULTI_PUNCT = (
    ">>>=", "===", "!==", ">>>", "<<=", ">>=", "**=", "&&=", "||=", "??=", "...",
    "=>", "==", "!=", "<=", ">=", "<<", ">>", "**", "&&", "||", "??",
    "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
)
_MULTI_PUNCT_BY_FIRST: dict[str, tuple[str, ...]] = {}
for _mp in _MULTI_PUNCT:
    _MULTI_PUNCT_BY_FIRST.setdefault(_mp[0], ())
    _MULTI_PUNCT_BY_FIRST[_mp[0]] = _MULTI_PUNCT_BY_FIRST[_mp[0]] + (_mp,)
_ID_ASCII_CONT_RE = re.compile(r"[A-Za-z0-9_$]+")
_STMT_END_KIND = frozenset({"id", "num", "str", "tpl_end", "tpl", "re"})
_STMT_END_PUNCT = frozenset({")", "]", "}", "++", "--"})
_STMT_START_KIND = frozenset({"id", "num", "str", "tpl_head", "tpl", "re"})
_STMT_START_PUNCT = frozenset({"{", "!", "~", "++", "--"})


def _minify_css_gap(span: str) -> str:
    span = re.sub(r"\s+", " ", span)
    span = re.sub(r"\s*([{};,>~])\s*", r"\1", span)
    span = re.sub(r":\s+(?![;}])", ":", span)
    span = re.sub(r"\(\s+", "(", span)
    span = re.sub(r"\s+\)", ")", span)
    return span.replace(";}", "}")


def minify_css(src: str) -> str:
    """Strips CSS comments and redundant whitespace without touching quoted string literals."""
    out: list[str] = []
    gap: list[str] = []
    pos = 0
    for m in _CSS_TOK_RE.finditer(src):
        if m.start() > pos:
            gap.append(src[pos:m.start()])
        quoted = m.group(1)
        if quoted is not None:
            if gap:
                out.append(_minify_css_gap("".join(gap)))
                gap.clear()
            out.append(quoted)
        else:
            gap.append(" ")
        pos = m.end()
    if pos < len(src):
        gap.append(src[pos:])
    if gap:
        out.append(_minify_css_gap("".join(gap)))
    if out and not out[0].startswith(('"', "'")):
        out[0] = out[0].lstrip()
    if out and not out[-1].startswith(('"', "'")):
        out[-1] = out[-1].rstrip()
    return "".join(out) + "\n"


def is_id_start(ch: str) -> bool:
    return ch in "_$#" or ch.isalpha()


def is_id_cont(ch: str) -> bool:
    return ch in "_$" or ch.isalnum()


def _scan_tpl(src: str, i: int, n: int) -> tuple[str, int, bool]:
    start = i - 1
    while i < n:
        ch = src[i]
        if ch == "\\":
            i += 2
        elif ch == "`":
            return src[start:i + 1], i + 1, False
        elif ch == "$" and i + 1 < n and src[i + 1] == "{":
            return src[start:i + 2], i + 2, True
        else:
            i += 1
    return src[start:], n, False


def tokenize_js(src: str) -> list[tuple[str, str, bool, int, int]]:
    """Tokenizes ES2022 source into `(kind, text, preceded_by_newline, start, end)` tuples."""
    n, i = len(src), 0
    toks: list[tuple[str, str, bool, int, int]] = []
    tpl_braces: list[int] = []
    cond_parens: list[bool] = []
    pk, pv = "", ""
    after_prop_dot = False
    nl = False
    close_cond = False

    def can_regex() -> bool:
        if not pk or close_cond or pk in ("tpl_head", "tpl_mid"):
            return True
        if pk == "punct":
            return pv in _REGEX_PREV_PUNCT
        return pk == "id" and not after_prop_dot and pv in _REGEX_PREV_KW

    def push(k: str, v: str, s: int, e: int) -> None:
        nonlocal pk, pv, after_prop_dot, nl, close_cond
        close_cond = False
        if k == "punct" and v == "(":
            cond_parens.append(pk == "id" and not after_prop_dot and pv in _COND_PAREN_KW)
        elif k == "punct" and v == ")" and cond_parens:
            close_cond = cond_parens.pop()
        after_prop_dot = k == "id" and pk == "punct" and pv in (".", "?.")
        toks.append((k, v, nl, s, e))
        pk, pv, nl = k, v, False

    while i < n:
        ch = src[i]
        if ch in " \t\f\v":
            i += 1
        elif ch in _NL_CHARS:
            nl = True
            i += 1
        elif ch == "/" and i + 1 < n and src[i + 1] == "/":
            i += 2
            while i < n and src[i] not in _NL_CHARS:
                i += 1
        elif ch == "/" and i + 1 < n and src[i + 1] == "*":
            end = src.find("*/", i + 2)
            seg = src[i + 2:] if end < 0 else src[i + 2:end]
            if any(c in seg for c in _NL_CHARS):
                nl = True
            i = n if end < 0 else end + 2
        elif ch in ("'", '"'):
            j = i + 1
            while j < n:
                if src[j] == "\\":
                    j += 2
                elif src[j] == ch:
                    j += 1
                    break
                else:
                    j += 1
            push("str", src[i:j], i, j)
            i = j
        elif ch == "`":
            s0 = i
            lit, i, has_expr = _scan_tpl(src, i + 1, n)
            if has_expr:
                tpl_braces.append(0)
            push("tpl_head" if has_expr else "tpl", lit, s0, i)
        elif ch == "}" and tpl_braces and tpl_braces[-1] == 0:
            s0 = i
            tpl_braces.pop()
            lit, i, has_expr = _scan_tpl(src, i + 1, n)
            if has_expr:
                tpl_braces.append(0)
            push("tpl_mid" if has_expr else "tpl_end", lit, s0, i)
        elif ch == "/" and can_regex():
            j = i + 1
            in_cls = False
            while j < n:
                rc = src[j]
                if rc == "\\":
                    j += 2
                    continue
                if rc == "[":
                    in_cls = True
                elif rc == "]":
                    in_cls = False
                elif rc == "/" and not in_cls:
                    j += 1
                    while j < n and src[j].isalpha():
                        j += 1
                    break
                j += 1
            push("re", src[i:j], i, j)
            i = j
        elif ch.isdigit() or (ch == "." and i + 1 < n and src[i + 1].isdigit()):
            j = i + 1
            while j < n and (src[j].isalnum() or src[j] in "._"):
                if src[j] in "eE" and j + 1 < n and src[j + 1] in "+-":
                    j += 2
                    continue
                j += 1
            push("num", src[i:j], i, j)
            i = j
        elif is_id_start(ch) or (ch == "\\" and i + 1 < n and src[i + 1] == "u"):
            m_id = _ID_ASCII_CONT_RE.match(src, i)
            j = m_id.end() if m_id else i + 1
            while j < n and (is_id_cont(src[j]) or (src[j] == "\\" and j + 1 < n and src[j + 1] == "u")):
                if src[j] == "\\":
                    j += 2
                    continue
                j += 1
            push("id", src[i:j], i, j)
            i = j
        elif ch == "?" and i + 1 < n and src[i + 1] == "." and not (i + 2 < n and src[i + 2].isdigit()):
            push("punct", "?.", i, i + 2)
            i += 2
        else:
            cands = _MULTI_PUNCT_BY_FIRST.get(ch)
            matched = ""
            if cands:
                for mp in cands:
                    if src.startswith(mp, i):
                        matched = mp
                        break
            if matched:
                push("punct", matched, i, i + len(matched))
                i += len(matched)
            else:
                if ch == "{" and tpl_braces:
                    tpl_braces[-1] += 1
                elif ch == "}" and tpl_braces:
                    tpl_braces[-1] -= 1
                push("punct", ch, i, i + 1)
                i += 1
    return toks


def _num_needs_dot_space(pv: str) -> bool:
    low = pv.lower()
    if low.endswith("n"):
        return False
    if low.startswith(("0x", "0b", "0o")):
        return True
    return "." not in low and "e" not in low


def minify_js(src: str) -> str:
    """Strips comments and insignificant whitespace while keeping identifiers unmangled."""
    toks = tokenize_js(src)
    out: list[str] = []
    pk, pv = "", ""
    after_prop_dot = False
    for k, v, nl, _, _ in toks:
        if pk:
            sep = ""
            if nl and (
                (pk == "id" and not after_prop_dot and pv in _ASI_RESTRICTED_KW)
                or (k == "punct" and v in ("++", "--"))
                or (
                    (pk in _STMT_END_KIND or (pk == "punct" and pv in _STMT_END_PUNCT))
                    and (k in _STMT_START_KIND or (k == "punct" and v in _STMT_START_PUNCT))
                    and not (pk == "id" and not after_prop_dot and pv in _REGEX_PREV_KW)
                    and not (k == "id" and v in _CONT_KW)
                )
            ):
                sep = "\n"
            else:
                a, b = pv[-1], v[0]
                if (
                    (is_id_cont(a) and (is_id_cont(b) or b in "\\#"))
                    or (pk == "re" and is_id_cont(b))
                    or (a == "+" and b == "+")
                    or (a == "-" and b == "-")
                    or (pv == "--" and b == ">")
                    or (a == "/" and b in "/*")
                    or (pv == "<" and b == "!")
                    or (pk == "num" and b == "." and _num_needs_dot_space(pv))
                ):
                    sep = " "
            if sep:
                out.append(sep)
        after_prop_dot = k == "id" and pk == "punct" and pv in (".", "?.")
        out.append(v)
        pk, pv = k, v
    return "".join(out)


def minify_js_bytes(src: str) -> bytes:
    return minify_js(src).encode("utf-8")


def compute_asset_manifest_hash(assets: Mapping[str, Mapping[str, object]]) -> str:
    """Computes the canonical 16-hex SHA-256 `asset_manifest_hash` over sorted `assets`."""
    h = hashlib.sha256()
    for key in sorted(assets):
        entry = assets[key]
        record = (
            f"{key}\0{entry['sha256']}\0{entry['sha16']}\0"
            f"{entry['bytes']}\0{entry['gzip_bytes']}\0{entry['mime']}\n"
        )
        h.update(record.encode("utf-8"))
    return h.hexdigest()[:16]
