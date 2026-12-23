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

import os
import pathlib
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
      if leaf in _BOUNDED_QUERY_STRUCTS or leaf in ("Edges", "EventsSince"):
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
      {k for k, v in query_aliases.items() if v == "EventsSince"}
      | {"EventsSince"}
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
    if _EVENTS_SINCE_CALL_RE.search(body) or ev_re.search(body):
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


def mask_ts(text: str) -> tuple[str, str]:
  """Returns ``(no_comments, no_comments_or_strings)`` keeping lines/offsets.

  Template-literal ``${...}`` interpolations remain unmasked in both outputs so
  forbidden calls inside templates (e.g. `` `${fetch(u)}` ``) are still caught.

  Args:
    text: Raw TypeScript source text.
  """
  n = len(text)
  nc = list(text)
  ncs = list(text)

  def blank(buf: list[str], a: int, b: int) -> None:
    for k in range(a, b):
      if buf[k] != "\n":
        buf[k] = " "

  def scan_code(i: int, stop_on_rbrace: bool) -> int:
    brace = 0
    prev_tok = ""
    while i < n:
      ch = text[i]
      if ch.isspace():
        i += 1
        continue
      if ch == "/" and i + 1 < n and text[i + 1] == "/":
        j = text.find("\n", i + 2)
        end = n if j == -1 else j
        blank(nc, i, end)
        blank(ncs, i, end)
        i = end
        continue
      if ch == "/" and i + 1 < n and text[i + 1] == "*":
        j = text.find("*/", i + 2)
        end = n if j == -1 else j + 2
        blank(nc, i, end)
        blank(ncs, i, end)
        i = end
        continue
      if ch in ("'", '"'):
        q = ch
        j = i + 1
        while j < n:
          if text[j] == "\\":
            j = min(n, j + 2)
          elif text[j] == q:
            j += 1
            break
          else:
            j += 1
        blank(ncs, i, j)
        prev_tok = "STR"
        i = j
        continue
      if ch == "`":
        i = scan_template(i)
        prev_tok = "STR"
        continue
      if ch == "/" and _can_start_ts_regex(prev_tok):
        j = i + 1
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
          blank(nc, i, j)
          blank(ncs, i, j)
          prev_tok = "RE"
          i = j
          continue
      if ch == "{":
        brace += 1
        prev_tok = "{"
        i += 1
        continue
      if ch == "}":
        if stop_on_rbrace and brace == 0:
          return i + 1
        brace = max(0, brace - 1)
        prev_tok = "}"
        i += 1
        continue
      if ch.isalnum() or ch in ("_", "$"):
        j = i + 1
        while j < n and (text[j].isalnum() or text[j] in ("_", "$")):
          j += 1
        prev_tok = text[i:j]
        i = j
        continue
      prev_tok = ch
      i += 1
    return i

  def scan_template(i: int) -> int:
    # Mask opening backtick in ncs only.
    blank(ncs, i, i + 1)
    i += 1
    while i < n:
      c = text[i]
      if c == "\\":
        end = min(n, i + 2)
        blank(ncs, i, end)
        i = end
      elif c == "`":
        blank(ncs, i, i + 1)
        return i + 1
      elif c == "$" and i + 1 < n and text[i + 1] == "{":
        blank(ncs, i, i + 2)
        i = scan_code(i + 2, stop_on_rbrace=True)
        if i > 0 and text[i - 1] == "}":
          blank(ncs, i - 1, i)
      else:
        blank(ncs, i, i + 1)
        i += 1
    return i

  scan_code(0, stop_on_rbrace=False)
  return "".join(nc), "".join(ncs)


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

