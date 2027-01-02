"""Deterministic static guards for path-encoded execution-zone files.

Canonical filename conventions (zero dual aliases):
- ``*_hot.rs``: latency-critical Rust request/query handlers and projections.
  Forbids subprocess spawning, blocking ``std::fs``/``std::net``/
  ``thread::sleep``
  (and blocking runtime/config-file reads), and unbounded full-store or
  from-seq-0 scans. Ignores comments, string/char literals, and strictly
  test-only ``#[cfg(...)]`` items (while still scanning ``#[cfg(not(test))]``
  and ``#[cfg(any(test, ...))]``).
- ``*_render.ts``: pure synchronous TypeScript DOM render modules.
  Forbids network/storage I/O, ``innerHTML``/raw-HTML wipes, timers, worker
  spawns, dynamic eval, and forced synchronous layout reads/thrash. Ignores
  comments and plain string contents while still scanning template-literal
  ``${...}`` expressions, bracket property access (``el['innerHTML']``), and
  forbidden module imports.
"""

from __future__ import annotations

import json
import os
import pathlib
import posixpath
import re
import tomllib
import types
from typing import Iterable, Mapping

SKIP_DIRS = frozenset({"target", ".git", ".jj", "__pycache__", "node_modules"})

# Pure, non-blocking address/error types under std::net that perform zero I/O.
_PURE_STD_NET_ITEMS = frozenset({
    "AddrParseError",
    "IpAddr",
    "Ipv4Addr",
    "Ipv6Addr",
    "SocketAddr",
    "SocketAddrV4",
    "SocketAddrV6",
})

_FORBIDDEN_RUST_USE_PREFIXES: tuple[tuple[str, str], ...] = (
    (
        "std::process",
        "subprocess spawning (`std::process`) forbidden in *_hot.rs",
    ),
    (
        "tokio::process",
        "subprocess spawning (`tokio::process`) forbidden in *_hot.rs",
    ),
    (
        "process_wrap",
        "subprocess spawning (`process_wrap`) forbidden in *_hot.rs",
    ),
    (
        "impromptu_core::child",
        "subprocess spawning (`impromptu_core::child`) forbidden in *_hot.rs",
    ),
    ("std::fs", "blocking filesystem I/O (`std::fs`) forbidden in *_hot.rs"),
    ("walkdir", "blocking directory walk (`walkdir`) forbidden in *_hot.rs"),
    (
        "ignore::Walk",
        "blocking directory walk (`ignore::Walk*`) forbidden in *_hot.rs",
    ),
    (
        "std::os::unix::net",
        "blocking network I/O (`std::os::unix::net`) forbidden in *_hot.rs",
    ),
    (
        "reqwest::blocking",
        "blocking network I/O (`reqwest::blocking`) forbidden in *_hot.rs",
    ),
    (
        "std::thread::sleep",
        "blocking sleep (`std::thread::sleep`) forbidden in *_hot.rs",
    ),
    (
        "std::thread::park",
        "blocking thread park (`std::thread::park*`) forbidden in *_hot.rs",
    ),
    (
        "tokio::task::block_in_place",
        "blocking `tokio::task::block_in_place` forbidden in *_hot.rs",
    ),
    (
        "nix::unistd::fork",
        "subprocess spawning (`nix::unistd::fork`) forbidden in *_hot.rs",
    ),
    (
        "nix::unistd::exec",
        "subprocess spawning (`nix::unistd::exec*`) forbidden in *_hot.rs",
    ),
    (
        "nix::unistd::sleep",
        "blocking sleep (`nix::unistd::sleep`) forbidden in *_hot.rs",
    ),
    (
        "nix::spawn",
        "subprocess spawning (`nix::spawn`) forbidden in *_hot.rs",
    ),
)

_FORBIDDEN_RUST_PATTERNS: tuple[tuple[re.Pattern[str], str], ...] = (
    (
        re.compile(r"\b(?:std|tokio)\s*::\s*process\b"),
        "subprocess spawning (`process`) forbidden in *_hot.rs",
    ),
    (
        re.compile(r"\b(?:process_wrap|impromptu_core\s*::\s*child)\b"),
        "subprocess spawning helper forbidden in *_hot.rs",
    ),
    (
        re.compile(r"\bCommand\s*::\s*new\b|\bCommandExt\b|\bposix_spawn\w*\b"),
        (
            "subprocess spawning (`Command::new`/`posix_spawn`) forbidden in"
            " *_hot.rs"
        ),
    ),
    (
        re.compile(
            r"\bnix\s*::\s*(?:spawn|unistd\s*::\s*(?:fork|vfork|exec\w*))\b"
        ),
        "subprocess spawning (`nix`) forbidden in *_hot.rs",
    ),
    (
        re.compile(r"\bstd\s*::\s*fs\b"),
        "blocking filesystem I/O (`std::fs`) forbidden in *_hot.rs",
    ),
    (
        re.compile(r"\bwalkdir\b|\bWalkDir\b|\bignore\s*::\s*Walk\w*\b"),
        "blocking directory walk forbidden in *_hot.rs",
    ),
    (
        re.compile(
            r"\.\s*(?:read_dir|canonicalize|symlink_metadata"
            r"|is_file|is_dir)\s*\("
        ),
        "blocking filesystem probe/walk method forbidden in *_hot.rs",
    ),
    (
        re.compile(r"\bload_config_json\b"),
        (
            "synchronous disk config load (`load_config_json`) forbidden in"
            " *_hot.rs; read cached config from background state"
        ),
    ),
    (
        re.compile(r"\bstd\s*::\s*os\s*::\s*unix\s*::\s*net\b"),
        "blocking network I/O (`std::os::unix::net`) forbidden in *_hot.rs",
    ),
    (
        re.compile(r"\breqwest\s*::\s*blocking\b"),
        "blocking network I/O (`reqwest::blocking`) forbidden in *_hot.rs",
    ),
    (
        re.compile(
            r"\b(?:TcpStream|UnixStream)\s*::\s*connect\w*\b"
            r"|\b(?:TcpListener|UdpSocket|UnixListener|UnixDatagram)"
            r"\s*::\s*bind\b"
            r"|\bToSocketAddrs\b|\.\s*to_socket_addrs\s*\("
        ),
        "blocking socket/DNS I/O forbidden in *_hot.rs",
    ),
    (
        re.compile(
            r"\b(?:std\s*::\s*)?thread\s*::\s*(?:sleep|park|park_timeout)\b"
            r"|\bnix\s*::\s*unistd\s*::\s*sleep\b"
        ),
        "blocking thread sleep/park forbidden in *_hot.rs",
    ),
    (
        re.compile(r"\bblock_in_place\s*\(|\bblock_on\s*\("),
        (
            "blocking runtime call (`block_in_place`/`block_on`) forbidden in"
            " *_hot.rs"
        ),
    ),
    (
        re.compile(r"\bNodeQuery\s*::\s*default\s*\("),
        (
            "unbounded `NodeQuery::default()` forbidden in *_hot.rs; pass"
            " explicit `limit: Some(...)`"
        ),
    ),
    (
        re.compile(
            r"\b(?:load_all_bindings|collect_all_nodes_by_tag"
            r"|query_all_nodes_by_tag)\b"
        ),
        "unbounded full-tag Store scan helper forbidden in *_hot.rs",
    ),
)

_ZERO_LIT_RE = re.compile(r"^0(?:_?0)*(?:u8|u16|u32|u64|u128|usize|i64)?$")
_STD_NET_REF_RE = re.compile(r"\bstd\s*::\s*net(?:\s*::\s*([A-Za-z_]\w*))?\b")
_ROOT_ALIAS_CRATES = frozenset({"std", "tokio", "nix", "reqwest", "ignore"})
_BOUNDED_QUERY_STRUCTS = frozenset({"NodeQuery", "Nodes", "NodeTagEntries"})
_EVENTS_SINCE_CALL_RE = re.compile(r"\bevents_since\s*\(")
_EVENTS_QUERY_CALL_RE = re.compile(r"\bevents_query\s*\(")
_TAG_ENTRIES_CALL_RE = re.compile(r"\btag_entries_page\s*\(")
_TABLE_QUERY_RE = re.compile(r"\bTableQuery\s*::\s*(?:new|default)\s*\(\s*\)")
_LOOP_RE = re.compile(r"\b(?:while|loop|for)\b")


def is_rust_hot_path(rel: str) -> bool:
  """Returns True when ``rel`` is a production ``*_hot.rs`` file."""
  norm = f"/{rel.replace(os.sep, '/')}"
  if "/tests/" in norm:
    return False
  name = norm.rsplit("/", 1)[-1]
  return name.endswith("_hot.rs") and len(name) > len("_hot.rs")


def is_ts_render_path(rel: str) -> bool:
  """Returns True when ``rel`` is a production ``*_render.ts`` file."""
  norm = f"/{rel.replace(os.sep, '/')}"
  if "/tests/" in norm or "/dist/" in norm:
    return False
  name = norm.rsplit("/", 1)[-1]
  return name.endswith("_render.ts") and len(name) > len("_render.ts")


def _blank_preserving_newlines(s: str) -> str:
  return "".join("\n" if ch == "\n" else " " for ch in s)


def _line_of(text: str, pos: int) -> int:
  return text.count("\n", 0, pos) + 1


def _find_matching(
    text: str, open_idx: int, open_ch: str, close_ch: str
) -> int:
  """Returns the index of the delimiter matching ``open_idx``, or ``-1``."""
  depth = 0
  i = open_idx
  n = len(text)
  while i < n:
    ch = text[i]
    if ch == open_ch:
      depth += 1
    elif ch == close_ch:
      depth -= 1
      if depth == 0:
        return i
    i += 1
  return -1


def _split_top_level(text: str, sep: str = ",") -> list[str]:
  """Splits ``text`` on ``sep`` outside nested ``()``, ``[]``, and ``{}``."""
  parts: list[str] = []
  depth = 0
  start = 0
  for i, ch in enumerate(text):
    if ch in "([{":
      depth += 1
    elif ch in ")]}":
      depth = max(0, depth - 1)
    elif ch == sep and depth == 0:
      parts.append(text[start:i])
      start = i + 1
  parts.append(text[start:])
  return parts


def mask_rust_comments_and_literals(
    text: str,
    *,
    keep_strings: bool = False,
) -> str:
  """Masks Rust comments (and string/char literals unless ``keep_strings``)."""
  out: list[str] = []
  n = len(text)
  i = 0
  block_depth = 0
  while i < n:
    ch = text[i]
    if block_depth > 0:
      if ch == "/" and i + 1 < n and text[i + 1] == "*":
        block_depth += 1
        out.append("  ")
        i += 2
      elif ch == "*" and i + 1 < n and text[i + 1] == "/":
        block_depth -= 1
        out.append("  ")
        i += 2
      else:
        out.append("\n" if ch == "\n" else " ")
        i += 1
      continue
    if ch == "/" and i + 1 < n and text[i + 1] == "/":
      while i < n and text[i] != "\n":
        out.append(" ")
        i += 1
      continue
    if ch == "/" and i + 1 < n and text[i + 1] == "*":
      block_depth = 1
      out.append("  ")
      i += 2
      continue
    at_word_start = i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")
    # Raw strings: r"...", r#"..."#, br#"..."#, cr#"..."#
    if at_word_start and (
        ch == "r"
        or (ch in ("b", "c") and i + 1 < n and text[i + 1] == "r")
    ):
      j = i + (2 if ch in ("b", "c") else 1)
      hashes = 0
      while j < n and text[j] == "#":
        hashes += 1
        j += 1
      if j < n and text[j] == '"':
        end_seq = '"' + ("#" * hashes)
        idx = text.find(end_seq, j + 1)
        stop = n if idx == -1 else idx + len(end_seq)
        out.append(
            text[i:stop]
            if keep_strings
            else _blank_preserving_newlines(text[i:stop])
        )
        i = stop
        continue
    # Normal, byte, and C strings: "...", b"...", c"..."
    if ch == '"' or (
        at_word_start and ch in ("b", "c") and i + 1 < n and text[i + 1] == '"'
    ):
      start = i
      i += 1 if ch == '"' else 2
      while i < n:
        if text[i] == "\\":
          i = min(n, i + 2)
        elif text[i] == '"':
          i += 1
          break
        else:
          i += 1
      out.append(
          text[start:i]
          if keep_strings
          else _blank_preserving_newlines(text[start:i])
      )
      continue
    # Char literals (avoid matching lifetimes like `'a` or `'static`).
    if ch == "'" and i + 1 < n:
      if text[i + 1] == "\\":
        end = text.find("'", i + 2)
        if end != -1 and end - i <= 12 and "\n" not in text[i:end]:
          out.append(" " * (end - i + 1))
          i = end + 1
          continue
      elif i + 2 < n and text[i + 2] == "'" and text[i + 1] != "\n":
        out.append("   ")
        i += 3
        continue
    out.append(ch)
    i += 1
  return "".join(out)


def _is_test_only_cfg(expr: str) -> bool:
  """Returns True only when a Rust ``cfg(...)`` predicate implies ``test``."""
  s = expr.strip()
  if s == "test":
    return True
  m = re.match(r"^(all|any|not)\s*\((.*)\)$", s, flags=re.S)
  if not m:
    return False
  op = m.group(1)
  open_p = s.index("(")
  if _find_matching(s, open_p, "(", ")") != len(s) - 1:
    return False
  inner = s[open_p + 1 : -1]
  if op == "not":
    return False
  args = [a.strip() for a in _split_top_level(inner) if a.strip()]
  if not args:
    return False
  if op == "all":
    return any(_is_test_only_cfg(a) for a in args)
  return all(_is_test_only_cfg(a) for a in args)


def mask_rust_cfg_test(clean: str) -> str:
  """Masks strictly test-only ``#[cfg(...)]`` items, keeping offsets/lines."""
  chars = list(clean)
  n = len(clean)
  i = 0
  while i < n:
    if clean[i] == "#":
      j = i + 1
      while j < n and clean[j].isspace():
        j += 1
      if j < n and clean[j] == "[":
        close_b = _find_matching(clean, j, "[", "]")
        if close_b != -1:
          attr = clean[j + 1 : close_b].strip()
          if re.match(r"^cfg\s*\(", attr):
            op = attr.index("(")
            cp = _find_matching(attr, op, "(", ")")
            if cp == len(attr) - 1 and _is_test_only_cfg(attr[op + 1 : cp]):
              end = _find_rust_item_end(clean, close_b + 1)
              for k in range(i, end):
                if chars[k] != "\n":
                  chars[k] = " "
              i = end
              continue
    i += 1
  return "".join(chars)


def _find_rust_item_end(clean: str, pos: int) -> int:
  """Returns the exclusive end offset of the Rust item starting at ``pos``."""
  n = len(clean)
  i = pos
  # Skip whitespace and any stacked outer attributes (e.g. #[path = "..."]).
  while i < n:
    while i < n and clean[i].isspace():
      i += 1
    if i < n and clean[i] == "#":
      j = i + 1
      while j < n and clean[j].isspace():
        j += 1
      if j < n and clean[j] == "[":
        cb = _find_matching(clean, j, "[", "]")
        if cb != -1:
          i = cb + 1
          continue
    break
  # Determine if this is a semicolon-terminated item (`use`, `const`, `static`,
  # `type`, `let`, `extern crate`) even if it contains `{...}`
  # (e.g. `use a::{b};`).
  head = clean[i:]
  head_no_vis = re.sub(
      r"^pub(?:\s*\([^)]*\))?\s+", "", head, count=1, flags=re.S
  )
  semi_item = bool(
      re.match(r"^(?:use|const|static|type|let|extern\s+crate)\b", head_no_vis)
  )
  brace = 0
  paren = 0
  bracket = 0
  seen_brace = False
  while i < n:
    ch = clean[i]
    if ch == "(":
      paren += 1
    elif ch == ")":
      paren = max(0, paren - 1)
    elif ch == "[":
      bracket += 1
    elif ch == "]":
      bracket = max(0, bracket - 1)
    elif ch == "{":
      brace += 1
      if paren == 0 and bracket == 0:
        seen_brace = True
    elif ch == "}":
      if brace == 0:
        return i
      brace -= 1
      if not semi_item and seen_brace and brace == 0 and paren == 0:
        return i + 1
    elif ch == ";" and brace == 0 and paren == 0 and bracket == 0:
      return i + 1
    i += 1
  return n


def _expand_use_tree(prefix: str, tree: str) -> list[tuple[str, str | None]]:
  """Expands a Rust ``use`` tree into ``(canonical_path, local_alias)``."""
  s = tree.strip()
  if not s:
    return []
  if s.startswith("::"):
    s = s[2:].strip()
  if s.startswith("{") and _find_matching(s, 0, "{", "}") == len(s) - 1:
    out: list[tuple[str, str | None]] = []
    for part in _split_top_level(s[1:-1]):
      out.extend(_expand_use_tree(prefix, part))
    return out
  # Split leading path before any top-level `{...}`.
  brace_idx = s.find("{")
  if brace_idx != -1:
    head = s[:brace_idx].strip()
    if head.endswith("::"):
      head = head[:-2].strip()
    head_norm = re.sub(r"\s*::\s*", "::", head)
    nxt = (
        f"{prefix}::{head_norm}"
        if (prefix and head_norm)
        else (prefix or head_norm)
    )
    return _expand_use_tree(nxt, s[brace_idx:])
  alias: str | None = None
  m_as = re.match(r"^(.*?)\s+as\s+([A-Za-z_]\w*)$", s, flags=re.S)
  if m_as:
    s = m_as.group(1).strip()
    alias = m_as.group(2)
  seg = re.sub(r"\s*::\s*", "::", s)
  if seg == "self":
    full = prefix
  elif prefix:
    full = f"{prefix}::{seg}"
  else:
    full = seg
  return [(full, alias)]


def _parse_struct_fields(body: str) -> tuple[dict[str, str], bool]:
  """Parses top-level Rust struct literal fields and whether ``..`` appears."""
  fields: dict[str, str] = {}
  has_rest = False
  for part in _split_top_level(body):
    p = part.strip()
    if not p:
      continue
    if p.startswith(".."):
      has_rest = True
      continue
    m = re.match(r"^([A-Za-z_]\w*)\s*:(?!:)(.*)$", p, flags=re.S)
    if m:
      fields[m.group(1)] = m.group(2).strip()
    elif re.match(r"^[A-Za-z_]\w*$", p):
      fields[p] = p
  return fields, has_rest


def _is_explicit_some(expr: str) -> bool:
  return bool(re.match(r"^(?:(?:std|core)::option::Option::)?Some\s*\(", expr))


def _is_std_net_forbidden(full_path: str) -> bool:
  if full_path == "std::net":
    return True
  if not full_path.startswith("std::net::"):
    return False
  rest = full_path[len("std::net::") :].split("::", 1)[0]
  return rest not in _PURE_STD_NET_ITEMS


def scan_rust_hot(rel: str, text: str) -> list[tuple[str, str, str]]:
  """Scans one ``*_hot.rs`` file; returns ``(category, loc, detail)``."""
  clean = mask_rust_cfg_test(mask_rust_comments_and_literals(text))
  findings: list[tuple[int, str]] = []
  seen: set[tuple[int, str]] = set()

  def emit(pos: int, msg: str) -> None:
    ln = _line_of(clean, pos)
    key = (ln, msg)
    if key not in seen:
      seen.add(key)
      findings.append(key)

  thread_aliases: set[str] = set()
  query_aliases: dict[str, str] = {}
  use_spans: list[tuple[int, int]] = []

  # 1. Inspect `use` trees (catches grouped imports and `as` alias bypasses).
  for m in re.finditer(r"(?<![A-Za-z0-9_:])use\b", clean):
    # Skip `impl Trait + use<'a>` precise capturing.
    after = clean[m.end() :].lstrip()
    if after.startswith("<"):
      continue
    end = _find_rust_item_end(clean, m.start())
    stmt = clean[m.end() : end].strip()
    if stmt.endswith(";"):
      stmt = stmt[:-1]
    use_spans.append((m.start(), end))
    for full, alias in _expand_use_tree("", stmt):
      if full in _ROOT_ALIAS_CRATES and alias and alias != full:
        emit(
            m.start(),
            f"aliasing `{full} as {alias}` forbidden in *_hot.rs"
            " (bypasses hot-path guard)",
        )
        continue
      for pfx, reason in _FORBIDDEN_RUST_USE_PREFIXES:
        if full == pfx or full.startswith(pfx + "::") or (
            pfx.endswith(("Walk", "park", "exec")) and full.startswith(pfx)
        ):
          emit(m.start(), reason)
          break
      if _is_std_net_forbidden(full):
        emit(
            m.start(),
            f"blocking network I/O (`{full}`) forbidden in *_hot.rs",
        )
      if full == "std::thread::*":
        emit(
            m.start(),
            "wildcard `use std::thread::*` forbidden in *_hot.rs"
            " (may import blocking `sleep`/`park`)",
        )
      if full == "std::thread" and alias:
        thread_aliases.add(alias)
      if full.endswith("::StoreRead::*"):
        query_aliases["Nodes"] = "Nodes"
        query_aliases["NodeTagEntries"] = "NodeTagEntries"
        query_aliases["Edges"] = "Edges"
      leaf = full.rsplit("::", 1)[-1]
      if leaf in _BOUNDED_QUERY_STRUCTS or leaf in (
          "Edges",
          "EventsSince",
          "EventQuery",
      ):
        query_aliases[alias or leaf] = leaf

  # Also catch `extern crate std as s;`.
  for m in re.finditer(
      r"\bextern\s+crate\s+(std|tokio|nix|reqwest|ignore)"
      r"\s+as\s+([A-Za-z_]\w*)",
      clean,
  ):
    emit(
        m.start(),
        f"aliasing `extern crate {m.group(1)} as {m.group(2)}` forbidden in"
        " *_hot.rs",
    )

  def in_use(pos: int) -> bool:
    return any(a <= pos < b for a, b in use_spans)

  # 2. Direct forbidden patterns.
  for pat, msg in _FORBIDDEN_RUST_PATTERNS:
    for m in pat.finditer(clean):
      if in_use(m.start()) and any(
          tok in msg for tok in ("std::fs", "process", "walkdir", "reqwest")
      ):
        continue
      emit(m.start(), msg)

  for m in _STD_NET_REF_RE.finditer(clean):
    if in_use(m.start()):
      continue
    item = m.group(1)
    if item is None or item not in _PURE_STD_NET_ITEMS:
      emit(
          m.start(),
          f"blocking network I/O (`{m.group(0)}`) forbidden in *_hot.rs",
      )

  for alias in sorted(thread_aliases):
    pat = re.compile(
        rf"\b{re.escape(alias)}\s*::\s*(?:sleep|park|park_timeout)\b"
    )
    for m in pat.finditer(clean):
      emit(
          m.start(),
          f"blocking thread sleep/park (`{m.group(0)}`) forbidden in *_hot.rs",
      )

  # 3. `events_since(since, limit)` and `tag_entries_page(..., limit)`.
  for m in _EVENTS_SINCE_CALL_RE.finditer(clean):
    op = clean.index("(", m.start())
    cp = _find_matching(clean, op, "(", ")")
    if cp == -1:
      continue
    args = [
        a.strip() for a in _split_top_level(clean[op + 1 : cp]) if a.strip()
    ]
    if args and _ZERO_LIT_RE.match(args[0]):
      emit(
          m.start(),
          "from-seq-0 `events_since(0, ...)` scan forbidden in *_hot.rs",
      )
    if len(args) >= 2 and not _is_explicit_some(args[1]):
      emit(
          m.start(),
          "unbounded `events_since` forbidden in *_hot.rs; pass explicit"
          " `Some(limit)`",
      )

  for m in _TAG_ENTRIES_CALL_RE.finditer(clean):
    op = clean.index("(", m.start())
    cp = _find_matching(clean, op, "(", ")")
    if cp == -1:
      continue
    args = [
        a.strip() for a in _split_top_level(clean[op + 1 : cp]) if a.strip()
    ]
    if len(args) >= 4 and not _is_explicit_some(args[3]):
      emit(
          m.start(),
          "unbounded `tag_entries_page` forbidden in *_hot.rs; pass explicit"
          " `Some(limit)`",
      )

  # 4. `EventsSince { ... }` struct literals (skip match-arm patterns `=>`).
  def is_pattern_arm(close_brace: int) -> bool:
    tail = clean[close_brace + 1 :].lstrip()
    return tail.startswith(("=>", "|", "if "))

  ev_names = sorted(
      {
          k
          for k, v in query_aliases.items()
          if v in ("EventsSince", "EventQuery")
      }
      | {"EventsSince", "EventQuery"}
  )
  ev_re = re.compile(
      r"\b(?:StoreRead\s*::\s*)?(?:"
      + "|".join(re.escape(x) for x in ev_names)
      + r")\s*\{"
  )
  for m in ev_re.finditer(clean):
    ob = clean.index("{", m.start())
    cb = _find_matching(clean, ob, "{", "}")
    if cb == -1 or is_pattern_arm(cb):
      continue
    fields, _ = _parse_struct_fields(clean[ob + 1 : cb])
    since_val = fields.get("since_seq", "")
    if _ZERO_LIT_RE.match(since_val):
      emit(
          m.start(),
          "from-seq-0 `EventsSince { since_seq: 0, .. }` forbidden in *_hot.rs",
      )
    lim_val = fields.get("limit", "")
    if not _is_explicit_some(lim_val):
      emit(
          m.start(),
          "unbounded `EventsSince` forbidden in *_hot.rs; pass explicit"
          " `limit: Some(...)`",
      )

  # 5. `NodeQuery`, `StoreRead::Nodes`, `StoreRead::NodeTagEntries`, `Edges`.
  extra_q = [
      re.escape(k)
      for k, v in sorted(query_aliases.items())
      if v in _BOUNDED_QUERY_STRUCTS or v == "Edges"
  ]
  q_alts = [
      r"NodeQuery",
      r"StoreRead\s*::\s*Nodes",
      r"StoreRead\s*::\s*NodeTagEntries",
      r"StoreRead\s*::\s*Edges",
  ] + extra_q
  q_re = re.compile(r"\b(" + "|".join(q_alts) + r")\s*\{")
  for m in q_re.finditer(clean):
    ob = clean.index("{", m.start())
    cb = _find_matching(clean, ob, "{", "}")
    if cb == -1 or is_pattern_arm(cb):
      continue
    raw_kind = re.sub(r"\s+", "", m.group(1))
    kind = query_aliases.get(raw_kind, raw_kind.rsplit("::", 1)[-1])
    fields, _ = _parse_struct_fields(clean[ob + 1 : cb])
    if kind == "Edges":
      if fields.get("src") == "None" and fields.get("dst") == "None":
        emit(
            m.start(),
            "unbounded `StoreRead::Edges { src: None, dst: None }` scan"
            " forbidden in *_hot.rs",
        )
    else:
      lim_val = fields.get("limit", "")
      if not _is_explicit_some(lim_val):
        emit(
            m.start(),
            f"unbounded `{raw_kind}` forbidden in *_hot.rs; pass explicit"
            " `limit: Some(...)`",
        )

  # 6. `TableQuery::new()` / `default()` without chained `.limit(`.
  for m in _TABLE_QUERY_RE.finditer(clean):
    tail = clean[m.end() : m.end() + 240]
    semi = tail.find(";")
    if semi != -1:
      tail = tail[:semi]
    if not re.search(r"\.\s*limit\s*\(", tail):
      emit(
          m.start(),
          "unbounded `TableQuery` forbidden in *_hot.rs; chain `.limit(...)`",
      )

  # 7. Event-paging loops (`while` / `loop` / `for` containing `events_since`).
  for m in _LOOP_RE.finditer(clean):
    # Skip `impl Trait for Type { ... }` and `for<'a>` HRTBs.
    if m.group(0) == "for":
      after = clean[m.end() :].lstrip()
      if after.startswith("<"):
        continue
      if re.search(r"\bimpl\b", clean[max(0, m.start() - 120) : m.start()]):
        if not re.search(r"\bin\b", clean[m.end() : m.end() + 120]):
          continue
    ob = clean.find("{", m.end())
    if ob == -1:
      continue
    # Skip struct patterns inside `while let Foo { .. } = expr { body }`.
    cb = _find_matching(clean, ob, "{", "}")
    while cb != -1 and clean[cb + 1 :].lstrip().startswith(("=", "in ")):
      ob = clean.find("{", cb + 1)
      cb = _find_matching(clean, ob, "{", "}") if ob != -1 else -1
    if cb == -1:
      continue
    body = clean[ob + 1 : cb]
    if (
        _EVENTS_SINCE_CALL_RE.search(body)
        or _EVENTS_QUERY_CALL_RE.search(body)
        or re.search(r"\bEventsQuery\b", body)
        or ev_re.search(body)
    ):
      emit(
          m.start(),
          "event-paging loop (`events_since`/`EventsSince`) forbidden in"
          " *_hot.rs; move to background indexer",
      )

  findings.sort(key=lambda x: (x[0], x[1]))
  return [("hot-path-guard", f"{rel}:{ln}", msg) for ln, msg in findings]


# ---------------------------------------------------------------------------
# TypeScript `*_render.ts` scanner
# ---------------------------------------------------------------------------

_TS_REGEX_PREFIX_KW = frozenset({
    "return",
    "throw",
    "case",
    "delete",
    "void",
    "typeof",
    "yield",
    "await",
    "in",
    "of",
    "instanceof",
    "new",
    "else",
    "do",
})
_TS_REGEX_PREFIX_CHARS = frozenset("=(:,;[!&|?+-*/%^{~<>")


def _can_start_ts_regex(prev_tok: str) -> bool:
  if not prev_tok:
    return True
  if prev_tok in _TS_REGEX_PREFIX_KW:
    return True
  return prev_tok[-1] in _TS_REGEX_PREFIX_CHARS


_TS_CODE_SPECIAL_RE = re.compile(r"""[/'"`{}]""")
_TS_CODE_SPECIAL_NOBRACE_RE = re.compile(r"""[/'"`]""")
_TS_TPL_SPECIAL_RE = re.compile(r"""[\\`]|\$\{""")
_TS_SQ_END_RE = re.compile(r"""(?:\\.|[^'\\])*'""", re.S)
_TS_DQ_END_RE = re.compile(r"""(?:\\.|[^"\\])*""" + '"', re.S)
_TS_IDENT_ASCII = frozenset(
    "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_$"
)
_TS_NON_NL_RE = re.compile(r"[^\n]")


def _ts_prev_tok(text: str, start: int, end: int) -> str | None:
  """Returns trailing ASCII ident or non-space char in ``text[start:end]``."""
  j = end - 1
  while j >= start and text[j].isspace():
    j -= 1
  if j < start:
    return None
  if text[j] in _TS_IDENT_ASCII:
    k = j - 1
    while k >= start and text[k] in _TS_IDENT_ASCII:
      k -= 1
    return text[k + 1 : j + 1]
  return text[j]


