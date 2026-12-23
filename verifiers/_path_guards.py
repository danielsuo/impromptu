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
from typing import Iterable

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


def mask_rust_comments_and_literals(text: str) -> str:
  """Masks Rust comments, strings, and char literals, keeping offsets/lines."""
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
        out.append(_blank_preserving_newlines(text[i:stop]))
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
      out.append(_blank_preserving_newlines(text[start:i]))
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