_TS_FORBIDDEN_IMPORT_RE = re.compile(
    r"""(?:\bfrom\s*|\bimport\s*\(\s*|\bimport\s+)['"]"""
    r"""(@imp/core/(?:client|idb|transports(?:/[^'"]*)?)(?:\.js)?)['"]"""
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

  for pat, msg in _TS_FORBIDDEN_CODE_PATTERNS:
    for m in pat.finditer(ncs):
      emit(m.start(), msg)

  for pat, msg in _TS_BRACKET_PATTERNS:
    for m in pat.finditer(nc):
      if ncs[m.start()] == "[":
        emit(m.start(), msg)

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
#   - `[role-prompt-budget]`: enforce `<= 60` lines and `<= 800` estimated
#     tokens on versioned `agents/*/AGENT.md` role prompts.
# ---------------------------------------------------------------------------

COMMIT_BEFORE_TOPIC = "store.commit.before"
RETIRED_EDGE_WRITE_KINDS = frozenset({"reply_to"})

MAX_OSS_COMMIT_BEFORE_HOOKS = 10  # target: <= 4 pure O(1) commit gates
TARGET_OSS_COMMIT_BEFORE_HOOKS = 4

OSS_APPROVED_COMMIT_BEFORE_RS: Mapping[str, int] = types.MappingProxyType({
    "plugins/store/src/policy.rs": 1,
    "plugins/services/src/rbac.rs": 1,
    "plugins/tasks/src/dag.rs": 1,
    "plugins/flywheel/src/landing_gate.rs": 1,
    "plugins/swarm/src/lib.rs": 1,
    "plugins/swarm/src/review_gate.rs": 1,
    "plugins/swarm/src/path_locks.rs": 1,
    "plugins/swarm/src/attention_cap.rs": 1,
    "plugins/swarm/src/channel_policy.rs": 1,
    "plugins/swarm/src/goal_sync.rs": 1,
})

OSS_APPROVED_COMMIT_BEFORE_CALLBACK_RS: Mapping[str, int] = (
    types.MappingProxyType({
        "plugins/services/src/rbac.rs": 1,
        "plugins/tasks/src/tools.rs": 1,
        "plugins/flywheel/src/lib.rs": 1,
    })
)

OSS_APPROVED_COMMIT_BEFORE_SUBPROCESS_RS: Mapping[str, int] = (
    types.MappingProxyType({
        # Pre-existing optional `verify_submitted_cmd` hook in LandingGate.
        "plugins/flywheel/src/landing_gate.rs": 1,
    })
)

OSS_APPROVED_COMMIT_BEFORE_GROUPS: frozenset[tuple[str, str]] = frozenset({
    ("plugins/store/plugin.toml", "protected_writes"),
    ("plugins/services/plugin.toml", "rbac"),
    ("plugins/tasks/plugin.toml", "task_dag"),
    ("plugins/flywheel/plugin.toml", "landing_gate"),
    ("plugins/swarm/plugin.toml", "review_gate"),
    ("plugins/swarm/plugin.toml", "path_locks"),
    ("plugins/swarm/plugin.toml", "attention_cap"),
    ("plugins/swarm/plugin.toml", "channel_policy"),
    ("plugins/swarm/plugin.toml", "goal_sync"),
})

OSS_APPROVED_COMMIT_BEFORE_CALLBACK_MANIFESTS: Mapping[str, int] = (
    types.MappingProxyType({
        "plugins/services/plugin.toml": 1,
        "plugins/tasks/plugin.toml": 1,
        "plugins/flywheel/plugin.toml": 1,
        "plugins/swarm/plugin.toml": 1,
    })
)

OSS_APPROVED_COMMIT_BEFORE_CONSUMES_MANIFESTS: frozenset[str] = frozenset(
    OSS_APPROVED_COMMIT_BEFORE_CALLBACK_MANIFESTS.keys()
)

# Substrate-only untyped `Store::edge_put` definition and raw Store tool/CLI
# pass-throughs (kept until strict `GraphSchemaRegistry` flips on). Zero
# grandfathered retired `reply_to` edge writes remain in OSS.
OSS_ALLOWED_UNTYPED_PUT_EDGE_RS: Mapping[str, int] = {
    "plugins/store/src/store.rs": 1,
}
OSS_ALLOWED_UNTYPED_EDGE_PUT_RS: Mapping[str, int] = {
    "plugins/store/src/tools.rs": 2,
    "plugins/store/src/bin/store.rs": 1,
}
OSS_ALLOWED_LEGACY_EDGE_PUT_KIND_RS: Mapping[str, int] = {}
OSS_ALLOWED_LEGACY_PUT_EDGE_TS: Mapping[str, int] = {}

MAX_ROLE_PROMPT_LINES = 60
MAX_ROLE_PROMPT_TOKENS = 800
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
        "plugins",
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
        "plugins",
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
      "reply_to" in text.lower() or any(name in text for name in extra)
  )
  if not has_edge_marker and not has_writes_marker:
    return [], 0
  no_comments, no_cs = masked if masked is not None else mask_ts(text)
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

  findings: list[tuple[str, str, str]] = []
  put_edge_hits: list[tuple[int, str]] = []

  # 1. `{ PutEdge: { src, dst, kind } }` commit op literals.
  for pm in re.finditer(r"""['"]?PutEdge['"]?\s*:\s*\{""", no_comments):
    open_b = pm.end() - 1
    if no_cs[open_b] != "{":
      continue
    close_b = _find_matching(no_cs, open_b, "{", "}")
    if close_b == -1:
      continue
    # Skip TypeScript type declarations (`PutEdge: { readonly src: string; ... }`).
    body = no_comments[open_b + 1 : close_b]
    if ";" in body or re.search(r"\bsrc\s*:\s*string\b", body):
      continue
    reason = _check_ts_edge_obj(body, bad_consts)
    if reason:
      if "retired edge kind" in reason:
        put_edge_hits.append((_line_of(text, pm.start()), f"PutEdge: {reason}"))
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
  for am in re.finditer(r"""['"`]/api/edges(?:\?[^'"`]*)?['"`]""", no_comments):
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
    # Check `JSON.stringify({ ... })` or direct second-arg `{ src: ..., dst: ... }`.
    sm = re.search(r"JSON\s*\.\s*stringify\s*\(\s*\{", call_body)
    if sm:
      ob = am.end() + sm.end() - 1
      cb = _find_matching(no_cs, ob, "{", "}")
      if cb != -1:
        reason = _check_ts_edge_obj(no_comments[ob + 1 : cb], bad_consts)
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
        reason = _check_ts_edge_obj(sub, bad_consts)
        if reason:
          findings.append((
              "typed-edge-writes",
              f"{rel}:{_line_of(text, am.start())}",
              f"POST /api/edges: {reason}",
          ))
        break

  # 3. Direct `putEdge(...)` / `edge_put*(...)` calls and tool-arg objects.
  for tm in re.finditer(
      r"""['"]edge_put['"]\s*,\s*\{""", no_comments
  ):
    ob = tm.end() - 1
    if no_cs[ob] != "{":
      continue
    cb = _find_matching(no_cs, ob, "{", "}")
    if cb != -1:
      reason = _check_ts_edge_obj(no_comments[ob + 1 : cb], bad_consts)
      if reason:
        findings.append((
            "typed-edge-writes",
            f"{rel}:{_line_of(text, tm.start())}",
            f"edge_put: {reason}",
        ))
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
      reason = _check_ts_edge_kind_expr(args[2][1], bad_consts)
    else:
      for ca_s, sa_s in args:
        if ca_s.startswith("{"):
          cb = _find_matching(ca_s, 0, "{", "}")
          if cb != -1:
            reason = _check_ts_edge_obj(sa_s[1:cb], bad_consts)
        else:
          reason = _check_ts_edge_kind_expr(
              sa_s, bad_consts, retired_only=True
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
      reason = _check_ts_edge_kind_expr(elem, bad_consts, retired_only=True)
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
    if "reply_to" not in text.lower() or not _EXPORT_RETIRED_FAST_RE.search(
        text
    ):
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
      if not rel.startswith("plugins/store/"):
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
  """Collects every `TypedEdge::KIND` string registered across `plugins/*/src/**/*.rs`."""
  plugins_dir = root / "plugins"
  if not plugins_dir.is_dir():
    return set()
  consts: dict[str, str] = {}
  rs_texts: list[str] = []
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
      _, prod_str = mask_rust_prod_pair(
          fpath.read_text(encoding="utf-8", errors="ignore")
      )
      rs_texts.append(prod_str)
      for cm in _RS_CONST_STR_RE.finditer(prod_str):
        val = cm.group(3) if cm.group(3) is not None else (cm.group(4) or "")
        consts[cm.group(1)] = val
  kinds: set[str] = set()
  impl_re = re.compile(
      r"\bimpl\s+(?:[\w:]+::)?TypedEdge\s+for\s+[A-Za-z_][A-Za-z0-9_]*\s*\{([^}]*)\}",
      re.S,
  )
  kind_re = re.compile(r"\bconst\s+KIND\s*:\s*&\s*'static\s+str\s*=\s*([^;]+);")
  for prod_str in rs_texts:
    for im in impl_re.finditer(prod_str):
      km = kind_re.search(im.group(1))
      if not km:
        continue
      rhs = km.group(1).strip()
      lit = _decode_rust_str_literal(rhs)
      if lit is not None:
        kinds.add(lit)
      else:
        tail = rhs.split("::")[-1].strip()
        if tail in consts:
          kinds.add(consts[tail])
  return kinds


def scan_ts_canonical_edge_kind_parity(
    root: pathlib.Path,
    *,
    check_rust_parity: bool = True,
) -> list[tuple[str, str, str]]:
  """Verifies `ui/core/idb.ts` locks `PutEdge.kind` to closed `CanonicalWriteEdgeKind` matching Rust."""
  idb_path = root / "ui" / "core" / "idb.ts"
  if not idb_path.is_file():
    return []
  rel = "ui/core/idb.ts"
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
  """Enforces ``agents/*/AGENT.md`` line & token budgets (Axiom 5).

  Returns:
    ``(findings, max_swarm_role_lines, max_swarm_role_tokens)``.
  """
  findings: list[tuple[str, str, str]] = []
  max_obs_lines = 0
  max_obs_tokens = 0
  agents_dir = root / "agents"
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
    line_cap, tok_cap = (
        override if override is not None else (max_lines, max_tokens)
    )
    if override is None:
      max_obs_lines = max(max_obs_lines, nlines)
      max_obs_tokens = max(max_obs_tokens, ntokens)
    if nlines > line_cap:
      findings.append((
          "role-prompt-budget",
          rel,
          (
              f"role prompt has {nlines} lines, exceeding budget <= {line_cap}"
              " lines (Axiom 5: keep role prompts judgment-only and move"
              " procedures into on-demand skills)"
          ),
      ))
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