def mask_ts(
    text: str,
    *,
    comment_spans: list[tuple[int, int]] | None = None,
) -> tuple[str, str]:
  """Returns ``(no_comments, no_comments_or_strings)`` keeping lines/offsets.

  Template-literal ``${...}`` interpolations remain unmasked in both outputs so
  forbidden calls inside templates (e.g. `` `${fetch(u)}` ``) are still caught.

  Args:
    text: Raw TypeScript source text.
    comment_spans: Optional output list receiving exact ``(start, end)`` spans
      for ``//`` and ``/* ... */`` comments (excluding regex literals).
  """
  n = len(text)
  nc_spans: list[tuple[int, int]] = []
  ncs_spans: list[tuple[int, int]] = []

  def apply_blanks(spans: list[tuple[int, int]]) -> str:
    if not spans:
      return text
    parts: list[str] = []
    pos = 0
    for a, b in spans:
      if a > pos:
        parts.append(text[pos:a])
      seg = text[a:b]
      if "\n" in seg:
        parts.append(_TS_NON_NL_RE.sub(" ", seg))
      else:
        parts.append(" " * (b - a))
      pos = b
    if pos < n:
      parts.append(text[pos:])
    return "".join(parts)

  def scan_code(i: int, stop_on_rbrace: bool) -> int:
    brace = 0
    prev_tok = ""
    prev_end = i
    spec_re = (
        _TS_CODE_SPECIAL_RE if stop_on_rbrace else _TS_CODE_SPECIAL_NOBRACE_RE
    )
    while i < n:
      m = spec_re.search(text, i)
      if m is None:
        return n
      pos = m.start()
      ch = text[pos]
      if ch == "/":
        nxt = text[pos + 1] if pos + 1 < n else ""
        if nxt == "/":
          if pos > prev_end:
            pt = _ts_prev_tok(text, prev_end, pos)
            if pt is not None:
              prev_tok = pt
          j = text.find("\n", pos + 2)
          end = n if j == -1 else j
          if comment_spans is not None:
            comment_spans.append((pos, end))
          nc_spans.append((pos, end))
          ncs_spans.append((pos, end))
          i = prev_end = end
          continue
        if nxt == "*":
          if pos > prev_end:
            pt = _ts_prev_tok(text, prev_end, pos)
            if pt is not None:
              prev_tok = pt
          j = text.find("*/", pos + 2)
          end = n if j == -1 else j + 2
          if comment_spans is not None:
            comment_spans.append((pos, end))
          nc_spans.append((pos, end))
          ncs_spans.append((pos, end))
          i = prev_end = end
          continue
        if pos > prev_end:
          pt = _ts_prev_tok(text, prev_end, pos)
          if pt is not None:
            prev_tok = pt
        if _can_start_ts_regex(prev_tok):
          j = pos + 1
          in_cls = False
          closed = False
          while j < n:
            c = text[j]
            if c == "\n":
              break
            if c == "\\":
              j = min(n, j + 2)
              continue
            if c == "[":
              in_cls = True
            elif c == "]" and in_cls:
              in_cls = False
            elif c == "/" and not in_cls:
              j += 1
              closed = True
              while j < n and text[j].isalpha():
                j += 1
              break
            j += 1
          if closed:
            nc_spans.append((pos, j))
            ncs_spans.append((pos, j))
            prev_tok = "RE"
            i = prev_end = j
            continue
        prev_tok = "/"
        i = prev_end = pos + 1
        continue
      if ch == "'" or ch == '"':
        q_re = _TS_SQ_END_RE if ch == "'" else _TS_DQ_END_RE
        sm = q_re.match(text, pos + 1)
        end = sm.end() if sm is not None else n
        ncs_spans.append((pos, end))
        prev_tok = "STR"
        i = prev_end = end
        continue
      if ch == "`":
        end = scan_template(pos)
        prev_tok = "STR"
        i = prev_end = end
        continue
      if ch == "{":
        brace += 1
        prev_tok = "{"
        i = prev_end = pos + 1
        continue
      if ch == "}":
        if stop_on_rbrace and brace == 0:
          return pos + 1
        brace = max(0, brace - 1)
        prev_tok = "}"
        i = prev_end = pos + 1
        continue
    return i

  def scan_template(i: int) -> int:
    lit_start = i
    i += 1
    while i < n:
      m = _TS_TPL_SPECIAL_RE.search(text, i)
      if m is None:
        ncs_spans.append((lit_start, n))
        return n
      pos = m.start()
      ch = text[pos]
      if ch == "\\":
        i = min(n, pos + 2)
      elif ch == "`":
        ncs_spans.append((lit_start, pos + 1))
        return pos + 1
      else:
        # `${` interpolation: mask literal up through `${`, scan inner code.
        ncs_spans.append((lit_start, pos + 2))
        end = scan_code(pos + 2, stop_on_rbrace=True)
        if end > pos + 2 and text[end - 1] == "}":
          lit_start = end - 1
        else:
          lit_start = end
        i = end
    if lit_start < n:
      ncs_spans.append((lit_start, n))
    return n

  scan_code(0, stop_on_rbrace=False)
  return apply_blanks(nc_spans), apply_blanks(ncs_spans)


_TS_LAYOUT_PROPS = (
    "getBoundingClientRect",
    "getClientRects",
    "getComputedStyle",
    "computedStyleMap",
    "getBBox",
    "getComputedTextLength",
    "elementFromPoint",
    "elementsFromPoint",
    "offsetWidth",
    "offsetHeight",
    "offsetTop",
    "offsetLeft",
    "offsetParent",
    "clientWidth",
    "clientHeight",
    "clientTop",
    "clientLeft",
    "scrollWidth",
    "scrollHeight",
    "scrollTop",
    "scrollLeft",
    "scrollIntoView",
    "innerText",
)

_TS_FORBIDDEN_CODE_PATTERNS: tuple[tuple[re.Pattern[str], str], ...] = (
    (
        re.compile(r"(?<![A-Za-z0-9_$])fetch\b"),
        "network I/O (`fetch`) forbidden in *_render.ts; move to controller",
    ),
    (
        re.compile(
            r"\b(?:XMLHttpRequest|EventSource|WebSocket|sendBeacon"
            r"|getDefaultImpClient)\b"
        ),
        "network I/O forbidden in *_render.ts; move to controller",
    ),
    (
        re.compile(
            r"\b(?:localStorage|sessionStorage|indexedDB|BroadcastChannel)\b"
            r"|\bdocument\s*\??\.\s*cookie\b"
            r"|\bnavigator\s*\??\.\s*storage\b"
            r"|\b(?:window|globalThis|self)\s*\??\.\s*caches\b"
            r"|\bcaches\s*\??\.\s*(?:open|match|has|keys|delete)\b"
        ),
        "storage/channel I/O forbidden in *_render.ts; move to controller",
    ),
    (
        re.compile(
            r"\b(?:innerHTML|outerHTML|insertAdjacentHTML"
            r"|createContextualFragment)\b"
            r"|\bdocument\s*\??\.\s*write(?:ln)?\s*\("
        ),
        (
            "raw HTML / `innerHTML` wipe forbidden in *_render.ts; use keyed"
            " DOM patching"
        ),
    ),
    (
        re.compile(
            r"\b(?:setInterval|setTimeout|setImmediate|requestAnimationFrame"
            r"|requestIdleCallback)\b"
        ),
        (
            "timer/frame scheduling forbidden in *_render.ts; coalesce in"
            " controller"
        ),
    ),
    (
        re.compile(r"\bnew\s+(?:Worker|SharedWorker)\s*\("),
        "worker spawning forbidden in *_render.ts; move to controller",
    ),
    (
        re.compile(r"(?<![A-Za-z0-9_$])eval\s*\(|\bnew\s+Function\s*\("),
        "dynamic code evaluation forbidden in *_render.ts",
    ),
    (
        re.compile(r"\b(?:" + "|".join(_TS_LAYOUT_PROPS) + r")\b"),
        "forced synchronous layout read/thrash forbidden in *_render.ts",
    ),
)

_TS_BRACKET_GROUPS: tuple[tuple[tuple[str, ...], str], ...] = (
    (
        ("fetch", "XMLHttpRequest", "EventSource", "WebSocket", "sendBeacon"),
        "network I/O (bracket access) forbidden in *_render.ts",
    ),
    (
        (
            "localStorage",
            "sessionStorage",
            "indexedDB",
            "cookie",
            "caches",
            "BroadcastChannel",
        ),
        "storage/channel I/O (bracket access) forbidden in *_render.ts",
    ),
    (
        (
            "innerHTML",
            "outerHTML",
            "insertAdjacentHTML",
            "createContextualFragment",
        ),
        "raw HTML / `innerHTML` wipe (bracket access) forbidden in *_render.ts",
    ),
    (
        (
            "setInterval",
            "setTimeout",
            "setImmediate",
            "requestAnimationFrame",
            "requestIdleCallback",
        ),
        "timer/frame scheduling (bracket access) forbidden in *_render.ts",
    ),
    (
        _TS_LAYOUT_PROPS,
        "forced synchronous layout (bracket access) forbidden in *_render.ts",
    ),
    (
        ("eval", "Function", "Worker", "SharedWorker"),
        "dynamic eval/worker (bracket access) forbidden in *_render.ts",
    ),
)

_TS_BRACKET_PATTERNS: tuple[tuple[re.Pattern[str], str], ...] = tuple(
    (
        re.compile(
            r"""\[\s*['"`](?:""" + "|".join(names) + r""")['"`]\s*\]"""
        ),
        msg,
    )
    for names, msg in _TS_BRACKET_GROUPS
)

_TS_FORBIDDEN_CODE_NEEDLES: tuple[tuple[str, ...], ...] = (
    ("fetch",),
    (
        "XMLHttpRequest",
        "EventSource",
        "WebSocket",
        "sendBeacon",
        "getDefaultImpClient",
    ),
    (
        "localStorage",
        "sessionStorage",
        "indexedDB",
        "BroadcastChannel",
        "cookie",
        "storage",
        "caches",
    ),
    (
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "createContextualFragment",
        "write",
    ),
    (
        "setInterval",
        "setTimeout",
        "setImmediate",
        "requestAnimationFrame",
        "requestIdleCallback",
    ),
    ("Worker",),
    ("eval", "Function"),
    _TS_LAYOUT_PROPS,
)

_TS_FORBIDDEN_IMPORT_NEEDLES = (
    "@imp/core/host",
    "@imp/core/sw",
    "@imp/core/client",
    "@imp/core/idb",
    "@imp/core/transports",
)

_TS_FORBIDDEN_IMPORT_RE = re.compile(
    r"""(?:\bfrom\s*|\bimport\s*\(\s*|\bimport\s+)['"]"""
    r"""(@imp/core/(?:host(?:/[^'"]*)?|sw|client|idb|transports(?:/[^'"]*)?)(?:\.js)?)['"]"""
)


def scan_ts_render(rel: str, text: str) -> list[tuple[str, str, str]]:
  """Scans one ``*_render.ts`` file; returns ``(category, loc, detail)``."""
  nc, ncs = mask_ts(text)
  findings: list[tuple[int, str]] = []
  seen: set[tuple[int, str]] = set()

  def emit(pos: int, msg: str) -> None:
    ln = _line_of(text, pos)
    key = (ln, msg)
    if key not in seen:
      seen.add(key)
      findings.append(key)

  for (pat, msg), needles in zip(
      _TS_FORBIDDEN_CODE_PATTERNS, _TS_FORBIDDEN_CODE_NEEDLES, strict=True
  ):
    if any(k in ncs for k in needles):
      for m in pat.finditer(ncs):
        emit(m.start(), msg)

  for (pat, msg), (names, _) in zip(
      _TS_BRACKET_PATTERNS, _TS_BRACKET_GROUPS, strict=True
  ):
    if any(k in nc for k in names):
      for m in pat.finditer(nc):
        if ncs[m.start()] == "[":
          emit(m.start(), msg)

  if "@imp/core/" in nc and any(k in nc for k in _TS_FORBIDDEN_IMPORT_NEEDLES):
    for m in _TS_FORBIDDEN_IMPORT_RE.finditer(nc):
      if ncs[m.start()] != " ":
        emit(
            m.start(),
            f"forbidden I/O module import `{m.group(1)}` in *_render.ts;"
            " keep network/storage in controller",
        )

  findings.sort(key=lambda x: (x[0], x[1]))
  return [("sync-render-guard", f"{rel}:{ln}", msg) for ln, msg in findings]


def scan_path_encoded_files(
    root: pathlib.Path,
    tops: Iterable[pathlib.Path],
    *,
    include_rust: bool = True,
    include_ts: bool = True,
) -> list[tuple[str, str, str]]:
  """Walks ``tops`` and scans every ``*_hot.rs`` and ``*_render.ts`` file."""
  out: list[tuple[str, str, str]] = []
  visited: set[str] = set()
  for top in tops:
    if not top.is_dir():
      continue
    for dirpath, dirnames, filenames in os.walk(top):
      dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
      dp = pathlib.Path(dirpath)
      for fn in sorted(filenames):
        want_rs = include_rust and fn.endswith("_hot.rs")
        want_ts = include_ts and fn.endswith("_render.ts")
        if not (want_rs or want_ts):
          continue
        fpath = dp / fn
        rel = fpath.relative_to(root).as_posix()
        if rel in visited:
          continue
        visited.add(rel)
        if want_rs and is_rust_hot_path(rel):
          out.extend(
              scan_rust_hot(
                  rel, fpath.read_text(encoding="utf-8", errors="ignore")
              )
          )
        elif want_ts and is_ts_render_path(rel):
          out.extend(
              scan_ts_render(
                  rel, fpath.read_text(encoding="utf-8", errors="ignore")
              )
          )
  return out


# ---------------------------------------------------------------------------
# Coordination axiom regression guards (Axioms 1, 2 & 5):
#   - `[commit-before-ratchet]`: `<=` ceiling + frozen per-file/group allowlist
#     on `store.commit.before` hook registrations (and zero new subprocesses in
#     before-commit gate modules). Removing hooks is always rewarded.
#   - `[typed-edge-writes]`: ban untyped (`kind: None` / `""`) and retired
#     `"reply_to"` edge writes across production Rust and TypeScript/JS sources
#     while allowing legacy read-compat matchers, delete cleanups, and tests.
#   - `[role-prompt-budget]`: enforce `<= 550` estimated
#     tokens on versioned `agent/profiles/*/AGENT.md` role prompts.
# ---------------------------------------------------------------------------

COMMIT_BEFORE_TOPIC = "store.commit.before"
RETIRED_EDGE_WRITE_KINDS = frozenset({"reply_to"})

MAX_OSS_COMMIT_BEFORE_HOOKS = 8  # target: <= 4 pure O(1) commit gates
TARGET_OSS_COMMIT_BEFORE_HOOKS = 4

OSS_APPROVED_COMMIT_BEFORE_RS: Mapping[str, int] = types.MappingProxyType({
    "state/store/src/policy.rs": 1,
    "packages/services/src/rbac.rs": 1,
    "packages/tasks/src/dag.rs": 1,
    "packages/flywheel/src/landing_gate.rs": 1,
    "packages/swarm/src/lib.rs": 1,
    "packages/swarm/src/review_gate.rs": 1,
    "packages/swarm/src/path_locks.rs": 1,
    "packages/swarm/src/channel_policy.rs": 1,
})

OSS_APPROVED_COMMIT_BEFORE_CALLBACK_RS: Mapping[str, int] = (
    types.MappingProxyType({
        "packages/services/src/rbac.rs": 1,
        "packages/tasks/src/tools.rs": 1,
        "packages/flywheel/src/lib.rs": 1,
    })
)

OSS_APPROVED_COMMIT_BEFORE_SUBPROCESS_RS: Mapping[str, int] = (
    types.MappingProxyType({
        # Pre-existing optional `verify_submitted_cmd` hook in LandingGate.
        "packages/flywheel/src/landing_gate.rs": 1,
    })
)

OSS_APPROVED_COMMIT_BEFORE_GROUPS: frozenset[tuple[str, str]] = frozenset({
    ("state/store/plugin.toml", "protected_writes"),
    ("packages/services/plugin.toml", "rbac"),
    ("packages/tasks/plugin.toml", "task_dag"),
    ("packages/flywheel/plugin.toml", "landing_gate"),
    ("packages/swarm/plugin.toml", "review_gate"),
    ("packages/swarm/plugin.toml", "path_locks"),
    ("packages/swarm/plugin.toml", "channel_policy"),
})

OSS_APPROVED_COMMIT_BEFORE_CALLBACK_MANIFESTS: Mapping[str, int] = (
    types.MappingProxyType({
        "packages/services/plugin.toml": 1,
        "packages/tasks/plugin.toml": 1,
        "packages/flywheel/plugin.toml": 1,
        "packages/swarm/plugin.toml": 1,
    })
)

OSS_APPROVED_COMMIT_BEFORE_CONSUMES_MANIFESTS: frozenset[str] = frozenset(
    OSS_APPROVED_COMMIT_BEFORE_CALLBACK_MANIFESTS.keys()
)

# Substrate-only untyped `Store::edge_put` definition and raw Store tool/CLI
# pass-throughs (kept until strict `GraphSchemaRegistry` flips on). Zero
# grandfathered retired `reply_to` edge writes remain in OSS.
OSS_ALLOWED_UNTYPED_PUT_EDGE_RS: Mapping[str, int] = {
    "state/store/src/store.rs": 1,
}
OSS_ALLOWED_UNTYPED_EDGE_PUT_RS: Mapping[str, int] = {
    "state/store/src/tools.rs": 2,
    "state/store/src/bin/store.rs": 1,
}
OSS_ALLOWED_LEGACY_EDGE_PUT_KIND_RS: Mapping[str, int] = {}
OSS_ALLOWED_LEGACY_PUT_EDGE_TS: Mapping[str, int] = {}

MAX_ROLE_PROMPT_LINES = 60
MAX_ROLE_PROMPT_TOKENS = 550
# Non-swarm general-purpose Chief-of-Staff persona overlay cap (`<=` ceiling).
OSS_ROLE_PROMPT_OVERRIDES: Mapping[str, tuple[int, int]] = {
    "cos": (120, 1500),
}

_EDGE_SKIP_DIRS = SKIP_DIRS | frozenset(
    {"dist", "tests", "benches", "examples", "fixtures", "testdata"}
)
_RS_CONST_STR_RE = re.compile(
    r"\b(?:const|static)\s+([A-Za-z_][A-Za-z0-9_]*)\s*:\s*&\s*(?:'static\s+)?str\s*=\s*"
    r'(?:r(#*)"(.*?)"\2|"((?:\\.|[^"\\])*)")\s*;',
    re.S,
)
_RS_CONST_IDENT_RE = re.compile(
    r"\b(?:const|static)\s+([A-Za-z_][A-Za-z0-9_]*)\s*:\s*&\s*(?:'static\s+)?str\s*=\s*"
    r"([A-Za-z_][A-Za-z0-9_:]*)\s*;"
)
_RS_CONST_SLICE_RE = re.compile(
    r"\b(?:const|static)\s+([A-Za-z_][A-Za-z0-9_]*)\s*:\s*&\s*(?:'static\s+)?\[\s*&\s*(?:'static\s+)?str\s*\]\s*=\s*"
    r"&?\s*\[([^\]]*)\]\s*;",
    re.S,
)
_RS_STR_LIT_RE = re.compile(r'r(#*)"(.*?)"\1|"((?:\\.|[^"\\])*)"', re.S)
_COMMIT_BEFORE_FAST_RE = re.compile(
    r"EVENT_STORE_COMMIT_BEFORE|store\.commit\.before"
    r'|r?#*"(?:s(?:t(?:o(?:r(?:e(?:\.(?:c(?:o(?:m(?:m(?:i(?:t(?:\.(?:b(?:e(?:f(?:o(?:r(?:e)?)?)?)?)?)?)?)?)?)?)?)?)?)?)?)?)?)?)?\*"'
)
_TS_STR_LIT_RE = re.compile(
    r'"((?:\\.|[^"\\])*)"|\'((?:\\.|[^\'\\])*)\'|`([^`$]*)`', re.S
)
_TS_CONST_STR_RE = re.compile(
    r"\bconst\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::[^=;\n]+)?=\s*"
    r'(?:"((?:\\.|[^"\\])*)"|\'((?:\\.|[^\'\\])*)\'|`([^`$]*)`)'
)
_TS_VAR_STR_RE = re.compile(
    r"\b(?:let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::[^=;\n]+)?=\s*"
    r'(?:"((?:\\.|[^"\\])*)"|\'((?:\\.|[^\'\\])*)\'|`([^`$]*)`)'
)
_RS_EXPORT_CONST_STR_RE = re.compile(
    r"\bpub(?:\s*\([^)]*\))?\s+(?:const|static)\s+([A-Za-z_]\w*)\s*:"
    r"\s*&\s*(?:'static\s+)?str\s*=\s*"
    r'(?:r(#*)"(.*?)"\2|"((?:\\.|[^"\\])*)")\s*;',
    re.S,
)
_TS_EXPORT_CONST_STR_RE = re.compile(
    r"\bexport\s+(?:const|let|var)\s+([A-Za-z_$][\w$]*)"
    r"\s*(?::[^=;\n]+)?=\s*"
    r'(?:"((?:\\.|[^"\\])*)"|\'((?:\\.|[^\'\\])*)\'|`([^`$]*)`)'
)
_EXPORT_RETIRED_FAST_RE = re.compile(
    r"""\b(?:pub|export)\b[^;]{0,240}["'`]\s*reply_to\s*["'`]""",
    re.I,
)
_RS_LET_BIND_RE = re.compile(
    r"\blet\s+(?:mut\s+)?([A-Za-z_]\w*)(?:\s*:[^=;]+)?\s*=\s*([^;]+);",
    re.S,
)
_ALIAS_IMPORT_RE = re.compile(
    r"\b([A-Za-z_$][\w$]*)\s+as\s+([A-Za-z_$][\w$]*)\b"
)
_ALIAS_TYPE_KEYWORDS = frozenset(
    {"_", "any", "const", "never", "str", "string", "String", "unknown"}
)
_TS_WRITES_ARRAY_RE = re.compile(
    r"""(?:^|[,{\s])(?:writes|["']writes["'])\s*:\s*"""
    r"""(?:Object\.freeze(?:\s*<[^>()]*>)?\s*\(\s*)?\["""
)
_RS_SOME_RE = re.compile(
    r"^(?:(?:std::option::)?Option::)?Some\s*\((.*)\)$", re.S
)


def is_prod_rust_path(rel: str) -> bool:
  """Returns True when ``rel`` is a production (non-test/bench) Rust source."""
  parts = rel.split("/")
  if any(
      seg in ("tests", "benches", "examples", "fixtures", "testdata")
      for seg in parts[:-1]
  ):
    return False
  fn = parts[-1]
  return fn.endswith(".rs") and not fn.endswith(("_test.rs", "_tests.rs"))


def is_prod_ts_path(rel: str) -> bool:
  """Returns True when ``rel`` is a production (non-test/dist) TS/JS source."""
  parts = rel.split("/")
  if any(
      seg in (
          "dist",
          "tests",
          "__tests__",
          "node_modules",
          "fixtures",
          "testdata",
      )
      for seg in parts[:-1]
  ):
    return False
  fn = parts[-1]
  if fn.endswith((
      ".d.ts",
      ".test.ts",
      ".spec.ts",
      ".test.js",
      ".spec.js",
      ".test.mjs",
      ".spec.mjs",
      ".min.js",
  )):
    return False
  return fn.endswith((".ts", ".js", ".mjs"))


def mask_rust_prod_pair(text: str) -> tuple[str, str]:
  """Returns ``(prod_clean, prod_with_strings)`` with test items masked."""
  raw_clean = mask_rust_comments_and_literals(text, keep_strings=False)
  prod_clean = mask_rust_cfg_test(raw_clean)
  with_strings = list(mask_rust_comments_and_literals(text, keep_strings=True))
  # Blank every index that ``mask_rust_cfg_test`` erased from ``raw_clean``,
  # plus any string literals nested inside that erased ``#[cfg(test)]`` span.
  n = len(raw_clean)
  i = 0
  while i < n:
    if raw_clean[i] == "#":
      j = i + 1
      while j < n and raw_clean[j].isspace():
        j += 1
      if j < n and raw_clean[j] == "[":
        close_b = _find_matching(raw_clean, j, "[", "]")
        if close_b != -1:
          attr = raw_clean[j + 1 : close_b].strip()
          if re.match(r"^cfg\s*\(", attr):
            op = attr.index("(")
            cp = _find_matching(attr, op, "(", ")")
            if cp == len(attr) - 1 and _is_test_only_cfg(attr[op + 1 : cp]):
              end = _find_rust_item_end(raw_clean, close_b + 1)
              for k in range(i, end):
                if with_strings[k] != "\n":
                  with_strings[k] = " "
              i = end
              continue
    i += 1
  return prod_clean, "".join(with_strings)


def topic_matches_commit_before(pattern: str) -> bool:
  """Returns True when event topic/wildcard ``pattern`` matches before-commit."""
  p = pattern.strip()
  if not p:
    return False
  if p in (COMMIT_BEFORE_TOPIC, "*", "store.*", "store.commit.*"):
    return True
  if p.endswith("*"):
    prefix = p[:-1]
    return COMMIT_BEFORE_TOPIC.startswith(prefix)
  return False


def _collect_commit_before_idents(prod_str: str) -> set[str]:
  """Collects Rust identifiers referring to ``store.commit.before`` in file."""
  idents: set[str] = {"EVENT_STORE_COMMIT_BEFORE"}
  for m in _RS_CONST_STR_RE.finditer(prod_str):
    val = m.group(3) if m.group(3) is not None else (m.group(4) or "")
    if topic_matches_commit_before(val):
      idents.add(m.group(1))
  # Propagate simple `const X: &str = EVENT_STORE_COMMIT_BEFORE;` and `use ... as Y;`.
  for m in re.finditer(
      r"\bEVENT_STORE_COMMIT_BEFORE\s+as\s+([A-Za-z_][A-Za-z0-9_]*)\b", prod_str
  ):
    idents.add(m.group(1))
  changed = True
  while changed:
    changed = False
    for m in _RS_CONST_IDENT_RE.finditer(prod_str):
      name, rhs = m.group(1), m.group(2).split("::")[-1]
      if rhs in idents and name not in idents:
        idents.add(name)
        changed = True
  for m in _RS_CONST_SLICE_RE.finditer(prod_str):
    if _expr_has_commit_before(m.group(2), idents):
      idents.add(m.group(1))
  return idents


def _expr_has_commit_before(expr: str, idents: set[str]) -> bool:
  """Returns True if Rust topic expression contains ``store.commit.before``."""
  for sm in _RS_STR_LIT_RE.finditer(expr):
    val = sm.group(2) if sm.group(2) is not None else (sm.group(3) or "")
    if topic_matches_commit_before(val):
      return True
  stripped = _RS_STR_LIT_RE.sub(" ", expr)
  for tok in re.findall(r"[A-Za-z_][A-Za-z0-9_:]*", stripped):
    tail = tok.split("::")[-1]
    if tail in idents:
      return True
  return False


def collect_commit_before_hooks(
    root: pathlib.Path,
    tops: Iterable[pathlib.Path],
) -> tuple[
    list[tuple[str, int]],
    list[tuple[str, int]],
    list[tuple[str, str]],
    list[tuple[str, str]],
    list[str],
    dict[str, list[int]],
]:
  """Collects production ``store.commit.before`` hooks across ``tops``.

  Returns:
    Tuple ``(rs_hooks, rs_callbacks, toml_groups, toml_callbacks,
    toml_consumes, subprocess_in_hook_files)``.
  """
  rs_hooks: list[tuple[str, int]] = []
  rs_callbacks: list[tuple[str, int]] = []
  toml_groups: list[tuple[str, str]] = []
  toml_callbacks: list[tuple[str, str]] = []
  toml_consumes: list[str] = []
  subprocess_by_file: dict[str, list[int]] = {}
  visited: set[str] = set()

  func_on_re = re.compile(r"\bFunc\s*::\s*(?:on|on_priority)\s*\(")
  cb_spec_re = re.compile(r"\bCallbackSpec\s*\{")
  subproc_re = re.compile(r"\bCommand\s*::\s*new\s*\(")

  for top in tops:
    if not top.is_dir():
      continue
    for dirpath, dirnames, filenames in os.walk(top):
      dirnames[:] = sorted(d for d in dirnames if d not in _EDGE_SKIP_DIRS)
      dp = pathlib.Path(dirpath)
      for fn in sorted(filenames):
        fpath = dp / fn
        rel = fpath.relative_to(root).as_posix()
        if rel in visited:
          continue
        visited.add(rel)

        if fn == "plugin.toml":
          try:
            data = tomllib.loads(fpath.read_text(encoding="utf-8"))
          except (OSError, tomllib.TOMLDecodeError):
            continue
          consumes = data.get("consumes")
          if isinstance(consumes, list) and any(
              isinstance(t, str) and topic_matches_commit_before(t)
              for t in consumes
          ):
            toml_consumes.append(rel)
          top_cbs = data.get("callbacks")
          if isinstance(top_cbs, list):
            for cb in top_cbs:
              if (
                  isinstance(cb, dict)
                  and isinstance(cb.get("pattern"), str)
                  and str(cb.get("mode", "blocking")).strip() != "observe"
              ):
                if topic_matches_commit_before(cb["pattern"]):
                  toml_callbacks.append((rel, cb["pattern"]))
          groups = data.get("groups")
          if isinstance(groups, list):
            for grp in groups:
              if not isinstance(grp, dict):
                continue
              gname = str(grp.get("name", "")).strip()
              on_list = grp.get("on")
              if isinstance(on_list, list) and any(
                  isinstance(t, str) and topic_matches_commit_before(t)
                  for t in on_list
              ):
                toml_groups.append((rel, gname))
              gcbs = grp.get("callbacks")
              if isinstance(gcbs, list):
                for cb in gcbs:
                  if (
                      isinstance(cb, dict)
                      and isinstance(cb.get("pattern"), str)
                      and str(cb.get("mode", "blocking")).strip() != "observe"
                  ):
                    if topic_matches_commit_before(cb["pattern"]):
                      toml_callbacks.append((rel, cb["pattern"]))
          continue

        if not is_prod_rust_path(rel):
          continue
        try:
          text = fpath.read_text(encoding="utf-8", errors="ignore")
        except OSError:
          continue
        if not _COMMIT_BEFORE_FAST_RE.search(text):
          continue
        if "Func" not in text and "CallbackSpec" not in text:
          continue
        prod_clean, prod_str = mask_rust_prod_pair(text)
        cb_idents = _collect_commit_before_idents(prod_str)
        file_has_hook = False

        for fm in func_on_re.finditer(prod_clean):
          open_p = fm.end() - 1
          close_p = _find_matching(prod_clean, open_p, "(", ")")
          if close_p == -1:
            continue
          # Split arguments on prod_clean so strings/commas never mis-split.
          clean_args = _split_top_level(prod_clean[open_p + 1 : close_p])
          if len(clean_args) < 2:
            continue
          # Compute exact slice for the 2nd argument (`topics`).
          arg0_len = len(clean_args[0])
          arg1_start = open_p + 1 + arg0_len + 1
          arg1_end = arg1_start + len(clean_args[1])
          topics_expr = prod_str[arg1_start:arg1_end]
          if _expr_has_commit_before(topics_expr, cb_idents):
            rs_hooks.append((rel, _line_of(text, fm.start())))
            file_has_hook = True

        for cm in cb_spec_re.finditer(prod_clean):
          open_b = cm.end() - 1
          close_b = _find_matching(prod_clean, open_b, "{", "}")
          if close_b == -1:
            continue
          body_str = prod_str[open_b + 1 : close_b]
          pm = re.search(r"\bpattern\s*:\s*([^,}]+)", body_str)
          if pm and _expr_has_commit_before(pm.group(1), cb_idents):
            rs_callbacks.append((rel, _line_of(text, cm.start())))

        if file_has_hook:
          lines = [
              _line_of(text, sm.start())
              for sm in subproc_re.finditer(prod_clean)
          ]
          if lines:
            subprocess_by_file[rel] = lines

  return (
      rs_hooks,
      rs_callbacks,
      toml_groups,
      toml_callbacks,
      toml_consumes,
      subprocess_by_file,
  )


def scan_commit_before_hooks(
    root: pathlib.Path,
    tops: Iterable[pathlib.Path],
    *,
    max_hooks: int = MAX_OSS_COMMIT_BEFORE_HOOKS,
    approved_rs: Mapping[str, int] = OSS_APPROVED_COMMIT_BEFORE_RS,
    approved_callbacks_rs: Mapping[
        str, int
    ] = OSS_APPROVED_COMMIT_BEFORE_CALLBACK_RS,
    approved_groups: frozenset[
        tuple[str, str]
    ] = OSS_APPROVED_COMMIT_BEFORE_GROUPS,
    approved_callback_manifests: Mapping[
        str, int
    ] = OSS_APPROVED_COMMIT_BEFORE_CALLBACK_MANIFESTS,
    approved_consumes_manifests: frozenset[
        str
    ] = OSS_APPROVED_COMMIT_BEFORE_CONSUMES_MANIFESTS,
    approved_subprocess_rs: Mapping[
        str, int
    ] = OSS_APPROVED_COMMIT_BEFORE_SUBPROCESS_RS,
) -> list[tuple[str, str, str]]:
  """Enforces subtraction-only ``<=`` ratchet on before-commit hooks."""
  findings, _ = scan_commit_before_hooks_with_stats(
      root,
      tops,
      max_hooks=max_hooks,
      approved_rs=approved_rs,
      approved_callbacks_rs=approved_callbacks_rs,
      approved_groups=approved_groups,
      approved_callback_manifests=approved_callback_manifests,
      approved_consumes_manifests=approved_consumes_manifests,
      approved_subprocess_rs=approved_subprocess_rs,
  )
  return findings


def scan_commit_before_hooks_with_stats(
    root: pathlib.Path,
    tops: Iterable[pathlib.Path],
    *,
    max_hooks: int = MAX_OSS_COMMIT_BEFORE_HOOKS,
    approved_rs: Mapping[str, int] = OSS_APPROVED_COMMIT_BEFORE_RS,
    approved_callbacks_rs: Mapping[
        str, int
    ] = OSS_APPROVED_COMMIT_BEFORE_CALLBACK_RS,
    approved_groups: frozenset[
        tuple[str, str]
    ] = OSS_APPROVED_COMMIT_BEFORE_GROUPS,
    approved_callback_manifests: Mapping[
        str, int
    ] = OSS_APPROVED_COMMIT_BEFORE_CALLBACK_MANIFESTS,
    approved_consumes_manifests: frozenset[
        str
    ] = OSS_APPROVED_COMMIT_BEFORE_CONSUMES_MANIFESTS,
    approved_subprocess_rs: Mapping[
        str, int
    ] = OSS_APPROVED_COMMIT_BEFORE_SUBPROCESS_RS,
) -> tuple[list[tuple[str, str, str]], int]:
  """Returns ``(findings, rs_hook_count)`` for ``store.commit.before`` hooks."""
  (
      rs_hooks,
      rs_callbacks,
      toml_groups,
      toml_callbacks,
      toml_consumes,
      subprocess_by_file,
  ) = collect_commit_before_hooks(root, tops)
  findings: list[tuple[str, str, str]] = []

  if len(rs_hooks) > max_hooks:
    findings.append((
        "commit-before-ratchet",
        "packages",
        (
            f"`store.commit.before` hook count {len(rs_hooks)} exceeds ratchet"
            f" ceiling <= {max_hooks} (Axiom 2: pure O(1) commit gates only;"
            " validate schemas via GraphSchemaRegistry or run side effects"
            " out-of-band)"
        ),
    ))

  per_rs: dict[str, list[int]] = {}
  for rel, ln in rs_hooks:
    per_rs.setdefault(rel, []).append(ln)
  for rel, lines in sorted(per_rs.items()):
    cap = approved_rs.get(rel, 0)
    if cap == 0:
      for ln in lines:
        findings.append((
            "commit-before-ratchet",
            f"{rel}:{ln}",
            (
                "unapproved new `store.commit.before` hook registration (Axiom"
                " 2: register schemas on ProtectedWrites/GraphSchemaRegistry or"
                " move side effects to `store.commit.after` / background tasks)"
            ),
        ))
    elif len(lines) > cap:
      for ln in lines[cap:]:
        findings.append((
            "commit-before-ratchet",
            f"{rel}:{ln}",
            (
                f"`store.commit.before` hook count in file ({len(lines)})"
                f" exceeds ratchet ceiling <= {cap}"
            ),
        ))

  per_cb_rs: dict[str, list[int]] = {}
  for rel, ln in rs_callbacks:
    per_cb_rs.setdefault(rel, []).append(ln)
  for rel, lines in sorted(per_cb_rs.items()):
    cap = approved_callbacks_rs.get(rel, 0)
    if len(lines) > cap:
      for ln in lines[cap:]:
        findings.append((
            "commit-before-ratchet",
            f"{rel}:{ln}",
            (
                "unapproved `store.commit.before` OOP CallbackSpec registration"
                f" (count {len(lines)} > ceiling {cap}; Axiom 2)"
            ),
        ))

  for rel, gname in toml_groups:
    if (rel, gname) not in approved_groups:
      findings.append((
          "commit-before-ratchet",
          rel,
          (
              f"unapproved `store.commit.before` group `{gname}` in plugin"
              " manifest (Axiom 2 ratchet)"
          ),
      ))
  if len(toml_groups) > len(approved_groups):
    findings.append((
        "commit-before-ratchet",
        "packages",
        (
            f"manifest `store.commit.before` group count {len(toml_groups)}"
            f" exceeds ratchet ceiling <= {len(approved_groups)}"
        ),
    ))

  per_cb_toml: dict[str, list[str]] = {}
  for rel, pat in toml_callbacks:
    per_cb_toml.setdefault(rel, []).append(pat)
  for rel, pats in sorted(per_cb_toml.items()):
    cap = approved_callback_manifests.get(rel, 0)
    if len(pats) > cap:
      findings.append((
          "commit-before-ratchet",
          rel,
          (
              f"unapproved `store.commit.before` [[callbacks]] entry"
              f" (count {len(pats)} > ceiling {cap}; Axiom 2)"
          ),
      ))

  for rel in toml_consumes:
    if rel not in approved_consumes_manifests:
      findings.append((
          "commit-before-ratchet",
          rel,
          "unapproved `store.commit.before` in manifest `consumes` (Axiom 2)",
      ))

  for rel, lines in sorted(subprocess_by_file.items()):
    cap = approved_subprocess_rs.get(rel, 0)
    if len(lines) > cap:
      for ln in lines[cap:]:
        findings.append((
            "commit-before-ratchet",
            f"{rel}:{ln}",
            (
                "subprocess spawn inside a `store.commit.before` gate module is"
                " forbidden (Axiom 2: run subprocesses out-of-band and verify"
                " pre-committed receipts in O(1))"
            ),
        ))

  return findings, len(rs_hooks)


def _unwrap_rust_str_expr(expr: str) -> str:
  """Strips common Rust string wrappers, borrows, and conversion suffixes."""
  s = expr.strip()
  for _ in range(4):
    prev = s
    s = re.sub(
        r"(?:\s*\.\s*(?:into|to_string|to_owned|clone|as_str|as_ref|trim)"
        r"\s*\(\s*\))+$",
        "",
        s,
    ).strip()
    m_wrap = re.match(
        r"^(?:(?:std::(?:string::|borrow::))?"
        r"(?:String::from|Cow::Borrowed|Cow::from)"
        r"|(?:[A-Za-z_][A-Za-z0-9_]*::)*"
        r"(?:EdgeKind::(?:new|parse|try_from)|From::from))"
        r"\s*\((.*)\)\s*(?:\?|\.unwrap\(\)|\.expect\([^)]*\))?$",
        s,
        re.S,
    )
    if m_wrap:
      s = m_wrap.group(1).strip()
    s = s.lstrip("&").strip()
    if s == prev:
      break
  return s


def _decode_rust_str_literal(expr: str) -> str | None:
  """Extracts a string literal from a simple Rust string/conversion expr."""
  s = _unwrap_rust_str_expr(expr)
  m = re.match(r'^(?:r(#*)"(.*)"\1|"((?:\\.|[^"\\])*)")$', s, re.S)
  if not m:
    return None
  return m.group(2) if m.group(2) is not None else (m.group(3) or "")


def _classify_bad_edge_kind_value(val: str) -> str | None:
  """Returns reason if ``val`` is empty/whitespace or a retired edge alias."""
  trimmed = val.strip()
  if not trimmed:
    return (
        'empty/untyped edge kind `""` is forbidden (use a canonical typed'
        " EdgeKind)"
    )
  if trimmed.lower() in RETIRED_EDGE_WRITE_KINDS:
    return (
        f"retired edge kind `\"{trimmed}\"` is forbidden on writes (use"
        " canonical `\"replies_to\"`)"
    )
  return None


def _is_retired_edge_value(val: str) -> bool:
  return val.strip().lower() in RETIRED_EDGE_WRITE_KINDS


def _collect_exported_retired_consts(
    prod_str: str,
    prod_clean: str,
    *,
    is_rust: bool,
) -> set[str]:
  """Returns exported const/static names bound to a retired edge kind."""
  exported: set[str] = set()
  if is_rust:
    for m in _RS_EXPORT_CONST_STR_RE.finditer(prod_str):
      if prod_clean[m.start(1)] == " ":
        continue
      val = m.group(3) if m.group(3) is not None else (m.group(4) or "")
      if _is_retired_edge_value(val):
        exported.add(m.group(1))
  else:
    for m in _TS_EXPORT_CONST_STR_RE.finditer(prod_str):
      if prod_clean[m.start(1)] == " ":
        continue
      val = next((g for g in m.groups()[1:] if g is not None), "")
      if _is_retired_edge_value(val):
        exported.add(m.group(1))
  return exported


def _collect_bad_rust_edge_consts(
    prod_str: str,
    prod_clean: str | None = None,
    extra_retired: Iterable[str] = (),
) -> dict[str, str]:
  """Maps in-file/imported Rust identifiers to their bad edge value."""
  bad: dict[str, str] = {
      "EDGE_REPLY_TO": "reply_to",
      "LEGACY_EDGE_REPLY_TO": "reply_to",
      "EDGE_KIND_REPLY_TO": "reply_to",
  }
  for name in extra_retired:
    bad[name] = "reply_to"
  shadowed: set[str] = set()
  for m in _RS_CONST_STR_RE.finditer(prod_str):
    if prod_clean is not None and prod_clean[m.start(1)] == " ":
      continue
    name = m.group(1)
    val = m.group(3) if m.group(3) is not None else (m.group(4) or "")
    if _classify_bad_edge_kind_value(val) is not None:
      bad[name] = val
    else:
      bad.pop(name, None)
      shadowed.add(name)
  alias_src = prod_clean if prod_clean is not None else prod_str
  changed = True
  while changed:
    changed = False
    for m in _ALIAS_IMPORT_RE.finditer(alias_src):
      src, dst = m.group(1), m.group(2)
      if (
          src in bad
          and dst not in bad
          and dst not in shadowed
          and dst not in _ALIAS_TYPE_KEYWORDS
      ):
        bad[dst] = bad[src]
        changed = True
    for m in _RS_CONST_IDENT_RE.finditer(prod_str):
      if prod_clean is not None and prod_clean[m.start(1)] == " ":
        continue
      name, rhs = m.group(1), m.group(2).split("::")[-1]
      if rhs in bad and name not in bad and name not in shadowed:
        bad[name] = bad[rhs]
        changed = True
  for lm in _RS_LET_BIND_RE.finditer(prod_str):
    if prod_clean is not None and prod_clean[lm.start(1)] == " ":
      continue
    rhs = lm.group(2).strip()
    sm = _RS_SOME_RE.match(rhs)
    reason = _check_rust_edge_kind_expr(sm.group(1) if sm else rhs, bad)
    if reason and "retired edge kind" in reason:
      bad[lm.group(1)] = "reply_to"
  return bad


def _check_rust_edge_kind_expr(
    expr: str,
    bad_consts: Mapping[str, str],
) -> str | None:
  """Returns violation reason if non-Option edge kind ``expr`` is untyped/legacy."""
  lit = _decode_rust_str_literal(expr)
  if lit is not None:
    return _classify_bad_edge_kind_value(lit)
  # Strip conversions and check empty constructors / `bad_consts` identifiers.
  core = _unwrap_rust_str_expr(expr)
  compact = re.sub(r"\s+", "", core)
  if compact in (
      "String::new()",
      "std::string::String::new()",
      "alloc::string::String::new()",
      "String::default()",
      "std::string::String::default()",
      "alloc::string::String::default()",
      "Default::default()",
      "std::default::Default::default()",
      "core::default::Default::default()",
  ):
    return _classify_bad_edge_kind_value("")
  if re.match(r"^[A-Za-z_][A-Za-z0-9_:]*$", core):
    tail = core.split("::")[-1]
    if tail in bad_consts:
      reason = _classify_bad_edge_kind_value(bad_consts[tail])
      if reason is not None:
        return f"{reason} (via `{tail}`)"
  return None


def _is_rust_put_edge_pattern_or_def(
    prod_clean: str,
    match_start: int,
    close_b: int,
    fields: Mapping[str, str],
    has_rest: bool,
) -> bool:
  """Returns True when ``PutEdge { ... }`` is an enum def or match pattern."""
  if has_rest:
    return True
  # Enum variant definition: `kind: Option<String>` (contains `#[...]` or `<String>`).
  kind_val = fields.get("kind", "").strip()
  if re.search(r"\bOption\s*<\s*String\s*>", kind_val):
    return True
  # Match / if-let / while-let / let destructuring: `PutEdge { ... } =>` or `=`.
  after = prod_clean[close_b + 1 : close_b + 80].lstrip()
  if after.startswith(("=>", "|", "if ")):
    return True
  if after.startswith("=") and not after.startswith("=="):
    return True
  # Shorthand field binding only (`PutEdge { actor, src, dst, kind }`) when all
  # fields lack `:` and `if let` / `let` precedes it.
  before = prod_clean[max(0, match_start - 80) : match_start]
  if re.search(r"\b(?:if\s+let|while\s+let|let)\s+[A-Za-z0-9_:&*\s]*$", before):
    return True
  return False


def _parse_struct_fields_paired(
    clean_body: str,
    str_body: str,
) -> tuple[dict[str, str], bool]:
  """Parses Rust struct fields using ``clean_body`` delimiters and ``str_body`` values."""
  fields: dict[str, str] = {}
  has_rest = False
  offset = 0
  for clean_part in _split_top_level(clean_body):
    str_part = str_body[offset : offset + len(clean_part)]
    offset += len(clean_part) + 1
    p = clean_part.strip()
    if not p:
      continue
    if p.startswith(".."):
      has_rest = True
      continue
    m = re.match(r"^([A-Za-z_][A-Za-z0-9_]*)\s*:(?!=)", p)
    if m:
      lead = len(clean_part) - len(clean_part.lstrip())
      val_start = lead + m.end()
      fields[m.group(1)] = str_part[val_start:].strip()
  return fields, has_rest


def _scan_rust_typed_edge_writes_file(
    rel: str,
    text: str,
    *,
    allowed_untyped_put_edge_rs: Mapping[str, int],
    allowed_untyped_edge_put_rs: Mapping[str, int],
    allowed_legacy_edge_put_kind_rs: Mapping[str, int],
    extra_retired: Iterable[str] = (),
    masked: tuple[str, str] | None = None,
) -> tuple[list[tuple[str, str, str]], int]:
  """Scans a single production Rust file for untyped/retired edge writes.

  Returns:
    ``(findings, grandfathered_legacy_write_count)``.
  """
  if (
      "PutEdge" not in text
      and "edge_put" not in text
  ):
    return [], 0
  prod_clean, prod_str = (
      masked if masked is not None else mask_rust_prod_pair(text)
  )
  bad_consts = _collect_bad_rust_edge_consts(
      prod_str, prod_clean, extra_retired
  )
  findings: list[tuple[str, str, str]] = []
  grandfathered = 0

  # 1. `PutEdge { ... }` struct literal constructions.
  untyped_put_edge_lines: list[tuple[int, str]] = []
  for pm in re.finditer(r"\bPutEdge\s*\{", prod_clean):
    open_b = pm.end() - 1
    close_b = _find_matching(prod_clean, open_b, "{", "}")
    if close_b == -1:
      continue
    fields_str, has_rest = _parse_struct_fields_paired(
        prod_clean[open_b + 1 : close_b],
        prod_str[open_b + 1 : close_b],
    )
    if _is_rust_put_edge_pattern_or_def(
        prod_clean, pm.start(), close_b, fields_str, has_rest
    ):
      continue
    ln = _line_of(text, pm.start())
    if "kind" not in fields_str:
      # Shorthand `PutEdge { actor, src, dst, kind }`: check nearby `let kind = ...`.
      raw_body = prod_clean[open_b + 1 : close_b]
      if re.search(r"\bkind\b", raw_body):
        window = prod_str[max(0, pm.start() - 320) : pm.start()]
        let_matches = list(
            re.finditer(
                r"\blet\s+(?:mut\s+)?kind(?:\s*:[^=;]+)?\s*=\s*([^;]+);", window
            )
        )
        if let_matches:
          rhs = let_matches[-1].group(1).strip()
          if re.match(
              r"^(?:(?:std::option::)?Option::)?None$|^(?:Default::default\(\))$",
              rhs,
          ):
            untyped_put_edge_lines.append(
                (ln, "PutEdge with `kind = None` is forbidden (Axiom 1)")
            )
          else:
            sm = re.match(
                r"^(?:(?:std::option::)?Option::)?Some\s*\((.*)\)$", rhs, re.S
            )
            if sm:
              reason = _check_rust_edge_kind_expr(sm.group(1), bad_consts)
              if reason:
                findings.append(
                    ("typed-edge-writes", f"{rel}:{ln}", f"PutEdge: {reason}")
                )
      continue

    kexpr = fields_str["kind"].strip()
    if re.match(
        r"^(?:(?:std::option::)?Option::)?None$|^(?:Default::default\(\))$",
        kexpr,
    ):
      untyped_put_edge_lines.append((
          ln,
          (
              "PutEdge with `kind: None` is forbidden in production sources"
              " (Axiom 1: supply a canonical non-empty `kind: Some(...)`)"
          ),
      ))
      continue
    sm = _RS_SOME_RE.match(kexpr)
    if sm:
      reason = _check_rust_edge_kind_expr(sm.group(1), bad_consts)
      if reason:
        findings.append((
            "typed-edge-writes",
            f"{rel}:{ln}",
            f"PutEdge: {reason}",
        ))
    else:
      reason = _check_rust_edge_kind_expr(kexpr, bad_consts)
      if reason and "retired edge kind" in reason:
        findings.append((
            "typed-edge-writes",
            f"{rel}:{ln}",
            f"PutEdge: {reason}",
        ))

  cap_pe = allowed_untyped_put_edge_rs.get(rel, 0)
  grandfathered += min(len(untyped_put_edge_lines), cap_pe)
  if len(untyped_put_edge_lines) > cap_pe:
    for ln, msg in untyped_put_edge_lines[cap_pe:]:
      findings.append(("typed-edge-writes", f"{rel}:{ln}", msg))

  # 2. Untyped `.edge_put(...)` calls.
  untyped_call_lines: list[int] = [
      _line_of(text, em.start())
      for em in re.finditer(r"\.\s*edge_put\s*\(", prod_clean)
  ]
  cap_ep = allowed_untyped_edge_put_rs.get(rel, 0)
  if len(untyped_call_lines) > cap_ep:
    for ln in untyped_call_lines[cap_ep:]:
      findings.append((
          "typed-edge-writes",
          f"{rel}:{ln}",
          (
              "untyped `.edge_put(...)` is forbidden in production sources"
              " (Axiom 1: use `link_typed::<E>` or `edge_put_kind` with a"
              " canonical EdgeKind)"
          ),
      ))

  # 3. `edge_put_kind` / `edge_put_typed` and other `edge_put_*` calls.
  legacy_epk: list[tuple[int, str]] = []
  for km in re.finditer(r"\b(edge_put_\w+)\s*\(", prod_clean):
    prefix = prod_clean[max(0, km.start() - 16) : km.start()]
    if re.search(r"\bfn\s+$", prefix):
      continue
    open_p = km.end() - 1
    close_p = _find_matching(prod_clean, open_p, "(", ")")
    if close_p == -1:
      continue
    fn_name = km.group(1)
    clean_args = _split_top_level(prod_clean[open_p + 1 : close_p])
    str_args: list[str] = []
    offset = open_p + 1
    for ca in clean_args:
      sa = prod_str[offset : offset + len(ca)].strip()
      if sa:
        str_args.append(sa)
      offset += len(ca) + 1
    is_method = prefix.rstrip().endswith(".")
    if fn_name in ("edge_put_kind", "edge_put_typed") and (
        (is_method and len(str_args) >= 4) or len(str_args) == 4
    ):
      reason = _check_rust_edge_kind_expr(str_args[3], bad_consts)
      if reason:
        if "retired edge kind" in reason:
          legacy_epk.append(
              (_line_of(text, km.start()), f"edge_put_kind: {reason}")
          )
        else:
          findings.append((
              "typed-edge-writes",
              f"{rel}:{_line_of(text, km.start())}",
              f"edge_put_kind: {reason}",
          ))
    else:
      for sa in str_args:
        sm = _RS_SOME_RE.match(sa)
        reason = _check_rust_edge_kind_expr(
            sm.group(1) if sm else sa, bad_consts
        )
        if reason and "retired edge kind" in reason:
          legacy_epk.append(
              (_line_of(text, km.start()), f"{fn_name}: {reason}")
          )
          break

  cap_epk = allowed_legacy_edge_put_kind_rs.get(rel, 0)
  grandfathered += min(len(legacy_epk), cap_epk)
  if len(legacy_epk) > cap_epk:
    for ln, msg in legacy_epk[cap_epk:]:
      findings.append(("typed-edge-writes", f"{rel}:{ln}", msg))

  # 4. Serialized JSON `{"PutEdge": { ... }}` payloads with missing/empty/legacy kind.
  for jm in re.finditer(r'"PutEdge"\s*:\s*\{', prod_str):
    open_b = jm.end() - 1
    if prod_clean[open_b] != "{":
      continue
    close_b = _find_matching(prod_clean, open_b, "{", "}")
    if close_b == -1:
      continue
    jbody = prod_str[open_b + 1 : close_b]
    ln = _line_of(text, jm.start())
    km = re.search(r'"kind"\s*:\s*([^,}]+)', jbody)
    if not km:
      findings.append((
          "typed-edge-writes",
          f"{rel}:{ln}",
          'JSON `PutEdge` missing non-empty canonical `"kind"` (Axiom 1)',
      ))
    else:
      rhs = km.group(1).strip()
      if rhs == "null":
        findings.append((
            "typed-edge-writes",
            f"{rel}:{ln}",
            'JSON `PutEdge` with `"kind": null` is forbidden (Axiom 1)',
        ))
      else:
        reason = _check_rust_edge_kind_expr(rhs, bad_consts)
        if reason:
          findings.append((
              "typed-edge-writes",
              f"{rel}:{ln}",
              f"JSON `PutEdge`: {reason}",
          ))

  return findings, grandfathered


def _decode_ts_str_literal(expr: str) -> str | None:
  s = expr.strip()
  m = re.match(
      r'^(?:"((?:\\.|[^"\\])*)"|\'((?:\\.|[^\'\\])*)\'|`([^`$]*)`)$', s, re.S
  )
  if not m:
    return None
  for g in m.groups():
    if g is not None:
      return g
  return None


def _check_ts_edge_kind_expr(
    expr: str,
    bad_consts: Mapping[str, str],
    *,
    retired_only: bool = False,
) -> str | None:
  """Validates a TS/JS edge-kind expression (including ternary branches)."""
  s = expr.strip()
  for _ in range(4):
    if s.startswith("(") and s.endswith(")"):
      if _find_matching(s, 0, "(", ")") == len(s) - 1:
        s = s[1:-1].strip()
        continue
    ms = re.match(r"^(.*?)\s+as\s+(?:const|string)\s*$", s, re.S)
    if ms:
      s = ms.group(1).strip()
      continue
    break
  if not s:
    return None
  if not retired_only and s in ("null", "undefined", "void 0"):
    return f"edge write with `kind: {s}` is forbidden (Axiom 1)"
  lit = _decode_ts_str_literal(s)
  if lit is not None:
    reason = _classify_bad_edge_kind_value(lit)
    if reason and (not retired_only or "retired edge kind" in reason):
      return reason
    return None
  if re.match(r"^[A-Za-z_$][A-Za-z0-9_$]*$", s) and s in bad_consts:
    reason = _classify_bad_edge_kind_value(bad_consts[s])
    if reason and (not retired_only or "retired edge kind" in reason):
      return f"{reason} (via `{s}`)"
    return None
  # Inspect ternary result branches, ignoring the condition so canonicalizers
  # like `k === 'reply_to' ? 'replies_to' : k` remain allowed.
  if "?" in s and ":" in s:
    _, s_ncs = mask_ts(s)
    depth = 0
    q_depth = 0
    q_idx = -1
    c_idx = -1
    for idx, ch in enumerate(s_ncs):
      if ch in "([{":
        depth += 1
      elif ch in ")]}":
        depth = max(0, depth - 1)
      elif depth == 0:
        if (
            ch == "?"
            and s_ncs[idx : idx + 2] not in ("?.", "??")
            and (idx == 0 or s_ncs[idx - 1] != "?")
        ):
          if q_idx == -1:
            q_idx = idx
          else:
            q_depth += 1
        elif ch == ":" and q_idx != -1:
          if q_depth == 0:
            c_idx = idx
            break
          q_depth -= 1
    if q_idx != -1 and c_idx != -1:
      return _check_ts_edge_kind_expr(
          s[q_idx + 1 : c_idx], bad_consts, retired_only=retired_only
      ) or _check_ts_edge_kind_expr(
          s[c_idx + 1 :], bad_consts, retired_only=retired_only
      )
  return None


def _check_ts_edge_obj(
    obj_body: str,
    bad_consts: Mapping[str, str],
) -> str | None:
  """Validates ``kind`` property on a TS/JS edge-write object literal."""
  _, clean_body = mask_ts(obj_body)
  offset = 0
  saw_shorthand = False
  for clean_part in _split_top_level(clean_body):
    part = obj_body[offset : offset + len(clean_part)].strip()
    offset += len(clean_part) + 1
    if not part:
      continue
    km = re.match(r"""^(?:kind|['"]kind['"])\s*:\s*(.+)$""", part, re.S)
    if km:
      return _check_ts_edge_kind_expr(km.group(1), bad_consts)
    if part == "kind":
      saw_shorthand = True
  if saw_shorthand:
    return _check_ts_edge_kind_expr("kind", bad_consts, retired_only=True)
  return "edge write missing canonical non-empty `kind` (Axiom 1)"


_TS_WRITES_FAST_RE = re.compile(r"""writes["']?\s*:""")


def _has_reply_to_ci(text: str) -> bool:
  """Exact equivalent of ``"reply_to" in text.lower()`` without eager copy."""
  if "reply_to" in text or "REPLY_TO" in text:
    return True
  # No non-ASCII Unicode codepoint lowercases to any character of "reply_to".
  if (
      "y_t" not in text
      and "Y_T" not in text
      and "y_T" not in text
      and "Y_t" not in text
  ):
    return False
  return "reply_to" in text.lower()


def _scan_ts_typed_edge_writes_file(
    rel: str,
    text: str,
    *,
    allowed_legacy_put_edge_ts: Mapping[str, int],
    extra_retired: Iterable[str] = (),
    masked: tuple[str, str] | None = None,
) -> tuple[list[tuple[str, str, str]], int]:
  """Scans a single production TS/JS file for untyped/retired edge writes."""
  extra = tuple(extra_retired)
  has_edge_marker = (
      "PutEdge" in text
      or "/api/edges" in text
      or "edge_put" in text
      or "putEdge" in text
  )
  has_writes_marker = "writes" in text and (
      _has_reply_to_ci(text) or any(name in text for name in extra)
  )
  if not has_edge_marker and not has_writes_marker:
    return [], 0
  no_comments, no_cs = masked if masked is not None else mask_ts(text)
  bad_consts_cache: dict[str, str] | None = None

  def get_bad_consts() -> dict[str, str]:
    nonlocal bad_consts_cache
    if bad_consts_cache is not None:
      return bad_consts_cache
    bad_consts: dict[str, str] = {
        "EDGE_REPLY_TO": "reply_to",
        "LEGACY_EDGE_REPLY_TO": "reply_to",
        "EDGE_KIND_REPLY_TO": "reply_to",
    }
    for name in extra:
      bad_consts[name] = "reply_to"
    shadowed: set[str] = set()
    for cm in _TS_CONST_STR_RE.finditer(no_comments):
      if no_cs[cm.start(1)] == " ":
        continue
      name = cm.group(1)
      val = next((g for g in cm.groups()[1:] if g is not None), "")
      if _classify_bad_edge_kind_value(val) is not None:
        bad_consts[name] = val
      else:
        bad_consts.pop(name, None)
        shadowed.add(name)
    for vm in _TS_VAR_STR_RE.finditer(no_comments):
      if no_cs[vm.start(1)] == " ":
        continue
      val = next((g for g in vm.groups()[1:] if g is not None), "")
      if _is_retired_edge_value(val):
        bad_consts[vm.group(1)] = val
    for am in _ALIAS_IMPORT_RE.finditer(no_cs):
      src, dst = am.group(1), am.group(2)
      if (
          src in bad_consts
          and dst not in bad_consts
          and dst not in shadowed
          and dst not in _ALIAS_TYPE_KEYWORDS
      ):
        bad_consts[dst] = bad_consts[src]
    bad_consts_cache = bad_consts
    return bad_consts

  findings: list[tuple[str, str, str]] = []
  put_edge_hits: list[tuple[int, str]] = []

  # 1. `{ PutEdge: { src, dst, kind } }` commit op literals.
  if "PutEdge" in no_comments:
    for pm in re.finditer(r"""['"]?PutEdge['"]?\s*:\s*\{""", no_comments):
      open_b = pm.end() - 1
      if no_cs[open_b] != "{":
        continue
      close_b = _find_matching(no_cs, open_b, "{", "}")
      if close_b == -1:
        continue
      # Skip TS type declarations (`PutEdge: { readonly src: string; ... }`).
      body = no_comments[open_b + 1 : close_b]
      if ";" in body or re.search(r"\bsrc\s*:\s*string\b", body):
        continue
      reason = _check_ts_edge_obj(body, get_bad_consts())
      if reason:
        if "retired edge kind" in reason:
          put_edge_hits.append(
              (_line_of(text, pm.start()), f"PutEdge: {reason}")
          )
        else:
          findings.append((
              "typed-edge-writes",
              f"{rel}:{_line_of(text, pm.start())}",
              f"PutEdge: {reason}",
          ))

  cap_ts = allowed_legacy_put_edge_ts.get(rel, 0)
  grandfathered = min(len(put_edge_hits), cap_ts)
  if len(put_edge_hits) > cap_ts:
    for ln, msg in put_edge_hits[cap_ts:]:
      findings.append(("typed-edge-writes", f"{rel}:{ln}", msg))

  # 2. POST `/api/edges` requests carrying inline object literals.
  if "/api/edges" in no_comments:
    for am in re.finditer(
        r"""['"`]/api/edges(?:\?[^'"`]*)?['"`]""", no_comments
    ):
      # Inspect enclosing call arguments.
      call_start = no_cs.rfind("(", max(0, am.start() - 80), am.start())
      if call_start == -1:
        continue
      call_end = _find_matching(no_cs, call_start, "(", ")")
      if call_end == -1:
        continue
      call_body = no_comments[am.end() : call_end]
      # Skip explicit GET / DELETE requests.
      if re.search(
          r"""\bmethod\s*:\s*['"](?:GET|DELETE|HEAD)['"]""", call_body, re.I
      ):
        continue
      # Check `JSON.stringify({ ... })` or direct `{ src: ..., dst: ... }` arg.
      sm = re.search(r"JSON\s*\.\s*stringify\s*\(\s*\{", call_body)
      if sm:
        ob = am.end() + sm.end() - 1
        cb = _find_matching(no_cs, ob, "{", "}")
        if cb != -1:
          reason = _check_ts_edge_obj(
              no_comments[ob + 1 : cb], get_bad_consts()
          )
          if reason:
            findings.append((
                "typed-edge-writes",
                f"{rel}:{_line_of(text, am.start())}",
                f"POST /api/edges: {reason}",
            ))
        continue
      for om in re.finditer(r"\{", call_body):
        ob = am.end() + om.start()
        cb = _find_matching(no_cs, ob, "{", "}")
        if cb == -1:
          continue
        sub = no_comments[ob + 1 : cb]
        if re.search(r"""['"]?src['"]?\s*:""", sub) and re.search(
            r"""['"]?dst['"]?\s*:""", sub
        ):
          reason = _check_ts_edge_obj(sub, get_bad_consts())
          if reason:
            findings.append((
                "typed-edge-writes",
                f"{rel}:{_line_of(text, am.start())}",
                f"POST /api/edges: {reason}",
            ))
          break

  # 3. Direct `putEdge(...)` / `edge_put*(...)` calls and tool-arg objects.
  if "edge_put" in no_comments:
    for tm in re.finditer(
        r"""['"]edge_put['"]\s*,\s*\{""", no_comments
    ):
      ob = tm.end() - 1
      if no_cs[ob] != "{":
        continue
      cb = _find_matching(no_cs, ob, "{", "}")
      if cb != -1:
        reason = _check_ts_edge_obj(
            no_comments[ob + 1 : cb], get_bad_consts()
        )
        if reason:
          findings.append((
              "typed-edge-writes",
              f"{rel}:{_line_of(text, tm.start())}",
              f"edge_put: {reason}",
          ))
  if "edge_put" in no_cs or "putEdge" in no_cs:
    for cm in re.finditer(r"\b(edge_put(?:_\w+)?|putEdge)\s*\(", no_cs):
      prefix = no_cs[max(0, cm.start() - 16) : cm.start()]
      if re.search(r"\bfunction\s+$", prefix):
        continue
      op = cm.end() - 1
      cp = _find_matching(no_cs, op, "(", ")")
      if cp == -1:
        continue
      if no_cs[cp + 1 : cp + 16].lstrip().startswith(("{", ":")):
        continue
      fn_name = cm.group(1)
      args: list[tuple[str, str]] = []
      offset = op + 1
      for ca in _split_top_level(no_cs[op + 1 : cp]):
        sa = no_comments[offset : offset + len(ca)]
        if sa.strip():
          args.append((ca.strip(), sa.strip()))
        offset += len(ca) + 1
      reason: str | None = None
      if fn_name == "putEdge" and len(args) >= 3:
        reason = _check_ts_edge_kind_expr(args[2][1], get_bad_consts())
      else:
        for ca_s, sa_s in args:
          if ca_s.startswith("{"):
            cb = _find_matching(ca_s, 0, "{", "}")
            if cb != -1:
              reason = _check_ts_edge_obj(sa_s[1:cb], get_bad_consts())
          else:
            reason = _check_ts_edge_kind_expr(
                sa_s, get_bad_consts(), retired_only=True
            )
          if reason:
            break
      if reason:
        findings.append((
            "typed-edge-writes",
            f"{rel}:{_line_of(text, cm.start())}",
            f"{fn_name}: {reason}",
        ))

  # 4. Capability manifest `writes: [...]` declaring retired edge kinds.
  if "writes" in no_comments and _TS_WRITES_FAST_RE.search(no_comments):
    for wm in _TS_WRITES_ARRAY_RE.finditer(no_comments):
      open_br = wm.end() - 1
      if no_cs[open_br] != "[":
        continue
      close_br = _find_matching(no_cs, open_br, "[", "]")
      if close_br == -1:
        continue
      offset = open_br + 1
      for clean_el in _split_top_level(no_cs[open_br + 1 : close_br]):
        elem = no_comments[offset : offset + len(clean_el)]
        reason = _check_ts_edge_kind_expr(
            elem, get_bad_consts(), retired_only=True
        )
        if reason:
          findings.append((
              "typed-edge-writes",
              f"{rel}:{_line_of(text, offset)}",
              f"manifest `writes`: {reason}",
          ))
        offset += len(clean_el) + 1

  return findings, grandfathered


def _iter_prod_edge_files(
    root: pathlib.Path,
    tops: Iterable[pathlib.Path],
    *,
    include_rust: bool,
    include_ts: bool,
) -> list[tuple[str, pathlib.Path, bool]]:
  """Collects sorted production ``(rel, path, is_rust)`` files under ``tops``."""
  files: list[tuple[str, pathlib.Path, bool]] = []
  visited: set[str] = set()
  for top in tops:
    if not top.is_dir():
      continue
    for dirpath, dirnames, filenames in os.walk(top):
      dirnames[:] = sorted(d for d in dirnames if d not in _EDGE_SKIP_DIRS)
      dp = pathlib.Path(dirpath)
      for fn in sorted(filenames):
        fpath = dp / fn
        rel = fpath.relative_to(root).as_posix()
        if rel in visited:
          continue
        visited.add(rel)
        if include_rust and is_prod_rust_path(rel):
          files.append((rel, fpath, True))
        elif include_ts and is_prod_ts_path(rel):
          files.append((rel, fpath, False))
  return files


def scan_typed_edge_writes(
    root: pathlib.Path,
    tops: Iterable[pathlib.Path],
    *,
    include_rust: bool = True,
    include_ts: bool = True,
    allowed_untyped_put_edge_rs: Mapping[
        str, int
    ] = OSS_ALLOWED_UNTYPED_PUT_EDGE_RS,
    allowed_untyped_edge_put_rs: Mapping[
        str, int
    ] = OSS_ALLOWED_UNTYPED_EDGE_PUT_RS,
    allowed_legacy_edge_put_kind_rs: Mapping[
        str, int
    ] = OSS_ALLOWED_LEGACY_EDGE_PUT_KIND_RS,
    allowed_legacy_put_edge_ts: Mapping[
        str, int
    ] = OSS_ALLOWED_LEGACY_PUT_EDGE_TS,
    extra_const_tops: Iterable[pathlib.Path] = (),
) -> list[tuple[str, str, str]]:
  """Scans production sources under ``tops`` for untyped/legacy edge writes."""
  findings, _ = scan_typed_edge_writes_with_stats(
      root,
      tops,
      include_rust=include_rust,
      include_ts=include_ts,
      allowed_untyped_put_edge_rs=allowed_untyped_put_edge_rs,
      allowed_untyped_edge_put_rs=allowed_untyped_edge_put_rs,
      allowed_legacy_edge_put_kind_rs=allowed_legacy_edge_put_kind_rs,
      allowed_legacy_put_edge_ts=allowed_legacy_put_edge_ts,
      extra_const_tops=extra_const_tops,
  )
  return findings


def scan_typed_edge_writes_with_stats(
    root: pathlib.Path,
    tops: Iterable[pathlib.Path],
    *,
    include_rust: bool = True,
    include_ts: bool = True,
    allowed_untyped_put_edge_rs: Mapping[
        str, int
    ] = OSS_ALLOWED_UNTYPED_PUT_EDGE_RS,
    allowed_untyped_edge_put_rs: Mapping[
        str, int
    ] = OSS_ALLOWED_UNTYPED_EDGE_PUT_RS,
    allowed_legacy_edge_put_kind_rs: Mapping[
        str, int
    ] = OSS_ALLOWED_LEGACY_EDGE_PUT_KIND_RS,
    allowed_legacy_put_edge_ts: Mapping[
        str, int
    ] = OSS_ALLOWED_LEGACY_PUT_EDGE_TS,
    extra_const_tops: Iterable[pathlib.Path] = (),
) -> tuple[list[tuple[str, str, str]], int]:
  """Returns ``(findings, non_store_grandfathered_count)`` across ``tops``."""
  scan_files = _iter_prod_edge_files(
      root, tops, include_rust=include_rust, include_ts=include_ts
  )
  scan_rels = {rel for rel, _, _ in scan_files}
  const_only = [
      item
      for item in _iter_prod_edge_files(
          root,
          extra_const_tops,
          include_rust=include_rust,
          include_ts=include_ts,
      )
      if item[0] not in scan_rels
  ]

  global_rs: set[str] = set()
  global_ts: set[str] = set()
  cached: dict[str, tuple[str, str]] = {}
  candidates: list[tuple[str, bool, str]] = []

  def _harvest_exports(rel: str, text: str, is_rs: bool, keep: bool) -> None:
    if not _has_reply_to_ci(text) or not _EXPORT_RETIRED_FAST_RE.search(text):
      return
    if is_rs:
      prod_clean, prod_str = mask_rust_prod_pair(text)
      global_rs.update(
          _collect_exported_retired_consts(prod_str, prod_clean, is_rust=True)
      )
      if keep:
        cached[rel] = (prod_clean, prod_str)
    else:
      no_comments, no_cs = mask_ts(text)
      global_ts.update(
          _collect_exported_retired_consts(no_comments, no_cs, is_rust=False)
      )
      if keep:
        cached[rel] = (no_comments, no_cs)

  for rel, fpath, is_rs in scan_files:
    text = fpath.read_text(encoding="utf-8", errors="ignore")
    is_cand = (
        "PutEdge" in text
        or "edge_put" in text
        or (
            not is_rs
            and (
                "/api/edges" in text or "putEdge" in text or "writes" in text
            )
        )
    )
    _harvest_exports(rel, text, is_rs, is_cand)
    if is_cand:
      candidates.append((rel, is_rs, text))

  for rel, fpath, is_rs in const_only:
    text = fpath.read_text(encoding="utf-8", errors="ignore")
    _harvest_exports(rel, text, is_rs, False)

  out: list[tuple[str, str, str]] = []
  grandfathered_domain = 0
  for rel, is_rs, text in candidates:
    if is_rs:
      rs_findings, gf = _scan_rust_typed_edge_writes_file(
          rel,
          text,
          allowed_untyped_put_edge_rs=allowed_untyped_put_edge_rs,
          allowed_untyped_edge_put_rs=allowed_untyped_edge_put_rs,
          allowed_legacy_edge_put_kind_rs=allowed_legacy_edge_put_kind_rs,
          extra_retired=global_rs,
          masked=cached.get(rel),
      )
      out.extend(rs_findings)
      if not rel.startswith("state/store/"):
        grandfathered_domain += gf
    else:
      ts_findings, gf_ts = _scan_ts_typed_edge_writes_file(
          rel,
          text,
          allowed_legacy_put_edge_ts=allowed_legacy_put_edge_ts,
          extra_retired=global_ts,
          masked=cached.get(rel),
      )
      out.extend(ts_findings)
      grandfathered_domain += gf_ts
  return out, grandfathered_domain


def _collect_rust_registered_typed_edge_kinds(root: pathlib.Path) -> set[str]:
  """Collects every `TypedEdge::KIND` string registered across `agent/src` and `{packages,state}/*/src/**/*.rs`."""
  scan_roots = [
      d for d in (root / "agent", root / "packages", root / "state")
      if d.is_dir()
  ]
  if not scan_roots:
    return set()
  raw_entries: list[tuple[str, str | None]] = []
  impl_re = re.compile(
      r"\bimpl\s+(?:[\w:]+::)?TypedEdge\s+for\s+[A-Za-z_][A-Za-z0-9_]*\s*\{([^}]*)\}",
      re.S,
  )
  kind_re = re.compile(r"\bconst\s+KIND\s*:\s*&\s*'static\s+str\s*=\s*([^;]+);")
  kinds: set[str] = set()
  needed_tails: list[str] = []
  for plugins_dir in scan_roots:
    for dirpath, dirnames, filenames in os.walk(plugins_dir):
      dirnames[:] = sorted(d for d in dirnames if d not in _EDGE_SKIP_DIRS)
      dp = pathlib.Path(dirpath)
      if dp.name == "tests":
        continue
      for fn in sorted(filenames):
        if not fn.endswith(".rs") or fn.endswith("_test.rs"):
          continue
        fpath = dp / fn
        if "src" not in fpath.relative_to(plugins_dir).parts:
          continue
        raw = fpath.read_text(encoding="utf-8", errors="ignore")
        prod_str: str | None = None
        if "TypedEdge" in raw:
          _, prod_str = mask_rust_prod_pair(raw)
          for im in impl_re.finditer(prod_str):
            km = kind_re.search(im.group(1))
            if not km:
              continue
            rhs = km.group(1).strip()
            lit = _decode_rust_str_literal(rhs)
            if lit is not None:
              kinds.add(lit)
            else:
              needed_tails.append(rhs.split("::")[-1].strip())
        raw_entries.append((raw, prod_str))
  if needed_tails:
    tail_set = set(needed_tails)
    tail_decl_re = re.compile(
        r"\b(?:"
        + "|".join(re.escape(t) for t in sorted(tail_set))
        + r")\s*(?::|/)"
    )
    consts: dict[str, str] = {}
    for raw, prod_str in raw_entries:
      if ("const" not in raw and "static" not in raw) or not any(
          t in raw for t in tail_set
      ):
        continue
      if not tail_decl_re.search(raw):
        continue
      if prod_str is None:
        _, prod_str = mask_rust_prod_pair(raw)
      for cm in _RS_CONST_STR_RE.finditer(prod_str):
        name = cm.group(1)
        if name in tail_set:
          val = cm.group(3) if cm.group(3) is not None else (cm.group(4) or "")
          consts[name] = val
    for tail in needed_tails:
      if tail in consts:
        kinds.add(consts[tail])
  return kinds


def scan_ts_canonical_edge_kind_parity(
    root: pathlib.Path,
    *,
    check_rust_parity: bool = True,
) -> list[tuple[str, str, str]]:
  """Verifies `clients/web/core/idb.ts` locks `PutEdge.kind` to closed `CanonicalWriteEdgeKind` matching Rust."""
  idb_path = root / "clients" / "web" / "core" / "idb.ts"
  if not idb_path.is_file():
    return []
  rel = "clients/web/core/idb.ts"
  text = idb_path.read_text(encoding="utf-8", errors="ignore")
  no_comments, _ = mask_ts(text)
  out: list[tuple[str, str, str]] = []

  m_arr = re.search(
      r"\bexport\s+const\s+CANONICAL_WRITE_EDGE_KINDS\s*=\s*Object\.freeze\(\s*\[([^\]]*)\]\s*as\s+const\s*\)",
      no_comments,
      re.S,
  )
  if not m_arr:
    out.append((
        "typed-edge-writes",
        rel,
        (
            "missing frozen `export const CANONICAL_WRITE_EDGE_KINDS ="
            " Object.freeze([... ] as const)`"
        ),
    ))
    return out

  items = re.findall(r"""['"]([^'"]*)['"]""", m_arr.group(1))
  ts_kinds = set(items)
  if len(items) != len(ts_kinds):
    out.append((
        "typed-edge-writes",
        f"{rel}:{_line_of(text, m_arr.start())}",
        "`CANONICAL_WRITE_EDGE_KINDS` contains duplicate edge kinds",
    ))
  for k in items:
    reason = _classify_bad_edge_kind_value(k)
    if reason is not None:
      out.append((
          "typed-edge-writes",
          f"{rel}:{_line_of(text, m_arr.start())}",
          f"`CANONICAL_WRITE_EDGE_KINDS`: {reason}",
      ))

  if not re.search(
      r"\bexport\s+type\s+CanonicalWriteEdgeKind\s*=\s*\(\s*typeof\s+CANONICAL_WRITE_EDGE_KINDS\s*\)\s*\[\s*number\s*\]",
      no_comments,
  ):
    out.append((
        "typed-edge-writes",
        rel,
        (
            "`CanonicalWriteEdgeKind` must be derived strictly as `(typeof"
            " CANONICAL_WRITE_EDGE_KINDS)[number]`"
        ),
    ))

  m_put = re.search(
      r"\bexport\s+type\s+PutEdgeOp\s*=\s*\{\s*readonly\s+PutEdge\s*:\s*\{([^}]*)\}\s*\}",
      no_comments,
      re.S,
  )
  if not m_put or not re.search(
      r"\breadonly\s+kind\s*:\s*CanonicalWriteEdgeKind\s*(?:;|$)",
      m_put.group(1),
  ):
    out.append((
        "typed-edge-writes",
        rel,
        (
            "`PutEdgeOp` must require closed `readonly kind:"
            " CanonicalWriteEdgeKind` (never optional or raw `string`)"
        ),
    ))

  m_commit = re.search(
      r"\bexport\s+type\s+CommitOp\s*=([\s\S]+?);\s*(?:\n\s*export\b|\Z)",
      no_comments,
  )
  if (
      not m_commit
      or not re.search(r"\|\s*PutEdgeOp\b", m_commit.group(1))
      or re.search(r"\bPutEdge\s*:\s*\{", m_commit.group(1))
  ):
    out.append((
        "typed-edge-writes",
        rel,
        (
            "`CommitOp` must reference `PutEdgeOp` (never an inline untyped"
            " `PutEdge: { ... kind?: string }`)"
        ),
    ))

  if check_rust_parity:
    rust_kinds = _collect_rust_registered_typed_edge_kinds(root)
    if rust_kinds and ts_kinds != rust_kinds:
      only_ts = sorted(ts_kinds - rust_kinds)
      only_rs = sorted(rust_kinds - ts_kinds)
      parts: list[str] = []
      if only_ts:
        parts.append(
            f"extra in TS (not in Rust GraphSchemaRegistry): {only_ts}"
        )
      if only_rs:
        parts.append(
            f"missing in TS (registered in Rust GraphSchemaRegistry): {only_rs}"
        )
      out.append((
          "typed-edge-writes",
          f"{rel}:{_line_of(text, m_arr.start())}",
          "TS `CANONICAL_WRITE_EDGE_KINDS` drifted from Rust"
          " `GraphSchemaRegistry` — "
          + "; ".join(parts),
      ))
  return out


def estimate_prompt_tokens(text: str) -> int:
  """Deterministic, dependency-free conservative token estimate for prompts."""
  nbytes = len(text.encode("utf-8"))
  nwords = len(text.split())
  return max((nbytes + 3) // 4, (nwords * 4 + 2) // 3)


def scan_role_prompt_budgets(
    root: pathlib.Path,
    *,
    max_lines: int = MAX_ROLE_PROMPT_LINES,
    max_tokens: int = MAX_ROLE_PROMPT_TOKENS,
    role_overrides: Mapping[str, tuple[int, int]] = OSS_ROLE_PROMPT_OVERRIDES,
) -> tuple[list[tuple[str, str, str]], int, int]:
  """Enforces ``agent/profiles/*/AGENT.md`` token budgets (Axiom 5).

  Returns:
    ``(findings, max_swarm_role_lines, max_swarm_role_tokens)``.
  """
  findings: list[tuple[str, str, str]] = []
  max_obs_lines = 0
  max_obs_tokens = 0
  agents_dir = root / "agent" / "profiles"
  if not agents_dir.is_dir():
    return findings, 0, 0
  for dirpath, dirnames, filenames in os.walk(agents_dir):
    dirnames[:] = sorted(
        d
        for d in dirnames
        if d not in SKIP_DIRS and not (pathlib.Path(dirpath) / d).is_symlink()
    )
    if "AGENT.md" not in filenames:
      continue
    fp = pathlib.Path(dirpath) / "AGENT.md"
    rel = fp.relative_to(root).as_posix()
    rel_parts = fp.relative_to(agents_dir).parts
    role = rel_parts[0] if len(rel_parts) >= 2 else ""
    try:
      text = fp.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
      continue
    nlines = len(text.splitlines())
    ntokens = estimate_prompt_tokens(text)
    override = role_overrides.get(role)
    _, tok_cap = (
        override if override is not None else (max_lines, max_tokens)
    )
    if override is None:
      max_obs_lines = max(max_obs_lines, nlines)
      max_obs_tokens = max(max_obs_tokens, ntokens)
    if ntokens > tok_cap:
      findings.append((
          "role-prompt-budget",
          rel,
          (
              f"role prompt has ~{ntokens} estimated tokens, exceeding budget"
              f" <= {tok_cap} tokens (Axiom 5: keep role prompts thin and"
              " reference skills progressively)"
          ),
      ))
  return findings, max_obs_lines, max_obs_tokens


# ---------------------------------------------------------------------------
# R4: Repo-wide path-encoded execution-zone & import-boundary guards.
# Mirrors clients/web/src/frame.rs constants 1:1 (checked by scan_core_zone_contracts).
# ---------------------------------------------------------------------------

HOST_CORE_PREFIX = "ui/core/host/"
SW_CORE_ENTRY = "ui/core/sw.js"
REPO_HOST_CORE_PREFIX = "clients/web/core/host/"
REPO_SW_CORE_ENTRY = "clients/web/core/sw.js"
FRAME_EXCLUDED_CORE_SUFFIXES: tuple[str, ...] = (".host", ".sw", ".worker")

# Subtraction-only caps strictly for zero-import pre-core bootstrap modules
# that structurally cannot import clients/web/core/:
# - clients/web/theme/theme.ts: Layer-1 zero-import @imp/theme contract (clients/web/SPEC.md §1.1)
#   persisting `imp:theme` for standalone & zero-FOUC SSR bootstrap.
# - clients/web/shell/shell_boot.ts: standalone zero-import /shell.html loader kept
#   outside clients/web/core/ and clients/web/dist/boot.js for critical-boot/core gzip budgets.
# - clients/web/shell/store_http_client.ts: standalone zero-import direct-to-Store
#   HTTP/SSE client SDK (specs/service-topology.md) kept outside clients/web/core/.
OSS_PRE_CORE_RAW_API_CAPS: Mapping[str, Mapping[str, int]] = (
    types.MappingProxyType({
        "clients/web/theme/theme.ts": types.MappingProxyType({"localStorage": 5}),
        "clients/web/shell/shell_boot.ts": types.MappingProxyType({
            "fetch": 1,
            "localStorage": 1,
            "sessionStorage": 2,
            "indexedDB": 2,
            "ImpHost": 1,
        }),
        "clients/web/shell/store_http_client.ts": types.MappingProxyType({"fetch": 1}),
    })
)

# Host-side <imp-frame> component mints /api/frame capabilities via ImpClient;
# opaque-origin frames cannot load ui/core/host/client.js (no wildcard CORS,
# CORP: same-origin).
_ALLOWED_COMPONENT_HOST_IMPORTS = frozenset({
    ("clients/web/components/frame.ts", "clients/web/core/host/client"),
})

_ZONE_SKIP_DIRS = SKIP_DIRS | frozenset({"dist", "tests", "www", ".build"})
_ZONE_TS_EXTS = (".ts", ".tsx", ".mts")
_STORAGE_NAMES = ("localStorage", "sessionStorage", "indexedDB")
_DI_STORAGE_RECEIVERS = frozenset({
    "opts",
    "options",
    "o",
    "cfg",
    "config",
    "args",
    "deps",
    "params",
})
_GLOBAL_RECVS = ("window", "globalThis", "self", "win")
_GLOBAL_RECV_RE = r"(?:window|globalThis|self|win)"
_ZONE_IMPORT_RE = re.compile(
    r"""(?:\bfrom\s*|\bimport\s*\(\s*|\brequire\s*\(\s*|\bimport\s+)['"]([^'"]+)['"]"""
)
_ZONE_IMPORT_HEAD_RES: tuple[tuple[str, re.Pattern[str]], ...] = (
    ("from", re.compile(r"""from\s*['"]""")),
    ("import", re.compile(r"""import(?:\s*\(\s*|\s+)['"]""")),
    ("require", re.compile(r"""require\s*\(\s*['"]""")),
)
_ZONE_STATIC_IMPORT_RE = re.compile(
    r"""(?:\bfrom\s*|\bimport\s+)['"]([^'"]+)['"]"""
)
_PLUGIN_UI_RE = re.compile(
    r"^(?:(?:(?:([^/]+)/)plugins|packages)/([^/]+)|(agent))/ui(?:/|$)"
)
_BARE_FETCH_CALL_RE = re.compile(
    rf"(?<![.\w$])fetch\s*\(|\b{_GLOBAL_RECV_RE}\s*\??\.\s*fetch\s*\("
)
_GLOBAL_FETCH_ALIAS_RE = re.compile(
    rf"\b{_GLOBAL_RECV_RE}\s*\??\.\s*fetch\s*\??\.\s*(?:bind|call|apply)\s*\("
)
_GLOBAL_FETCH_BRACKET_RE = re.compile(
    rf"""\b{_GLOBAL_RECV_RE}\s*(?:\?\.\s*)?\[\s*['"`]fetch['"`]\s*\]"""
)
_FETCH_DESTRUCT_RE = re.compile(
    rf"\{{[^{{}}]*\bfetch\b[^{{}}]*\}}\s*=\s*{_GLOBAL_RECV_RE}\b"
)
_FETCH_WORD_RE = re.compile(r"fetch\b")
_FETCH_CALL_FAST_RE = re.compile(r"fetch\s*\(")
_FETCH_ALIAS_FAST_RE = re.compile(
    r"fetch\s*\??\.\s*(?:bind|call|apply)\s*\("
)
_FETCH_BRACKET_FAST_RE = re.compile(r"""fetch['"`]\s*\]""")
_STORAGE_IDENT_RE = re.compile(r"\b(localStorage|sessionStorage|indexedDB)\b")
_STORAGE_BRACKET_RE = re.compile(
    r"""\[\s*['"`](localStorage|sessionStorage|indexedDB)['"`]\s*\]"""
)
_STORAGE_DESTRUCT_RE = re.compile(
    r"\{[^{}]*\b(localStorage|sessionStorage|indexedDB)\b[^{}]*\}\s*=\s*([^;,\n]+)"
)
_DI_WINDOW_ALIAS_RE = re.compile(
    r"\b(?:const|let|var)\s+(?:"
    + "|".join(sorted(_DI_STORAGE_RECEIVERS))
    + r")\s*(?::[^=;\n]+)?=\s*(?:window|globalThis|self|win)\b"
)
_NEW_EVENT_SOURCE_RE = re.compile(
    r"\bnew\s+(?:[A-Za-z_$][\w$]*\s*\??\.\s*)*EventSource\b"
    rf"|\b{_GLOBAL_RECV_RE}\s*\??\.\s*EventSource\b"
)
_EVENT_SOURCE_BRACKET_RE = re.compile(r"""\[\s*['"`]EventSource['"`]\s*\]""")
_FRAME_SAFE_CORE_HOST_API_RE = re.compile(
    r"(?<![.\w$])fetch\s*\("
    rf"|\b{_GLOBAL_RECV_RE}\s*\??\.\s*fetch\b"
    r"|\bnew\s+(?:[A-Za-z_$][\w$]*\s*\??\.\s*)*"
    r"(?:EventSource|Worker|SharedWorker|WebSocket|XMLHttpRequest)\b"
    r"|\b(?:sendBeacon|serviceWorker)\b"
)
_FRAME_SAFE_CORE_HOST_BRACKET_RE = re.compile(
    r"""\[\s*['"`](?:fetch|EventSource|Worker|SharedWorker|WebSocket"""
    r"""|XMLHttpRequest|sendBeacon|serviceWorker)['"`]\s*\]"""
)
_ZONE_A_BRIDGE_RE = re.compile(r"\b(Capacitor|impZoneA)\b")
_ZONE_A_BRIDGE_BRACKET_RE = re.compile(
    r"""\[\s*['"`](Capacitor|impZoneA)['"`]\s*\]"""
)
_IMP_HOST_RE = re.compile(r"\bImpHost\b")
_IMP_HOST_BRACKET_RE = re.compile(r"""\[\s*['"`]ImpHost['"`]\s*\]""")

_FRAME_SAFE_HOST_NEEDLES = (
    "fetch",
    "EventSource",
    "Worker",
    "WebSocket",
    "XMLHttpRequest",
    "sendBeacon",
    "serviceWorker",
)
_TOP_LEVEL_ALWAYS_BAD_NEEDLES = (
    "setTimeout",
    "setInterval",
    "setImmediate",
    "requestAnimationFrame",
    "requestIdleCallback",
    "queueMicrotask",
    "fetch",
    "EventSource",
    "Worker",
    "WebSocket",
    "XMLHttpRequest",
    "BroadcastChannel",
    "MutationObserver",
    "ResizeObserver",
    "IntersectionObserver",
)
_TOP_LEVEL_DOM_NEEDLES = (
    "customElements",
    "document",
    "window",
    "addEventListener",
    "removeEventListener",
)
_TOP_LEVEL_ALWAYS_BAD_RE = re.compile(
    r"\b(?:setTimeout|setInterval|setImmediate|requestAnimationFrame"
    r"|requestIdleCallback|queueMicrotask)\s*\("
    r"|(?<![A-Za-z0-9_$])fetch\s*\("
    r"|\bnew\s+(?:[A-Za-z_$][\w$]*\s*\??\.\s*)*"
    r"(?:EventSource|Worker|SharedWorker|WebSocket|XMLHttpRequest"
    r"|BroadcastChannel|MutationObserver|ResizeObserver|IntersectionObserver)\s*\("
)
_TOP_LEVEL_DOM_RE = re.compile(
    r"\bcustomElements\s*\??\.\s*define\s*\("
    r"|(?<![.\w$])(?:document|window)\s*\??\.\s*[A-Za-z_$][\w$]*"
    r"|\b(?:addEventListener|removeEventListener)\s*\("
)
_GUARD_COND_RE = re.compile(
    r"\btypeof\s+(?:document|window|customElements)\s*!==?\s*(?:['\"]undefined['\"]|$|\s)"
    r"|\bglobalThis\s*\??\.\s*(?:document|window|customElements)\b"
)
_FRAME_RS_HOST_PFX_RE = re.compile(
    r'\bconst\s+HOST_CORE_PREFIX\s*:\s*&str\s*=\s*"([^"]+)"\s*;'
)
_FRAME_RS_SW_ENTRY_RE = re.compile(
    r'\bconst\s+SW_CORE_ENTRY\s*:\s*&str\s*=\s*"([^"]+)"\s*;'
)
_FRAME_RS_SFX_RE = re.compile(
    r"\bconst\s+FRAME_EXCLUDED_CORE_SUFFIXES\s*:\s*&\[&str\]\s*=\s*&\[(.*?)\]\s*;",
    re.S,
)


def _strip_module_ext(path: str) -> str:
  for ext in (".d.mts", ".d.ts", ".tsx", ".mts", ".ts", ".mjs", ".js"):
    if path.endswith(ext):
      return path[: -len(ext)]
  return path


def is_sw_or_worker_module(rel: str) -> bool:
  """Returns True for Service Worker and worker execution-zone modules."""
  stem = _strip_module_ext(rel.replace(os.sep, "/"))
  sw_stem = _strip_module_ext(REPO_SW_CORE_ENTRY)
  return (
      stem == sw_stem
      or stem == "clients/web/core/host/sse_worker"
      or stem.endswith((".sw", ".worker"))
  )


def is_host_core_module(rel: str) -> bool:
  """Returns True for host-only ``clients/web/core/host/`` or ``*.host`` core modules."""
  norm = rel.replace(os.sep, "/")
  stem = _strip_module_ext(norm)
  return norm.startswith(REPO_HOST_CORE_PREFIX) or (
      norm.startswith("clients/web/core/") and stem.endswith(".host")
  )


def is_frame_excluded_core_module(rel: str) -> bool:
  """Mirrors ``clients/web/src/frame.rs::is_frame_excluded_core_asset``."""
  norm = rel.replace(os.sep, "/")
  if not norm.startswith("clients/web/core/"):
    return False
  stem = _strip_module_ext(norm)
  return (
      norm.startswith(REPO_HOST_CORE_PREFIX)
      or stem == _strip_module_ext(REPO_SW_CORE_ENTRY)
      or stem.endswith(FRAME_EXCLUDED_CORE_SUFFIXES)
  )


def is_mobile_zone_a_path(rel: str) -> bool:
  """Returns True for trusted Zone A mobile shell sources."""
  norm = rel.replace(os.sep, "/")
  return norm.startswith(("clients/mobile/src/", "clients/mobile/zone-a/"))


def is_sandboxed_frame_path(rel: str) -> bool:
  """Returns True for sandboxed frame-guest / frame-transport TS modules."""
  norm = rel.replace(os.sep, "/")
  stem = _strip_module_ext(norm)
  return (
      stem == "clients/web/core/transports/frame"
      or stem.endswith(".frame")
      or "/ui/frames/" in f"/{norm}"
      or norm.startswith("clients/web/frames/")
  )


def _resolve_ts_spec(importer_rel: str, spec: str) -> str | None:
  """Resolves a relative or ``@imp/*`` TS specifier to a repo-relative path."""
  if spec.startswith(("./", "../")):
    base = posixpath.dirname(importer_rel)
    return posixpath.normpath(posixpath.join(base, spec))
  if spec == "@imp/theme":
    return "clients/web/theme/index"
  if spec.startswith("@imp/theme/"):
    return posixpath.normpath("clients/web/theme/" + spec[len("@imp/theme/") :])
  if spec.startswith("@imp/core/"):
    return posixpath.normpath("clients/web/core/" + spec[len("@imp/core/") :])
  if spec.startswith("@imp/components/"):
    return posixpath.normpath(
        "clients/web/components/" + spec[len("@imp/components/") :]
    )
  if spec == "@imp/mobile" or spec.startswith("@imp/mobile/"):
    tail = spec[len("@imp/mobile") :].lstrip("/")
    return posixpath.normpath(f"clients/mobile/{tail}" if tail else "clients/mobile")
  if spec.startswith(
      ("clients/mobile/", "clients/web/", "agent/", "packages/", "plugins/")
  ):
    return posixpath.normpath(spec)
  return None


def _is_zone_ts_file(rel: str, *, include_dts: bool = False) -> bool:
  """Returns True when ``rel`` is a production TS file in zone-lint scope."""
  norm = rel.replace(os.sep, "/")
  parts = norm.split("/")
  if any(p in _ZONE_SKIP_DIRS for p in parts[:-1]):
    return False
  if "/scripts/" in f"/{norm}" or "/tools/" in f"/{norm}":
    return False
  if norm.startswith("clients/web/src/"):
    return False
  name = parts[-1]
  if name.endswith((".test.ts", ".test.tsx", ".test.mts", ".spec.ts")):
    return False
  if name.endswith((".d.ts", ".d.mts")):
    return include_dts and norm.startswith("clients/web/core/")
  return name.endswith(_ZONE_TS_EXTS)


_DELIM_PAIR_RES: dict[str, re.Pattern[str]] = {
    "{": re.compile(r"[{}]"),
    "(": re.compile(r"[()]"),
    "[": re.compile(r"[\[\]]"),
}
_EXPR_DELIM_RE = re.compile(r"[()\[\]{},;]")
_NON_WS_RE = re.compile(r"\S")
_TL_TOK_RE = re.compile(
    r"=>|\b(?:interface|enum|declare|type|function|class|if|typeof)\b|\{"
)
_TL_OBJ_TOK_RE = re.compile(
    r"=>|[A-Za-z_$][\w$]*|\{"
)
_STATIC_OR_BRACE_RE = re.compile(r"[{}]|\bstatic\b")
_TYPE_EXPECT_KW = frozenset({
    "is",
    "asserts",
    "readonly",
    "keyof",
    "typeof",
    "infer",
    "extends",
    "new",
    "unique",
})
_OBJ_PREFIX_KW = frozenset({"return", "yield", "await", "default"})
_OBJ_METHOD_MOD_KW = frozenset({"async", "get", "set"})
_NON_METHOD_KW = frozenset({
    "if",
    "for",
    "while",
    "switch",
    "catch",
    "with",
    "return",
    "throw",
    "typeof",
    "void",
    "delete",
    "await",
    "yield",
    "new",
    "case",
    "else",
    "do",
    "try",
    "finally",
    "import",
    "export",
    "function",
    "class",
    "interface",
    "enum",
    "declare",
    "type",
    "const",
    "let",
    "var",
})


def _find_matching_fast(
    text: str, open_idx: int, open_ch: str, close_ch: str
) -> int:
  """Regex-accelerated delimiter matcher on masked code."""
  pat = _DELIM_PAIR_RES[open_ch]
  depth = 0
  for m in pat.finditer(text, open_idx):
    tok = m.group(0)
    if tok == open_ch:
      depth += 1
    elif tok == close_ch:
      depth -= 1
      if depth == 0:
        return m.start()
  return -1


def _skip_ws(text: str, i: int) -> int:
  m = _NON_WS_RE.search(text, i)
  return len(text) if m is None else m.start()


def _skip_expr_to_delim(text: str, i: int) -> int:
  """Advances past a concise arrow body or type alias to `,`, `;`, or closer."""
  p = b = c = 0
  for m in _EXPR_DELIM_RE.finditer(text, i):
    ch = m.group(0)
    if ch == "(":
      p += 1
    elif ch == ")":
      if p == 0 and b == 0 and c == 0:
        return m.start()
      p = max(0, p - 1)
    elif ch == "[":
      b += 1
    elif ch == "]":
      if p == 0 and b == 0 and c == 0:
        return m.start()
      b = max(0, b - 1)
    elif ch == "{":
      c += 1
    elif ch == "}":
      if p == 0 and b == 0 and c == 0:
        return m.start()
      c = max(0, c - 1)
    elif p == 0 and b == 0 and c == 0:
      return m.start()
  return len(text)


def _skip_type_params(ncs: str, i: int, end: int) -> int:
  """Skips `<...>` TS type parameter list starting at `i` (returns -1 if unclosed)."""
  angle = 0
  while i < end:
    ch = ncs[i]
    if ch == "=" and i + 1 < end and ncs[i + 1] == ">":
      i += 2
      continue
    if ch in ("(", "[", "{"):
      closer = {"(": ")", "[": "]", "{": "}"}[ch]
      close = _find_matching_fast(ncs, i, ch, closer)
      if close == -1 or close >= end:
        return -1
      i = close + 1
      continue
    if ch == "<":
      angle += 1
    elif ch == ">":
      angle -= 1
      if angle == 0:
        return i + 1
    elif ch == ";":
      return -1
    i += 1
  return -1


def _find_fn_body_brace(nc: str, ncs: str, after_paren: int, end: int) -> int:
  """Finds function/method body `{` or overload `;` after `)`, skipping return types."""
  j = _skip_ws(ncs, after_paren)
  if j >= end:
    return -1
  if ncs[j] in ("{", ";"):
    return j
  if ncs[j] != ":":
    return -1
  j += 1
  angle = 0
  expect_type = True
  while j < end:
    ch = ncs[j]
    if ch.isspace():
      if nc[j] in ("'", '"', "`"):
        expect_type = False
      j += 1
      continue
    if ch == "=" and j + 1 < end and ncs[j + 1] == ">":
      expect_type = True
      j += 2
      continue
    if ch in ("(", "["):
      close = _find_matching_fast(ncs, j, ch, ")" if ch == "(" else "]")
      if close == -1 or close >= end:
        return -1
      expect_type = False
      j = close + 1
      continue
    if ch == "<":
      angle += 1
      expect_type = True
      j += 1
      continue
    if ch == ">":
      if angle > 0:
        angle -= 1
        expect_type = False
        j += 1
        continue
      return -1
    if ch == "{":
      if angle > 0 or expect_type:
        close = _find_matching_fast(ncs, j, "{", "}")
        if close == -1 or close >= end:
          return -1
        expect_type = False
        j = close + 1
        continue
      return j
    if angle == 0 and ch == ";":
      return j
    if angle == 0 and ch in (",", "}", ")"):
      return -1
    if ch in ("|", "&", "?", ":", ","):
      expect_type = True
      j += 1
      continue
    if ch.isalnum() or ch in ("_", "$"):
      k = j + 1
      while k < end and (ncs[k].isalnum() or ncs[k] in ("_", "$")):
        k += 1
      expect_type = ncs[j:k] in _TYPE_EXPECT_KW
      j = k
      continue
    j += 1
  return -1


def _collect_top_level_spans(
    nc: str,
    ncs: str,
    start: int = 0,
    end: int | None = None,
    guarded: bool = False,
    in_obj: bool = False,
) -> list[tuple[int, int, bool]]:
  """Returns ``(lo, hi, dom_guarded)`` spans of module-scope executable code.

  Skips ``function`` signatures/bodies (including object-literal return types),
  object-literal method shorthands, ``class`` bodies (except ``static {}``),
  ``interface``/``type``/``enum``/``declare`` blocks, and non-IIFE arrow bodies,
  while descending into IIFEs, object literals, and top-level control blocks.

  Args:
    nc: Comment-masked TypeScript source preserving string literals.
    ncs: Comment- and string-masked TypeScript source.
    start: Inclusive start offset within ``ncs``.
    end: Exclusive end offset within ``ncs`` (defaults to ``len(ncs)``).
    guarded: Whether the enclosing block is already DOM-existence-guarded.
    in_obj: Whether the enclosing braces represent an object literal.
  """
  if end is None:
    end = len(ncs)
  spans: list[tuple[int, int, bool]] = []
  seg_start = start
  i = start
  tok_re = _TL_OBJ_TOK_RE if in_obj else _TL_TOK_RE

  def flush(pos: int) -> None:
    nonlocal seg_start
    if pos > seg_start:
      spans.append((seg_start, pos, guarded))
    seg_start = pos

  def is_ident_ch(ch: str) -> bool:
    return ch.isalnum() or ch in ("_", "$")

  def prev_tok(pos: int) -> str:
    j = pos - 1
    while j >= start and ncs[j].isspace():
      j -= 1
    if j < start:
      return ""
    if is_ident_ch(ncs[j]):
      k = j
      while k >= start and is_ident_ch(ncs[k]):
        k -= 1
      return ncs[k + 1 : j + 1]
    return ncs[j]

  def is_iife_after(body_end: int) -> bool:
    j = _skip_ws(ncs, body_end)
    if j < end and ncs[j] == ")":
      k = _skip_ws(ncs, j + 1)
      return k < end and ncs[k] == "("
    return j < end and ncs[j] == "("

  def skip_class_body(open_brace: int) -> int:
    close = _find_matching_fast(ncs, open_brace, "{", "}")
    body_end = end if close == -1 else close + 1
    if "static" in ncs[open_brace + 1 : body_end - 1]:
      cdepth = 0
      k = open_brace + 1
      while k < body_end - 1:
        sm = _STATIC_OR_BRACE_RE.search(ncs, k, body_end - 1)
        if sm is None:
          break
        st = sm.group(0)
        if st == "{":
          cdepth += 1
          k = sm.end()
        elif st == "}":
          cdepth = max(0, cdepth - 1)
          k = sm.end()
        elif cdepth == 0:
          sb = _skip_ws(ncs, sm.end())
          if sb < body_end - 1 and ncs[sb] == "{":
            sc = _find_matching_fast(ncs, sb, "{", "}")
            se = body_end - 1 if sc == -1 else sc
            spans.extend(_collect_top_level_spans(nc, ncs, sb + 1, se, guarded))
            k = se + 1
          else:
            k = sm.end()
        else:
          k = sm.end()
    return body_end

  while i < end:
    m = tok_re.search(ncs, i, end)
    if m is None:
      break
    pos = m.start()
    w = m.group(0)
    if w == "=>":
      flush(pos)
      j = _skip_ws(ncs, pos + 2)
      if j < end and ncs[j] == "{":
        close = _find_matching_fast(ncs, j, "{", "}")
        body_end = end if close == -1 else close + 1
        if is_iife_after(body_end):
          spans.extend(
              _collect_top_level_spans(nc, ncs, j + 1, body_end - 1, guarded)
          )
        i = seg_start = body_end
        continue
      body_end = min(end, _skip_expr_to_delim(ncs, j))
      if is_iife_after(body_end):
        spans.extend(_collect_top_level_spans(nc, ncs, j, body_end, guarded))
      i = seg_start = body_end
      continue

    if w == "{":
      close = _find_matching_fast(ncs, pos, "{", "}")
      if close == -1 or close >= end:
        i = pos + 1
        continue
      pt = prev_tok(pos)
      child_is_obj = (
          pt in ("=", ":", "(", "[", ",", "?", ">", "&", "|")
          or pt in _OBJ_PREFIX_KW
      )
      flush(pos)
      spans.extend(
          _collect_top_level_spans(
              nc, ncs, pos + 1, close, guarded, in_obj=child_is_obj
          )
      )
      i = seg_start = close + 1
      continue

    if (pos > start and ncs[pos - 1] == "$") or (
        m.end() < end and ncs[m.end()] == "$"
    ):
      i = m.end()
      continue
    prev = prev_tok(pos)
    if prev != "." and w in ("interface", "enum", "declare"):
      flush(pos)
      j = m.end()
      while j < end and ncs[j] not in ("{", ";"):
        if ncs[j] == "<":
          tp = _skip_type_params(ncs, j, end)
          if tp != -1:
            j = tp
            continue
        j += 1
      if j < end and ncs[j] == "{":
        close = _find_matching_fast(ncs, j, "{", "}")
        i = seg_start = end if close == -1 else close + 1
      else:
        i = seg_start = min(end, j + 1)
      continue
    if prev != "." and w == "type":
      # Skip `type Foo = ...;` (not `import type` or property `type:`).
      j = _skip_ws(ncs, m.end())
      if j < end and is_ident_ch(ncs[j]):
        k = j
        while k < end and ncs[k] not in ("=", ";", "{", "}", "\n"):
          k += 1
        if k < end and ncs[k] == "=":
          flush(pos)
          i = seg_start = min(end, _skip_expr_to_delim(ncs, k + 1) + 1)
          continue
    if prev != "." and w == "function":
      flush(pos)
      j = m.end()
      while j < end and ncs[j] not in ("(", ";"):
        if ncs[j] == "<":
          tp = _skip_type_params(ncs, j, end)
          if tp != -1:
            j = tp
            continue
        j += 1
      if j < end and ncs[j] == "(":
        pc = _find_matching_fast(ncs, j, "(", ")")
        j = end if pc == -1 else pc + 1
        fb = _find_fn_body_brace(nc, ncs, j, end)
        if fb != -1:
          j = fb
        else:
          while j < end and ncs[j] not in ("{", ";"):
            j += 1
      if j < end and ncs[j] == "{":
        close = _find_matching_fast(ncs, j, "{", "}")
        body_end = end if close == -1 else close + 1
        if is_iife_after(body_end):
          spans.extend(
              _collect_top_level_spans(nc, ncs, j + 1, body_end - 1, guarded)
          )
        i = seg_start = body_end
      else:
        i = seg_start = min(end, j + 1)
      continue
    if prev != "." and w == "class":
      flush(pos)
      j = m.end()
      while j < end and ncs[j] not in ("{", ";"):
        if ncs[j] == "<":
          tp = _skip_type_params(ncs, j, end)
          if tp != -1:
            j = tp
            continue
        j += 1
      if j < end and ncs[j] == "{":
        i = seg_start = skip_class_body(j)
      else:
        i = seg_start = min(end, j + 1)
      continue
    if prev != "." and w == "if":
      j = _skip_ws(ncs, m.end())
      if j < end and ncs[j] == "(":
        pc = _find_matching_fast(ncs, j, "(", ")")
        if pc != -1 and pc < end:
          flush(pos)
          cond_nc = nc[j + 1 : pc]
          cond_guarded = guarded or bool(_GUARD_COND_RE.search(cond_nc))
          spans.extend(
              _collect_top_level_spans(nc, ncs, j + 1, pc, cond_guarded)
          )
          bstart = _skip_ws(ncs, pc + 1)
          if bstart < end and ncs[bstart] == "{":
            bc = _find_matching_fast(ncs, bstart, "{", "}")
            bend = end if bc == -1 else bc + 1
            spans.extend(
                _collect_top_level_spans(
                    nc, ncs, bstart + 1, bend - 1, cond_guarded
                )
            )
            i = seg_start = bend
          else:
            bend = min(end, _skip_expr_to_delim(ncs, bstart))
            spans.extend(
                _collect_top_level_spans(nc, ncs, bstart, bend, cond_guarded)
            )
            i = seg_start = bend
          continue
    if prev != "." and w == "typeof":
      # Treat `typeof document/window/customElements !== 'undefined' ? ...`
      # and `&& ...` as DOM-guarded for the remainder of the expression.
      tail_end = min(end, _skip_expr_to_delim(ncs, pos))
      if _GUARD_COND_RE.match(nc[pos:tail_end]):
        flush(pos)
        spans.extend(
            _collect_top_level_spans(nc, ncs, pos + 6, tail_end, True)
        )
        i = seg_start = tail_end
        continue
    if (
        in_obj
        and w not in _NON_METHOD_KW
        and (prev in ("", ",", "*") or prev in _OBJ_METHOD_MOD_KW)
    ):
      j = _skip_ws(ncs, m.end())
      if j < end and ncs[j] == "<":
        tp = _skip_type_params(ncs, j, end)
        j = _skip_ws(ncs, tp) if tp != -1 else end
      if j < end and ncs[j] == "(":
        pc = _find_matching_fast(ncs, j, "(", ")")
        if pc != -1 and pc < end:
          fb = _find_fn_body_brace(nc, ncs, pc + 1, end)
          if fb != -1 and fb < end and ncs[fb] == "{":
            close = _find_matching_fast(ncs, fb, "{", "}")
            flush(pos)
            i = seg_start = end if close == -1 else close + 1
            continue
    i = m.end()

  flush(end)
  return spans


def _is_raw_storage_ident(ncs: str, start: int, end: int) -> bool:
  """Returns True when a storage identifier accesses a raw global/window."""
  j = start - 1
  while j >= 0 and ncs[j].isspace():
    j -= 1
  if j >= 0 and ncs[j] == ".":
    k = j - 1
    if k >= 0 and ncs[k] == "?":
      k -= 1
    while k >= 0 and ncs[k].isspace():
      k -= 1
    r_end = k + 1
    while k >= 0 and (ncs[k].isalnum() or ncs[k] in ("_", "$")):
      k -= 1
    recv = ncs[k + 1 : r_end]
    return recv not in _DI_STORAGE_RECEIVERS
  # Allow object/interface property keys (`{ indexedDB: x }`,
  # `readonly localStorage?: ...`) while flagging ternaries and shorthands.
  after = _skip_ws(ncs, end)
  if after < len(ncs) and ncs[after] == "?":
    after = _skip_ws(ncs, after + 1)
  if after < len(ncs) and ncs[after] == ":":
    if j >= 0 and ncs[j] in ("{", ",", ";"):
      return False
    p_end = j + 1
    p_start = j
    while p_start >= 0 and (ncs[p_start].isalnum() or ncs[p_start] == "_"):
      p_start -= 1
    if ncs[p_start + 1 : p_end] == "readonly":
      return False
  return True


def _iter_zone_imports(nc: str, ncs: str) -> Iterable[re.Match[str]]:
  """Exact literal-prefix-accelerated ``_ZONE_IMPORT_RE.finditer(nc)``."""
  if "from" not in ncs and "import" not in ncs and "require" not in ncs:
    return
  starts: list[int] = []
  for kw, head_re in _ZONE_IMPORT_HEAD_RES:
    if kw in nc:
      for hm in head_re.finditer(nc):
        starts.append(hm.start())
  if not starts:
    return
  starts.sort()
  last_end = 0
  for pos in starts:
    if pos < last_end:
      continue
    m = _ZONE_IMPORT_RE.match(nc, pos)
    if m is not None:
      last_end = m.end()
      yield m


def _has_bare_fetch_call_candidate(ncs: str) -> bool:
  """Returns True if ``ncs`` may contain a ``_BARE_FETCH_CALL_RE`` match."""
  for m in _FETCH_CALL_FAST_RE.finditer(ncs):
    p = m.start()
    if p == 0:
      return True
    prev = ncs[p - 1]
    if prev.isalnum() or prev in ("_", "$"):
      continue
    if prev != ".":
      return True
    j = p - 2
    if j >= 0 and ncs[j] == "?":
      j -= 1
    while j >= 0 and ncs[j].isspace():
      j -= 1
    if j >= 0 and ncs.endswith(_GLOBAL_RECVS, 0, j + 1):
      return True
  return False


def _has_fetch_destruct_candidate(ncs: str) -> bool:
  """Returns True if ``ncs`` may contain a ``_FETCH_DESTRUCT_RE`` match."""
  for m in _FETCH_WORD_RE.finditer(ncs):
    p = m.start()
    if p == 0 or ncs[p - 1].isalnum() or ncs[p - 1] == "_":
      continue
    lb = ncs.rfind("{", 0, p)
    if lb != -1 and _FETCH_DESTRUCT_RE.match(ncs, lb) is not None:
      return True
  return False


def scan_ts_execution_zone(
    rel: str,
    text: str,
    *,
    raw_api_caps: Mapping[str, Mapping[str, int]] = OSS_PRE_CORE_RAW_API_CAPS,
) -> list[tuple[str, str, str]]:
  """Scans one production TS/TSX file for R4 execution-zone & import rules."""
  norm = rel.replace(os.sep, "/")
  is_dts = norm.endswith((".d.ts", ".d.mts"))
  nc, ncs = mask_ts(text)
  findings: list[tuple[int, str]] = []
  seen: set[tuple[int, str]] = set()

  def emit(pos: int, msg: str) -> None:
    ln = _line_of(text, pos)
    key = (ln, msg)
    if key not in seen:
      seen.add(key)
      findings.append(key)

  in_core = norm.startswith("clients/web/core/")
  in_host_core = is_host_core_module(norm)
  in_sw_worker = is_sw_or_worker_module(norm)
  in_frame_safe_core = in_core and not is_frame_excluded_core_module(norm)
  in_theme = norm.startswith("clients/web/theme/")
  in_components = norm.startswith("clients/web/components/")
  in_gallery = norm.startswith("clients/web/gallery/")
  in_zone_a = is_mobile_zone_a_path(norm)
  in_frame = is_sandboxed_frame_path(norm)
  plugin_m = _PLUGIN_UI_RE.match(norm)
  stem = _strip_module_ext(norm)

  # 1. Placement rules: *.sw.ts / *.worker.ts stay inside clients/web/core/ (compiled by
  #    clients/web/core/tsconfig.sw.json), and clients/web/core/ stays <= 1 subdir deep so
  #    build_frontend.sh / asset_pack.rs / ui_overlay.rs never drop a module.
  if not in_core and stem.endswith((".sw", ".worker")):
    emit(
        0,
        "Service Worker/worker module (`*.sw.ts`/`*.worker.ts`) must live"
        " under `clients/web/core/` so `clients/web/core/tsconfig.sw.json` typechecks it"
        " without DOM lib",
    )
  if in_core and not is_dts:
    core_parts = norm[len("clients/web/core/") :].split("/")
    if len(core_parts) > 2:
      emit(
          0,
          "`clients/web/core/` modules must be at most 1 subdirectory deep"
          " (`clients/web/core/<sub>/<file>.ts`) to match asset packing and"
          " `clients/web/core/host/`",
      )

  file_caps = raw_api_caps.get(norm, {})
  if file_caps:
    for m in _ZONE_STATIC_IMPORT_RE.finditer(nc):
      if ncs[m.start()] != " ":
        emit(
            m.start(),
            f"pre-core raw-API-exempt module `{norm}` must remain zero-import"
            f" (found `{m.group(1)}`)",
        )

  # 2. Cross-plugin & cross-zone import boundaries.
  for m in _iter_zone_imports(nc, ncs):
    if ncs[m.start()] == " ":
      continue
    spec = m.group(1)
    pos = m.start()
    target = _resolve_ts_spec(norm, spec)
    t_stem = _strip_module_ext(target) if target is not None else ""

    # Zone A / Capacitor isolation.
    if spec == "@capacitor" or spec.startswith("@capacitor/"):
      if not in_zone_a:
        emit(
            pos,
            f"`{spec}` is restricted to Zone A (`clients/mobile/src/` or"
            " `clients/mobile/zone-a/`)",
        )
      continue
    if target is not None and (
        target == "clients/mobile" or target.startswith("clients/mobile/")
    ):
      if not in_zone_a:
        emit(
            pos,
            f"non-Zone-A module must not import from `clients/mobile/` (`{spec}`)",
        )
        continue

    # SW / worker outbound & inbound isolation.
    if in_sw_worker:
      if target is None or not (
          target.startswith("clients/web/core/")
          and (is_sw_or_worker_module(target) or t_stem.endswith(".pure"))
      ):
        emit(
            pos,
            f"worker/SW module must not import non-worker/DOM module `{spec}`",
        )
      continue

    if target is not None and is_sw_or_worker_module(target):
      if t_stem == "clients/web/core/host/sse_worker":
        if not in_host_core:
          emit(
              pos,
              f"only `clients/web/core/host/` may import worker module `{spec}`",
          )
      elif not (norm == "clients/web/core/host/sw.ts" and t_stem == "clients/web/core/sw"):
        emit(
            pos,
            f"main-thread module must not import SW/worker entrypoint `{spec}`"
            " directly (use `@imp/core/host/sw`)",
        )

    # Layer-specific rules.
    if in_theme:
      if target is None or not target.startswith("clients/web/theme/"):
        emit(
            pos,
            f"Layer-1 `clients/web/theme/` must not import outside `clients/web/theme/`"
            f" (`{spec}`)",
        )
      continue

    if in_frame_safe_core:
      if target is not None:
        if is_host_core_module(target):
          emit(
              pos,
              f"frame-safe `clients/web/core/` must not import host-only module"
              f" `{spec}` (move caller to `clients/web/core/host/` or share types)",
          )
        elif target.startswith(
            (
                "clients/web/components/",
                "clients/web/gallery/",
                "clients/web/shell/",
                "agent/",
                "packages/",
                "plugins/",
            )
        ) or "/plugins/" in f"/{target}" or "/packages/" in f"/{target}":
          emit(pos, f"`clients/web/core/` must not import `{spec}`")
      continue

    if in_host_core:
      if target is not None and (
          target.startswith(
              (
                  "clients/web/components/",
                  "clients/web/gallery/",
                  "clients/web/shell/",
                  "agent/",
                  "packages/",
                  "plugins/",
              )
          )
          or "/plugins/" in f"/{target}"
          or "/packages/" in f"/{target}"
      ):
        emit(pos, f"`clients/web/core/host/` must not import `{spec}`")
      continue

    if in_components:
      if target is not None:
        if is_host_core_module(target) and (
            (norm, t_stem) not in _ALLOWED_COMPONENT_HOST_IMPORTS
        ):
          emit(
              pos,
              f"`clients/web/components/` must not import host-only `{spec}`",
          )
        elif target.startswith(
            (
                "clients/web/gallery/",
                "clients/web/shell/",
                "agent/",
                "packages/",
                "plugins/",
            )
        ) or "/plugins/" in f"/{target}" or "/packages/" in f"/{target}":
          emit(pos, f"`clients/web/components/` must not import `{spec}`")
      continue

    if in_gallery:
      if target is not None and (
          is_host_core_module(target)
          or target.startswith(
              ("clients/web/shell/", "agent/", "plugins/", "packages/")
          )
          or "/plugins/" in f"/{target}"
          or "/packages/" in f"/{target}"
      ):
        emit(pos, f"`clients/web/gallery/` must not import `{spec}`")
      continue

    if in_zone_a:
      if spec.startswith(("@plugin/", "@imp/plugin")) or (
          target is not None
          and (
              is_host_core_module(target)
              or t_stem == "clients/web/components/frame"
              or target.startswith((
                  "clients/web/gallery/",
                  "clients/web/shell/",
                  "agent/",
                  "packages/",
                  "plugins/",
              ))
              or "/plugins/" in f"/{target}"
              or "/packages/" in f"/{target}"
          )
      ):
        emit(
            pos,
            f"Zone A (`clients/mobile/src/` / `clients/mobile/zone-a/`) must not import"
            f" Zone B host/plugin module `{spec}`",
        )
      continue

    if in_frame and target is not None:
      if (
          is_host_core_module(target)
          or t_stem == "clients/web/components/frame"
          or target.startswith("clients/web/shell/")
      ):
        emit(
            pos,
            f"sandboxed frame module must not import host-only `{spec}`",
        )

    if plugin_m is not None:
      own_stack = plugin_m.group(1)
      own_name = "agents" if plugin_m.group(3) else plugin_m.group(2)
      if own_stack:
        own_ui_prefix = f"{own_stack}/plugins/{own_name}/ui/"
      elif plugin_m.group(3):
        own_ui_prefix = "agent/ui/"
      else:
        own_ui_prefix = f"packages/{own_name}/ui/"
      if spec.startswith(("@plugin/", "@imp/plugin")):
        emit(pos, f"plugin UI must not cross-import another plugin (`{spec}`)")
      elif target is not None:
        tm = _PLUGIN_UI_RE.match(target)
        tm_name = (
            ("agents" if tm.group(3) else tm.group(2))
            if tm is not None
            else None
        )
        if tm is not None and (tm.group(1), tm_name) != (
            own_stack,
            own_name,
        ):
          emit(
              pos,
              f"plugin UI must not cross-import another plugin (`{spec}`)",
          )
        elif spec.startswith(("./", "../")) and not target.startswith(
            own_ui_prefix
        ):
          emit(
              pos,
              f"plugin UI relative import `{spec}` must stay inside"
              f" `{own_ui_prefix}` (use `@imp/*` for shared SDK)",
          )
    elif not norm.startswith("clients/web/"):
      # Non-plugin downstream UI (e.g. `<stack>/ui/`): ban plugin UI imports.
      if spec.startswith(("@plugin/", "@imp/plugin")) or (
          target is not None and _PLUGIN_UI_RE.match(target) is not None
      ):
        emit(pos, f"UI module must not import plugin UI directly (`{spec}`)")

  if is_dts:
    findings.sort(key=lambda x: (x[0], x[1]))
    return [("execution-zone", f"{norm}:{ln}", msg) for ln, msg in findings]

  # 3. Native bridge globals (Capacitor/impZoneA -> Zone A; ImpHost -> host/).
  if not in_zone_a and ("Capacitor" in nc or "impZoneA" in nc):
    for m in _ZONE_A_BRIDGE_RE.finditer(ncs):
      emit(
          m.start(),
          f"Zone A bridge `{m.group(1)}` forbidden outside `clients/mobile/src/` and"
          " `clients/mobile/zone-a/`",
      )
    for m in _ZONE_A_BRIDGE_BRACKET_RE.finditer(nc):
      if ncs[m.start()] == "[":
        emit(
            m.start(),
            f"Zone A bridge `{m.group(1)}` (bracket access) forbidden outside"
            " `clients/mobile/src/` and `clients/mobile/zone-a/`",
        )

  raw_hits: dict[str, list[tuple[int, str]]] = {}

  def record_raw(kind: str, pos: int, msg: str) -> None:
    raw_hits.setdefault(kind, []).append((pos, msg))

  if not in_host_core and "ImpHost" in nc:
    for m in _IMP_HOST_RE.finditer(ncs):
      record_raw(
          "ImpHost",
          m.start(),
          "`ImpHost` bridge access forbidden outside `clients/web/core/host/`",
      )
    for m in _IMP_HOST_BRACKET_RE.finditer(nc):
      if ncs[m.start()] == "[":
        record_raw(
            "ImpHost",
            m.start(),
            "`ImpHost` bridge (bracket access) forbidden outside"
            " `clients/web/core/host/`",
        )

  # 4. Frame-safe clients/web/core/ must not invoke host-only network/worker APIs.
  if in_frame_safe_core and any(k in nc for k in _FRAME_SAFE_HOST_NEEDLES):
    if any(k in ncs for k in _FRAME_SAFE_HOST_NEEDLES):
      for m in _FRAME_SAFE_CORE_HOST_API_RE.finditer(ncs):
        emit(
            m.start(),
            f"host-only API `{m.group(0).strip()}` forbidden in frame-safe"
            " `clients/web/core/`; place module under `clients/web/core/host/`",
        )
    for m in _FRAME_SAFE_CORE_HOST_BRACKET_RE.finditer(nc):
      if ncs[m.start()] == "[":
        emit(
            m.start(),
            f"host-only API `{m.group(0).strip()}` (bracket access) forbidden"
            " in frame-safe `clients/web/core/`; place module under `clients/web/core/host/`",
        )

  # 5. Raw fetch / storage / EventSource outside clients/web/core/.
  if not in_core:
    if "fetch" in nc:
      fetch_in_ncs = "fetch" in ncs
      if fetch_in_ncs and _has_bare_fetch_call_candidate(ncs):
        for m in _BARE_FETCH_CALL_RE.finditer(ncs):
          record_raw(
              "fetch",
              m.start(),
              "bare `fetch(` forbidden outside `clients/web/core/`; route via"
              " `@imp/core/host/client` (`ImpClient`)",
          )
      if (
          not in_zone_a
          and fetch_in_ncs
          and _FETCH_ALIAS_FAST_RE.search(ncs) is not None
      ):
        for m in _GLOBAL_FETCH_ALIAS_RE.finditer(ncs):
          record_raw(
              "fetch",
              m.start(),
              "global `fetch` alias forbidden outside `clients/web/core/`; route via"
              " `@imp/core/host/client` (`ImpClient`)",
          )
      if _FETCH_BRACKET_FAST_RE.search(nc) is not None:
        for m in _GLOBAL_FETCH_BRACKET_RE.finditer(nc):
          if ncs[m.start()] != " ":
            record_raw(
                "fetch",
                m.start(),
                "global `fetch` (bracket access) forbidden outside `clients/web/core/`",
            )
      if fetch_in_ncs and _has_fetch_destruct_candidate(ncs):
        for m in _FETCH_DESTRUCT_RE.finditer(ncs):
          record_raw(
              "fetch",
              m.start(),
              "destructuring global `fetch` forbidden outside `clients/web/core/`",
          )

    if any(sn in nc for sn in _STORAGE_NAMES):
      has_di_window_alias = bool(_DI_WINDOW_ALIAS_RE.search(ncs))
      for m in _STORAGE_IDENT_RE.finditer(ncs):
        kind = m.group(1)
        if has_di_window_alias or _is_raw_storage_ident(
            ncs, m.start(), m.end()
        ):
          record_raw(
              kind,
              m.start(),
              f"raw `{kind}` forbidden outside `clients/web/core/`; use"
              " `getWebStorage`/`getIdbFactory` from `@imp/core/idb`",
          )
      for m in _STORAGE_BRACKET_RE.finditer(nc):
        if ncs[m.start()] == "[":
          kind = m.group(1)
          record_raw(
              kind,
              m.start(),
              f"raw `{kind}` (bracket access) forbidden outside `clients/web/core/`",
          )
      if any(sn in ncs for sn in _STORAGE_NAMES):
        for m in _STORAGE_DESTRUCT_RE.finditer(ncs):
          rhs = m.group(2).strip()
          if rhs not in _DI_STORAGE_RECEIVERS or has_di_window_alias:
            kind = m.group(1)
            record_raw(
                kind,
                m.start(),
                f"destructuring raw `{kind}` forbidden outside `clients/web/core/`",
            )

    if "EventSource" in nc:
      for m in _NEW_EVENT_SOURCE_RE.finditer(ncs):
        record_raw(
            "EventSource",
            m.start(),
            "raw `EventSource` forbidden outside `clients/web/core/`; route via"
            " `@imp/core/host/client` (`ImpClient.openSse`)",
        )
      for m in _EVENT_SOURCE_BRACKET_RE.finditer(nc):
        if ncs[m.start()] == "[":
          record_raw(
              "EventSource",
              m.start(),
              "raw `EventSource` (bracket access) forbidden outside `clients/web/core/`",
          )

  for kind, hits in sorted(raw_hits.items()):
    cap = file_caps.get(kind, 0)
    if len(hits) > cap:
      if cap == 0:
        for pos, msg in hits:
          emit(pos, msg)
      else:
        emit(
            hits[0][0],
            f"pre-core `{kind}` count {len(hits)} exceeds pinned cap {cap} in"
            f" `{norm}`",
        )

  # 6. Unguarded top-level DOM/network/timer side effects outside clients/web/core/
  #    (plus top-level network/timer/worker spawns inside clients/web/core/).
  bad_needles = tuple(k for k in _TOP_LEVEL_ALWAYS_BAD_NEEDLES if k in ncs)
  dom_needles = (
      () if in_core else tuple(k for k in _TOP_LEVEL_DOM_NEEDLES if k in ncs)
  )
  if bad_needles or dom_needles:
    has_tl_bad: bool | None = None
    has_tl_dom: bool | None = None
    for lo, hi, dom_guarded in _collect_top_level_spans(nc, ncs):
      chunk = ncs[lo:hi]
      if (
          bad_needles
          and (has_tl_bad is None or has_tl_bad)
          and any(k in chunk for k in bad_needles)
      ):
        for m in _TOP_LEVEL_ALWAYS_BAD_RE.finditer(chunk):
          if has_tl_bad is None:
            has_tl_bad = _TOP_LEVEL_ALWAYS_BAD_RE.search(ncs) is not None
            if not has_tl_bad:
              break
          emit(
              lo + m.start(),
              f"top-level module-evaluation side effect `{m.group(0).strip()}`"
              " forbidden; defer into a function/mount lifecycle",
          )
      if (
          dom_needles
          and not dom_guarded
          and (has_tl_dom is None or has_tl_dom)
          and any(k in chunk for k in dom_needles)
      ):
        for m in _TOP_LEVEL_DOM_RE.finditer(chunk):
          if has_tl_dom is None:
            has_tl_dom = _TOP_LEVEL_DOM_RE.search(ncs) is not None
            if not has_tl_dom:
              break
          emit(
              lo + m.start(),
              f"unguarded top-level DOM side effect `{m.group(0).strip()}`"
              " forbidden outside `clients/web/core/`; guard or defer into mount",
          )

  findings.sort(key=lambda x: (x[0], x[1]))
  return [("execution-zone", f"{norm}:{ln}", msg) for ln, msg in findings]


def scan_execution_zone_boundaries(
    root: pathlib.Path,
    tops: Iterable[pathlib.Path],
    *,
    raw_api_caps: Mapping[str, Mapping[str, int]] = OSS_PRE_CORE_RAW_API_CAPS,
    skip_rel_prefixes: tuple[str, ...] = (),
) -> tuple[list[tuple[str, str, str]], int]:
  """Walks ``tops`` and scans production TS/TSX files; returns (findings, count)."""
  out: list[tuple[str, str, str]] = []
  visited: set[str] = set()
  for top in tops:
    if not top.is_dir():
      continue
    for dirpath, dirnames, filenames in os.walk(top):
      dp = pathlib.Path(dirpath)
      kept: list[str] = []
      for d in sorted(dirnames):
        if d in _ZONE_SKIP_DIRS:
          continue
        drel = (dp / d).relative_to(root).as_posix() + "/"
        if skip_rel_prefixes and drel.startswith(skip_rel_prefixes):
          continue
        kept.append(d)
      dirnames[:] = kept
      for fn in sorted(filenames):
        if not fn.endswith(_ZONE_TS_EXTS):
          continue
        fp = dp / fn
        if fp.is_symlink():
          continue
        rel = fp.relative_to(root).as_posix()
        if rel in visited or not _is_zone_ts_file(rel, include_dts=True):
          continue
        if skip_rel_prefixes and rel.startswith(skip_rel_prefixes):
          continue
        visited.add(rel)
        try:
          text = fp.read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError) as exc:
          out.append(("execution-zone", rel, f"unreadable TS file: {exc}"))
          continue
        out.extend(
            scan_ts_execution_zone(rel, text, raw_api_caps=raw_api_caps)
        )
  return out, len(visited)


def scan_core_zone_contracts(
    root: pathlib.Path,
) -> list[tuple[str, str, str]]:
  """Validates ``clients/web/core/tsconfig.sw.json`` and ``clients/web/src/frame.rs`` parity."""
  out: list[tuple[str, str, str]] = []
  core_dir = root / "clients" / "web" / "core"
  sw_cfg = core_dir / "tsconfig.sw.json"
  has_sw = False
  if core_dir.is_dir():
    for dirpath, dirnames, filenames in os.walk(core_dir):
      dirnames[:] = sorted(d for d in dirnames if d not in _ZONE_SKIP_DIRS)
      dp = pathlib.Path(dirpath)
      for fn in filenames:
        if fn.endswith((".d.ts", ".d.mts")):
          continue
        if (dp == core_dir and fn == "sw.ts") or fn.endswith(
            (".sw.ts", ".worker.ts")
        ):
          has_sw = True
          break
      if has_sw:
        break

  if has_sw and not sw_cfg.is_file():
    out.append((
        "execution-zone",
        "clients/web/core/tsconfig.sw.json",
        (
            "missing `clients/web/core/tsconfig.sw.json` required to typecheck"
            " `clients/web/core/sw.ts` / `*.sw.ts` / `*.worker.ts` without DOM lib"
        ),
    ))
  elif sw_cfg.is_file():
    try:
      data = json.loads(sw_cfg.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
      out.append((
          "execution-zone",
          "clients/web/core/tsconfig.sw.json",
          f"invalid JSON in `clients/web/core/tsconfig.sw.json`: {exc}",
      ))
    else:
      co = data.get("compilerOptions", {}) if isinstance(data, dict) else {}
      libs = co.get("lib") if isinstance(co, dict) else None
      if not isinstance(libs, list) or not all(
          isinstance(x, str) for x in libs
      ):
        out.append((
            "execution-zone",
            "clients/web/core/tsconfig.sw.json",
            "`compilerOptions.lib` must be `[\"ES2022\", \"WebWorker\"]`",
        ))
      else:
        dom_libs = [x for x in libs if "dom" in x.lower()]
        if dom_libs:
          out.append((
              "execution-zone",
              "clients/web/core/tsconfig.sw.json",
              f"`compilerOptions.lib` must not include DOM libs: {dom_libs}",
          ))
        if "ES2022" not in libs or "WebWorker" not in libs:
          out.append((
              "execution-zone",
              "clients/web/core/tsconfig.sw.json",
              f"`compilerOptions.lib` must include `ES2022` and `WebWorker`,"
              f" got {libs}",
          ))
      inc = data.get("include") if isinstance(data, dict) else None
      if not isinstance(inc, list) or "./sw.ts" not in inc or (
          "./**/*.sw.ts" not in inc
      ):
        out.append((
            "execution-zone",
            "clients/web/core/tsconfig.sw.json",
            "`include` must cover `./sw.ts` and `./**/*.sw.ts`",
        ))

  frame_rs = root / "clients" / "web" / "src" / "frame.rs"
  if frame_rs.is_file():
    raw = frame_rs.read_text(encoding="utf-8", errors="ignore")
    clean, with_str = mask_rust_prod_pair(raw)
    if re.search(r"\bOMITTED_CORE_IMPORTS\b", clean):
      out.append((
          "execution-zone",
          "clients/web/src/frame.rs",
          (
              "retired manual `OMITTED_CORE_IMPORTS` denylist is forbidden; use"
              " path-encoded `ui/core/host/` (`is_frame_excluded_core_asset`)"
          ),
      ))
    m_pfx = _FRAME_RS_HOST_PFX_RE.search(with_str)
    m_sw = _FRAME_RS_SW_ENTRY_RE.search(with_str)
    m_sfx = _FRAME_RS_SFX_RE.search(with_str)
    if not m_pfx or m_pfx.group(1) != HOST_CORE_PREFIX:
      out.append((
          "execution-zone",
          "clients/web/src/frame.rs",
          f"`HOST_CORE_PREFIX` must equal `{HOST_CORE_PREFIX}`",
      ))
    if not m_sw or m_sw.group(1) != SW_CORE_ENTRY:
      out.append((
          "execution-zone",
          "clients/web/src/frame.rs",
          f"`SW_CORE_ENTRY` must equal `{SW_CORE_ENTRY}`",
      ))
    got_sfx = (
        tuple(re.findall(r'"([^"]+)"', m_sfx.group(1))) if m_sfx else ()
    )
    if got_sfx != FRAME_EXCLUDED_CORE_SUFFIXES:
      out.append((
          "execution-zone",
          "clients/web/src/frame.rs",
          f"`FRAME_EXCLUDED_CORE_SUFFIXES` {list(got_sfx)} drifted from"
          f" {list(FRAME_EXCLUDED_CORE_SUFFIXES)}",
      ))
  return out


# ---------------------------------------------------------------------------
# R8-3: Deterministic non-doc `//` comment hygiene (shared with downstream).
# ---------------------------------------------------------------------------

_TS_JS_COMMENT_EXTS = (".ts", ".tsx", ".mts", ".cts", ".js", ".mjs", ".cjs")
_C_COMMENT_EXTS = (".c", ".cc", ".cpp", ".h", ".hpp")
_COMMENT_HYGIENE_EXTS = (
    (".rs", ".swift") + _TS_JS_COMMENT_EXTS + _C_COMMENT_EXTS
)
_COMMENT_NEEDLES = (
    "TODO",
    "FIXME",
    "HACK",
    "XXX",
    "todo/",
    "docs/",
    "host/src/",
    "§",
)
_COMMENT_LINE_PREFILTER_RE = re.compile(
    r"^(?![ \t]*//(?:/(?!/)|!)(?:(?!//)[^\n])*$)[^\n]*//[^\n]*"
    r"(?:(?<![A-Za-z0-9_.])(?:TODO|FIXME|HACK|XXX)\b|todo/|docs/|host/src/|§)",
    re.M,
)
_COMMENT_MARKER_RE = re.compile(
    r"(?<![A-Za-z0-9_./])\b(TODO|FIXME|HACK|XXX)\b(?!\.(?:md|txt)\b)"
)
_DEFAULT_STRONG_TRACKED_REFS = (
    r"https://\S+",
    r"\btask-(?:\d+|fw-[0-9a-f]+)\b",
)
_DEFAULT_INLINE_TRACKED_REFS = _DEFAULT_STRONG_TRACKED_REFS + (
    r"#\d+\b",
    r"\b[A-Z]{2,10}-\d+\b",
)
_COMMENT_DEAD_PATH_RE = re.compile(
    r"(?<![A-Za-z0-9_./:-])(?:\.\.?/)*(?:todo/|docs/|host/src/)"
    r"|(?<![A-Za-z0-9_.-])impromptu/(?:todo/|docs/|host/src/)"
)
_COMMENT_VOLATILE_SEC_RE = re.compile(
    r"§+\s*(?:\d+(?:\s*[,–—\-&/]\s*§*\s*|\s+and\s+))*\d+\.\d+(?:\.\d+)*[a-z]?"
)


def _mask_swift_or_c_comments(text: str, *, swift: bool) -> str:
  """Blanks comments in Swift (nested, multiline) or C/C++ keeping offsets."""
  out = list(text)
  n = len(text)
  i = 0

  def blank(a: int, b: int) -> None:
    for k in range(a, b):
      if out[k] != "\n":
        out[k] = " "

  while i < n:
    ch = text[i]
    if ch == "/" and i + 1 < n:
      nxt = text[i + 1]
      if nxt == "/":
        end = text.find("\n", i + 2)
        stop = n if end == -1 else end
        blank(i, stop)
        i = stop
        continue
      if nxt == "*":
        if swift:
          depth = 1
          j = i + 2
          while j < n and depth > 0:
            pair = text[j : j + 2]
            if pair == "/*":
              depth += 1
              j += 2
            elif pair == "*/":
              depth -= 1
              j += 2
            else:
              j += 1
          stop = j
        else:
          end = text.find("*/", i + 2)
          stop = n if end == -1 else end + 2
        blank(i, stop)
        i = stop
        continue
    if swift and ch == "#":
      j = i
      while j < n and text[j] == "#":
        j += 1
      hashes = j - i
      if text[j : j + 3] == '"""':
        delim = '"""' + ("#" * hashes)
        end = text.find(delim, j + 3)
        i = n if end == -1 else end + len(delim)
        continue
      if j < n and text[j] == '"':
        delim = '"' + ("#" * hashes)
        end = text.find(delim, j + 1)
        i = n if end == -1 else end + len(delim)
        continue
    if swift and text[i : i + 3] == '"""':
      i += 3
      while i < n:
        if text[i] == "\\":
          i = min(n, i + 2)
        elif text[i : i + 3] == '"""':
          i += 3
          break
        else:
          i += 1
      continue
    if (
        not swift
        and ch == "R"
        and i + 1 < n
        and text[i + 1] == '"'
        and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_"))
    ):
      lp = text.find("(", i + 2)
      if lp != -1 and lp - (i + 2) <= 16:
        delim = text[i + 2 : lp]
        if all(c not in " \t\r\n()\\" for c in delim):
          end_seq = f"){delim}\""
          end = text.find(end_seq, lp + 1)
          i = n if end == -1 else end + len(end_seq)
          continue
    if ch == '"' or (not swift and ch == "'"):
      q = ch
      i += 1
      while i < n:
        if text[i] == "\\":
          i = min(n, i + 2)
        elif text[i] == q:
          i += 1
          break
        else:
          i += 1
      continue
    i += 1
  return "".join(out)


def _iter_nondoc_line_comments(
    text: str, nc: str, *, nested_block: bool
) -> Iterable[tuple[int, str]]:
  """Yields ``(lineno, body)`` for non-doc ``//`` comments (skips doc/block)."""
  n = len(text)
  i = 0
  while True:
    pos = text.find("/", i)
    if pos == -1 or pos + 1 >= n:
      break
    if nc[pos] == " " and nc[pos + 1] == " ":
      nxt = text[pos + 1]
      if nxt == "*":
        if nested_block:
          depth = 1
          j = pos + 2
          while j < n and depth > 0:
            pair = text[j : j + 2]
            if pair == "/*":
              depth += 1
              j += 2
            elif pair == "*/":
              depth -= 1
              j += 2
            else:
              j += 1
          i = j
        else:
          end = text.find("*/", pos + 2)
          i = n if end == -1 else end + 2
        continue
      if nxt == "/":
        end = text.find("\n", pos + 2)
        stop = n if end == -1 else end
        raw = text[pos:stop]
        is_doc = raw.startswith("//!") or (
            raw.startswith("///") and not raw.startswith("////")
        )
        if not is_doc:
          yield _line_of(text, pos), raw.lstrip("/")
        i = stop
        continue
    i = pos + 1


def scan_comment_hygiene(
    rel: str,
    text: str,
    *,
    extra_tracked_ref_patterns: tuple[str, ...] = (),
) -> list[tuple[str, str, str]]:
  """Checks non-doc ``//`` comments for bare markers, dead paths, and ``§X.Y``.

  Preserves ``///``, ``//!``, JSDoc ``/** */`` (and block comments), string and
  regex literals, URLs, and valid ``// SAFETY:`` comments.

  Args:
    rel: Repository-relative POSIX path of the source file.
    text: Raw UTF-8 source text.
    extra_tracked_ref_patterns: Optional downstream regex fragments accepted as
      tracked references on ``TODO``/``FIXME``/``HACK``/``XXX`` markers.

  Returns:
    List of ``(category, location, message)`` findings.
  """
  if (
      "//" not in text
      or not any(k in text for k in _COMMENT_NEEDLES)
      or _COMMENT_LINE_PREFILTER_RE.search(text) is None
  ):
    return []
  if rel.endswith(".rs"):
    nc = mask_rust_comments_and_literals(text, keep_strings=True)
    line_comments = _iter_nondoc_line_comments(text, nc, nested_block=True)
  elif rel.endswith(_TS_JS_COMMENT_EXTS):
    ts_spans: list[tuple[int, int]] = []
    mask_ts(text, comment_spans=ts_spans)
    ts_lines: list[tuple[int, str]] = []
    for start, end in ts_spans:
      raw = text[start:end]
      if not raw.startswith("//"):
        continue
      if raw.startswith("//!") or (
          raw.startswith("///") and not raw.startswith("////")
      ):
        continue
      ts_lines.append((_line_of(text, start), raw.lstrip("/")))
    line_comments = ts_lines
  elif rel.endswith(".swift"):
    nc = _mask_swift_or_c_comments(text, swift=True)
    line_comments = _iter_nondoc_line_comments(text, nc, nested_block=True)
  elif rel.endswith(_C_COMMENT_EXTS):
    nc = _mask_swift_or_c_comments(text, swift=False)
    line_comments = _iter_nondoc_line_comments(text, nc, nested_block=False)
  else:
    return []

  inline_alt = "|".join(
      _DEFAULT_INLINE_TRACKED_REFS + extra_tracked_ref_patterns
  )
  strong_alt = "|".join(
      _DEFAULT_STRONG_TRACKED_REFS + extra_tracked_ref_patterns
  )
  inline_re = re.compile(inline_alt)
  lead_re = re.compile(r"^\s*[:\-]?\s*(?:" + inline_alt + r")")
  strong_re = re.compile(strong_alt)
  paren_re = re.compile(r"^\s*(?:\(([^)]+)\)|\[([^\]]+)\])")

  findings: list[tuple[str, str, str]] = []
  for ln, body in line_comments:
    markers = list(_COMMENT_MARKER_RE.finditer(body))
    for idx, m in enumerate(markers):
      clause_end = (
          markers[idx + 1].start() if idx + 1 < len(markers) else len(body)
      )
      tail = body[m.end() : clause_end]
      pm = paren_re.match(tail)
      ref_tok = (pm.group(1) or pm.group(2)) if pm else None
      has_ref = (
          (ref_tok is not None and inline_re.search(ref_tok) is not None)
          or lead_re.match(tail) is not None
          or strong_re.search(tail) is not None
      )
      if not has_ref:
        findings.append((
            "comment-hygiene",
            f"{rel}:{ln}",
            (
                f"bare `{m.group(1)}` in non-doc `//` comment without a"
                " tracked reference (e.g. `https://...`, `task-N`, or `#N`)"
            ),
        ))
    m_dead = _COMMENT_DEAD_PATH_RE.search(body)
    if m_dead:
      findings.append((
          "comment-hygiene",
          f"{rel}:{ln}",
          (
              f"dead path `{m_dead.group(0)}` in non-doc `//` comment"
              " (use `specs/` or current crate path)"
          ),
      ))
    m_sec = _COMMENT_VOLATILE_SEC_RE.search(body)
    if m_sec:
      findings.append((
          "comment-hygiene",
          f"{rel}:{ln}",
          (
              f"volatile spec-section citation `{m_sec.group(0)}` in non-doc"
              " `//` comment (cite the spec path or invariant name instead)"
          ),
      ))
  return findings


def scan_comment_hygiene_trees(
    root: pathlib.Path,
    tops: Iterable[pathlib.Path],
    *,
    include_rust: bool = True,
    include_ts: bool = True,
    include_other_comments: bool = True,
    skip_prefixes: tuple[str, ...] = (),
    extra_tracked_ref_patterns: tuple[str, ...] = (),
    protected_legacy_caps: Mapping[str, int] | None = None,
) -> list[tuple[str, str, str]]:
  """Runs non-doc ``//`` comment-hygiene scans across directory trees."""
  findings: list[tuple[str, str, str]] = []
  seen: set[str] = set()
  caps = protected_legacy_caps or {}
  for top in tops:
    if not top.is_dir():
      continue
    for dirpath, dirnames, filenames in os.walk(top):
      dirnames[:] = sorted(
          d for d in dirnames if d not in SKIP_DIRS and d != "dist"
      )
      dp = pathlib.Path(dirpath)
      for fn in sorted(filenames):
        if not fn.endswith(_COMMENT_HYGIENE_EXTS):
          continue
        is_rs = fn.endswith(".rs")
        is_ts_js = fn.endswith(_TS_JS_COMMENT_EXTS)
        if is_rs and not include_rust:
          continue
        if is_ts_js and not include_ts:
          continue
        if not is_rs and not is_ts_js and not include_other_comments:
          continue
        fp = dp / fn
        if fp.is_symlink() or not fp.is_file():
          continue
        rel = fp.relative_to(root).as_posix()
        if rel in seen or any(rel.startswith(sp) for sp in skip_prefixes):
          continue
        seen.add(rel)
        try:
          text = fp.read_text(encoding="utf-8", errors="ignore")
        except OSError:
          continue
        file_hits = scan_comment_hygiene(
            rel,
            text,
            extra_tracked_ref_patterns=extra_tracked_ref_patterns,
        )
        if file_hits:
          cap = caps.get(rel, 0)
          if cap <= 0 or len(file_hits) > cap:
            findings.extend(file_hits)
  return findings


# ---------------------------------------------------------------------------
# R8-1: Zero production Rust #[allow]/#![allow]/#[expect] suppressions
#       (shared across OSS tools/verify/doctor.sh and downstream doctors).
# ---------------------------------------------------------------------------

_RUST_ALLOW_PREFILTER_RE = re.compile(
    r"(?:[\[,]|^|\*/)\s*(?:allow|expect)\s*(?:\(|/)", re.M
)
_RUST_ALLOW_HEAD_RE = re.compile(r"^(allow|expect)\s*\(")
_RUST_CFG_ATTR_HEAD_RE = re.compile(r"^cfg_attr\s*\(")


def _find_forbidden_rust_attr(attr: str) -> str | None:
  """Returns the forbidden ``allow``/``expect`` form in a Rust attr body."""
  s = attr.strip()
  m = _RUST_ALLOW_HEAD_RE.match(s)
  if m:
    return f"{m.group(1)}(...)"
  if _RUST_CFG_ATTR_HEAD_RE.match(s):
    op = s.index("(")
    cp = _find_matching(s, op, "(", ")")
    if cp == -1:
      return None
    parts = _split_top_level(s[op + 1 : cp], ",")
    if len(parts) >= 2 and not _is_test_only_cfg(parts[0]):
      for sub in parts[1:]:
        hit = _find_forbidden_rust_attr(sub)
        if hit is not None:
          return f"cfg_attr(..., {hit})"
  return None


def scan_rust_prod_allows(rel: str, text: str) -> list[tuple[str, str, str]]:
  """Rejects any ``#[allow]``/``#![allow]``/``#[expect]`` in prod Rust code."""
  if "#" not in text or not _RUST_ALLOW_PREFILTER_RE.search(text):
    return []
  prod_clean = mask_rust_cfg_test(
      mask_rust_comments_and_literals(text, keep_strings=False)
  )
  findings: list[tuple[str, str, str]] = []
  n = len(prod_clean)
  i = 0
  while True:
    pos = prod_clean.find("#", i)
    if pos == -1:
      break
    j = pos + 1
    while j < n and prod_clean[j].isspace():
      j += 1
    inner = False
    if j < n and prod_clean[j] == "!":
      inner = True
      j += 1
      while j < n and prod_clean[j].isspace():
        j += 1
    if j < n and prod_clean[j] == "[":
      close_b = _find_matching(prod_clean, j, "[", "]")
      if close_b != -1:
        hit = _find_forbidden_rust_attr(prod_clean[j + 1 : close_b])
        if hit is not None:
          prefix = "#!" if inner else "#"
          ln = _line_of(prod_clean, pos)
          findings.append((
              "hygiene-rust-allow",
              f"{rel}:{ln}",
              (
                  f"forbidden `{prefix}[{hit}]` lint suppression in"
                  " production Rust (fix the root cause)"
              ),
          ))
        i = close_b + 1
        continue
    i = pos + 1
  return findings


def scan_rust_prod_allows_trees(
    root: pathlib.Path,
    tops: Iterable[pathlib.Path],
    *,
    skip_prefixes: tuple[str, ...] = (),
) -> list[tuple[str, str, str]]:
  """Walks ``tops`` and enforces zero production Rust lint suppressions."""
  findings: list[tuple[str, str, str]] = []
  seen: set[str] = set()
  for top in tops:
    if not top.is_dir():
      continue
    for dirpath, dirnames, filenames in os.walk(top):
      dirnames[:] = sorted(
          d for d in dirnames if d not in SKIP_DIRS and d != "dist"
      )
      dp = pathlib.Path(dirpath)
      for fn in sorted(filenames):
        if not fn.endswith(".rs"):
          continue
        fp = dp / fn
        if fp.is_symlink() or not fp.is_file():
          continue
        rel = fp.relative_to(root).as_posix()
        if rel in seen or any(rel.startswith(sp) for sp in skip_prefixes):
          continue
        seen.add(rel)
        if not is_prod_rust_path(rel):
          continue
        try:
          text = fp.read_text(encoding="utf-8", errors="ignore")
        except OSError:
          continue
        findings.extend(scan_rust_prod_allows(rel, text))
  return findings


# ---------------------------------------------------------------------------
# PWA-first branch-free layout lock & Swift <-> TS <-> Rust ImpHost parity
# ---------------------------------------------------------------------------

PLATFORM_PARITY_CAT = "platform-contract-parity"

_PLATFORM_BINARY_EXTS = frozenset({
    ".avif",
    ".db",
    ".gif",
    ".gz",
    ".ico",
    ".jpeg",
    ".jpg",
    ".otf",
    ".png",
    ".sqlite",
    ".ttf",
    ".wasm",
    ".webp",
    ".woff",
    ".woff2",
    ".zip",
})
_IOS_TYPOGRAPHY_EXTS = frozenset({".css", ".ts", ".js", ".mjs", ".html"})
_IOS_SCRIPT_EXTS = frozenset({".ts", ".js", ".mjs", ".html"})
_IOS_CODE_EXTS = frozenset({".ts", ".js", ".mjs"})
_DATA_IMP_HOST_RE = re.compile(r"data-imp-host", re.IGNORECASE)
_DATASET_IMP_HOST_RE = re.compile(
    r"(?<![A-Za-z0-9_])dataset"
    r"(?:\s*(?:\?\.|\.)\s*impHost|\s*(?:\?\.)?\s*\[\s*['\"`]impHost)"
)
_RAW_SAFE_AREA_RE = re.compile(r"(?<![-\w])env\(\s*safe-area-inset-", re.I)
_CSS_BLOCK_COMMENT_RE = re.compile(r"/\*.*?\*/", re.DOTALL)
_HTML_COMMENT_RE = re.compile(r"<!--.*?-->", re.DOTALL)
_IOS_SUPPORTS_RE = re.compile(
    r"@supports\b[^{;]*-webkit-touch-callout[^{;]*\{", re.I
)
_CSS_TYPOGRAPHY_DECL_RE = re.compile(
    r"(?<![-\w])(font(?:-size|-family|-weight|-style|-stretch|-variant"
    r"|-size-adjust)?|line-height|letter-spacing|word-spacing"
    r"|--imp-(?:fs|font|lh)-[a-z0-9-]+|--imp-text-scale)\s*:",
    re.I,
)

# Minimal, exact-file allowlist of remaining iOS/WebKit/native-host hooks in
# non-test source files under clients/web/**, agent/ui/**, packages/**/ui/**,
# and clients/mobile/src/**. Every entry maps repo-relative path -> concrete
# OS/WebKit/Apple reason; any unapproved new hook fails doctor.sh --strict.
IOS_HOOK_ALLOWLIST: dict[str, dict[str, str]] = {
    "raw-safe-area-inset": {
        "clients/web/theme/tokens.css": (
            "canonical --imp-inset-{top,right,bottom,left} token definitions"
        ),
    },
    "ios-supports-touch-callout": {
        "packages/workbench/ui/shell.css": (
            "keeps iOS WebKit root box at 100dvh while preserving base.css"
            " 100lvb for Android dynamic URL bar (layout-only; typography"
            " forbidden)"
        ),
    },
    "webkit-touch-callout": {
        "clients/web/components/shell.ts": (
            "CSS.supports probe for iOS WebKit-only maximum-scale=1 focus-zoom"
            " suppression"
        ),
        "packages/workbench/ui/shell.css": (
            "layout-only 100dvh root box @supports guard"
        ),
        "clients/web/components/sheet.css": (
            "suppresses native long-press callout on explicit sheet drag handle"
        ),
        "packages/workbench/ui/bottombar.css": (
            "suppresses native long-press callout on nav reorder handles"
        ),
        "packages/views/ui/views.css": (
            "suppresses native long-press callout on draggable view rows"
        ),
        "packages/swarm/ui/reactions.css": (
            "suppresses native long-press callout during reaction press while"
            " keeping imp-markdown selectable"
        ),
    },
    "webkit-message-handlers": {
        "clients/mobile/src/host_bridge.ts": (
            "trusted Zone A <-> native iOS WKWebView impZoneA bridge"
        ),
    },
    "ios-ua-sniff": {
        "clients/web/core/host/platform.ts": (
            "canonical shared isIosNavigator/isWebViewNavigator/"
            "isMobileNavigator helpers and NavigatorUaLike type"
        ),
        "clients/web/core/idb.ts": (
            "leaf-module mobile/iPadOS IndexedDB maxRecords cap (cannot import"
            " core/host/platform)"
        ),
        "clients/web/core/key.ts": (
            "Apple hardware keyboard modifier display (Cmd vs Ctrl)"
        ),
    },
    "navigator-standalone": {
        "clients/web/core/host/platform.ts": (
            "PWA standalone detection for iOS Safari Add-to-Home-Screen Web"
            " Push requirement"
        ),
    },
    "display-mode-standalone": {
        "clients/web/core/host/platform.ts": (
            "PWA display-mode detection for iOS Safari Add-to-Home-Screen Web"
            " Push requirement"
        ),
    },
    "raw-imp-host-global": {
        "clients/web/core/host/platform.ts": (
            "canonical PlatformAdapter binding over window.ImpHost"
        ),
        "clients/web/shell/shell_boot.ts": (
            "pre-boot offline shell handshake before platform.ts loads"
        ),
    },
    "raw-imp-native-intake-global": {
        "clients/web/components/native_intake.ts": (
            "shared Share Extension and Quick Actions ImpNativeIntake adapter"
        ),
        "packages/workbench/ui/boot.ts": (
            "lazy boot trigger and early-action queue for ImpNativeIntake"
        ),
    },
    "viewport-scale-cap": {
        "clients/web/components/shell.ts": (
            "runtime iOS WebKit-only maximum-scale=1 paired with"
            " ignoresViewportScaleLimits (never in static HTML)"
        ),
    },
    "platform-kind-ios-branch": {
        "clients/web/core/host/platform.ts": (
            "validates inbound window.ImpHost.kind during PlatformAdapter"
            " construction"
        ),
    },
    "max-1rem-font-floor": {},
    "legacy-webkit-shim": {},
}

# Built dist/ outputs permitted for the subset of hooks also enforced on dist/.
_IOS_DIST_HOOK_ALLOWLIST: dict[str, frozenset[str]] = {
    "raw-safe-area-inset": frozenset({"clients/web/dist/theme.css"}),
    "ios-supports-touch-callout": frozenset(),
    "webkit-message-handlers": frozenset(),
    "viewport-scale-cap": frozenset({"clients/web/components/dist/shell.js"}),
    "max-1rem-font-floor": frozenset(),
    "legacy-webkit-shim": frozenset(),
}

# (hook_id, extensions, pattern, check_dist, message)
_IOS_HOOK_RULES: tuple[
    tuple[str, frozenset[str], re.Pattern[str], bool, str], ...
] = (
    (
        "raw-safe-area-inset",
        _IOS_TYPOGRAPHY_EXTS,
        _RAW_SAFE_AREA_RE,
        True,
        (
            "forbidden raw `env(safe-area-inset-*)` outside"
            " IOS_HOOK_ALLOWLIST (use canonical `var(--imp-inset-*)` tokens)"
        ),
    ),
    (
        "ios-supports-touch-callout",
        _IOS_TYPOGRAPHY_EXTS,
        re.compile(r"@supports\b[^{;]*-webkit-touch-callout", re.I),
        True,
        (
            "unapproved `@supports (-webkit-touch-callout)` iOS fork outside"
            " IOS_HOOK_ALLOWLIST (keep iOS and PWA layout/styles unified)"
        ),
    ),
    (
        "webkit-touch-callout",
        _IOS_TYPOGRAPHY_EXTS,
        re.compile(r"-webkit-touch-callout", re.I),
        False,
        (
            "unapproved `-webkit-touch-callout` hook outside"
            " IOS_HOOK_ALLOWLIST (scope strictly to explicit drag/long-press"
            " handles or <imp-shell>)"
        ),
    ),
    (
        "webkit-message-handlers",
        _IOS_SCRIPT_EXTS,
        re.compile(r"\bmessageHandlers\b"),
        True,
        (
            "unapproved `webkit.messageHandlers` reference outside"
            " IOS_HOOK_ALLOWLIST (use @imp/core/host/platform or Zone A"
            " host_bridge.ts)"
        ),
    ),
    (
        "ios-ua-sniff",
        _IOS_SCRIPT_EXTS,
        re.compile(
            r"\b(?:isIos(?:Navigator)?|isAppleWebKit|isSafari|isWebKit"
            r"|AppleWebKit|MacIntel|Macintosh)\b"
            r"|iP\(\?:hone\|ad\|od\)"
            r"|/[^/\n]*(?:iphone|ipad|ipod|applewebkit)[^/\n]*/[gimsuvy]*"
            r"|\buserAgent\b|\bmaxTouchPoints\b"
            r"|\bnavigator\s*(?:\?\.|\.)\s*platform\b",
            re.I,
        ),
        False,
        (
            "unapproved iOS/UA sniffing or `userAgent`/`maxTouchPoints` hook"
            " outside IOS_HOOK_ALLOWLIST (reuse @imp/core/host/platform"
            " helpers and NavigatorUaLike)"
        ),
    ),
    (
        "navigator-standalone",
        _IOS_SCRIPT_EXTS,
        re.compile(r"(?:\?\.|\.)\s*standalone\b"),
        False,
        (
            "unapproved standalone probe outside IOS_HOOK_ALLOWLIST (reuse"
            " @imp/core/host/platform)"
        ),
    ),
    (
        "display-mode-standalone",
        _IOS_TYPOGRAPHY_EXTS,
        re.compile(r"display-mode\s*:\s*(?:standalone|minimal-ui|\$)", re.I),
        False,
        (
            "unapproved display-mode standalone/minimal-ui probe outside"
            " IOS_HOOK_ALLOWLIST (reuse @imp/core/host/platform)"
        ),
    ),
    (
        "raw-imp-host-global",
        _IOS_SCRIPT_EXTS,
        re.compile(r"(?:\?\.|\.)\s*ImpHost\b|\[\s*['\"`]ImpHost['\"`]\s*\]"),
        False,
        (
            "unapproved raw `window.ImpHost` access outside IOS_HOOK_ALLOWLIST"
            " (use @imp/core/host/platform)"
        ),
    ),
    (
        "raw-imp-native-intake-global",
        _IOS_SCRIPT_EXTS,
        re.compile(r"\bImpNativeIntake\b"),
        False,
        (
            "unapproved raw `ImpNativeIntake` access outside"
            " IOS_HOOK_ALLOWLIST (use @imp/components/native_intake)"
        ),
    ),
    (
        "viewport-scale-cap",
        _IOS_SCRIPT_EXTS,
        re.compile(r"\b(?:maximum-scale|user-scalable)\b", re.I),
        True,
        (
            "unapproved `maximum-scale`/`user-scalable` viewport cap outside"
            " IOS_HOOK_ALLOWLIST (keep static HTML uncapped; <imp-shell> owns"
            " iOS focus-zoom suppression)"
        ),
    ),
    (
        "platform-kind-ios-branch",
        _IOS_CODE_EXTS,
        re.compile(r"\.kind\s*[!=]==?\s*['\"`](?:ios|android)['\"`]"),
        False,
        (
            "unapproved `.kind === 'ios'|'android'` branch outside"
            " IOS_HOOK_ALLOWLIST (gate on PlatformAdapter.capabilities or"
            " `kind !== 'web'`)"
        ),
    ),
    (
        "max-1rem-font-floor",
        _IOS_TYPOGRAPHY_EXTS,
        re.compile(
            r"(?<![-\w])font-size\s*:\s*(?:max|clamp)\("
            r"[^;{}]*\b(?:1rem|16px)\b",
            re.I,
        ),
        True,
        (
            "forbidden `max/clamp(1rem|16px)` font-size floor (max = 0; use"
            " canonical `var(--imp-fs-*)` tokens — <imp-shell> suppresses iOS"
            " focus auto-zoom)"
        ),
    ),
    (
        "legacy-webkit-shim",
        _IOS_TYPOGRAPHY_EXTS,
        re.compile(
            r"-webkit-fill-available"
            r"|-webkit-overflow-scrolling"
            r"|interactive-widget\s*=\s*resizes-content"
            r"|\b(?:webkitAudioContext|webkitConnection|mozConnection)\b"
            r"|data-imp-glass",
            re.I,
        ),
        True,
        (
            "forbidden legacy WebKit/glass/viewport shim (max = 0; use"
            " standard APIs, 100dvh, visualViewport, and canonical opaque PWA"
            " surfaces)"
        ),
    ),
)

_IMP_HOST_CONSTANTS_REL = (
    "clients/mobile/ios/Sources/ImpromptuIOSCore/Constants.swift"
)
_IMP_HOST_BRIDGE_REL = (
    "clients/mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift"
)
_IMP_HOST_PLATFORM_REL = "clients/web/core/host/platform.ts"
_IMP_HOST_REGISTRY_REL = "clients/mobile/src/registry.ts"
_IMP_HOST_PUSH_REL = "packages/workbench/ui/push_client.ts"
_IMP_HOST_AUTH_REL = "state/http/src/auth.rs"
IMP_HOST_CONTRACT_FILES = (
    _IMP_HOST_CONSTANTS_REL,
    _IMP_HOST_BRIDGE_REL,
    _IMP_HOST_PLATFORM_REL,
    _IMP_HOST_REGISTRY_REL,
    _IMP_HOST_PUSH_REL,
    _IMP_HOST_AUTH_REL,
)

# Legacy umbrella aliases accepted by both BridgeEnvelope.swift and platform.ts
# without being advertised in Constants.swift impHostCapabilities (empty: all
# legacy aliases such as `background.v1` have been retired).
_IMP_HOST_LEGACY_COMPAT_CAPS: frozenset[str] = frozenset()
# Capabilities wired exclusively inside the native-injected BridgeEnvelope.swift
# bootstrap script rather than exposed on PlatformAdapter.
_IMP_HOST_BOOTSTRAP_ONLY_CAPS = frozenset({"live_activity.v1", "status_bar.v1"})
_REQUIRED_AUTH_COOKIE_KEYS = frozenset({
    "imp_ui_session",
    "imp_ui_device",
    "__Host-imp_ui_session",
    "__Host-imp_ui_device",
})
_BLOCK_COMMENT_RE = re.compile(r"/\*.*?\*/", re.S)
_LINE_COMMENT_RE = re.compile(r"//[^\n]*")
_QUOTED_STR_RE = re.compile(r"""['"]([^'"]+)['"]""")


def _strip_block_comments(body: str) -> str:
  return _LINE_COMMENT_RE.sub("", _BLOCK_COMMENT_RE.sub("", body))


def _drop_comment_only_lines(text: str) -> str:
  return "\n".join(
      "" if ln.lstrip().startswith(("//", "*", "/*")) else ln
      for ln in text.splitlines()
  )


def _extract_literal_list(
    text: str,
    pattern: str,
    rel: str,
    label: str,
    findings: list[tuple[str, str, str]],
) -> set[str] | None:
  """Extracts a non-empty deduplicated set of quoted literals from a block."""
  m = re.search(pattern, text, re.S)
  if m is None:
    findings.append(
        (PLATFORM_PARITY_CAT, rel, f"unable to parse `{label}` (fail-closed)")
    )
    return None
  items = _QUOTED_STR_RE.findall(_strip_block_comments(m.group(1)))
  if not items:
    findings.append(
        (PLATFORM_PARITY_CAT, rel, f"`{label}` is empty (fail-closed)")
    )
    return None
  seen: set[str] = set()
  dups: list[str] = []
  for item in items:
    if item in seen:
      dups.append(item)
    seen.add(item)
  if dups:
    findings.append((
        PLATFORM_PARITY_CAT,
        rel,
        f"`{label}` contains duplicate entries: {sorted(set(dups))}",
    ))
  return seen


def _check_set_equal(
    actual: set[str],
    expected: set[str],
    rel: str,
    actual_label: str,
    expected_label: str,
    findings: list[tuple[str, str, str]],
) -> None:
  """Appends a parity finding when ``actual`` and ``expected`` differ."""
  if actual == expected:
    return
  missing = sorted(expected - actual)
  extra = sorted(actual - expected)
  parts: list[str] = []
  if missing:
    parts.append(f"missing={missing}")
  if extra:
    parts.append(f"extra={extra}")
  findings.append((
      PLATFORM_PARITY_CAT,
      rel,
      f"`{actual_label}` drifted from `{expected_label}` ({', '.join(parts)})",
  ))


def _find_ios_supports_typography_forks(text: str) -> list[tuple[int, str]]:
  """Returns `(line, property)` for typography rules inside iOS `@supports`."""
  cleaned = _CSS_BLOCK_COMMENT_RE.sub(
      lambda m: "\n" * m.group(0).count("\n"), text
  )
  hits: list[tuple[int, str]] = []
  n = len(cleaned)
  for ms in _IOS_SUPPORTS_RE.finditer(cleaned):
    body_start = ms.end()
    depth = 1
    i = body_start
    quote = ""
    while i < n and depth > 0:
      ch = cleaned[i]
      if quote:
        if ch == "\\":
          i += 2
          continue
        if ch == quote:
          quote = ""
      elif ch in ("'", '"'):
        quote = ch
      elif ch == "{":
        depth += 1
      elif ch == "}":
        depth -= 1
      i += 1
    body_end = i - 1 if depth == 0 else n
    for md in _CSS_TYPOGRAPHY_DECL_RE.finditer(cleaned, body_start, body_end):
      ln = cleaned.count("\n", 0, md.start()) + 1
      hits.append((ln, md.group(1).lower()))
  return hits


def _strip_hook_comments(text: str, suffix: str) -> str:
  """Strips comments while preserving line numbers for iOS hook scanning."""
  if suffix in _IOS_CODE_EXTS:
    return mask_ts(text)[0]
  cleaned = _CSS_BLOCK_COMMENT_RE.sub(
      lambda m: "\n" * m.group(0).count("\n"), text
  )
  if suffix == ".html":
    cleaned = _HTML_COMMENT_RE.sub(
        lambda m: "\n" * m.group(0).count("\n"), cleaned
    )
  return cleaned


def scan_pwa_layout_locks(
    root: pathlib.Path,
) -> tuple[list[tuple[str, str, str]], int]:
  """Enforces zero host layout/typography forks and the minimal iOS allowlist.

  Scans non-test files (including ``dist/``) under ``clients/web/**``,
  ``agent/ui/**``, ``packages/**/ui/**``, and ``clients/mobile/src/**`` for
  ``data-imp-host`` and ``dataset.impHost`` (dot, optional-chain, or bracket
  form), bans typography declarations inside
  ``@supports (... -webkit-touch-callout ...)`` blocks, and enforces
  ``IOS_HOOK_ALLOWLIST`` (exact file -> reason) across every remaining
  iOS/WebKit/native-host hook and raw ``env(safe-area-inset-*)`` usage.

  Args:
    root: Repository root directory to scan.

  Returns:
    A tuple of ``(findings, scanned_file_count)``.
  """
  findings: list[tuple[str, str, str]] = []
  scanned = 0
  tops: list[pathlib.Path] = [
      root / "clients" / "web",
      root / "agent" / "ui",
      root / "clients" / "mobile" / "src",
  ]
  pkg_root = root / "packages"
  if pkg_root.is_dir():
    for dp_s, dns, _ in os.walk(pkg_root):
      dns[:] = sorted(
          d for d in dns if d not in SKIP_DIRS and d not in ("tests", "Tests")
      )
      if "ui" in dns:
        tops.append(pathlib.Path(dp_s) / "ui")
        dns.remove("ui")

  for top in sorted(tops):
    if not top.is_dir():
      continue
    for dirpath, dirnames, filenames in os.walk(top):
      dirnames[:] = sorted(
          d for d in dirnames if d not in SKIP_DIRS and d != "tests"
      )
      dp = pathlib.Path(dirpath)
      in_dist = "dist" in dp.relative_to(top).parts
      for fn in sorted(filenames):
        if ".test." in fn:
          continue
        fp = dp / fn
        suffix = fp.suffix.lower()
        if suffix in _PLATFORM_BINARY_EXTS:
          continue
        if fp.is_symlink() or not fp.is_file():
          continue
        try:
          text = fp.read_text(encoding="utf-8", errors="ignore")
        except OSError:
          continue
        scanned += 1
        low = text.lower()
        rel: str | None = None
        if "data-imp-host" in low:
          rel = fp.relative_to(root).as_posix()
          for mh in _DATA_IMP_HOST_RE.finditer(text):
            ln = text.count("\n", 0, mh.start()) + 1
            findings.append((
                PLATFORM_PARITY_CAT,
                f"{rel}:{ln}",
                (
                    "forbidden `data-imp-host` host-layout fork (max = 0;"
                    " render the canonical PWA layout)"
                ),
            ))
        if "impHost" in text:
          for md in _DATASET_IMP_HOST_RE.finditer(text):
            if rel is None:
              rel = fp.relative_to(root).as_posix()
            ln = text.count("\n", 0, md.start()) + 1
            findings.append((
                PLATFORM_PARITY_CAT,
                f"{rel}:{ln}",
                (
                    "forbidden `dataset.impHost` host-layout fork (max = 0;"
                    " render the canonical PWA layout)"
                ),
            ))
        if (
            suffix in _IOS_TYPOGRAPHY_EXTS
            and "-webkit-touch-callout" in low
            and "@supports" in low
        ):
          for ln, prop in _find_ios_supports_typography_forks(text):
            if rel is None:
              rel = fp.relative_to(root).as_posix()
            findings.append((
                PLATFORM_PARITY_CAT,
                f"{rel}:{ln}",
                (
                    f"forbidden iOS-only `{prop}` typography fork inside"
                    " `@supports (-webkit-touch-callout)` (max = 0; keep"
                    " canonical PWA `--imp-fs-*` tokens and prevent focus"
                    " auto-zoom via `<imp-shell>` viewport +"
                    " `ignoresViewportScaleLimits`)"
                ),
            ))
        if suffix in _IOS_TYPOGRAPHY_EXTS:
          no_comments: str | None = None
          for hook_id, exts, pat, check_dist, msg in _IOS_HOOK_RULES:
            if suffix not in exts or (in_dist and not check_dist):
              continue
            if pat.search(text) is None:
              continue
            if rel is None:
              rel = fp.relative_to(root).as_posix()
            allowed = (
                _IOS_DIST_HOOK_ALLOWLIST[hook_id]
                if in_dist
                else IOS_HOOK_ALLOWLIST[hook_id]
            )
            if rel in allowed:
              continue
            if no_comments is None:
              no_comments = _strip_hook_comments(text, suffix)
            for mk in pat.finditer(no_comments):
              ln = no_comments.count("\n", 0, mk.start()) + 1
              findings.append((PLATFORM_PARITY_CAT, f"{rel}:{ln}", msg))
  return findings, scanned


def scan_imp_host_contract_parity(
    root: pathlib.Path,
    *,
    require_all: bool = False,
) -> list[tuple[str, str, str]]:
  """Verifies 1:1 Swift <-> TS <-> Rust ImpHost capability & auth-key parity."""
  findings: list[tuple[str, str, str]] = []
  bridge_files = IMP_HOST_CONTRACT_FILES[:-1]
  if not require_all and not any((root / r).is_file() for r in bridge_files):
    return findings

  texts: dict[str, str] = {}
  for rel in IMP_HOST_CONTRACT_FILES:
    fp = root / rel
    if not fp.is_file():
      findings.append((
          PLATFORM_PARITY_CAT,
          rel,
          "missing required ImpHost contract file (fail-closed)",
      ))
      continue
    texts[rel] = fp.read_text(encoding="utf-8", errors="ignore")
  if len(texts) != len(IMP_HOST_CONTRACT_FILES):
    return findings

  c_txt = texts[_IMP_HOST_CONSTANTS_REL]
  b_txt = texts[_IMP_HOST_BRIDGE_REL]
  p_txt = texts[_IMP_HOST_PLATFORM_REL]
  r_txt = texts[_IMP_HOST_REGISTRY_REL]
  u_txt = texts[_IMP_HOST_PUSH_REL]
  a_txt = texts[_IMP_HOST_AUTH_REL]

  # Protocol name & bridge version.
  c_proto = re.search(
      r'static\s+let\s+impHostProtocol\s*=\s*"([^"]+)"', c_txt
  )
  c_ver = re.search(
      r"static\s+let\s+impHostBridgeVersion\s*=\s*(\d+)", c_txt
  )
  p_proto = re.search(r"h\.protocol\s*===\s*['\"]([^'\"]+)['\"]", p_txt)
  p_ver = re.search(r"h\.bridgeVersion\s*===\s*(\d+)", p_txt)
  if not c_proto or not c_ver:
    findings.append((
        PLATFORM_PARITY_CAT,
        _IMP_HOST_CONSTANTS_REL,
        "unable to parse `impHostProtocol` / `impHostBridgeVersion`",
    ))
  elif not p_proto or not p_ver:
    findings.append((
        PLATFORM_PARITY_CAT,
        _IMP_HOST_PLATFORM_REL,
        "unable to parse `h.protocol` / `h.bridgeVersion` handshake check",
    ))
  elif (c_proto.group(1), c_ver.group(1)) != (
      p_proto.group(1),
      p_ver.group(1),
  ):
    findings.append((
        PLATFORM_PARITY_CAT,
        _IMP_HOST_PLATFORM_REL,
        f"ImpHost protocol/version ({p_proto.group(1)} v{p_ver.group(1)})"
        f" drifted from Constants.swift ({c_proto.group(1)} v{c_ver.group(1)})",
    ))

  # Capabilities.
  swift_caps = _extract_literal_list(
      c_txt,
      r"static\s+let\s+impHostCapabilities\s*:\s*\[String\]\s*=\s*\[(.*?)\]",
      _IMP_HOST_CONSTANTS_REL,
      "impHostCapabilities",
      findings,
  )
  swift_demo_caps = _extract_literal_list(
      c_txt,
      r"static\s+let\s+impHostDemoCapabilities\s*:\s*\[String\]\s*=\s*"
      r"\[(.*?)\]",
      _IMP_HOST_CONSTANTS_REL,
      "impHostDemoCapabilities",
      findings,
  )
  ts_cap_type = _extract_literal_list(
      p_txt,
      r"export\s+type\s+ImpHostCapability\s*=\s*(.*?);",
      _IMP_HOST_PLATFORM_REL,
      "ImpHostCapability",
      findings,
  )

  b_code = _drop_comment_only_lines(b_txt)
  bridge_caps = set(
      re.findall(r'capabilities\.contains\(\s*"([^"]+)"\s*\)', b_code)
  ) | set(re.findall(r"""capSet\.has\(\s*['"]([^'"]+)['"]\s*\)""", b_code))
  if not bridge_caps:
    findings.append((
        PLATFORM_PARITY_CAT,
        _IMP_HOST_BRIDGE_REL,
        "found 0 capability checks in BridgeEnvelope.swift (fail-closed)",
    ))

  p_code = _drop_comment_only_lines(p_txt)
  ts_runtime_caps = set(
      re.findall(r"""(?<![.\w])has\(\s*['"]([^'"]+)['"]\s*\)""", p_code)
  )
  for grp in re.findall(
      r"""(?<![.\w])hasAny\(\s*[A-Za-z0-9_]+\s*,\s*['"]([^'"]+)['"]\s*\)""",
      p_code,
  ):
    ts_runtime_caps.update(grp.split())
  if not ts_runtime_caps:
    findings.append((
        PLATFORM_PARITY_CAT,
        _IMP_HOST_PLATFORM_REL,
        "found 0 runtime capability checks in platform.ts (fail-closed)",
    ))

  u_code = _drop_comment_only_lines(u_txt)
  push_caps = set(
      re.findall(
          r"""platform\.capabilities\.has\(\s*['"]([^'"]+)['"]\s*\)""", u_code
      )
  )
  if not push_caps:
    findings.append((
        PLATFORM_PARITY_CAT,
        _IMP_HOST_PUSH_REL,
        "found 0 `platform.capabilities.has(...)` checks (fail-closed)",
    ))

  r_code = _drop_comment_only_lines(r_txt)
  reg_push_caps = set(
      re.findall(
          r"""handshake\.capabilities\.includes\(\s*['"](push\.relay_[^'"]+)"""
          r"""['"]\s*\)""",
          r_code,
      )
  )
  if not reg_push_caps:
    findings.append((
        PLATFORM_PARITY_CAT,
        _IMP_HOST_REGISTRY_REL,
        "found 0 `push.relay_*` capability checks (fail-closed)",
    ))

  if swift_caps is not None:
    if ts_cap_type is not None:
      _check_set_equal(
          ts_cap_type,
          swift_caps,
          _IMP_HOST_PLATFORM_REL,
          "ImpHostCapability",
          "Constants.swift:impHostCapabilities",
          findings,
      )
    if swift_demo_caps is not None and not swift_demo_caps <= swift_caps:
      findings.append((
          PLATFORM_PARITY_CAT,
          _IMP_HOST_CONSTANTS_REL,
          "`impHostDemoCapabilities` contains capabilities outside"
          f" `impHostCapabilities`: {sorted(swift_demo_caps - swift_caps)}",
      ))
    bridge_extra = bridge_caps - swift_caps
    ts_extra = ts_runtime_caps - swift_caps
    if not bridge_extra <= _IMP_HOST_LEGACY_COMPAT_CAPS:
      findings.append((
          PLATFORM_PARITY_CAT,
          _IMP_HOST_BRIDGE_REL,
          "unknown capability checked in BridgeEnvelope.swift:"
          f" {sorted(bridge_extra - _IMP_HOST_LEGACY_COMPAT_CAPS)}",
      ))
    if not ts_extra <= _IMP_HOST_LEGACY_COMPAT_CAPS:
      findings.append((
          PLATFORM_PARITY_CAT,
          _IMP_HOST_PLATFORM_REL,
          "unknown capability checked in platform.ts:"
          f" {sorted(ts_extra - _IMP_HOST_LEGACY_COMPAT_CAPS)}",
      ))
    if bridge_extra != ts_extra:
      _check_set_equal(
          ts_extra,
          bridge_extra,
          _IMP_HOST_PLATFORM_REL,
          "platform.ts legacy capability aliases",
          "BridgeEnvelope.swift legacy capability aliases",
          findings,
      )
    unwired = swift_caps - (ts_runtime_caps | _IMP_HOST_BOOTSTRAP_ONLY_CAPS)
    if unwired:
      findings.append((
          PLATFORM_PARITY_CAT,
          _IMP_HOST_PLATFORM_REL,
          "advertised `impHostCapabilities` missing runtime check in"
          f" platform.ts: {sorted(unwired)}",
      ))
    missing_boot = (_IMP_HOST_BOOTSTRAP_ONLY_CAPS & swift_caps) - bridge_caps
    if missing_boot:
      findings.append((
          PLATFORM_PARITY_CAT,
          _IMP_HOST_BRIDGE_REL,
          "bootstrap-only capability missing check in BridgeEnvelope.swift:"
          f" {sorted(missing_boot)}",
      ))
    if not push_caps <= swift_caps:
      findings.append((
          PLATFORM_PARITY_CAT,
          _IMP_HOST_PUSH_REL,
          "unknown `platform.capabilities.has(...)` capability:"
          f" {sorted(push_caps - swift_caps)}",
      ))
    if not reg_push_caps <= swift_caps:
      findings.append((
          PLATFORM_PARITY_CAT,
          _IMP_HOST_REGISTRY_REL,
          "unknown `push.relay_*` capability:"
          f" {sorted(reg_push_caps - swift_caps)}",
      ))

  # Forbidden prototype & Tier-1 auth/cookie keys.
  swift_proto = _extract_literal_list(
      c_txt,
      r"static\s+let\s+forbiddenProtoKeys\s*:\s*Set<String>\s*=\s*\[(.*?)\]",
      _IMP_HOST_CONSTANTS_REL,
      "forbiddenProtoKeys",
      findings,
  )
  swift_tier1 = _extract_literal_list(
      c_txt,
      r"static\s+let\s+forbiddenTier1Keys\s*:\s*Set<String>\s*=\s*\[(.*?)\]",
      _IMP_HOST_CONSTANTS_REL,
      "forbiddenTier1Keys",
      findings,
  )
  bridge_proto = _extract_literal_list(
      b_txt,
      r"const\s+FORBIDDEN\s*=\s*new\s+Set\(\s*\[(.*?)\]\s*\)",
      _IMP_HOST_BRIDGE_REL,
      "FORBIDDEN",
      findings,
  )
  reg_proto = _extract_literal_list(
      r_txt,
      r"FORBIDDEN_PROTO_KEYS[^=]*=\s*new\s+Set\(\s*\[(.*?)\]\s*\)",
      _IMP_HOST_REGISTRY_REL,
      "FORBIDDEN_PROTO_KEYS",
      findings,
  )
  reg_tier1 = _extract_literal_list(
      r_txt,
      r"FORBIDDEN_TIER1_KEYS[^=]*=\s*new\s+Set\(\s*\[(.*?)\]\s*\)",
      _IMP_HOST_REGISTRY_REL,
      "FORBIDDEN_TIER1_KEYS",
      findings,
  )
  push_forb = _extract_literal_list(
      u_txt,
      r"FORBIDDEN_BRIDGE_KEYS[^=]*=\s*new\s+Set\(\s*\[(.*?)\]\s*\)",
      _IMP_HOST_PUSH_REL,
      "FORBIDDEN_BRIDGE_KEYS",
      findings,
  )

  plat_forb: set[str] | None = None
  pm = re.search(r"""\bFORB\s*=\s*mkS\(\s*['"]([^'"]+)['"]\s*\)""", p_txt)
  if pm is None:
    findings.append((
        PLATFORM_PARITY_CAT,
        _IMP_HOST_PLATFORM_REL,
        "unable to parse `FORB = mkS(...)` (fail-closed)",
    ))
  else:
    toks = pm.group(1).split()
    plat_forb = set(toks)
    if len(toks) != len(plat_forb):
      dups = sorted({t for t in toks if toks.count(t) > 1})
      findings.append((
          PLATFORM_PARITY_CAT,
          _IMP_HOST_PLATFORM_REL,
          f"`FORB` contains duplicate entries: {dups}",
      ))

  auth_cookies = set(
      re.findall(
          r'pub\s+const\s+[A-Z0-9_]*COOKIE_NAME\s*:\s*&str\s*=\s*"([^"]+)"',
          _drop_comment_only_lines(a_txt),
      )
  )
  if not _REQUIRED_AUTH_COOKIE_KEYS <= auth_cookies:
    findings.append((
        PLATFORM_PARITY_CAT,
        _IMP_HOST_AUTH_REL,
        "missing expected `*_COOKIE_NAME` constants:"
        f" {sorted(_REQUIRED_AUTH_COOKIE_KEYS - auth_cookies)}",
    ))

  if swift_proto is not None:
    if bridge_proto is not None:
      _check_set_equal(
          bridge_proto,
          swift_proto,
          _IMP_HOST_BRIDGE_REL,
          "FORBIDDEN",
          "Constants.swift:forbiddenProtoKeys",
          findings,
      )
    if reg_proto is not None:
      _check_set_equal(
          reg_proto,
          swift_proto,
          _IMP_HOST_REGISTRY_REL,
          "FORBIDDEN_PROTO_KEYS",
          "Constants.swift:forbiddenProtoKeys",
          findings,
      )
  if swift_tier1 is not None:
    if reg_tier1 is not None:
      _check_set_equal(
          reg_tier1,
          swift_tier1,
          _IMP_HOST_REGISTRY_REL,
          "FORBIDDEN_TIER1_KEYS",
          "Constants.swift:forbiddenTier1Keys",
          findings,
      )
    required_cookies = auth_cookies | _REQUIRED_AUTH_COOKIE_KEYS
    if not required_cookies <= swift_tier1:
      findings.append((
          PLATFORM_PARITY_CAT,
          _IMP_HOST_CONSTANTS_REL,
          "`forbiddenTier1Keys` missing auth cookie keys:"
          f" {sorted(required_cookies - swift_tier1)}",
      ))
  if swift_proto is not None and swift_tier1 is not None:
    combined = swift_proto | swift_tier1
    if plat_forb is not None:
      _check_set_equal(
          plat_forb,
          combined,
          _IMP_HOST_PLATFORM_REL,
          "FORB",
          "Constants.swift:forbiddenProtoKeys|forbiddenTier1Keys",
          findings,
      )
    if push_forb is not None:
      _check_set_equal(
          push_forb,
          combined,
          _IMP_HOST_PUSH_REL,
          "FORBIDDEN_BRIDGE_KEYS",
          "Constants.swift:forbiddenProtoKeys|forbiddenTier1Keys",
          findings,
      )
  return findings


def scan_platform_contract_parity(
    root: pathlib.Path,
    *,
    require_all: bool = False,
) -> tuple[list[tuple[str, str, str]], int]:
  """Runs PWA layout locks and Swift <-> TS <-> Rust ImpHost parity checks."""
  findings, scanned = scan_pwa_layout_locks(root)
  findings.extend(
      scan_imp_host_contract_parity(root, require_all=require_all)
  )
  return findings, scanned


CDP_ASYNC_CLEANUP_CAT = "cdp-async-cleanup"
_CDP_DISCOVERY_ROOTS = ("agent", "clients", "packages", "state")
_CDP_SKIP_DIRS = frozenset(
    {".git", ".jj", "__pycache__", "dist", "node_modules", "target"}
)
_CDP_SHARED_HARNESS_REL = "clients/web/tests/craft_tier_a.ts"
# Mirrors tools/verify/_visual_checks.py:_SERVER_BIN_RE so server-backed
# IMP_BIN / IMP_VIEWS_BIN suites stay outside the frontend-tier gate.
_CDP_SERVER_BIN_RE = re.compile(
    r"""env(?:\[['"](?:IMP_BIN|IMP_VIEWS_BIN)['"]\]|\.(?:IMP_BIN|IMP_VIEWS_BIN)\b)"""
)
_CDP_SYNC_RM_RE = re.compile(r"\b(rmSync|rmdirSync)\b")
_CDP_SYNC_RM_BRACKET_RE = re.compile(
    r"""\[\s*['"](rmSync|rmdirSync)['"]\s*\]"""
)


def scan_frontend_cdp_rmsync(
    root: pathlib.Path,
) -> tuple[list[tuple[str, str, str]], int]:
  """Forbids sync rmSync/rmdirSync in frontend CDP/Chrome suites and harness.

  Node 22's synchronous ``rmSync`` retries only ``rmdirSync`` without re-reading
  the directory on ``ENOTEMPTY``, so a late write from an exiting Chrome helper
  (e.g. ``Default/TransportSecurity``) fails teardown even with ``maxRetries``.
  Frontend suites must use ``stopChromeAndCleanProfile`` from
  ``clients/web/tests/craft_tier_a.ts`` (backed by async ``fs/promises``
  ``rm``).

  Args:
    root: Repository root directory.

  Returns:
    ``(findings, scanned_count)`` across frontend-tier ``*cdp*.test.ts`` /
    ``*chrome*.test.ts`` files and ``clients/web/tests/craft_tier_a.ts``.
  """
  candidates: list[tuple[str, pathlib.Path]] = []
  for top in _CDP_DISCOVERY_ROOTS:
    base = root / top
    if not base.is_dir():
      continue
    for dirpath, dirnames, filenames in os.walk(base):
      dirnames[:] = sorted(d for d in dirnames if d not in _CDP_SKIP_DIRS)
      for fn in sorted(filenames):
        if fn.endswith(".test.ts") and ("cdp" in fn or "chrome" in fn):
          p = pathlib.Path(dirpath) / fn
          candidates.append((p.relative_to(root).as_posix(), p))
  harness = root / _CDP_SHARED_HARNESS_REL
  if harness.is_file():
    candidates.append((_CDP_SHARED_HARNESS_REL, harness))
  candidates.sort(key=lambda item: item[0])

  findings: list[tuple[str, str, str]] = []
  scanned = 0
  for rel, path in candidates:
    try:
      text = path.read_text(encoding="utf-8", errors="replace")
    except OSError as exc:
      findings.append((CDP_ASYNC_CLEANUP_CAT, rel, f"unreadable file: {exc}"))
      continue
    is_harness = rel == _CDP_SHARED_HARNESS_REL
    if "rmSync" not in text and "rmdirSync" not in text:
      if is_harness or not _CDP_SERVER_BIN_RE.search(text):
        scanned += 1
      continue
    if not is_harness:
      srv_match = _CDP_SERVER_BIN_RE.search(text)
      if srv_match is not None:
        prefix_nc, _ = mask_ts(text[: srv_match.end()])
        if _CDP_SERVER_BIN_RE.search(prefix_nc):
          continue
    no_comments, no_comments_or_strings = mask_ts(text)
    if not is_harness and _CDP_SERVER_BIN_RE.search(no_comments):
      continue
    scanned += 1
    nc_lines = no_comments.splitlines()
    for lineno, line in enumerate(no_comments_or_strings.splitlines(), start=1):
      match = _CDP_SYNC_RM_RE.search(line)
      if match is None and lineno <= len(nc_lines):
        match = _CDP_SYNC_RM_BRACKET_RE.search(nc_lines[lineno - 1])
      if match is not None:
        sym = match.group(1)
        findings.append((
            CDP_ASYNC_CLEANUP_CAT,
            f"{rel}:{lineno}",
            f"synchronous `{sym}` is forbidden in frontend CDP/Chrome suites "
            "(Node 22 ENOTEMPTY race on Chrome profile dirs); use "
            "`stopChromeAndCleanProfile` from "
            "`clients/web/tests/craft_tier_a.ts`",
        ))
  return findings, scanned


# ---------------------------------------------------------------------------
# Full-view visual screenshot matrix coverage & permanent iOS-purity gates
# ---------------------------------------------------------------------------

VISUAL_MATRIX_CAT = "visual-matrix-coverage"
IOS_PURITY_CAT = "ios-purity"

_VISUAL_MATRIX_REL = "tools/verify/visual_matrix.json"
_WEB_MATRIX_RUNNER_REL = "clients/web/tests/surface_crawler_cdp.test.ts"
_IOS_MATRIX_DIR_REL = "clients/mobile/ios/Tests/ImpromptuTests"
_IOS_MATRIX_RUNNER_REL = (
    "clients/mobile/ios/Tests/ImpromptuTests/VisualMatrixTests.swift"
)
_IOS_PBXPROJ_REL = "clients/mobile/ios/Impromptu.xcodeproj/project.pbxproj"
_REQUIRED_IOS_MODES = frozenset({
    "portrait-dark",
    "portrait-light",
    "portrait-dark-kb",
    "landscape-dark",
})
_REQUIRED_WEB_VIEWPORTS = frozenset({"1440x900", "390x844"})
_REQUIRED_WEB_SCHEMES = frozenset({"dark", "light"})


def _discover_registered_ui_pages(
    root: pathlib.Path,
) -> tuple[set[str], set[str], list[tuple[str, str, str]]]:
  """Collect OSS [[ui.pages]] IDs and specs/feature-map.toml ui.page.* IDs."""
  root_res = root.resolve()
  manifest_pages: set[str] = set()
  fmap_pages: set[str] = set()
  findings: list[tuple[str, str, str]] = []
  manifests: dict[str, pathlib.Path] = {}

  for top in ("agent", "packages", "state"):
    tdir = root_res / top
    if not tdir.is_dir():
      continue
    dirs: list[pathlib.Path] = []
    if any(
        (tdir / rel).is_file()
        for rel in ("plugin.toml", "ui/plugin.toml", "package.toml")
    ):
      dirs.append(tdir)
    for ch in sorted(tdir.iterdir()):
      if ch.is_dir() and ch.name not in (SKIP_DIRS | {"dist", "tests"}):
        dirs.append(ch)
    for d in dirs:
      for cand in (d / "plugin.toml", d / "ui" / "plugin.toml"):
        if cand.is_file():
          manifests[cand.relative_to(root_res).as_posix()] = cand
      pkgt = d / "package.toml"
      if pkgt.is_file():
        try:
          pdata = tomllib.loads(pkgt.read_text(encoding="utf-8"))
        except (OSError, tomllib.TOMLDecodeError):
          continue
        slots = pdata.get("slots")
        if isinstance(slots, dict) and isinstance(slots.get("ui"), dict):
          mrel = slots["ui"].get("manifest")
          if isinstance(mrel, str) and mrel:
            mp = (d / mrel).resolve()
            if mp.is_file() and mp.is_relative_to(root_res):
              manifests[mp.relative_to(root_res).as_posix()] = mp

  for rel in sorted(manifests):
    mf = manifests[rel]
    try:
      data = tomllib.loads(mf.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
      findings.append((VISUAL_MATRIX_CAT, rel, f"invalid TOML: {exc}"))
      continue
    ui = data.get("ui")
    if not isinstance(ui, dict):
      continue
    for pg in ui.get("pages") or []:
      if isinstance(pg, dict) and isinstance(pg.get("id"), str) and pg["id"]:
        manifest_pages.add(pg["id"])

  fmap_path = root_res / "specs" / "feature-map.toml"
  if fmap_path.is_file():
    try:
      fdata = tomllib.loads(fmap_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
      findings.append(
          (VISUAL_MATRIX_CAT, "specs/feature-map.toml", f"invalid TOML: {exc}")
      )
    else:
      for feat in fdata.get("feature") or []:
        if not isinstance(feat, dict):
          continue
        fid = feat.get("id")
        if isinstance(fid, str) and fid.startswith("ui.page."):
          pid = fid[len("ui.page.") :].strip()
          if pid:
            fmap_pages.add(pid)

  return manifest_pages, fmap_pages, findings


def scan_visual_matrix_coverage(
    root: pathlib.Path,
) -> tuple[list[tuple[str, str, str]], dict[str, object]]:
  """Require every [[ui.pages]] & ui.page.* view in both Web and iOS matrices.

  Activates whenever ``tools/verify/visual_matrix.json``, the Web CDP crawler
  (``surface_crawler_cdp.test.ts``), or
  ``clients/mobile/ios/Tests/ImpromptuTests`` is present so deleting the
  manifest fails closed while unrelated minimal test fixtures stay unaffected.

  Args:
    root: Repository root directory to inspect.

  Returns:
    A ``(findings, summary)`` pair where ``findings`` contains
    ``(category, location, message)`` tuples and ``summary`` reports coverage
    counts and missing/stale page IDs.
  """
  root_res = root.resolve()
  matrix_path = root_res / _VISUAL_MATRIX_REL
  web_runner = root_res / _WEB_MATRIX_RUNNER_REL
  ios_dir = root_res / _IOS_MATRIX_DIR_REL
  ios_runner = root_res / _IOS_MATRIX_RUNNER_REL
  pbxproj = root_res / _IOS_PBXPROJ_REL

  if (
      not matrix_path.is_file()
      and not web_runner.is_file()
      and not ios_dir.is_dir()
  ):
    return [], {
        "active": False,
        "total": 0,
        "web_covered": 0,
        "ios_covered": 0,
        "missing_web": [],
        "missing_ios": [],
        "stale": [],
        "findings": [],
    }

  manifest_pages, fmap_pages, findings = _discover_registered_ui_pages(root_res)
  expected = manifest_pages | fmap_pages
  web_pages: set[str] = set()
  ios_pages: set[str] = set()

  if not matrix_path.is_file():
    findings.append((
        VISUAL_MATRIX_CAT,
        _VISUAL_MATRIX_REL,
        "missing canonical visual_matrix.json manifest",
    ))
  else:
    try:
      data = json.loads(matrix_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
      findings.append(
          (VISUAL_MATRIX_CAT, _VISUAL_MATRIX_REL, f"invalid JSON: {exc}")
      )
      data = None
    if isinstance(data, dict):
      if data.get("schema_version") != 1:
        findings.append((
            VISUAL_MATRIX_CAT,
            _VISUAL_MATRIX_REL,
            "expected schema_version = 1",
        ))
      ios_modes = set(data.get("ios_modes") or [])
      missing_modes = sorted(_REQUIRED_IOS_MODES - ios_modes)
      if missing_modes:
        findings.append((
            VISUAL_MATRIX_CAT,
            _VISUAL_MATRIX_REL,
            f"ios_modes missing required mode(s): {', '.join(missing_modes)}",
        ))
      web_vps = set(data.get("web_required_viewports") or [])
      missing_vps = sorted(_REQUIRED_WEB_VIEWPORTS - web_vps)
      if missing_vps:
        findings.append((
            VISUAL_MATRIX_CAT,
            _VISUAL_MATRIX_REL,
            "web_required_viewports missing required viewport(s):"
            f" {', '.join(missing_vps)}",
        ))
      web_schemes = set(data.get("web_schemes") or [])
      missing_schemes = sorted(_REQUIRED_WEB_SCHEMES - web_schemes)
      if missing_schemes:
        findings.append((
            VISUAL_MATRIX_CAT,
            _VISUAL_MATRIX_REL,
            "web_schemes missing required scheme(s):"
            f" {', '.join(missing_schemes)}",
        ))
      views = data.get("views")
      if not isinstance(views, list):
        findings.append((
            VISUAL_MATRIX_CAT,
            _VISUAL_MATRIX_REL,
            "`views` must be a JSON array",
        ))
      else:
        seen_ids: set[str] = set()
        has_composer = False
        for idx, entry in enumerate(views):
          if not isinstance(entry, dict):
            findings.append((
                VISUAL_MATRIX_CAT,
                _VISUAL_MATRIX_REL,
                f"views[{idx}] must be an object",
            ))
            continue
          vid = entry.get("id")
          page = entry.get("page")
          if not isinstance(vid, str) or not vid.strip():
            findings.append((
                VISUAL_MATRIX_CAT,
                _VISUAL_MATRIX_REL,
                f"views[{idx}] missing non-empty `id`",
            ))
            continue
          if vid in seen_ids:
            findings.append((
                VISUAL_MATRIX_CAT,
                _VISUAL_MATRIX_REL,
                f"duplicate view id `{vid}`",
            ))
          seen_ids.add(vid)
          if not isinstance(page, str) or not page.strip():
            findings.append((
                VISUAL_MATRIX_CAT,
                _VISUAL_MATRIX_REL,
                f"view `{vid}` missing non-empty `page`",
            ))
            continue
          web_flag = entry.get("web")
          ios_flag = entry.get("ios")
          composer_flag = entry.get("composer")
          if isinstance(web_flag, bool) and web_flag:
            web_pages.add(page)
          if isinstance(ios_flag, bool) and ios_flag:
            ios_pages.add(page)
            if isinstance(composer_flag, bool) and composer_flag:
              has_composer = True
        if expected and not has_composer:
          findings.append((
              VISUAL_MATRIX_CAT,
              _VISUAL_MATRIX_REL,
              (
                  "at least one iOS view must set `composer: true` for"
                  " portrait-dark-kb coverage"
              ),
          ))
    elif data is not None:
      findings.append((
          VISUAL_MATRIX_CAT,
          _VISUAL_MATRIX_REL,
          "top-level JSON value must be an object",
      ))

  missing_web = sorted(expected - web_pages)
  missing_ios = sorted(expected - ios_pages)
  stale = sorted((web_pages | ios_pages) - expected)
  for pid in missing_web:
    findings.append((
        VISUAL_MATRIX_CAT,
        _VISUAL_MATRIX_REL,
        f"registered view `{pid}` missing from Web CDP visual matrix"
        f" (`web: true` in {_VISUAL_MATRIX_REL} / {_WEB_MATRIX_RUNNER_REL})",
    ))
  for pid in missing_ios:
    findings.append((
        VISUAL_MATRIX_CAT,
        _VISUAL_MATRIX_REL,
        f"registered view `{pid}` missing from iOS Simulator visual matrix"
        f" (`ios: true` in {_VISUAL_MATRIX_REL} / {_IOS_MATRIX_RUNNER_REL})",
    ))
  for pid in stale:
    findings.append((
        VISUAL_MATRIX_CAT,
        _VISUAL_MATRIX_REL,
        f"stale visual matrix page `{pid}` is not declared in any"
        " [[ui.pages]] manifest or specs/feature-map.toml",
    ))

  if not web_runner.is_file():
    findings.append((
        VISUAL_MATRIX_CAT,
        _WEB_MATRIX_RUNNER_REL,
        "missing Web CDP full-view visual matrix runner",
    ))
  else:
    web_txt = web_runner.read_text(encoding="utf-8", errors="ignore")
    for needle in ("visual_matrix.json", "web-visual-matrix.json"):
      if needle not in web_txt:
        findings.append((
            VISUAL_MATRIX_CAT,
            _WEB_MATRIX_RUNNER_REL,
            f"Web CDP visual matrix runner must reference `{needle}`",
        ))

  if not ios_runner.is_file():
    findings.append((
        VISUAL_MATRIX_CAT,
        _IOS_MATRIX_RUNNER_REL,
        "missing real iOS Simulator full-view visual matrix runner",
    ))
  else:
    ios_txt = ios_runner.read_text(encoding="utf-8", errors="ignore")
    for needle in (
        "visual_matrix",
        "ios-visual-matrix.json",
        "IMP_IOS_VISUAL_OUT",
    ):
      if needle not in ios_txt:
        findings.append((
            VISUAL_MATRIX_CAT,
            _IOS_MATRIX_RUNNER_REL,
            f"iOS Simulator visual matrix runner must reference `{needle}`",
        ))

  if pbxproj.is_file():
    pbx_txt = pbxproj.read_text(encoding="utf-8", errors="ignore")
    for needle in ("VisualMatrixTests.swift", "stage_test_fixtures.sh"):
      if needle not in pbx_txt:
        findings.append((
            VISUAL_MATRIX_CAT,
            _IOS_PBXPROJ_REL,
            f"ImpromptuTests Xcode target must wire `{needle}`",
        ))

  summary: dict[str, object] = {
      "active": True,
      "total": len(expected),
      "web_covered": len(expected & web_pages),
      "ios_covered": len(expected & ios_pages),
      "missing_web": missing_web,
      "missing_ios": missing_ios,
      "stale": stale,
      "findings": [f"{loc}: {msg}" for _, loc, msg in findings],
  }
  return findings, summary


_IOS_PURITY_WEB_EXTS = frozenset(
    {".ts", ".tsx", ".js", ".mjs", ".css", ".html", ".rs"}
)
_IOS_PURITY_SKIP_DIRS = SKIP_DIRS | {"tests", "Tests"}
_IOS_PURITY_FORBIDDEN_RE = re.compile(
    r"(?i:data-imp-host-kb|data-imp-host-height"
    r"|-webkit-overflow-scrolling"
    r"|interactive-widget\s*=\s*resizes-content)"
    r"|obscuredContentInsets"
    r"|UIResponder\.keyboard[A-Za-z0-9_]*"
)
_IOS_PURITY_SWIFT_INSET_RE = re.compile(
    r"--imp-inset-[A-Za-z0-9_-]*"
    r"|\bcaptureEditableCaret\b"
    r"|window\.SharedWorker\s*="
)


def scan_ios_purity(
    root: pathlib.Path,
) -> list[tuple[str, str, str]]:
  """Ban iOS-specific keyboard/inset layout forks across Web, plugin UI, & iOS.

  Forbids ``data-imp-host-kb``, ``data-imp-host-height``,
  ``obscuredContentInsets``, and ``UIResponder.keyboard*`` observers across
  non-test files in ``clients/web/**``, ``packages/**/ui/**``, ``agent/ui/**``,
  ``clients/mobile/src/**``, ``clients/mobile/ios/App/**``, and
  ``clients/mobile/ios/Sources/**``, plus any Swift-to-JS ``--imp-inset-*`` CSS
  writes/references inside ``clients/mobile/ios/{App,Sources}/**``.

  Args:
    root: Repository root directory to inspect.

  Returns:
    List of ``(category, location, message)`` violation tuples.
  """
  root_res = root.resolve()
  findings: list[tuple[str, str, str]] = []

  web_roots: list[pathlib.Path] = [
      root_res / "clients" / "web",
      root_res / "agent" / "ui",
      root_res / "clients" / "mobile" / "src",
      root_res / "imp" / "src",
  ]
  pkgs_dir = root_res / "packages"
  if pkgs_dir.is_dir():
    for dp, dns, _ in os.walk(pkgs_dir):
      dns[:] = sorted(d for d in dns if d not in _IOS_PURITY_SKIP_DIRS)
      if "ui" in dns:
        web_roots.append(pathlib.Path(dp) / "ui")
        dns.remove("ui")

  swift_roots = [
      root_res / "clients" / "mobile" / "ios" / "App",
      root_res / "clients" / "mobile" / "ios" / "Sources",
  ]

  def _scan_tree(
      base: pathlib.Path, exts: frozenset[str], *, check_inset: bool
  ) -> None:
    if not base.is_dir():
      return
    for dp, dns, fns in os.walk(base):
      dns[:] = sorted(d for d in dns if d not in _IOS_PURITY_SKIP_DIRS)
      dpath = pathlib.Path(dp)
      for fn in sorted(fns):
        fp = dpath / fn
        if fp.suffix not in exts or not fp.is_file():
          continue
        try:
          txt = fp.read_text(encoding="utf-8", errors="ignore")
        except OSError:
          continue
        has_common = _IOS_PURITY_FORBIDDEN_RE.search(txt) is not None
        has_inset = (
            check_inset and _IOS_PURITY_SWIFT_INSET_RE.search(txt) is not None
        )
        if not has_common and not has_inset:
          continue
        rel = fp.relative_to(root_res).as_posix()
        for lineno, line in enumerate(txt.splitlines(), start=1):
          if has_common:
            m = _IOS_PURITY_FORBIDDEN_RE.search(line)
            if m is not None:
              findings.append((
                  IOS_PURITY_CAT,
                  f"{rel}:{lineno}",
                  f"forbidden iOS keyboard/layout fork `{m.group(0)}`"
                  " (keep iOS a thin full-bleed PWA view driven by"
                  " visualViewport and env(safe-area-inset-*))",
              ))
          if has_inset:
            mi = _IOS_PURITY_SWIFT_INSET_RE.search(line)
            if mi is not None:
              findings.append((
                  IOS_PURITY_CAT,
                  f"{rel}:{lineno}",
                  f"forbidden Swift-to-JS `{mi.group(0)}` shim/reference"
                  " (native shell must not mutate web `--imp-inset-*` vars,"
                  " inject legacy caret guards, or proxy"
                  " `window.SharedWorker`)",
              ))

  for wr in sorted(web_roots):
    _scan_tree(wr, _IOS_PURITY_WEB_EXTS, check_inset=False)
  for sr in swift_roots:
    _scan_tree(sr, frozenset({".swift"}), check_inset=True)
  return findings


_FORBIDDEN_TOOL_SCHEMA_KEYWORDS = ("const", "oneOf")
_TOOL_SCHEMA_REMEDIATION = (
    'use `type = "string"` + single-value `enum = [...]` instead of `const`,'
    " and `anyOf` instead of `oneOf`"
)


def find_forbidden_tool_schema_keywords(
    schema: object,
    path: str,
) -> list[tuple[str, str, str]]:
  """Finds raw ``const`` and ``oneOf`` JSON Schema keywords in tool schemas.

  Mirrors strict OpenAPI 3.0 / provider schema rules for
  ``[[tools]].parameters`` declarations in ``plugin.toml`` manifests:

  - Allows tool parameters literally named ``"const"`` or ``"oneOf"`` (or
    ``"default"`` / ``"example"``) as keys inside ``"properties"``, while still
    recursing into each property's schema value.
  - Skips ``"default"`` and ``"example"`` literal value subtrees at schema
    keyword position.
  - Recurses into nested dicts and lists (including ``anyOf``, ``oneOf``,
    ``allOf``, ``items``, ``$defs``, ``additionalProperties``, etc.) so every
    forbidden keyword is reported at its exact dotted/indexed path.
  - Tolerates boolean schemas and missing/non-dict values without crashing.

  Args:
    schema: Parsed ``[[tools]].parameters`` value (typically a ``dict``).
    path: Dotted path prefix (e.g. tool name ``"automation.create"``).

  Returns:
    List of ``(dotted_path, keyword, message)`` tuples in deterministic order.
  """
  findings: list[tuple[str, str, str]] = []

  def _walk(node: object, cur_path: str) -> None:
    if not isinstance(node, Mapping):
      return
    for key, val in node.items():
      if key in _FORBIDDEN_TOOL_SCHEMA_KEYWORDS:
        findings.append((
            cur_path,
            key,
            f"{cur_path}: raw `{key}` keyword forbidden in plugin tool"
            f" schema ({_TOOL_SCHEMA_REMEDIATION})",
        ))
      if key == "properties":
        if isinstance(val, Mapping):
          for prop_name, prop_schema in val.items():
            _walk(prop_schema, f"{cur_path}.properties.{prop_name}")
      elif key in ("default", "example"):
        continue
      elif isinstance(val, Mapping):
        _walk(val, f"{cur_path}.{key}")
      elif isinstance(val, list):
        for idx, item in enumerate(val):
          _walk(item, f"{cur_path}.{key}[{idx}]")

  _walk(schema, path)
  return findings
