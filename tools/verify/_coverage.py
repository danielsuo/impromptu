#!/usr/bin/env python3
"""Unified OSS coverage, surface-completeness, assurance, and ratchet engine.

Invoked by `tools/verify/coverage.sh`. Uses only the Python 3.11+ standard
library so the declarative `--surface` and `--assurance` checks run in under
two seconds with zero compilation inside `tools/verify/doctor.sh` and CI.

Workspace crates are discovered dynamically from root `Cargo.toml` so directory
consolidations (for example `state/*` or `agent/*`) require zero edits here.
"""

from __future__ import annotations

import argparse
from concurrent import futures
from concurrent.futures import process as futures_process
import dataclasses
import datetime
import fnmatch
import json
import math
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tomllib
from typing import Any

Path = pathlib.Path

SCHEMA_VERSION = 1
DEFAULT_TARGET_PCT = 100.0
DEFAULT_RATCHET_REL = "tools/verify/coverage_ratchet.toml"
WAIVER_CHANGE_ENV = "IMPROMPTU_COVERAGE_RATCHET_CHANGE"
WAIVER_REASON_ENV = "IMPROMPTU_COVERAGE_RATCHET_REASON"
WAIVER_TOKEN = "[ratchet-waiver]"

# OSS top-level roots scanned for plugin/package manifests and UI directories
# when a package directory is excluded from Cargo workspace members.
_OSS_PKG_ROOTS = ("packages", "state", "agent", "clients")
_SKIP_DIRS = frozenset({
    ".git",
    ".jj",
    "target",
    "node_modules",
    "__pycache__",
    "dist",
    "mutants.out",
})
_UI_SRC_SKIP_DIRS = _SKIP_DIRS | frozenset({
    "tests",
    "scripts",
    "skills",
    "src",
    "fixtures",
})

# Direct-Store query/read op verbs invoked over `/api/v1/*`.
_STORE_OPS = frozenset({
    "read",
    "try_read_table",
    "tagged_page",
    "incoming_tree",
    "incoming_trees",
    "events_page",
    "active_nodes_page",
    "table_revs",
})

# Non-CDP Rust tests in clients/web/tests that actually drive headless Chrome.
_RUST_CDP_TEST_NAMES = frozenset({
    "view_spec_and_frame_test.rs",
    "plugin_disable_modularity_test.rs",
    "workspace_3win_test.rs",
    "channels_layout_test.rs",
})

# Untrusted-input parser, protocol, and boundary signals for fuzz/mutant audits.
_BOUNDARY_FILE_NAMES = frozenset({
    "protocol.rs",
    "parser.rs",
    "archive.rs",
    "auth.rs",
    "mcp_bridge.rs",
})
_BOUNDARY_DEPS: tuple[tuple[str, str], ...] = (
    ("toml", "toml"),
    ("yaml", "serde_yaml"),
    ("json5", "json5"),
    ("http_server", "axum"),
    ("http_client", "reqwest"),
    ("markdown", "pulldown-cmark"),
    ("js_engine", "boa_engine"),
    ("compression", "flate2"),
    ("image_decode", "image"),
    ("websocket", "tokio-tungstenite"),
    ("shell_lex", "shlex"),
    ("sqlite", "rusqlite"),
    ("postgres", "tokio-postgres"),
)

# Canonical UI variant matrix: 2 viewports x 2 themes x 5 state fixtures = 20.
_VIEWPORT_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    ("1440x900", re.compile(r"\b1440\b.{0,40}\b900\b", re.DOTALL)),
    ("390x844", re.compile(r"\b390\b.{0,40}\b844\b", re.DOTALL)),
)
_THEME_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    (
        "dark",
        re.compile(
            r"""(?:data-scheme['"]?\s*[,=:]\s*['"]dark['"]|"""
            r"""data-theme['"]?\s*[,=:]\s*['"]terminal-one-dark['"]|"""
            r"""['"]terminal-one-dark['"]\s*,\s*['"]dark['"]|"""
            r"""\b(?:theme|scheme)\s*[:=]\s*['"]dark['"])"""
        ),
    ),
    (
        "light",
        re.compile(
            r"""(?:data-scheme['"]?\s*[,=:]\s*['"]light['"]|"""
            r"""data-theme['"]?\s*[,=:]\s*['"]warm-paper['"]|"""
            r"""['"]warm-paper['"]\s*,\s*['"]light['"]|"""
            r"""\b(?:theme|scheme)\s*[:=]\s*['"]light['"])"""
        ),
    ),
)
_STATE_FIXTURE_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    (
        "zero_provider",
        re.compile(
            r"(?:zero[-_]provider|0[-_]provider|no[-_]providers?|providers\s*:\s*\[\s*\])",
            re.IGNORECASE,
        ),
    ),
    (
        "multi_provider_quota",
        re.compile(
            r"(?:multi[-_]provider|quota_snapshots|/api/quota/summary|effective_bucket_key)",
            re.IGNORECASE,
        ),
    ),
    (
        "active_sessions_approvals",
        re.compile(
            r"(?:active[-_]sessions|approval|brief/actions|decision[-_]card|elicitation)",
            re.IGNORECASE,
        ),
    ),
    (
        "error",
        re.compile(
            r"(?:\bstatus\s*:\s*50[023]\b|\berror[-_]state\b|\berror[-_]boundary\b|"
            r"\bE_[A-Z0-9_]{2,}\b|\bnetwork[-_]error\b)"
        ),
    ),
    (
        "offline",
        re.compile(
            r"""(?:\bsetOffline\b|\bemulateNetworkConditions\b|"""
            r"""\boffline\s*:\s*true\b|\boutbox\b|['"]offline['"])"""
        ),
    ),
)

_PROTOCOL_CRATE_NAMES = frozenset({
    "impromptu_acp",
    "impromptu_claude",
    "impromptu_codex",
    "impromptu_gemini",
    "impromptu_mcp",
})

_TS_COMMENT_RE = re.compile(
    r"""("[^"\\]*(?:\\.[^"\\]*)*"|'[^'\\]*(?:\\.[^'\\]*)*'|`[^`\\]*(?:\\.[^`\\]*)*`)|"""
    r"""//[^\n]*|/\*[^*]*(?:\*(?!/)[^*]*)*\*/"""
)
_RS_COMMENT_RE = re.compile(
    r"""(r#*"[\s\S]*?"#*|"(?:[^"\\]|\\.)*")|//[^\n]*|/\*[^*]*(?:\*(?!/)[^*]*)*\*/"""
)
_TAG_BOUND_CHARS = frozenset("abcdefghijklmnopqrstuvwxyz0123456789-")
_IDX_IMP_TAG_RE = re.compile(r"imp-[a-z0-9-]+")
_IDX_QUOTED_RE = re.compile(r"""['"`]([a-z][a-z0-9_.-]{1,80})['"`]""")
_IDX_API_RE = re.compile(r"""/api/[A-Za-z0-9_./:${}()[\]-]+""")
_IDX_PAGE_KV_RE = re.compile(
    r"""(?:view|page|viewId|pageId|data-view|data-page)\s*[:=]\s*['"]?([a-z0-9_-]+)"""
)
_IDX_FILE_STEM_RE = re.compile(r"/([A-Za-z0-9_.-]+)\.(?:ts|js)\b")
_API_CONCAT_RE = re.compile(
    r"""(['"])(/api[^'"]*)\1\s*\+\s*(['"])(/[^'"]*)\3"""
)
_API_LIT_RE = re.compile(
    r"""(['"`])((?:\$\{[^}]+\})?/api/[A-Za-z0-9_./:${}()[\]?&=#%-]*)\1"""
)
_DISPATCH_CALL_RE = re.compile(
    r"""\b(?:dispatch[A-Za-z0-9_]*Command|run[A-Za-z0-9_]*AgentCommand)"""
    r"""\s*(?:<(?:[^<>]|<[^<>]*>)*>)?\s*\("""
)
_OP_FIELD_RE = re.compile(r"""\bop\s*:\s*['"]([a-z][a-z0-9_.-]*)['"]""")
_OP_POS_RE = re.compile(r"""['"]([a-z][a-z0-9_-]*\.[a-z0-9_.-]+)['"]""")
_OP_CONST_RE = re.compile(
    r"""\bconst\s+(OP_[A-Z0-9_]+)\s*=\s*['"]([a-z][a-z0-9_-]*\.[a-z0-9_.-]+)['"]"""
)
_REGISTER_PAGE_RE = re.compile(
    r"""\bregisterPage\s*\(\s*(?:['"]([a-z0-9_.-]+)['"]|\{\s*id\s*:\s*['"]([a-z0-9_.-]+)['"])"""
)
_INV_TAG_RE = re.compile(r"\[(INV-[A-Z0-9-]+)\]")
_TEST_ATTR_RE = re.compile(r"#\[\s*(?:tokio::)?test\b")


@dataclasses.dataclass(frozen=True)
class CrateInfo:
  name: str
  rel: str
  role: str  # "lib", "cli", or "test_support"
  has_lib: bool
  has_bin: bool
  features: frozenset[str]
  deps: frozenset[str]


def _pct(covered: int, total: int) -> float | None:
  if total <= 0:
    return None
  return round((covered / total) * 100.0, 2)


def _floor_pct(val: float) -> float:
  return math.floor(val * 100.0 + 1e-9) / 100.0


def _metric(covered: int, total: int) -> dict[str, Any]:
  return {
      "covered": int(covered),
      "total": int(total),
      "pct": _pct(covered, total),
  }


def _read_text(path: Path) -> str:
  try:
    return path.read_text(encoding="utf-8", errors="replace")
  except OSError:
    return ""


def _read_many(paths: list[Path]) -> dict[Path, str]:
  if not paths:
    return {}
  if len(paths) <= 8:
    return {p: _read_text(p) for p in paths}
  workers = min(8, max(2, os.cpu_count() or 4))
  with futures.ThreadPoolExecutor(max_workers=workers) as pool:
    texts = list(pool.map(_read_text, paths))
  return dict(zip(paths, texts))


def _has_bounded(txt: str, needle: str, bad: frozenset[str]) -> bool:
  """Fast Boyer-Moore substring check with character-class boundaries."""
  nlen = len(needle)
  tlen = len(txt)
  pos = txt.find(needle)
  while pos != -1:
    end = pos + nlen
    if (pos == 0 or txt[pos - 1] not in bad) and (
        end == tlen or txt[end] not in bad
    ):
      return True
    pos = txt.find(needle, pos + 1)
  return False


def _strip_ts_comments(src: str) -> str:
  if "//" not in src and "/*" not in src:
    return src
  return _TS_COMMENT_RE.sub(r"\1", src)


def _strip_rs_comments(src: str) -> str:
  if "//" not in src and "/*" not in src:
    return src
  return _RS_COMMENT_RE.sub(r"\1", src)


def _count_code_lines(src: str, lang: str) -> int:
  stripped = (
      _strip_ts_comments(src) if lang == "ts" else _strip_rs_comments(src)
  )
  return sum(1 for ln in stripped.splitlines() if ln.strip())


def _is_excluded(rel: str, excludes: list[str]) -> bool:
  for pat in excludes:
    norm = pat.strip().strip("/")
    if not norm:
      continue
    if rel == norm or fnmatch.fnmatchcase(rel, norm):
      return True
  return False


def discover_workspace_crates(root: Path) -> list[CrateInfo]:
  """Discover workspace member crates dynamically from root Cargo.toml."""
  manifest = root / "Cargo.toml"
  if not manifest.is_file():
    return []
  data = tomllib.loads(manifest.read_text(encoding="utf-8"))
  ws = data.get("workspace")
  if not isinstance(ws, dict):
    return []
  members = [str(m) for m in ws.get("members") or [] if isinstance(m, str)]
  excludes = [str(e) for e in ws.get("exclude") or [] if isinstance(e, str)]

  cand_dirs: dict[str, Path] = {}
  for pat in members:
    norm = pat.strip().strip("/")
    if not norm:
      continue
    if any(ch in norm for ch in "*?["):
      for matched in sorted(root.glob(norm)):
        if matched.is_dir():
          rel = matched.relative_to(root).as_posix()
          if not _is_excluded(rel, excludes):
            cand_dirs[rel] = matched
    else:
      matched = root / norm
      if matched.is_dir() and not _is_excluded(norm, excludes):
        cand_dirs[norm] = matched

  crates: list[CrateInfo] = []
  for rel in sorted(cand_dirs):
    cdir = cand_dirs[rel]
    ctoml = cdir / "Cargo.toml"
    if not ctoml.is_file():
      continue
    cdata = tomllib.loads(ctoml.read_text(encoding="utf-8"))
    pkg = cdata.get("package")
    if not isinstance(pkg, dict) or not pkg.get("name"):
      continue
    name = str(pkg["name"])
    has_lib = "lib" in cdata or (cdir / "src" / "lib.rs").is_file()
    has_bin = (
        bool(cdata.get("bin"))
        or (cdir / "src" / "main.rs").is_file()
        or (cdir / "src" / "bin").is_dir()
    )
    feats_raw = cdata.get("features")
    feats = (
        frozenset(str(k) for k in feats_raw.keys())
        if isinstance(feats_raw, dict)
        else frozenset()
    )
    deps_raw = cdata.get("dependencies")
    deps = (
        frozenset(str(k) for k in deps_raw.keys())
        if isinstance(deps_raw, dict)
        else frozenset()
    )
    if "/tests/" in f"/{rel}/":
      role = "test_support"
    elif rel == "imp" or name == "impromptu":
      role = "cli"
    else:
      role = "lib"
    crates.append(
        CrateInfo(
            name=name,
            rel=rel,
            role=role,
            has_lib=has_lib,
            has_bin=has_bin,
            features=feats,
            deps=deps,
        )
    )
  return crates


def discover_package_dirs(root: Path, crates: list[CrateInfo]) -> list[Path]:
  """Return all OSS crate/package directories (including non-Cargo packages)."""
  seen: dict[str, Path] = {}
  for c in crates:
    seen[c.rel] = root / c.rel
  for top in _OSS_PKG_ROOTS:
    tdir = root / top
    if not tdir.is_dir():
      continue
    if (tdir / "plugin.toml").is_file() or (tdir / "package.toml").is_file():
      seen[top] = tdir
    for entry in sorted(os.scandir(tdir), key=lambda e: e.name):
      if entry.is_dir(follow_symlinks=False) and entry.name not in _SKIP_DIRS:
        rel = f"{top}/{entry.name}"
        seen[rel] = Path(entry.path)
  return [seen[k] for k in sorted(seen)]


def discover_ui_roots(root: Path, pkg_dirs: list[Path]) -> list[Path]:
  """Return `clients/web` and every `<pkg>/ui` directory."""
  roots: dict[str, Path] = {}
  web = root / "clients" / "web"
  if web.is_dir():
    roots["clients/web"] = web
  for pdir in pkg_dirs:
    uidir = pdir / "ui"
    if uidir.is_dir():
      rel = uidir.relative_to(root).as_posix()
      if not rel.startswith("clients/web/"):
        roots[rel] = uidir
  return [roots[k] for k in sorted(roots)]


def _is_rust_prod_src(rel_in_crate: str) -> bool:
  if not rel_in_crate.startswith("src/") or not rel_in_crate.endswith(".rs"):
    return False
  parts = rel_in_crate.split("/")
  if "tests" in parts[1:-1]:
    return False
  base = parts[-1]
  return base != "tests.rs" and not base.endswith(("_test.rs", "_tests.rs"))


_RS_FN_IDENT_RE = re.compile(r"\bfn\s+[A-Za-z_][A-Za-z0-9_]*")


def _has_rust_fn_def(src: str) -> bool:
  """Return True if Rust source defines at least one function with a body."""
  if "fn" not in src:
    return False
  cleaned = _RS_COMMENT_RE.sub(lambda m: '""' if m.group(1) else " ", src)
  n = len(cleaned)
  for m in _RS_FN_IDENT_RE.finditer(cleaned):
    i = m.end()
    while i < n:
      ch = cleaned[i]
      if ch == "(":
        end = _find_matching(cleaned, i, "(", ")")
        i = end + 1 if end >= 0 else n
      elif ch == "[":
        end = _find_matching(cleaned, i, "[", "]")
        i = end + 1 if end >= 0 else n
      elif ch == "{":
        return True
      elif ch == ";":
        break
      else:
        i += 1
  return False


def _resolve_repo_rel(raw_path: str, root: Path, root_real: Path) -> str | None:
  """Resolve a raw path to a POSIX path relative to root, or None."""
  p = Path(raw_path)
  if not p.is_absolute():
    p = root / p
  norm = Path(os.path.normpath(str(p)))
  for base in (root, root_real):
    try:
      return norm.relative_to(base).as_posix()
    except ValueError:
      pass
  try:
    resolved = norm.resolve()
  except OSError:
    return None
  for base in (root_real, root):
    try:
      return resolved.relative_to(base).as_posix()
    except ValueError:
      pass
  return None


def _empty_rust_counts() -> dict[str, list[int]]:
  return {
      "lines": [0, 0],
      "functions": [0, 0],
      "regions": [0, 0],
      "branches": [0, 0],
  }


def _add_llvm_summary(
    acc: dict[str, list[int]], summary: dict[str, Any]
) -> None:
  for key in ("lines", "functions", "regions", "branches"):
    entry = summary.get(key)
    if isinstance(entry, dict):
      acc[key][0] += int(entry.get("covered", 0) or 0)
      acc[key][1] += int(entry.get("count", 0) or 0)


def _finalize_rust_counts(acc: dict[str, list[int]]) -> dict[str, Any]:
  return {k: _metric(v[0], v[1]) for k, v in acc.items()}


def parse_llvm_cov_json(
    llvm_json_path: Path,
    root: Path,
    crates: list[CrateInfo],
    *,
    want_lib: bool,
    want_cli: bool,
) -> tuple[
    dict[str, Any] | None, dict[str, Any] | None, dict[str, dict[str, Any]]
]:
  """Parse `llvm-cov export --summary-only` JSON into Library and CLI reports."""
  payload = json.loads(llvm_json_path.read_text(encoding="utf-8"))
  data_list = payload.get("data")
  if not isinstance(data_list, list) or not data_list:
    raise ValueError(
        f"invalid llvm-cov JSON (missing data[]): {llvm_json_path}"
    )

  root_real = root.resolve()
  # Sort longest crate prefix first so nested crates (e.g. clients/web/manifest)
  # match before their parent (clients/web).
  by_prefix = sorted(crates, key=lambda c: len(c.rel), reverse=True)

  per_file: dict[str, dict[str, list[int]]] = {}
  file_owner: dict[str, CrateInfo] = {}

  for block in data_list:
    if not isinstance(block, dict):
      continue
    for fentry in block.get("files") or []:
      if not isinstance(fentry, dict):
        continue
      fname = fentry.get("filename")
      summary = fentry.get("summary")
      if not isinstance(fname, str) or not isinstance(summary, dict):
        continue
      rel = _resolve_repo_rel(fname, root, root_real)
      if rel is None:
        continue
      owner: CrateInfo | None = None
      for c in by_prefix:
        prefix = f"{c.rel}/"
        if rel.startswith(prefix):
          owner = c
          break
      if owner is None or owner.role == "test_support":
        continue
      rel_in_crate = rel[len(owner.rel) + 1 :]
      if not _is_rust_prod_src(rel_in_crate):
        continue
      cur = per_file.get(rel)
      if cur is None:
        cur = _empty_rust_counts()
        _add_llvm_summary(cur, summary)
        per_file[rel] = cur
        file_owner[rel] = owner
      else:
        for key in ("lines", "functions", "regions", "branches"):
          entry = summary.get(key)
          if isinstance(entry, dict):
            cur[key][0] = max(cur[key][0], int(entry.get("covered", 0) or 0))
            cur[key][1] = max(cur[key][1], int(entry.get("count", 0) or 0))

  # Include any workspace crate production .rs file missing from llvm-cov
  # as an uninstrumented 0-line-covered file entry (tracked separately so we
  # keep exact LLVM counts while flagging uninstrumented files).
  uninstrumented_by_crate: dict[str, list[str]] = {c.name: [] for c in crates}
  for c in crates:
    if c.role == "test_support":
      continue
    src_dir = root / c.rel / "src"
    if not src_dir.is_dir():
      continue
    for dp, dns, fns in os.walk(src_dir):
      dns[:] = sorted(d for d in dns if d not in _SKIP_DIRS and d != "tests")
      for fn in sorted(fns):
        if not fn.endswith(".rs"):
          continue
        rel = Path(dp, fn).relative_to(root).as_posix()
        rel_in_crate = rel[len(c.rel) + 1 :]
        if _is_rust_prod_src(rel_in_crate) and rel not in per_file:
          # Skip declaration-only files (pure mod/use/type barrels); rustc emits
          # no coverage map for files without executable function bodies.
          if _has_rust_fn_def(_read_text(Path(dp, fn))):
            uninstrumented_by_crate[c.name].append(rel)

  file_cov_map: dict[str, dict[str, Any]] = {}
  for rel, counts in sorted(per_file.items()):
    file_cov_map[rel] = {
        "crate": file_owner[rel].name,
        "role": file_owner[rel].role,
        **_finalize_rust_counts(counts),
    }

  def _build_role_report(role: str) -> dict[str, Any]:
    agg = _empty_rust_counts()
    crate_rows: list[dict[str, Any]] = []
    role_crates = [c for c in crates if c.role == role]
    per_crate_acc = {c.name: _empty_rust_counts() for c in role_crates}
    per_crate_files = {c.name: 0 for c in role_crates}
    for rel, counts in per_file.items():
      owner = file_owner[rel]
      if owner.role != role:
        continue
      per_crate_files[owner.name] += 1
      for key in ("lines", "functions", "regions", "branches"):
        per_crate_acc[owner.name][key][0] += counts[key][0]
        per_crate_acc[owner.name][key][1] += counts[key][1]
        agg[key][0] += counts[key][0]
        agg[key][1] += counts[key][1]
    for c in sorted(role_crates, key=lambda x: x.name):
      fin = _finalize_rust_counts(per_crate_acc[c.name])
      crate_rows.append({
          "crate": c.name,
          "path": c.rel,
          "instrumented_files": per_crate_files[c.name],
          "uninstrumented_files": len(uninstrumented_by_crate[c.name]),
          **fin,
      })
    fin_agg = _finalize_rust_counts(agg)
    uninst: list[str] = []
    for c in role_crates:
      uninst.extend(uninstrumented_by_crate[c.name])
    uninst.sort()
    return {
        "measured": True,
        "crate_count": len(role_crates),
        "instrumented_files": sum(per_crate_files.values()),
        "uninstrumented_files": uninst,
        "branch_mode": (
            "llvm-branch" if agg["branches"][1] > 0 else "regions-only-stable"
        ),
        **fin_agg,
        "crates": crate_rows,
    }

  lib_report = _build_role_report("lib") if want_lib else None
  cli_report = _build_role_report("cli") if want_cli else None
  return lib_report, cli_report, file_cov_map


def _discover_ui_source_files(root: Path, ui_roots: list[Path]) -> list[Path]:
  """Return sorted production UI TypeScript source files."""
  files: list[Path] = []
  for uroot in ui_roots:
    for dp, dns, fns in os.walk(uroot):
      dns[:] = sorted(d for d in dns if d not in _UI_SRC_SKIP_DIRS)
      for fn in sorted(fns):
        if (
            fn.endswith(".ts")
            and not fn.endswith(".d.ts")
            and not fn.endswith(".test.ts")
        ):
          files.append(Path(dp, fn))
  return sorted(files, key=lambda p: p.relative_to(root).as_posix())


def _map_ui_lcov_path(rel: str, src_set: set[str]) -> tuple[str, bool] | None:
  """Map an LCOV repo-relative path to `(canonical_ts_rel, is_direct_ts)`."""
  if rel in src_set:
    return rel, True
  if not rel.endswith((".js", ".mjs")):
    return None
  parts = rel.split("/")
  if "dist" not in parts:
    return None
  idx = len(parts) - 1 - parts[::-1].index("dist")
  stem_parts = parts[:idx] + parts[idx + 1 :]
  cand = "/".join(stem_parts)
  cand_ts = re.sub(r"\.m?js$", ".ts", cand)
  if cand_ts in src_set:
    return cand_ts, False
  # Also handle `clients/web/dist/<name>.js` -> `clients/web/<sub>/<name>.ts`.
  if rel.startswith("clients/web/dist/"):
    tail = re.sub(r"\.m?js$", ".ts", rel[len("clients/web/dist/") :])
    for sub in ("shell", "core", "components", "theme"):
      alt = f"clients/web/{sub}/{tail}"
      if alt in src_set:
        return alt, False
  return None


def parse_ui_lcov(
    lcov_path: Path,
    root: Path,
    ui_roots: list[Path],
) -> tuple[dict[str, Any], dict[str, dict[str, Any]]]:
  """Parse Node V8 `--test-reporter=lcov` output into UI TS/JS coverage."""
  src_paths = _discover_ui_source_files(root, ui_roots)
  src_rels = [p.relative_to(root).as_posix() for p in src_paths]
  src_set = set(src_rels)
  root_real = root.resolve()

  raw_records: dict[str, dict[str, Any]] = {}
  cur_sf: str | None = None
  cur_da: dict[str, int] = {}
  cur_fn: list[tuple[str, str]] = []
  cur_fnda_raw: list[tuple[str, int]] = []
  cur_brda: dict[str, int] = {}
  cur_sum: dict[str, int] = {}

  def _flush() -> None:
    nonlocal cur_sf, cur_da, cur_fn, cur_fnda_raw, cur_brda, cur_sum
    if cur_sf is None:
      return
    rel = _resolve_repo_rel(cur_sf, root, root_real)
    if rel is not None:
      rec = raw_records.get(rel)
      if rec is None:
        rec = {"da": {}, "fnda": {}, "brda": {}, "sum": {}}
        raw_records[rel] = rec
      for k, v in cur_da.items():
        rec["da"][k] = max(rec["da"].get(k, 0), v)
      # Key FNDA entries by (line, name, same_line_occ) when FN: aligns so
      # distinct same-named functions are never collapsed while repeated SF:
      # records still merge cleanly.
      fn_aligned = len(cur_fn) == len(cur_fnda_raw) and all(
          fn_name == fnda_name
          for (_, fn_name), (fnda_name, _) in zip(cur_fn, cur_fnda_raw)
      )
      occ: dict[tuple[str, str], int] = {}
      for idx, (fname, hits) in enumerate(cur_fnda_raw):
        fline = cur_fn[idx][0] if fn_aligned else ""
        n_occ = occ.get((fline, fname), 0)
        occ[(fline, fname)] = n_occ + 1
        fkey = f"{fline}:{fname}:{n_occ}"
        rec["fnda"][fkey] = max(rec["fnda"].get(fkey, 0), hits)
      for k, v in cur_brda.items():
        rec["brda"][k] = max(rec["brda"].get(k, 0), v)
      for k, v in cur_sum.items():
        rec["sum"][k] = max(rec["sum"].get(k, 0), v)
    cur_sf = None
    cur_da = {}
    cur_fn = []
    cur_fnda_raw = []
    cur_brda = {}
    cur_sum = {}

  for raw_line in lcov_path.read_text(
      encoding="utf-8", errors="replace"
  ).splitlines():
    line = raw_line.strip()
    if not line:
      continue
    if line.startswith("SF:"):
      _flush()
      cur_sf = line[3:].strip()
    elif line == "end_of_record":
      _flush()
    elif cur_sf is None:
      continue
    elif line.startswith("DA:"):
      parts = line[3:].split(",")
      if len(parts) >= 2 and parts[1].isdigit():
        cur_da[parts[0]] = max(cur_da.get(parts[0], 0), int(parts[1]))
    elif line.startswith("FN:"):
      parts = line[3:].split(",", 1)
      if len(parts) == 2 and parts[0].isdigit():
        cur_fn.append((parts[0], parts[1]))
    elif line.startswith("FNDA:"):
      parts = line[5:].split(",", 1)
      if len(parts) == 2 and parts[0].isdigit():
        cur_fnda_raw.append((parts[1], int(parts[0])))
    elif line.startswith("BRDA:"):
      parts = line[5:].split(",")
      if len(parts) >= 4:
        key = ",".join(parts[:3])
        hits = int(parts[3]) if parts[3].isdigit() else 0
        cur_brda[key] = max(cur_brda.get(key, 0), hits)
    else:
      for tag in ("LF", "LH", "FNF", "FNH", "BRF", "BRH"):
        if line.startswith(f"{tag}:"):
          val = line[len(tag) + 1 :].strip()
          if val.isdigit():
            cur_sum[tag] = int(val)
          break
  _flush()

  def _rec_counts(rec: dict[str, Any]) -> tuple[int, int, int, int, int, int]:
    s = rec["sum"]
    if rec["da"]:
      lf = len(rec["da"])
      lh = sum(1 for v in rec["da"].values() if v > 0)
    else:
      lf, lh = s.get("LF", 0), s.get("LH", 0)
    if rec["fnda"]:
      fnf = max(len(rec["fnda"]), s.get("FNF", 0))
      fnh = sum(1 for v in rec["fnda"].values() if v > 0)
    else:
      fnf, fnh = s.get("FNF", 0), s.get("FNH", 0)
    if rec["brda"]:
      brf = len(rec["brda"])
      brh = sum(1 for v in rec["brda"].values() if v > 0)
    else:
      brf, brh = s.get("BRF", 0), s.get("BRH", 0)
    return lh, lf, fnh, fnf, brh, brf

  # Map each LCOV record to its canonical `.ts` source file without
  # double-counting when one test imports `.ts` and another imports `dist/*.js`.
  direct_ts: dict[str, tuple[int, int, int, int, int, int]] = {}
  dist_js: dict[str, tuple[int, int, int, int, int, int]] = {}
  for rel, rec in sorted(raw_records.items()):
    mapped = _map_ui_lcov_path(rel, src_set)
    if mapped is None:
      continue
    canon, is_ts = mapped
    counts = _rec_counts(rec)
    if is_ts:
      direct_ts[canon] = counts
    else:
      prev = dist_js.get(canon)
      if prev is None or counts[0] > prev[0]:
        dist_js[canon] = counts

  chosen: dict[str, tuple[tuple[int, int, int, int, int, int], str]] = {}
  for canon in sorted(set(direct_ts) | set(dist_js)):
    if canon in direct_ts and canon in dist_js:
      ts_c = direct_ts[canon]
      js_c = dist_js[canon]
      # Prefer direct unminified .ts unless dist/.js covered strictly more
      # functions (e.g. .ts was only imported for a helper while dist/.js
      # ran the full module suite).
      if js_c[2] > ts_c[2]:
        chosen[canon] = (js_c, "dist_js")
      else:
        chosen[canon] = (ts_c, "ts")
    elif canon in direct_ts:
      chosen[canon] = (direct_ts[canon], "ts")
    else:
      chosen[canon] = (dist_js[canon], "dist_js")

  tot_lh = tot_lf = tot_fnh = tot_fnf = tot_brh = tot_brf = 0
  covered_files = 0
  file_cov_map: dict[str, dict[str, Any]] = {}
  per_group: dict[str, list[int]] = {}
  for canon, (c, origin) in sorted(chosen.items()):
    lh, lf, fnh, fnf, brh, brf = c
    tot_lh += lh
    tot_lf += lf
    tot_fnh += fnh
    tot_fnf += fnf
    tot_brh += brh
    tot_brf += brf
    if lh > 0:
      covered_files += 1
    file_cov_map[canon] = {
        "origin": origin,
        "lines": _metric(lh, lf),
        "functions": _metric(fnh, fnf),
        "branches": _metric(brh, brf),
    }
    grp = (
        "clients/web"
        if canon.startswith("clients/web/")
        else "/".join(canon.split("/")[:2])
    )
    g = per_group.setdefault(grp, [0, 0, 0, 0, 0, 0, 0, 0])
    g[0] += lh
    g[1] += lf
    g[2] += fnh
    g[3] += fnf
    g[4] += brh
    g[5] += brf
    if lh > 0:
      g[6] += 1

  unloaded_rels = [r for r in src_rels if r not in chosen]
  for r in src_rels:
    grp = (
        "clients/web"
        if r.startswith("clients/web/")
        else "/".join(r.split("/")[:2])
    )
    g = per_group.setdefault(grp, [0, 0, 0, 0, 0, 0, 0, 0])
    g[7] += 1

  unloaded_texts = _read_many([root / r for r in unloaded_rels])
  unloaded_loc = 0
  for r in unloaded_rels:
    loc = _count_code_lines(unloaded_texts[root / r], "ts")
    unloaded_loc += loc
    file_cov_map[r] = {
        "origin": "unloaded",
        "lines": _metric(0, loc),
        "functions": _metric(0, 0),
        "branches": _metric(0, 0),
    }

  groups = [
      {
          "group": grp,
          "files": _metric(v[6], v[7]),
          "lines": _metric(v[0], v[1]),
          "functions": _metric(v[2], v[3]),
          "branches": _metric(v[4], v[5]),
      }
      for grp, v in sorted(per_group.items())
  ]

  report = {
      "measured": True,
      "files": {
          "covered": covered_files,
          "loaded": len(chosen),
          "total": len(src_rels),
          "pct": _pct(covered_files, len(src_rels)),
      },
      "lines": _metric(tot_lh, tot_lf),
      "functions": _metric(tot_fnh, tot_fnf),
      "branches": _metric(tot_brh, tot_brf),
      "all_files_lines": _metric(tot_lh, tot_lf + unloaded_loc),
      "direct_ts_files": sum(1 for _, o in chosen.values() if o == "ts"),
      "dist_js_files": sum(1 for _, o in chosen.values() if o == "dist_js"),
      "unloaded_files": unloaded_rels,
      "groups": groups,
  }
  return report, file_cov_map


def _to_kebab(ident: str) -> str:
  s1 = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1-\2", ident)
  s2 = re.sub(r"([a-z0-9])([A-Z])", r"\1-\2", s1)
  return s2.replace("_", "-").lower()


def _find_matching(src: str, open_idx: int, open_ch: str, close_ch: str) -> int:
  """Find the matching closing delimiter index, skipping string literals."""
  depth = 0
  i = open_idx
  n = len(src)
  in_str = False
  while i < n:
    ch = src[i]
    if in_str:
      if ch == "\\" and i + 1 < n:
        i += 2
        continue
      if ch == '"':
        in_str = False
    else:
      if ch == '"':
        in_str = True
      elif ch == open_ch:
        depth += 1
      elif ch == close_ch:
        depth -= 1
        if depth == 0:
          return i
    i += 1
  return -1


def _unwrap_rust_type(raw: str) -> tuple[str, bool]:
  """Return `(base_ident, is_optional)` stripping Option/Box/path prefixes."""
  t = raw.strip()
  is_opt = False
  while True:
    m = re.fullmatch(r"(Option|Box)\s*<\s*(.+)\s*>", t)
    if not m:
      break
    if m.group(1) == "Option":
      is_opt = True
    t = m.group(2).strip()
  return t.split("::")[-1].strip(), is_opt


def _parse_cli_subcommands(root: Path) -> list[dict[str, Any]]:
  """Enumerate reachable CLI subcommands from `imp/src/` clap Subcommand enums."""
  imp_src = root / "imp" / "src"
  if not imp_src.is_dir():
    return []
  rs_paths: list[Path] = []
  cli_dir = imp_src / "cli"
  if cli_dir.is_dir():
    for dp, dns, fns in os.walk(cli_dir):
      dns[:] = sorted(d for d in dns if d not in _SKIP_DIRS)
      for fn in sorted(fns):
        if fn.endswith(".rs"):
          rs_paths.append(Path(dp, fn))
  for entry in sorted(os.scandir(imp_src), key=lambda e: e.name):
    if entry.is_file() and entry.name.endswith(".rs"):
      rs_paths.append(Path(entry.path))

  texts = _read_many(rs_paths)
  enums: dict[str, list[dict[str, Any]]] = {}
  struct_sub: dict[str, tuple[str, bool]] = {}
  struct_flatten: dict[str, list[str]] = {}

  derive_enum_re = re.compile(
      r"#\[\s*derive\s*\([^)]*\bSubcommand\b[^)]*\)\s*\]"
      r"(?:\s*#\[[^\]]*\])*\s*(?:pub(?:\([^)]*\))?\s+)?enum\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{"
  )
  struct_re = re.compile(
      r"(?:pub(?:\([^)]*\))?\s+)?struct\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{"
  )
  sub_field_re = re.compile(
      r"#\[\s*command\s*\(\s*subcommand\s*\)\s*\]"
      r"(?:\s*#\[[^\]]*\])*\s*(?:pub(?:\([^)]*\))?\s+)?[A-Za-z_][A-Za-z0-9_]*\s*:\s*([^,}]+)"
  )
  flatten_field_re = re.compile(
      r"#\[\s*command\s*\(\s*flatten\s*\)\s*\]"
      r"(?:\s*#\[[^\]]*\])*\s*(?:pub(?:\([^)]*\))?\s+)?[A-Za-z_][A-Za-z0-9_]*\s*:\s*([^,}]+)"
  )

  for path, raw in texts.items():
    if (
        "Subcommand" not in raw
        and "subcommand" not in raw
        and "flatten" not in raw
    ):
      continue
    src = _strip_rs_comments(raw)
    rel = path.relative_to(root).as_posix()

    for sm in struct_re.finditer(src):
      sname = sm.group(1)
      open_i = sm.end() - 1
      close_i = _find_matching(src, open_i, "{", "}")
      if close_i < 0:
        continue
      body = src[open_i + 1 : close_i]
      fm = sub_field_re.search(body)
      if fm:
        struct_sub[sname] = _unwrap_rust_type(fm.group(1))
      flats = [
          _unwrap_rust_type(flm.group(1))[0]
          for flm in flatten_field_re.finditer(body)
      ]
      if flats:
        struct_flatten[sname] = flats

    for em in derive_enum_re.finditer(src):
      ename = em.group(1)
      open_i = em.end() - 1
      close_i = _find_matching(src, open_i, "{", "}")
      if close_i < 0:
        continue
      body = src[open_i + 1 : close_i]
      variants: dict[str, dict[str, Any]] = {}
      i = 0
      n = len(body)
      while i < n:
        while i < n and body[i] in " \t\r\n,":
          i += 1
        if i >= n:
          break
        attrs: list[str] = []
        while i + 1 < n and body[i : i + 2] == "#[":
          end_a = _find_matching(body, i + 1, "[", "]")
          if end_a < 0:
            break
          attrs.append(body[i : end_a + 1])
          i = end_a + 1
          while i < n and body[i] in " \t\r\n":
            i += 1
        vm = re.match(r"([A-Za-z_][A-Za-z0-9_]*)", body[i:])
        if not vm:
          break
        vname = vm.group(1)
        i += vm.end()
        while i < n and body[i] in " \t\r\n":
          i += 1
        payload_kind = "unit"
        payload_text = ""
        if i < n and body[i] == "(":
          end_p = _find_matching(body, i, "(", ")")
          if end_p < 0:
            break
          payload_kind = "tuple"
          payload_text = body[i + 1 : end_p].strip()
          i = end_p + 1
        elif i < n and body[i] == "{":
          end_b = _find_matching(body, i, "{", "}")
          if end_b < 0:
            break
          payload_kind = "struct"
          payload_text = body[i + 1 : end_b]
          i = end_b + 1

        attr_blob = " ".join(attrs)
        if re.search(r"\bexternal_subcommand\b", attr_blob):
          continue
        if (
            payload_kind == "tuple"
            and _unwrap_rust_type(payload_text)[0] == "DisabledCommandArgs"
        ):
          if vname in variants:
            continue
          is_disabled_stub = True
        else:
          is_disabled_stub = False

        nm = re.search(r'\bname\s*=\s*"([^"]+)"', attr_blob)
        cli_name = nm.group(1) if nm else _to_kebab(vname)
        hidden = bool(re.search(r"\bhide\s*=\s*true\b", attr_blob))
        inline_sub: tuple[str, bool] | None = None
        tuple_ty: str | None = None
        if payload_kind == "struct":
          fm = sub_field_re.search(payload_text)
          if fm:
            inline_sub = _unwrap_rust_type(fm.group(1))
        elif payload_kind == "tuple" and payload_text:
          tuple_ty = _unwrap_rust_type(payload_text)[0]

        prev = variants.get(vname)
        if prev is not None and not prev["disabled_stub"] and is_disabled_stub:
          continue
        variants[vname] = {
            "enum": ename,
            "variant": vname,
            "cli_name": cli_name,
            "hidden": hidden,
            "source": rel,
            "inline_sub": inline_sub,
            "tuple_ty": tuple_ty,
            "disabled_stub": is_disabled_stub,
        }
      enums[ename] = list(variants.values())

  root_enum = (
      "EngineCommand"
      if "EngineCommand" in enums
      else (sorted(enums.keys())[0] if enums else "")
  )
  if not root_enum:
    return []

  out: list[dict[str, Any]] = []
  seen_ids: set[str] = set()

  def _resolve_struct_sub(
      sname: str, seen: frozenset[str] = frozenset()
  ) -> tuple[str, bool] | None:
    if sname in seen:
      return None
    if sname in struct_sub:
      return struct_sub[sname]
    for fl in struct_flatten.get(sname, ()):
      found = _resolve_struct_sub(fl, seen | {sname})
      if found is not None:
        return found
    return None

  def _walk(
      ename: str,
      prefix: tuple[str, ...],
      parent_hidden: bool,
      stack: frozenset[str],
  ) -> None:
    if ename in stack or ename not in enums:
      return
    next_stack = stack | {ename}
    for v in enums[ename]:
      tokens = prefix + (v["cli_name"],)
      hidden = parent_hidden or v["hidden"]
      child: tuple[str, bool] | None = v["inline_sub"]
      if child is None and v["tuple_ty"]:
        tty = v["tuple_ty"]
        if tty in enums:
          child = (tty, False)
        else:
          child = _resolve_struct_sub(tty)

      # Do not re-expand full subtrees under a hidden compatibility shim
      # (e.g. `imp serve state` already mirrors public `imp state`).
      expand_child = (
          child is not None
          and child[0] in enums
          and not (parent_hidden and len(prefix) >= 1 and prefix[0] == "serve")
      )
      is_invocable = (not expand_child) or (child is not None and child[1])
      cmd_id = "imp " + " ".join(tokens)
      if is_invocable and cmd_id not in seen_ids:
        seen_ids.add(cmd_id)
        out.append({
            "id": cmd_id,
            "tokens": list(tokens),
            "enum": v["enum"],
            "variant": v["variant"],
            "hidden": hidden,
            "source": v["source"],
        })
      if expand_child and child is not None:
        _walk(child[0], tokens, hidden, next_stack)

  _walk(root_enum, (), False, frozenset())
  out.sort(key=lambda x: x["id"])
  return out


def _extract_cfg_test_blocks(src: str) -> str:
  """Return concatenated `#[cfg(test)]` items/blocks from a Rust source file."""
  if "#[cfg(test)]" not in src:
    return ""
  cleaned = _strip_rs_comments(src)
  blocks: list[str] = []
  n = len(cleaned)
  pos = 0
  while True:
    idx = cleaned.find("#[cfg(test)]", pos)
    if idx < 0:
      break
    i = idx + len("#[cfg(test)]")
    while i < n:
      ch = cleaned[i]
      if ch == "[":
        end = _find_matching(cleaned, i, "[", "]")
        i = end + 1 if end >= 0 else n
      elif ch == "(":
        end = _find_matching(cleaned, i, "(", ")")
        i = end + 1 if end >= 0 else n
      elif ch == ";":
        blocks.append(cleaned[idx : i + 1])
        pos = i + 1
        break
      elif ch == "{":
        end = _find_matching(cleaned, i, "{", "}")
        stop = end + 1 if end >= 0 else n
        blocks.append(cleaned[idx:stop])
        pos = stop
        break
      else:
        i += 1
    else:
      break
  return "\n".join(blocks)


def _match_cli_subcommands(
    root: Path,
    commands: list[dict[str, Any]],
) -> dict[str, Any]:
  """Match parsed CLI subcommands against Rust and shell test suites."""
  test_paths: list[Path] = []
  imp_tests = root / "imp" / "tests"
  if imp_tests.is_dir():
    for dp, dns, fns in os.walk(imp_tests):
      dns[:] = sorted(d for d in dns if d not in _SKIP_DIRS)
      for fn in sorted(fns):
        if fn.endswith(".rs"):
          test_paths.append(Path(dp, fn))

  inline_paths: list[Path] = []
  imp_src = root / "imp" / "src"
  if imp_src.is_dir():
    for dp, dns, fns in os.walk(imp_src):
      dns[:] = sorted(d for d in dns if d not in _SKIP_DIRS)
      for fn in sorted(fns):
        if fn.endswith(".rs"):
          inline_paths.append(Path(dp, fn))

  shell_paths: list[Path] = []
  vdir = root / "tools" / "verify"
  if vdir.is_dir():
    for entry in sorted(os.scandir(vdir), key=lambda e: e.name):
      if (
          entry.is_file()
          and entry.name.endswith(".sh")
          and (
              entry.name == "test.sh"
              or entry.name.startswith(("test_", "verify_"))
          )
          and entry.name not in ("coverage.sh", "test_coverage.sh")
      ):
        shell_paths.append(Path(entry.path))

  all_texts = _read_many(test_paths + inline_paths + shell_paths)
  corpus: list[tuple[str, str, str]] = []  # (rel, kind, text)
  for p in test_paths:
    corpus.append((
        p.relative_to(root).as_posix(),
        "integration",
        _strip_rs_comments(all_texts[p]),
    ))
  for p in inline_paths:
    rel_in_imp = p.relative_to(root / "imp").as_posix()
    if not _is_rust_prod_src(rel_in_imp):
      blk = _strip_rs_comments(all_texts[p])
    else:
      blk = _extract_cfg_test_blocks(all_texts[p])
    if blk:
      corpus.append((p.relative_to(root).as_posix(), "unit", blk))
  for p in shell_paths:
    corpus.append((p.relative_to(root).as_posix(), "shell", all_texts[p]))

  items: list[dict[str, Any]] = []
  for cmd in commands:
    tokens: list[str] = cmd["tokens"]
    enum_pat = re.compile(
        rf"\b{re.escape(cmd['enum'])}::{re.escape(cmd['variant'])}\b"
    )
    if len(tokens) == 1:
      t0 = re.escape(tokens[0])
      rs_pat = re.compile(
          rf'(?:\.arg\s*\(\s*"{t0}"\s*\)|'
          rf'\.args\s*\(\s*&?\s*\[[^\]]{{0,120}}"{t0}"|'
          rf'try_parse_from\s*\(\s*&?\s*\[[^\]]{{0,120}}"{t0}"|'
          rf'\[\s*"imp"\s*,\s*"{t0}"|'
          rf'run_imp[a-z0-9_]*\s*\([^)]{{0,120}}"{t0}")'
      )
      sh_pat = re.compile(rf'(?:run_imp_cli|IMP_BIN\}}"|"imp")\s+{t0}(?:\s|$)')
    else:
      seq = r"[\s\S]{0,160}?".join(rf'"{re.escape(t)}"' for t in tokens)
      rs_pat = re.compile(seq)
      sh_seq = r"\s+".join(re.escape(t) for t in tokens)
      sh_pat = re.compile(
          rf'(?:run_imp_cli|IMP_BIN\}}"|\bimp)\s+{sh_seq}(?:\s|$)'
      )

    enum_needle = f"{cmd['enum']}::{cmd['variant']}"
    quoted_tokens = [f'"{t}"' for t in tokens]
    unit_hits: list[str] = []
    integ_hits: list[str] = []
    for rel, kind, txt in corpus:
      if kind == "shell":
        if all(t in txt for t in tokens) and sh_pat.search(txt):
          integ_hits.append(rel)
      else:
        hit = enum_needle in txt and bool(enum_pat.search(txt))
        if not hit and all(qt in txt for qt in quoted_tokens):
          hit = bool(rs_pat.search(txt))
        if hit:
          if kind == "unit":
            unit_hits.append(rel)
          else:
            integ_hits.append(rel)

    items.append({
        "id": cmd["id"],
        "hidden": cmd["hidden"],
        "source": cmd["source"],
        "covered": bool(unit_hits or integ_hits),
        "unit_tests": unit_hits,
        "integration_tests": integ_hits,
    })

  public = [x for x in items if not x["hidden"]]
  hidden = [x for x in items if x["hidden"]]
  pub_cov = sum(1 for x in public if x["covered"])
  hid_cov = sum(1 for x in hidden if x["covered"])
  pub_uncov = [x["id"] for x in public if not x["covered"]]
  hid_uncov = [x["id"] for x in hidden if not x["covered"]]
  return {
      "covered": pub_cov,
      "total": len(public),
      "uncovered_count": len(pub_uncov),
      "pct": _pct(pub_cov, len(public)),
      "uncovered": pub_uncov,
      "hidden": {
          "covered": hid_cov,
          "total": len(hidden),
          "uncovered_count": len(hid_uncov),
          "pct": _pct(hid_cov, len(hidden)),
          "uncovered": hid_uncov,
      },
      "items": items,
  }


def _discover_ui_manifests(root: Path, pkg_dirs: list[Path]) -> list[Path]:
  """Return sorted plugin.toml manifests across OSS package directories."""
  found: dict[str, Path] = {}
  for pdir in pkg_dirs:
    pt = pdir / "plugin.toml"
    if pt.is_file():
      found[pt.relative_to(root).as_posix()] = pt
    upt = pdir / "ui" / "plugin.toml"
    if upt.is_file():
      found[upt.relative_to(root).as_posix()] = upt
    pkgt = pdir / "package.toml"
    if pkgt.is_file():
      try:
        d = tomllib.loads(pkgt.read_text(encoding="utf-8"))
      except (OSError, tomllib.TOMLDecodeError):
        continue
      slots = d.get("slots")
      if isinstance(slots, dict) and isinstance(slots.get("ui"), dict):
        mrel = slots["ui"].get("manifest")
        if isinstance(mrel, str) and mrel:
          mp = (pdir / mrel).resolve()
          try:
            rel = mp.relative_to(root.resolve()).as_posix()
          except ValueError:
            continue
          if mp.is_file():
            found[rel] = root / rel
  return [found[k] for k in sorted(found)]


def _normalize_api_path(raw: str) -> str | None:
  """Normalize a `/api/...` literal or template path into canonical form."""
  # Drop leading `${base}` interpolation and query/hash suffix.
  s = re.sub(r"^\$\{[^}]+\}", "", raw.strip())
  if not s.startswith("/api/"):
    return None
  # Strip query/fragment before normalizing params.
  s = re.split(r"[?#]", s, maxsplit=1)[0]
  # Replace `${...}` template expressions (incl. nested parens) with `:param`.
  out: list[str] = []
  i = 0
  n = len(s)
  while i < n:
    if s[i : i + 2] == "${":
      depth = 1
      j = i + 2
      while j < n and depth > 0:
        if s[j] == "{":
          depth += 1
        elif s[j] == "}":
          depth -= 1
        j += 1
      if depth != 0:
        return None
      out.append(":param")
      i = j
    else:
      out.append(s[i])
      i += 1
  norm = "".join(out)
  # Ignore bare prefix constants ending in `/` (e.g. `/api/tasks/`, `/api/v1/`)
  # and bare `/api/v1` prefix, as well as malformed segments.
  if norm.endswith("/") or norm in ("/api", "/api/v1"):
    return None
  if not re.fullmatch(
      r"/api/(?:[A-Za-z0-9_.-]+|:param)(?:/(?:[A-Za-z0-9_.-]+|:param))*", norm
  ):
    return None
  return norm


def _extract_ui_rpc_actions(
    root: Path,
    ui_src_texts: dict[Path, str],
) -> tuple[list[dict[str, Any]], list[tuple[str, str]]]:
  """Extract UI->backend HTTP/SSE routes, command RPC ops, and Store ops."""
  actions: dict[str, dict[str, Any]] = {}
  registered_pages: list[tuple[str, str]] = []

  def _add(aid: str, kind: str, target: str, rel: str, alias: str = "") -> None:
    rec = actions.get(aid)
    if rec is None:
      rec = {
          "id": aid,
          "kind": kind,
          "target": target,
          "sources": set(),
          "aliases": set(),
      }
      actions[aid] = rec
    rec["sources"].add(rel)
    if alias:
      rec["aliases"].add(alias)

  for path, raw in sorted(ui_src_texts.items(), key=lambda kv: kv[0]):
    if (
        "/api" not in raw
        and "Command" not in raw
        and "op:" not in raw
        and "op :" not in raw
        and "OP_" not in raw
        and "registerPage" not in raw
    ):
      continue
    rel = path.relative_to(root).as_posix()
    src = _strip_ts_comments(raw)
    has_api = "/api" in src
    if has_api and ("'/api'" in src or '"/api"' in src):
      src = _API_CONCAT_RE.sub(lambda m: f"'{m.group(2)}{m.group(4)}'", src)

    if rel.startswith("clients/web/") and "registerPage" in src:
      for pm in _REGISTER_PAGE_RE.finditer(src):
        pid = pm.group(1) or pm.group(2)
        if pid:
          registered_pages.append((pid, rel))

    if has_api:
      for ln in src.splitlines():
        if "/api/" not in ln:
          continue
        for am in _API_LIT_RE.finditer(ln):
          norm = _normalize_api_path(am.group(2))
          if norm:
            _add(f"http:{norm}", "http", norm, rel)

    op_consts: dict[str, str] = {}
    if "OP_" in src:
      for cm in _OP_CONST_RE.finditer(src):
        op_consts[cm.group(1)] = cm.group(2)
        _add(
            f"cmd:{cm.group(2)}", "command", cm.group(2), rel, alias=cm.group(1)
        )

    if "Command" in src and ("dispatch" in src or "AgentCommand" in src):
      for dm in _DISPATCH_CALL_RE.finditer(src):
        open_i = dm.end() - 1
        close_i = _find_matching(src, open_i, "(", ")")
        snippet = (
            src[open_i + 1 : close_i]
            if close_i > 0
            else src[open_i + 1 : open_i + 300]
        )
        if len(snippet) > 800:
          snippet = snippet[:800]
        found_field = False
        for om in _OP_FIELD_RE.finditer(snippet):
          op = om.group(1)
          if "." in op:
            _add(f"cmd:{op}", "command", op, rel)
            found_field = True
        if not found_field:
          # Positional command op before the first `{` payload object.
          head = snippet.split("{", 1)[0]
          for pm in _OP_POS_RE.finditer(head):
            _add(f"cmd:{pm.group(1)}", "command", pm.group(1), rel)
        for cname, cval in op_consts.items():
          if cname in snippet and re.search(
              rf"\b{re.escape(cname)}\b", snippet
          ):
            _add(f"cmd:{cval}", "command", cval, rel, alias=cname)

    if "op:" in src or "op :" in src:
      for om in _OP_FIELD_RE.finditer(src):
        op = om.group(1)
        if op in _STORE_OPS:
          _add(f"store:{op}", "store_op", op, rel)

  result = [
      {
          "id": r["id"],
          "kind": r["kind"],
          "target": r["target"],
          "sources": sorted(r["sources"]),
          "aliases": sorted(r["aliases"]),
      }
      for r in sorted(actions.values(), key=lambda x: x["id"])
  ]
  return result, registered_pages


def _collect_ui_test_corpus(
    root: Path,
    ui_roots: list[Path],
) -> tuple[list[tuple[str, str]], list[tuple[str, str]]]:
  """Return `(unit_tests, cdp_tests)` as `(rel_path, comment_stripped_text)`."""
  unit_paths: list[Path] = []
  cdp_paths: list[Path] = []
  for uroot in ui_roots:
    for dp, dns, fns in os.walk(uroot):
      dns[:] = sorted(d for d in dns if d not in _SKIP_DIRS and d != "src")
      for fn in sorted(fns):
        if not fn.endswith(".test.ts"):
          continue
        p = Path(dp, fn)
        if (
            "_cdp" in fn
            or fn.endswith("cdp.test.ts")
            or fn == "theme_chrome.test.ts"
        ):
          cdp_paths.append(p)
        else:
          unit_paths.append(p)
  web_tests = root / "clients" / "web" / "tests"
  if web_tests.is_dir():
    for entry in sorted(os.scandir(web_tests), key=lambda e: e.name):
      if not entry.is_file() or not entry.name.endswith("_test.rs"):
        continue
      p = Path(entry.path)
      if "_cdp_" in entry.name or entry.name in _RUST_CDP_TEST_NAMES:
        cdp_paths.append(p)
      else:
        unit_paths.append(p)

  texts = _read_many(unit_paths + cdp_paths)

  def _prep(paths: list[Path]) -> list[tuple[str, str]]:
    out: list[tuple[str, str]] = []
    for p in sorted(paths):
      rel = p.relative_to(root).as_posix()
      raw = texts[p]
      cleaned = (
          _strip_rs_comments(raw)
          if rel.endswith(".rs")
          else _strip_ts_comments(raw)
      )
      if "/api" in cleaned and ("'/api'" in cleaned or '"/api"' in cleaned):
        cleaned = _API_CONCAT_RE.sub(
            lambda m: f"'{m.group(2)}{m.group(4)}'", cleaned
        )
      out.append((rel, cleaned))
    return out

  return _prep(unit_paths), _prep(cdp_paths)


def _summarize_surface_items(items: list[dict[str, Any]]) -> dict[str, Any]:
  total = len(items)
  covered = sum(1 for x in items if x["covered"])
  unit_cov = sum(1 for x in items if x["unit_tests"])
  cdp_cov = sum(1 for x in items if x["cdp_tests"])
  uncov = [x["id"] for x in items if not x["covered"]]
  unit_only = [x["id"] for x in items if x["unit_tests"] and not x["cdp_tests"]]
  return {
      "covered": covered,
      "total": total,
      "uncovered_count": len(uncov),
      "pct": _pct(covered, total),
      "unit_covered": unit_cov,
      "unit_pct": _pct(unit_cov, total),
      "cdp_covered": cdp_cov,
      "cdp_pct": _pct(cdp_cov, total),
      "uncovered": uncov,
      "unit_only_count": len(unit_only),
      "items": items,
  }


def _api_match_pattern(norm_path: str) -> re.Pattern[str]:
  segs = norm_path.lstrip("/").split("/")
  parts: list[str] = []
  for seg in segs:
    if seg == ":param":
      parts.append(r"""(?:\$\{[^}]+\}|[^/'"`?\s]+)""")
    else:
      parts.append(re.escape(seg))
  return re.compile("/" + "/".join(parts) + r"""(?=$|['"`/?#\s])""")


_IDX_OP_ALIAS_RE = re.compile(r"OP_[A-Z0-9_]+")
_ERR_CODE_RE = re.compile(r"\bE_[A-Z0-9_]{2,}\b")


def _classify_cdp_variants(txt: str) -> tuple[list[str], list[str], list[str]]:
  """Return matched viewport, theme, and state-fixture tags for a CDP test."""
  vps: set[str] = set()
  if "1440" in txt and "900" in txt:
    pos = txt.find("1440")
    while pos != -1:
      if "900" in txt[pos : pos + 48]:
        vps.add("1440x900")
        break
      pos = txt.find("1440", pos + 4)
  if "390" in txt and "844" in txt:
    pos = txt.find("390")
    while pos != -1:
      if "844" in txt[pos : pos + 48]:
        vps.add("390x844")
        break
      pos = txt.find("390", pos + 3)
  ths: set[str] = set()
  if "dark" in txt and (
      'data-scheme="dark"' in txt
      or "data-scheme='dark'" in txt
      or "'data-scheme', 'dark'" in txt
      or "'terminal-one-dark', 'dark'" in txt
      or 'data-theme="terminal-one-dark"' in txt
      or "scheme: 'dark'" in txt
      or "theme: 'dark'" in txt
      or ("data-scheme" in txt and _THEME_PATTERNS[0][1].search(txt))
  ):
    ths.add("dark")
  if ("light" in txt or "warm-paper" in txt) and (
      'data-scheme="light"' in txt
      or "data-scheme='light'" in txt
      or "'data-scheme', 'light'" in txt
      or "'warm-paper', 'light'" in txt
      or 'data-theme="warm-paper"' in txt
      or "scheme: 'light'" in txt
      or "theme: 'light'" in txt
      or ("data-scheme" in txt and _THEME_PATTERNS[1][1].search(txt))
  ):
    ths.add("light")
  low = txt.lower()
  sts: set[str] = set()
  if any(
      s in low
      for s in (
          "zero-provider",
          "zero_provider",
          "0-provider",
          "0_provider",
          "no-provider",
          "no_provider",
          "providers: []",
          "providers:[]",
      )
  ):
    sts.add("zero_provider")
  if any(
      s in low
      for s in (
          "multi-provider",
          "multi_provider",
          "quota_snapshots",
          "/api/quota/summary",
          "effective_bucket_key",
      )
  ):
    sts.add("multi_provider_quota")
  if any(
      s in low
      for s in (
          "active-sessions",
          "active_sessions",
          "approval",
          "brief/actions",
          "decision-card",
          "decision_card",
          "elicitation",
      )
  ):
    sts.add("active_sessions_approvals")
  if any(
      s in txt
      for s in (
          "status: 500",
          "status: 502",
          "status: 503",
          "error-state",
          "error_state",
          "error-boundary",
          "error_boundary",
          "network-error",
          "network_error",
      )
  ) or ("E_" in txt and _ERR_CODE_RE.search(txt)):
    sts.add("error")
  if any(
      s in txt
      for s in (
          "setOffline",
          "emulateNetworkConditions",
          "offline: true",
          "'offline'",
          '"offline"',
          "outbox",
      )
  ):
    sts.add("offline")
  return sorted(vps), sorted(ths), sorted(sts)


def _worker_cli_surface(root: Path) -> dict[str, Any]:
  return _match_cli_subcommands(root, _parse_cli_subcommands(root))


def _worker_rpc_chunk(
    args: tuple[str, list[str]],
) -> tuple[list[dict[str, Any]], list[tuple[str, str]]]:
  root = Path(args[0])
  paths = [root / r for r in args[1]]
  texts = {p: _read_text(p) for p in paths}
  return _extract_ui_rpc_actions(root, texts)


def _worker_prep_test_chunk(
    args: tuple[str, list[str], str, list[str], list[str], bool],
) -> list[tuple[Any, ...]]:
  """Strip comments and extract inverted-index tokens for a test chunk."""
  root_str, rels, dotted_pat, wanted_list, extra_tags, want_dims = args
  root = Path(root_str)
  wanted = set(wanted_list)
  dotted_re = re.compile(dotted_pat) if dotted_pat else None
  out = []
  for rel in rels:
    raw = _read_text(root / rel)
    txt = (
        _strip_rs_comments(raw)
        if rel.endswith(".rs")
        else _strip_ts_comments(raw)
    )
    if "/api" in txt and ("'/api'" in txt or '"/api"' in txt):
      txt = _API_CONCAT_RE.sub(lambda m: f"'{m.group(2)}{m.group(4)}'", txt)
    tag_set = set(_IDX_IMP_TAG_RE.findall(txt)) if "imp-" in txt else set()
    for et in extra_tags:
      if _has_bounded(txt, et, _TAG_BOUND_CHARS):
        tag_set.add(et)
    quoted = sorted(set(_IDX_QUOTED_RE.findall(txt)))
    dotted = (
        sorted({d for d in dotted_re.findall(txt) if d in wanted})
        if dotted_re is not None
        else []
    )
    pages = sorted(set(_IDX_PAGE_KV_RE.findall(txt)))
    stems = sorted(set(_IDX_FILE_STEM_RE.findall(txt)))
    apis = sorted(set(_IDX_API_RE.findall(txt))) if "/api/" in txt else []
    op_aliases = (
        sorted(set(_IDX_OP_ALIAS_RE.findall(txt))) if "OP_" in txt else []
    )
    dims = (
        _classify_cdp_variants(txt)
        if (want_dims and rel.endswith(".ts"))
        else None
    )
    out.append((
        rel,
        sorted(tag_set),
        quoted,
        dotted,
        pages,
        stems,
        apis,
        op_aliases,
        dims,
    ))
  return out


def _list_ui_test_paths(
    root: Path, ui_roots: list[Path]
) -> tuple[list[str], list[str]]:
  """Return sorted repo-relative `(unit_tests, cdp_tests)` paths."""
  unit_rels: list[str] = []
  cdp_rels: list[str] = []
  for uroot in ui_roots:
    for dp, dns, fns in os.walk(uroot):
      dns[:] = sorted(d for d in dns if d not in _SKIP_DIRS and d != "src")
      for fn in sorted(fns):
        if not fn.endswith(".test.ts"):
          continue
        rel = Path(dp, fn).relative_to(root).as_posix()
        if (
            "_cdp" in fn
            or fn.endswith("cdp.test.ts")
            or fn == "theme_chrome.test.ts"
        ):
          cdp_rels.append(rel)
        else:
          unit_rels.append(rel)
  web_tests = root / "clients" / "web" / "tests"
  if web_tests.is_dir():
    for entry in sorted(os.scandir(web_tests), key=lambda e: e.name):
      if not entry.is_file() or not entry.name.endswith("_test.rs"):
        continue
      rel = Path(entry.path).relative_to(root).as_posix()
      if "_cdp_" in entry.name or entry.name in _RUST_CDP_TEST_NAMES:
        cdp_rels.append(rel)
      else:
        unit_rels.append(rel)
  return sorted(unit_rels), sorted(cdp_rels)


def analyze_surface(
    root: Path,
    crates: list[CrateInfo],
    pkg_dirs: list[Path],
    ui_roots: list[Path],
    *,
    want_cdp_dims: bool = False,
) -> tuple[
    dict[str, Any],
    dict[str, Any],
    dict[str, tuple[set[str], set[str], set[str]]],
]:
  """Compute CLI subcommand and UI declarative surface/action coverage."""
  _ = crates
  unit_rels, cdp_rels = _list_ui_test_paths(root, ui_roots)

  # 1. Registered UI views / routes (pages, blocks, declarative views).
  view_defs: dict[str, dict[str, Any]] = {}
  for mpath in _discover_ui_manifests(root, pkg_dirs):
    mrel = mpath.relative_to(root).as_posix()
    try:
      data = tomllib.loads(mpath.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
      continue
    ui = data.get("ui")
    if not isinstance(ui, dict):
      continue
    for pg in ui.get("pages") or []:
      if not isinstance(pg, dict) or not pg.get("id"):
        continue
      pid = str(pg["id"])
      vid = f"page:{pid}"
      entry = str(pg.get("entry") or pg.get("frame_entry") or "")
      view_defs[vid] = {
          "id": vid,
          "kind": "page",
          "name": pid,
          "widget": str(pg.get("widget") or ""),
          "entry": entry,
          "source": mrel,
      }
    for blk in ui.get("blocks") or []:
      if not isinstance(blk, dict) or not blk.get("kind"):
        continue
      bkind = str(blk["kind"])
      vid = f"block:{bkind}"
      reps = blk.get("representations") or []
      entry = ""
      if isinstance(reps, list) and reps and isinstance(reps[0], dict):
        entry = str(reps[0].get("entry") or "")
      view_defs[vid] = {
          "id": vid,
          "kind": "block",
          "name": bkind,
          "widget": "",
          "entry": entry,
          "source": mrel,
      }
    for vw in ui.get("views") or []:
      if not isinstance(vw, dict) or not vw.get("id"):
        continue
      vwid = str(vw["id"])
      vid = f"view:{vwid}"
      view_defs[vid] = {
          "id": vid,
          "kind": "view",
          "name": vwid,
          "widget": "",
          "entry": str(vw.get("spec_ref") or ""),
          "source": mrel,
      }
  # Build a single-pass inverted index over the UI test corpus in parallel
  # with CLI and UI-RPC extraction (string-safe comment stripping, <2s wall).
  wanted_dotted: set[str] = set()
  for vd in view_defs.values():
    if vd["kind"] == "block":
      wanted_dotted.add(vd["name"])
    elif vd["kind"] == "page":
      if vd["widget"]:
        wanted_dotted.add(vd["widget"])
      wanted_dotted.add(f"workbench.view.{vd['name']}")
    elif vd["entry"]:
      wanted_dotted.add(Path(vd["entry"]).name)
  dotted_prefixes = sorted(
      {w.split(".", 1)[0] for w in wanted_dotted if "." in w}
  )
  dotted_pat = ""
  if dotted_prefixes:
    joined_pfx = "|".join(re.escape(p) for p in dotted_prefixes)
    dotted_pat = rf"(?:{joined_pfx})\.[a-z0-9_.-]+"
  # Pre-read Web Component declarations so non-`imp-` tags are indexed in the
  # same worker pass without shipping raw file texts back across IPC.
  cem_path = root / "clients" / "web" / "dist" / "custom-elements.json"
  comp_defs: dict[str, str] = {}
  if cem_path.is_file():
    cem = json.loads(cem_path.read_text(encoding="utf-8"))
    for mod in cem.get("modules") or []:
      if not isinstance(mod, dict):
        continue
      mpath_str = str(mod.get("path") or "")
      for decl in mod.get("declarations") or []:
        if isinstance(decl, dict) and decl.get("tagName"):
          comp_defs[str(decl["tagName"])] = mpath_str
  extra_tags = sorted(t for t in comp_defs if not t.startswith("imp-"))

  wanted_list = sorted(wanted_dotted)
  u_chunks = [unit_rels[i::2] for i in range(2) if unit_rels[i::2]]
  c_chunks = [cdp_rels[i::2] for i in range(2) if cdp_rels[i::2]]
  chunk_args = [
      (str(root), ch, dotted_pat, wanted_list, extra_tags, False)
      for ch in u_chunks
  ] + [
      (str(root), ch, dotted_pat, wanted_list, extra_tags, want_cdp_dims)
      for ch in c_chunks
  ]
  ui_src_rels = [
      p.relative_to(root).as_posix()
      for p in _discover_ui_source_files(root, ui_roots)
  ]
  rpc_chunks = [
      (str(root), ui_src_rels[i::2]) for i in range(2) if ui_src_rels[i::2]
  ]

  prepped_rows: list[Any] = []
  rpc_parts: list[tuple[list[dict[str, Any]], list[tuple[str, str]]]] = []
  used_pool = False
  if (
      (len(unit_rels) + len(cdp_rels)) >= 32
      and (os.cpu_count() or 1) >= 2
      and bool(sys.executable)
  ):
    try:
      with futures.ProcessPoolExecutor(
          max_workers=min(7, os.cpu_count() or 2)
      ) as pool:
        f_cli = pool.submit(_worker_cli_surface, root)
        f_rpcs = [pool.submit(_worker_rpc_chunk, rc) for rc in rpc_chunks]
        f_chunks = [
            pool.submit(_worker_prep_test_chunk, ca) for ca in chunk_args
        ]
        cli_sub = f_cli.result()
        rpc_parts = [fr.result() for fr in f_rpcs]
        for fc in f_chunks:
          prepped_rows.extend(fc.result())
      used_pool = True
    except (OSError, PermissionError, futures_process.BrokenProcessPool):
      prepped_rows = []
      rpc_parts = []
  if not used_pool:
    cli_sub = _worker_cli_surface(root)
    rpc_parts = [_worker_rpc_chunk(rc) for rc in rpc_chunks]
    for ca in chunk_args:
      prepped_rows.extend(_worker_prep_test_chunk(ca))

  merged_rpcs: dict[str, dict[str, Any]] = {}
  reg_pages: list[tuple[str, str]] = []
  for part_rpcs, part_pages in rpc_parts:
    reg_pages.extend(part_pages)
    for r in part_rpcs:
      cur = merged_rpcs.get(r["id"])
      if cur is None:
        merged_rpcs[r["id"]] = {
            "id": r["id"],
            "kind": r["kind"],
            "target": r["target"],
            "sources": set(r["sources"]),
            "aliases": set(r["aliases"]),
        }
      else:
        cur["sources"].update(r["sources"])
        cur["aliases"].update(r["aliases"])
  rpc_defs = [
      {
          "id": r["id"],
          "kind": r["kind"],
          "target": r["target"],
          "sources": sorted(r["sources"]),
          "aliases": sorted(r["aliases"]),
      }
      for r in sorted(merged_rpcs.values(), key=lambda x: x["id"])
  ]

  for pid, srel in sorted(reg_pages):
    vid = f"page:{pid}"
    if vid not in view_defs:
      view_defs[vid] = {
          "id": vid,
          "kind": "page",
          "name": pid,
          "widget": "",
          "entry": "",
          "source": srel,
      }

  unit_set = set(unit_rels)
  prepped_rows.sort(key=lambda r: r[0])

  def _assemble_index(rows: list[Any]) -> dict[str, Any]:
    tags: dict[str, list[str]] = {}
    quoted: dict[str, list[str]] = {}
    dotted: dict[str, list[str]] = {}
    pages: dict[str, list[str]] = {}
    stems: dict[str, list[str]] = {}
    aliases: dict[str, list[str]] = {}
    api_exact: dict[str, list[str]] = {}
    api_by_file: list[tuple[str, str]] = []
    for (
        rel,
        r_tags,
        r_quoted,
        r_dotted,
        r_pages,
        r_stems,
        found_apis,
        r_aliases,
        _,
    ) in rows:
      for t in r_tags:
        tags.setdefault(t, []).append(rel)
      for q in r_quoted:
        quoted.setdefault(q, []).append(rel)
      for d in r_dotted:
        dotted.setdefault(d, []).append(rel)
      for pg in r_pages:
        pages.setdefault(pg, []).append(rel)
      for st in r_stems:
        stems.setdefault(st, []).append(rel)
      for al in r_aliases:
        aliases.setdefault(al, []).append(rel)
      if found_apis:
        seen_pfx: set[str] = set()
        for ap in found_apis:
          clean = ap.rstrip("/")
          seen_pfx.add(clean)
          parts = clean.split("/")
          for k in range(3, len(parts)):
            seen_pfx.add("/".join(parts[:k]))
        for pfx in seen_pfx:
          api_exact.setdefault(pfx, []).append(rel)
        api_by_file.append((rel, "\n".join(found_apis)))
    return {
        "tags": tags,
        "quoted": quoted,
        "dotted": dotted,
        "pages": pages,
        "stems": stems,
        "aliases": aliases,
        "api_exact": api_exact,
        "api_by_file": api_by_file,
    }

  u_rows = [r for r in prepped_rows if r[0] in unit_set]
  c_rows = [r for r in prepped_rows if r[0] not in unit_set]
  u_idx = _assemble_index(u_rows)
  c_idx = _assemble_index(c_rows)
  cdp_dims: dict[str, tuple[set[str], set[str], set[str]]] = {
      r[0]: (set(r[8][0]), set(r[8][1]), set(r[8][2]))
      for r in c_rows
      if r[8] is not None
  }

  def _view_hits(vd: dict[str, Any], idx: dict[str, Any]) -> list[str]:
    hits: set[str] = set()
    name = vd["name"]
    kind = vd["kind"]
    if kind == "block":
      hits.update(idx["dotted"].get(name, ()))
    elif kind == "page":
      widget = vd["widget"]
      if widget:
        hits.update(idx["dotted"].get(widget, ()))
      hits.update(idx["dotted"].get(f"workbench.view.{name}", ()))
      hits.update(idx["pages"].get(name, ()))
    else:
      if vd["entry"]:
        hits.update(idx["dotted"].get(Path(vd["entry"]).name, ()))
      hits.update(idx["pages"].get(name, ()))
    if vd["entry"] and kind in ("page", "block"):
      stem = Path(vd["entry"]).stem
      if stem and stem != "index":
        hits.update(idx["stems"].get(stem, ()))
    return sorted(hits)

  view_items: list[dict[str, Any]] = []
  for vd in sorted(view_defs.values(), key=lambda x: x["id"]):
    uh = _view_hits(vd, u_idx)
    ch = _view_hits(vd, c_idx)
    view_items.append({
        "id": vd["id"],
        "kind": vd["kind"],
        "source": vd["source"],
        "covered": bool(uh or ch),
        "unit_tests": uh,
        "cdp_tests": ch,
    })

  # 2. Web Components from clients/web/dist/custom-elements.json.
  comp_items: list[dict[str, Any]] = []
  for tag, mpath_str in sorted(comp_defs.items()):
    uh = list(u_idx["tags"].get(tag, ()))
    ch = list(c_idx["tags"].get(tag, ()))
    comp_items.append({
        "id": tag,
        "source": mpath_str,
        "covered": bool(uh or ch),
        "unit_tests": uh,
        "cdp_tests": ch,
    })

  # 3. UI->Backend RPC / Store actions.
  def _cmd_hits(
      target: str, aliases: list[str], idx: dict[str, Any]
  ) -> list[str]:
    hits = set(idx["quoted"].get(target, ()))
    for al in aliases:
      hits.update(idx["aliases"].get(al, ()))
    return sorted(hits)

  rpc_items: list[dict[str, Any]] = []
  for rd in rpc_defs:
    target = rd["target"]
    if rd["kind"] == "http":
      if ":param" not in target:
        uh = list(u_idx["api_exact"].get(target, ()))
        ch = list(c_idx["api_exact"].get(target, ()))
      else:
        pat = _api_match_pattern(target)
        needle = target.split(":param", 1)[0]
        uh = [
            rel
            for rel, blob in u_idx["api_by_file"]
            if needle in blob and pat.search(blob)
        ]
        ch = [
            rel
            for rel, blob in c_idx["api_by_file"]
            if needle in blob and pat.search(blob)
        ]
    elif rd["kind"] == "command":
      uh = _cmd_hits(target, rd["aliases"], u_idx)
      ch = _cmd_hits(target, rd["aliases"], c_idx)
    else:
      uh = list(u_idx["quoted"].get(target, ()))
      ch = list(c_idx["quoted"].get(target, ()))
    rpc_items.append({
        "id": rd["id"],
        "kind": rd["kind"],
        "sources": rd["sources"],
        "covered": bool(uh or ch),
        "unit_tests": uh,
        "cdp_tests": ch,
    })

  views_sum = _summarize_surface_items(view_items)
  views_sum["by_kind"] = {
      k: {
          "covered": sum(
              1 for x in view_items if x["kind"] == k and x["covered"]
          ),
          "total": sum(1 for x in view_items if x["kind"] == k),
      }
      for k in ("page", "block", "view")
  }
  comps_sum = _summarize_surface_items(comp_items)
  rpcs_sum = _summarize_surface_items(rpc_items)
  rpcs_sum["by_kind"] = {
      k: {
          "covered": sum(
              1 for x in rpc_items if x["kind"] == k and x["covered"]
          ),
          "total": sum(1 for x in rpc_items if x["kind"] == k),
      }
      for k in ("http", "command", "store_op")
  }

  from _path_guards import scan_visual_matrix_coverage  # pylint: disable=g-import-not-at-top

  _, visual_matrix = scan_visual_matrix_coverage(root)

  surface = {
      "measured": True,
      "test_corpus": {
          "unit_files": len(unit_rels),
          "cdp_files": len(cdp_rels),
      },
      "views": views_sum,
      "components": comps_sum,
      "rpc_actions": rpcs_sum,
      "visual_matrix": visual_matrix,
  }
  return cli_sub, surface, cdp_dims


def _parse_mutants_outcomes(
    path: Path,
    crates: list[CrateInfo],
) -> dict[str, Any]:
  """Parse cargo-mutants outcomes.json into counts and kill-rate percent."""
  data = json.loads(path.read_text(encoding="utf-8"))
  caught = missed = timeout = unviable = 0
  covered_crates: set[str] = set()
  by_prefix = sorted(crates, key=lambda c: len(c.rel), reverse=True)

  outcomes = data.get("outcomes")
  if isinstance(outcomes, list):
    for item in outcomes:
      if not isinstance(item, dict):
        continue
      summary = str(item.get("summary") or "")
      if summary == "CaughtMutant":
        caught += 1
      elif summary == "MissedMutant":
        missed += 1
      elif summary == "Timeout":
        timeout += 1
      elif summary == "Unviable":
        unviable += 1
      else:
        continue
      scen = item.get("scenario")
      if isinstance(scen, dict) and isinstance(scen.get("Mutant"), dict):
        mut = scen["Mutant"]
        pkg = mut.get("package")
        if isinstance(pkg, str) and pkg:
          covered_crates.add(pkg)
        mfile = mut.get("file")
        if isinstance(mfile, str) and mfile:
          norm = mfile.replace("\\", "/").lstrip("./")
          for c in by_prefix:
            if norm.startswith(f"{c.rel}/"):
              covered_crates.add(c.name)
              break
  else:
    caught = int(data.get("caught", 0) or 0)
    missed = int(data.get("missed", 0) or 0)
    timeout = int(data.get("timeout", 0) or 0)
    unviable = int(data.get("unviable", 0) or 0)
    for pkg in data.get("crates") or []:
      if isinstance(pkg, str) and pkg:
        covered_crates.add(pkg)

  viable = caught + missed
  return {
      "source": str(path),
      "caught": caught,
      "missed": missed,
      "timeout": timeout,
      "unviable": unviable,
      "viable": viable,
      "kill_rate_pct": _pct(caught, viable),
      "crates": sorted(covered_crates),
  }


_FUZZ_CRATE_TAG_RE = re.compile(
    r"^\s*//\s*fuzz-crate:\s*([A-Za-z0-9_-]+)\s*$", re.M
)


def _resolve_fuzz_target_crates(
    target_name: str,
    target_path: Path,
    owner_crate: str | None,
    deps: set[str],
) -> list[str]:
  """Attribute a fuzz target strictly to the workspace crate(s) it exercises.

  Single-crate fuzz manifests (`<crate>/fuzz/` or `len(deps) == 1`) preserve
  direct attribution. Multi-crate manifests (such as `tools/fuzz/Cargo.toml`)
  never blanket-credit unused dependencies: each target is matched against an
  explicit `// fuzz-crate: <name>` marker, direct `<crate>::` reference in the
  target source, or its `fuzz_<crate>` / `fuzz_<short>` stem, restricted to
  declared `deps`.

  Args:
    target_name: Fuzz binary name or target file stem.
    target_path: Path to the fuzz target Rust source file.
    owner_crate: Owning crate name for `<crate>/fuzz/`, or None if shared.
    deps: Workspace crate names declared in the fuzz manifest dependencies.

  Returns:
    Sorted list of attributed workspace crate names.
  """
  if owner_crate:
    return [owner_crate]
  if len(deps) <= 1:
    return sorted(deps)
  matched: set[str] = set()
  if target_path.is_file():
    try:
      src = target_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
      src = ""
    for m in _FUZZ_CRATE_TAG_RE.finditer(src):
      cand = m.group(1)
      if cand in deps:
        matched.add(cand)
    if not matched:
      for dk in deps:
        if re.search(rf"\b{re.escape(dk)}::", src):
          matched.add(dk)
  if not matched and target_name.startswith("fuzz_"):
    stem = target_name[len("fuzz_") :]
    for cand in (stem, f"impromptu_{stem}"):
      if cand in deps:
        matched.add(cand)
        break
  return sorted(matched)


def analyze_assurance(
    root: Path,
    crates: list[CrateInfo],
    ui_roots: list[Path],
    *,
    mutants_outcomes_path: Path | None = None,
    cdp_dims: dict[str, tuple[set[str], set[str], set[str]]] | None = None,
) -> dict[str, Any]:
  """Inventory fuzz targets, mutation scope/kill-rate, and invariants/variants."""
  prod_crates = [c for c in crates if c.role != "test_support"]

  # 1. Detect untrusted-input boundary crates (via Cargo.toml parser/IO deps
  #    and boundary module filenames) and fuzz targets.
  boundary_signals: dict[str, list[str]] = {}
  protocol_crates: set[str] = set()
  for c in prod_crates:
    sigs: set[str] = set()
    if c.name in _PROTOCOL_CRATE_NAMES:
      protocol_crates.add(c.name)
      sigs.add("protocol_adapter")
    for label, dep in _BOUNDARY_DEPS:
      if dep in c.deps:
        sigs.add(f"dep:{label}")
    sdir = root / c.rel / "src"
    if sdir.is_dir():
      for dp, dns, fns in os.walk(sdir):
        dns[:] = sorted(d for d in dns if d not in _SKIP_DIRS and d != "tests")
        for fn in fns:
          if fn in _BOUNDARY_FILE_NAMES:
            sigs.add(f"file:{fn}")
          if fn == "protocol.rs" and c.name != "impromptu_core":
            protocol_crates.add(c.name)
    if sigs:
      boundary_signals[c.name] = sorted(sigs)

  fuzz_targets: list[dict[str, Any]] = []
  fuzzed_crates: set[str] = set()
  fuzz_dirs: list[tuple[Path, str | None]] = [
      (root / "fuzz", None),
      (root / "tools" / "fuzz", None),
  ]
  for c in prod_crates:
    fuzz_dirs.append((root / c.rel / "fuzz", c.name))
  crate_names = {c.name for c in prod_crates}
  for fdir, owner_crate in fuzz_dirs:
    if not fdir.is_dir():
      continue
    tdir = fdir / "fuzz_targets"
    seen_t: set[str] = set()
    ftoml = fdir / "Cargo.toml"
    deps: set[str] = set()
    if ftoml.is_file():
      try:
        fd = tomllib.loads(ftoml.read_text(encoding="utf-8"))
      except (OSError, tomllib.TOMLDecodeError):
        fd = {}
      for dk in (fd.get("dependencies") or {}).keys():
        if dk in crate_names:
          deps.add(dk)
      for b in fd.get("bin") or []:
        if isinstance(b, dict) and b.get("name"):
          bname = str(b["name"])
          bpath = str(b.get("path") or f"fuzz_targets/{bname}.rs")
          tpath = fdir / bpath
          rel = tpath.relative_to(root).as_posix()
          seen_t.add(rel)
          t_crates = _resolve_fuzz_target_crates(
              bname, tpath, owner_crate, deps
          )
          fuzz_targets.append({
              "name": bname,
              "path": rel,
              "crate": t_crates[0] if len(t_crates) == 1 else "",
              "manifest": ftoml.relative_to(root).as_posix(),
          })
          fuzzed_crates.update(t_crates)
    if tdir.is_dir():
      for entry in sorted(os.scandir(tdir), key=lambda e: e.name):
        if entry.is_file() and entry.name.endswith(".rs"):
          tpath = Path(entry.path)
          rel = tpath.relative_to(root).as_posix()
          if rel in seen_t:
            continue
          bname = Path(entry.name).stem
          t_crates = _resolve_fuzz_target_crates(
              bname, tpath, owner_crate, deps
          )
          fuzz_targets.append({
              "name": bname,
              "path": rel,
              "crate": t_crates[0] if len(t_crates) == 1 else "",
              "manifest": (
                  ftoml.relative_to(root).as_posix() if ftoml.is_file() else ""
              ),
          })
          fuzzed_crates.update(t_crates)

  # 2. Scan crate tests/ for proptest, stateright, fuzz, and fake_* harnesses.
  test_files: list[tuple[CrateInfo, Path]] = []
  for c in prod_crates:
    tdir = root / c.rel / "tests"
    if not tdir.is_dir():
      continue
    for entry in sorted(os.scandir(tdir), key=lambda e: e.name):
      if entry.is_file() and entry.name.endswith(".rs"):
        test_files.append((c, Path(entry.path)))
  t_texts = _read_many([p for _, p in test_files])

  prop_suites: list[dict[str, Any]] = []
  prop_crates: set[str] = set()
  mc_suites: list[str] = []
  mc_crates: set[str] = set()
  fake_harnesses: dict[str, list[str]] = {}
  crates_with_tests: set[str] = set()

  for c, p in test_files:
    rel = p.relative_to(root).as_posix()
    txt = t_texts[p]
    if p.name.endswith("_test.rs") or _TEST_ATTR_RE.search(txt):
      crates_with_tests.add(c.name)
    if (
        p.name.startswith(("fake_", "mock_"))
        or "_fake_" in p.name
        or "_mock_" in p.name
    ):
      fake_harnesses.setdefault(c.name, []).append(rel)
    if "fuzz_target!" in txt or "bolero::check!" in txt:
      fuzz_targets.append({
          "name": p.stem,
          "path": rel,
          "crate": c.name,
          "manifest": f"{c.rel}/Cargo.toml",
      })
      fuzzed_crates.add(c.name)
    has_prop = ("proptest" in txt or "quickcheck" in txt) and bool(
        re.search(r"\b(?:use\s+proptest\b|proptest!|quickcheck!)", txt)
    )
    has_mc = "stateright" in txt and bool(
        re.search(r"\buse\s+stateright\b", txt)
    )
    if has_prop or has_mc:
      n_tests = len(_TEST_ATTR_RE.findall(txt))
      if has_prop:
        prop_crates.add(c.name)
        prop_suites.append({
            "crate": c.name,
            "target": p.stem,
            "path": rel,
            "test_count": n_tests,
            "model_check": has_mc,
        })
      if has_mc:
        mc_crates.add(c.name)
        mc_suites.append(rel)

  boundary_list = sorted(boundary_signals.keys())
  fuzz_cov_b = [b for b in boundary_list if b in fuzzed_crates]
  fuzz_uncov_b = [b for b in boundary_list if b not in fuzzed_crates]

  # 3. Mutation testing scope & optional outcomes.json kill rate.
  outcomes_file = mutants_outcomes_path
  if outcomes_file is None:
    default_out = root / "mutants.out" / "outcomes.json"
    if default_out.is_file():
      outcomes_file = default_out
  outcomes: dict[str, Any] | None = None
  if outcomes_file is not None:
    if not outcomes_file.is_file():
      raise FileNotFoundError(
          f"mutants outcomes file not found: {outcomes_file}"
      )
    outcomes = _parse_mutants_outcomes(outcomes_file, prod_crates)

  mut_cov_crates = set(outcomes["crates"]) if outcomes else set()
  mut_cov_b = [b for b in boundary_list if b in mut_cov_crates]
  mut_uncov_b = [b for b in boundary_list if b not in mut_cov_crates]

  # 4. UI invariants & viewport x theme x state-variant matrix.
  inv_paths: list[Path] = []
  for uroot in ui_roots:
    for dp, dns, fns in os.walk(uroot):
      dns[:] = sorted(d for d in dns if d not in _SKIP_DIRS and d != "src")
      for fn in sorted(fns):
        if "invariant" in fn.lower() and fn.endswith(".test.ts"):
          inv_paths.append(Path(dp, fn))
  inv_texts = _read_many(inv_paths)
  inv_tags: set[str] = set()
  for txt in inv_texts.values():
    inv_tags.update(_INV_TAG_RE.findall(txt))

  dim_vp: dict[str, list[str]] = {k: [] for k, _ in _VIEWPORT_PATTERNS}
  dim_th: dict[str, list[str]] = {k: [] for k, _ in _THEME_PATTERNS}
  dim_st: dict[str, list[str]] = {k: [] for k, _ in _STATE_FIXTURE_PATTERNS}
  if cdp_dims is None:
    _, cdp_corpus = _collect_ui_test_corpus(root, ui_roots)
    file_dims: dict[str, tuple[set[str], set[str], set[str]]] = {}
    for rel, txt in cdp_corpus:
      if not rel.endswith(".ts"):
        continue
      vp_l, th_l, st_l = _classify_cdp_variants(txt)
      file_dims[rel] = (set(vp_l), set(th_l), set(st_l))
  else:
    file_dims = cdp_dims
  for rel, (vps, ths, sts) in sorted(file_dims.items()):
    for k in vps:
      dim_vp[k].append(rel)
    for k in ths:
      dim_th[k].append(rel)
    for k in sts:
      dim_st[k].append(rel)

  cells: list[dict[str, Any]] = []
  for vp, _ in _VIEWPORT_PATTERNS:
    for th, _ in _THEME_PATTERNS:
      for st, _ in _STATE_FIXTURE_PATTERNS:
        hits = [
            rel
            for rel, (vps, ths, sts) in sorted(file_dims.items())
            if vp in vps and th in ths and st in sts
        ]
        cells.append({
            "cell": f"{vp}/{th}/{st}",
            "covered": bool(hits),
            "tests": hits,
        })
  cov_cells = sum(1 for c in cells if c["covered"])

  # 5. Protocol variant matrix.
  proto_rows: list[dict[str, Any]] = []
  for cname in sorted(protocol_crates):
    fakes = fake_harnesses.get(cname, [])
    proto_rows.append({
        "crate": cname,
        "has_tests": cname in crates_with_tests,
        "fake_harnesses": fakes,
        "has_fake_harness": bool(fakes),
        "has_property_suite": cname in prop_crates,
        "has_fuzz_target": cname in fuzzed_crates,
    })
  proto_fake_count = sum(1 for r in proto_rows if r["has_fake_harness"])

  return {
      "measured": True,
      "mutants": {
          "harness_present": (
              (root / "tools" / "verify" / "mutants.sh").is_file()
          ),
          "config_present": (
              (root / ".cargo" / "mutants.toml").is_file()
              or (root / "mutants.toml").is_file()
          ),
          "tool_installed": shutil.which("cargo-mutants") is not None,
          "outcomes": outcomes,
          "kill_rate_pct": outcomes["kill_rate_pct"] if outcomes else None,
          "boundary_crates": _metric(len(mut_cov_b), len(boundary_list)),
          "covered_boundary_crates": mut_cov_b,
          "uncovered_boundary_crates": mut_uncov_b,
      },
      "fuzz": {
          "tool_installed": shutil.which("cargo-fuzz") is not None,
          "target_count": len(fuzz_targets),
          "targets": sorted(fuzz_targets, key=lambda x: x["path"]),
          "boundary_crates": _metric(len(fuzz_cov_b), len(boundary_list)),
          "uncovered_boundary_count": len(fuzz_uncov_b),
          "covered_boundary_crates": fuzz_cov_b,
          "uncovered_boundary_crates": fuzz_uncov_b,
          "boundary_signals": boundary_signals,
      },
      "invariants_and_variants": {
          "property_suites": prop_suites,
          "property_suite_count": len(prop_suites),
          "property_test_count": sum(s["test_count"] for s in prop_suites),
          "property_crates": _metric(len(prop_crates), len(prod_crates)),
          "model_check_suites": sorted(mc_suites),
          "model_check_suite_count": len(mc_suites),
          "ui_invariant_suites": sorted(
              p.relative_to(root).as_posix() for p in inv_paths
          ),
          "ui_invariant_suite_count": len(inv_paths),
          "ui_invariant_tags": sorted(inv_tags),
          "ui_invariant_tag_count": len(inv_tags),
          "ui_variant_matrix": {
              "covered": cov_cells,
              "total": len(cells),
              "pct": _pct(cov_cells, len(cells)),
              "uncovered": [c["cell"] for c in cells if not c["covered"]],
              "dimensions": {
                  "viewports": {k: len(v) for k, v in dim_vp.items()},
                  "themes": {k: len(v) for k, v in dim_th.items()},
                  "state_fixtures": {k: len(v) for k, v in dim_st.items()},
              },
              "cells": cells,
          },
          "protocol_variants": {
              "total": len(proto_rows),
              "fake_harness_count": proto_fake_count,
              "fake_harness_pct": _pct(proto_fake_count, len(proto_rows)),
              "missing_fake_harness": [
                  r["crate"] for r in proto_rows if not r["has_fake_harness"]
              ],
              "crates": proto_rows,
          },
      },
  }


def _norm_changed_rel(raw: str) -> str:
  s = raw.strip()
  while s.startswith("./"):
    s = s.removeprefix("./")
  return s.lstrip("/")


def _collect_changed_entries(
    root: Path,
    diff_base: str,
    changed_files_arg: str,
) -> list[tuple[str, str]]:
  """Return `(status, repo_rel_path)` pairs where status is `'A'` or `'M'`."""
  entries: dict[str, str] = {}
  if diff_base:
    proc = subprocess.run(
        [
            "git",
            "-C",
            str(root),
            "diff",
            "--name-status",
            "--diff-filter=ACMR",
            f"{diff_base}...HEAD",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
      proc = subprocess.run(
          [
              "git",
              "-C",
              str(root),
              "diff",
              "--name-status",
              "--diff-filter=ACMR",
              diff_base,
          ],
          capture_output=True,
          text=True,
          check=False,
      )
    if proc.returncode != 0:
      raise RuntimeError(
          f"git diff against '{diff_base}' failed: {proc.stderr.strip()}"
      )
    for ln in proc.stdout.splitlines():
      parts = ln.split("\t")
      if len(parts) < 2:
        continue
      st = "A" if parts[0].startswith(("A", "C")) else "M"
      rel = _norm_changed_rel(parts[-1])
      if rel:
        entries[rel] = st
  if changed_files_arg:
    if changed_files_arg.startswith("@"):
      p = Path(changed_files_arg[1:])
      if not p.is_file():
        raise RuntimeError(f"changed-files manifest not found: {p}")
      raw_items = p.read_text(encoding="utf-8").splitlines()
    else:
      raw_items = changed_files_arg.split(",")
    for item in raw_items:
      tok = item.strip()
      if not tok:
        continue
      if tok.startswith(("A:", "M:")):
        st, rel = tok[0], _norm_changed_rel(tok[2:])
      elif "\t" in tok:
        parts = tok.split("\t")
        st = "A" if parts[0].startswith(("A", "C")) else "M"
        rel = _norm_changed_rel(parts[-1])
      else:
        st, rel = "M", _norm_changed_rel(tok)
      if rel:
        entries[rel] = st
  return sorted((st, rel) for rel, st in entries.items())


def check_changed_files(
    root: Path,
    crates: list[CrateInfo],
    ui_roots: list[Path],
    entries: list[tuple[str, str]],
    rust_files: dict[str, dict[str, Any]],
    ui_files: dict[str, dict[str, Any]],
    ratchet: dict[str, Any],
    *,
    has_rust: bool,
    has_ui: bool,
) -> dict[str, Any]:
  """Verify changed/added production Rust and UI TS files are tested."""
  cfg = (
      ratchet.get("changed_files")
      if isinstance(ratchet.get("changed_files"), dict)
      else {}
  )
  min_mod = float(cfg.get("min_modified_file_line_pct", 0.01))
  min_new = float(cfg.get("min_new_file_line_pct", 80.0))

  by_prefix = sorted(crates, key=lambda c: len(c.rel), reverse=True)
  ui_src_set = {
      p.relative_to(root).as_posix()
      for p in _discover_ui_source_files(root, ui_roots)
  }

  checked: list[dict[str, Any]] = []
  failures: list[str] = []

  for st, rel in entries:
    if not (root / rel).is_file():
      continue
    floor = min_new if st == "A" else min_mod
    if rel.endswith(".rs") and has_rust:
      owner = next((c for c in by_prefix if rel.startswith(f"{c.rel}/")), None)
      if owner is None or owner.role == "test_support":
        continue
      if not _is_rust_prod_src(rel[len(owner.rel) + 1 :]):
        continue
      info = rust_files.get(rel)
      if info is None:
        src_txt = _read_text(root / rel)
        if not _has_rust_fn_def(src_txt):
          continue
        loc = _count_code_lines(src_txt, "rs")
        if loc == 0:
          continue
        pct = 0.0
        cov, tot = 0, loc
        ok = pct + 1e-9 >= floor
        reason = "uninstrumented (0 executable lines hit)"
      else:
        cov = info["lines"]["covered"]
        tot = info["lines"]["total"]
        if tot == 0:
          continue
        pct = float(info["lines"]["pct"] or 0.0)
        ok = pct + 1e-9 >= floor
        reason = ""
      checked.append({
          "path": rel,
          "status": st,
          "lines": _metric(cov, tot),
          "min_line_pct": floor,
          "ok": ok,
      })
      if not ok:
        extra = f" [{reason}]" if reason else ""
        failures.append(
            f"changed_file ({st}) {rel}: line coverage {pct:.2f}% <"
            f" {floor:.2f}%{extra}"
        )
    elif rel in ui_src_set and has_ui:
      info = ui_files.get(rel)
      if info is None:
        continue
      cov = info["lines"]["covered"]
      tot = info["lines"]["total"]
      if tot == 0:
        continue
      pct = float(info["lines"]["pct"] or 0.0)
      ok = pct + 1e-9 >= floor
      checked.append({
          "path": rel,
          "status": st,
          "lines": _metric(cov, tot),
          "min_line_pct": floor,
          "ok": ok,
      })
      if not ok:
        failures.append(
            f"changed_file ({st}) {rel}: line coverage {pct:.2f}% <"
            f" {floor:.2f}% ({info.get('origin', 'unknown')})"
        )

  return {
      "checked_count": len(checked),
      "min_modified_file_line_pct": min_mod,
      "min_new_file_line_pct": min_new,
      "ok": not failures,
      "failures": failures,
      "files": checked,
  }


def _build_top_gaps(report: dict[str, Any]) -> list[dict[str, Any]]:
  """Return the top prioritized uncovered gaps across measured surfaces."""
  gaps: list[dict[str, Any]] = []
  lib = report.get("library")
  if lib:
    for c in lib.get("crates", []):
      ln = c["lines"]
      miss = ln["total"] - ln["covered"]
      if miss > 0:
        gaps.append({
            "surface": "library",
            "item": c["crate"],
            "uncovered": miss,
            "unit": "lines",
            "pct": ln["pct"],
        })
  cli = report.get("cli")
  if cli and cli.get("code"):
    ln = cli["code"]["lines"]
    miss = ln["total"] - ln["covered"]
    if miss > 0:
      gaps.append({
          "surface": "cli",
          "item": "impromptu (imp/)",
          "uncovered": miss,
          "unit": "lines",
          "pct": ln["pct"],
      })
  if cli and cli.get("subcommands"):
    sc = cli["subcommands"]
    if sc["uncovered_count"] > 0:
      gaps.append({
          "surface": "cli_subcommands",
          "item": "public CLI subcommands",
          "uncovered": sc["uncovered_count"],
          "unit": "subcommands",
          "pct": sc["pct"],
      })
  ui = report.get("ui")
  if ui:
    ln = ui["all_files_lines"]
    miss = ln["total"] - ln["covered"]
    if miss > 0:
      gaps.append({
          "surface": "ui_code",
          "item": f"UI TS ({len(ui['unloaded_files'])} unloaded files)",
          "uncovered": miss,
          "unit": "lines",
          "pct": ln["pct"],
      })
  surf = report.get("surface")
  if surf:
    for key, label in (
        ("views", "UI views/blocks"),
        ("components", "Web Components"),
        ("rpc_actions", "UI RPC/Store actions"),
    ):
      s = surf[key]
      if s["uncovered_count"] > 0:
        gaps.append({
            "surface": f"ui_{key}",
            "item": label,
            "uncovered": s["uncovered_count"],
            "unit": key,
            "pct": s["pct"],
        })
  ass = report.get("assurance")
  if ass:
    fz = ass["fuzz"]
    if fz["uncovered_boundary_count"] > 0:
      gaps.append({
          "surface": "fuzz",
          "item": "untrusted-input boundary crates",
          "uncovered": fz["uncovered_boundary_count"],
          "unit": "crates",
          "pct": fz["boundary_crates"]["pct"],
      })
    vm = ass["invariants_and_variants"]["ui_variant_matrix"]
    if vm["total"] - vm["covered"] > 0:
      gaps.append({
          "surface": "ui_variants",
          "item": "viewport x theme x state matrix",
          "uncovered": vm["total"] - vm["covered"],
          "unit": "cells",
          "pct": vm["pct"],
      })
  gaps.sort(
      key=lambda g: (
          0 if g["unit"] != "lines" else 1,
          -g["uncovered"],
          g["item"],
      )
  )
  return gaps[:15]


def _extract_measured_ratchet_values(
    report: dict[str, Any],
) -> dict[str, dict[str, float | int]]:
  """Extract ratchet-comparable floor/ceiling values from a report."""
  vals: dict[str, dict[str, float | int]] = {}
  lib = report.get("library")
  if lib:
    vals["library"] = {
        "min_line_pct": _floor_pct(float(lib["lines"]["pct"] or 0.0)),
        "min_function_pct": _floor_pct(float(lib["functions"]["pct"] or 0.0)),
        "min_region_pct": _floor_pct(float(lib["regions"]["pct"] or 0.0)),
    }
  cli = report.get("cli")
  if cli:
    cvals: dict[str, float | int] = {}
    if cli.get("code"):
      cc = cli["code"]
      cvals["min_line_pct"] = _floor_pct(float(cc["lines"]["pct"] or 0.0))
      cvals["min_function_pct"] = _floor_pct(
          float(cc["functions"]["pct"] or 0.0)
      )
      cvals["min_region_pct"] = _floor_pct(float(cc["regions"]["pct"] or 0.0))
    if cli.get("subcommands"):
      sc = cli["subcommands"]
      cvals["min_subcommand_pct"] = _floor_pct(float(sc["pct"] or 0.0))
      cvals["max_uncovered_cli_subcommands"] = int(sc["uncovered_count"])
    if cvals:
      vals["cli"] = cvals
  ui = report.get("ui")
  if ui:
    vals["ui"] = {
        "min_line_pct": _floor_pct(float(ui["lines"]["pct"] or 0.0)),
        "min_function_pct": _floor_pct(float(ui["functions"]["pct"] or 0.0)),
        "min_branch_pct": _floor_pct(float(ui["branches"]["pct"] or 0.0)),
        "min_file_pct": _floor_pct(float(ui["files"]["pct"] or 0.0)),
        "min_all_files_line_pct": _floor_pct(
            float(ui["all_files_lines"]["pct"] or 0.0)
        ),
    }
  surf = report.get("surface")
  if surf:
    vals["surface"] = {
        "min_view_pct": _floor_pct(float(surf["views"]["pct"] or 0.0)),
        "max_uncovered_views": int(surf["views"]["uncovered_count"]),
        "min_component_pct": _floor_pct(
            float(surf["components"]["pct"] or 0.0)
        ),
        "max_uncovered_components": int(surf["components"]["uncovered_count"]),
        "min_rpc_action_pct": _floor_pct(
            float(surf["rpc_actions"]["pct"] or 0.0)
        ),
        "max_uncovered_rpc_actions": int(
            surf["rpc_actions"]["uncovered_count"]
        ),
    }
  ass = report.get("assurance")
  if ass:
    iv = ass["invariants_and_variants"]
    avals: dict[str, float | int] = {
        "min_fuzz_targets": int(ass["fuzz"]["target_count"]),
        "max_unfuzzed_boundary_crates": int(
            ass["fuzz"]["uncovered_boundary_count"]
        ),
        "min_property_suites": int(iv["property_suite_count"]),
        "min_model_check_suites": int(iv["model_check_suite_count"]),
        "min_ui_invariant_suites": int(iv["ui_invariant_suite_count"]),
        "min_ui_invariant_tags": int(iv["ui_invariant_tag_count"]),
        "min_ui_variant_cells": int(iv["ui_variant_matrix"]["covered"]),
        "min_protocol_fake_harnesses": int(
            iv["protocol_variants"]["fake_harness_count"]
        ),
    }
    mut = ass["mutants"]
    if mut.get("outcomes") is not None:
      if mut["kill_rate_pct"] is not None:
        avals["min_mutant_kill_rate_pct"] = _floor_pct(
            float(mut["kill_rate_pct"])
        )
      avals["min_mutant_covered_crates"] = int(
          mut["boundary_crates"]["covered"]
      )
    vals["assurance"] = avals
  return vals


def validate_ratchet_schema(ratchet: dict[str, Any]) -> list[str]:
  errs: list[str] = []
  if ratchet.get("schema_version") != SCHEMA_VERSION:
    errs.append(f"expected schema_version = {SCHEMA_VERSION}")
  target = ratchet.get("target")
  if (
      isinstance(target, bool)
      or not isinstance(target, (int, float))
      or not (0.0 <= float(target) <= 100.0)
  ):
    errs.append("expected numeric target in [0.0, 100.0]")
  return errs


def check_ratchet(
    report: dict[str, Any],
    ratchet: dict[str, Any],
) -> list[str]:
  """Validate measured report metrics against coverage_ratchet.toml bounds."""
  failures = validate_ratchet_schema(ratchet)
  measured = _extract_measured_ratchet_values(report)
  for section, mvals in sorted(measured.items()):
    rsec = ratchet.get(section)
    if not isinstance(rsec, dict):
      failures.append(f"missing [{section}] table in coverage_ratchet.toml")
      continue
    for key, actual in sorted(mvals.items()):
      if key not in rsec:
        failures.append(f"missing {section}.{key} in coverage_ratchet.toml")
        continue
      bound = rsec[key]
      if (
          isinstance(bound, bool)
          or not isinstance(bound, (int, float))
          or not math.isfinite(float(bound))
      ):
        failures.append(f"invalid non-numeric {section}.{key}: {bound!r}")
        continue
      if key.startswith("min_"):
        if float(actual) + 1e-9 < float(bound):
          if key.endswith("_pct"):
            failures.append(
                f"{section}.{key}: {float(actual):.2f}% < floor"
                f" {float(bound):.2f}%"
            )
          else:
            failures.append(f"{section}.{key}: {actual} < floor {bound}")
      elif key.startswith("max_"):
        if float(actual) > float(bound) + 1e-9:
          failures.append(f"{section}.{key}: {actual} > ceiling {bound}")
  surf = report.get("surface")
  if isinstance(surf, dict):
    vm = surf.get("visual_matrix")
    if isinstance(vm, dict) and vm.get("active"):
      for msg in vm.get("findings") or []:
        failures.append(f"surface.visual_matrix: {msg}")
  return failures


def _has_valid_waiver() -> bool:
  flag = os.environ.get(WAIVER_CHANGE_ENV, "").strip()
  reason = os.environ.get(WAIVER_REASON_ENV, "").strip()
  return (
      flag == "1"
      and reason.startswith(WAIVER_TOKEN)
      and len(reason) > len(WAIVER_TOKEN) + 1
  )


def _format_ratchet_toml(data: dict[str, Any]) -> str:
  """Serialize coverage ratchet tables to deterministic TOML text."""
  lines = [
      (
          "# Monotonic OSS test coverage, surface-completeness, and assurance"
          " ratchet."
      ),
      (
          "# Checked by `tools/verify/coverage.sh --check-ratchet` and"
          " `tools/verify/doctor.sh`."
      ),
      (
          "# Floors (`min_*`) may only move UP toward `target = 100.0`;"
          " ceilings (`max_*`)"
      ),
      "# may only move DOWN toward 0. Relaxing any bound requires:",
      (
          f'#   {WAIVER_CHANGE_ENV}=1 {WAIVER_REASON_ENV}="{WAIVER_TOKEN}'
          ' <reason>"'
      ),
      f"schema_version = {SCHEMA_VERSION}",
      f"target = {float(data.get('target', DEFAULT_TARGET_PCT)):.1f}",
  ]
  section_order = (
      "library",
      "cli",
      "ui",
      "surface",
      "assurance",
      "changed_files",
  )
  for sec in section_order:
    tbl = data.get(sec)
    if not isinstance(tbl, dict) or not tbl:
      continue
    lines.append("")
    lines.append(f"[{sec}]")
    for k, v in tbl.items():
      if isinstance(v, list):
        items = ", ".join(f'"{x}"' for x in v)
        lines.append(f"{k} = [{items}]")
      elif k.endswith("_pct") or isinstance(v, float):
        lines.append(f"{k} = {float(v):.2f}")
      else:
        lines.append(f"{k} = {int(v)}")
  lines.append("")
  return "\n".join(lines)


def update_ratchet(
    ratchet_path: Path,
    report: dict[str, Any],
) -> tuple[bool, list[str]]:
  """Monotonically tighten coverage_ratchet.toml (waiver required to relax)."""
  existing: dict[str, Any] = {}
  if ratchet_path.is_file():
    existing = tomllib.loads(ratchet_path.read_text(encoding="utf-8"))
  measured = _extract_measured_ratchet_values(report)
  waiver = _has_valid_waiver()
  relaxations: list[str] = []

  merged: dict[str, Any] = {
      "schema_version": SCHEMA_VERSION,
      "target": float(existing.get("target", DEFAULT_TARGET_PCT)),
  }
  for sec in ("library", "cli", "ui", "surface", "assurance", "changed_files"):
    prev = (
        dict(existing.get(sec) or {})
        if isinstance(existing.get(sec), dict)
        else {}
    )
    new_vals = measured.get(sec, {})
    for k, actual in new_vals.items():
      if k in prev and isinstance(prev[k], (int, float)):
        old = prev[k]
        if k.startswith("min_") and float(actual) + 1e-9 < float(old):
          relaxations.append(f"{sec}.{k}: {old} -> {actual}")
        elif k.startswith("max_") and float(actual) > float(old) + 1e-9:
          relaxations.append(f"{sec}.{k}: {old} -> {actual}")
      prev[k] = actual
    if sec == "assurance":
      prev.setdefault("min_mutant_kill_rate_pct", 0.0)
      prev.setdefault("min_mutant_covered_crates", 0)
    if sec == "changed_files":
      prev.setdefault("min_modified_file_line_pct", 0.01)
      prev.setdefault("min_new_file_line_pct", 80.0)
    if prev:
      merged[sec] = prev

  if relaxations and not waiver:
    return False, relaxations

  ratchet_path.parent.mkdir(parents=True, exist_ok=True)
  ratchet_path.write_text(_format_ratchet_toml(merged), encoding="utf-8")
  return True, relaxations


def _fmt_m(m: dict[str, Any]) -> str:
  if m["pct"] is None:
    return f"n/a (0/{m['total']})"
  return f"{m['pct']:.2f}% ({m['covered']}/{m['total']})"


def render_markdown(report: dict[str, Any]) -> str:
  """Render a Markdown coverage and assurance scoreboard."""
  lines = [
      "## Impromptu Coverage & Assurance Scoreboard",
      "",
      (
          f"Target: **{report['target_pct']:.1f}%** | Status:"
          f" **{'PASS' if report['ok'] else 'FAIL'}**"
      ),
      "",
      "| Surface | Metric | Measured | Uncovered |",
      "| :--- | :--- | :--- | :--- |",
  ]
  lib = report.get("library")
  if lib:
    for k, lbl in (
        ("lines", "Lines"),
        ("functions", "Functions"),
        ("regions", "Regions"),
        ("branches", "Branches"),
    ):
      m = lib[k]
      lines.append(
          f"| Library ({lib['crate_count']} crates) | {lbl} | {_fmt_m(m)} |"
          f" {m['total'] - m['covered']} |"
      )
  cli = report.get("cli")
  if cli and cli.get("code"):
    cc = cli["code"]
    for k, lbl in (
        ("lines", "Lines"),
        ("functions", "Functions"),
        ("regions", "Regions"),
    ):
      m = cc[k]
      lines.append(
          f"| CLI (`imp/`) | {lbl} | {_fmt_m(m)} |"
          f" {m['total'] - m['covered']} |"
      )
  if cli and cli.get("subcommands"):
    sc = cli["subcommands"]
    lines.append(
        f"| CLI (`imp/`) | Public subcommands | {_fmt_m(sc)} |"
        f" {sc['uncovered_count']} |"
    )
  ui = report.get("ui")
  if ui:
    for k, lbl in (
        ("lines", "Lines (loaded V8)"),
        ("functions", "Functions (loaded V8)"),
        ("branches", "Branches (loaded V8)"),
        ("files", "Source `.ts` files"),
        ("all_files_lines", "Lines (incl. unloaded `.ts`)"),
    ):
      m = ui[k]
      lines.append(
          f"| UI TS/JS | {lbl} | {_fmt_m(m)} | {m['total'] - m['covered']} |"
      )
  surf = report.get("surface")
  if surf:
    for k, lbl in (
        ("views", "Views / blocks"),
        ("components", "Web Components"),
        ("rpc_actions", "RPC / Store actions"),
    ):
      s = surf[k]
      lines.append(
          f"| UI Surface | {lbl} | {_fmt_m(s)} (unit {s['unit_covered']}, CDP"
          f" {s['cdp_covered']}) | {s['uncovered_count']} |"
      )
  ass = report.get("assurance")
  if ass:
    fz = ass["fuzz"]
    mut = ass["mutants"]
    iv = ass["invariants_and_variants"]
    if mut.get("outcomes") and mut["kill_rate_pct"] is not None:
      kr = (
          f"{mut['kill_rate_pct']:.2f}%"
          f" ({mut['outcomes']['caught']}/{mut['outcomes']['viable']})"
      )
    else:
      kr = "not run"
    lines.append(
        f"| Assurance | Fuzz targets / boundaries | {fz['target_count']}"
        f" targets; {_fmt_m(fz['boundary_crates'])} |"
        f" {fz['uncovered_boundary_count']} crates |"
    )
    lines.append(
        f"| Assurance | Mutants kill rate | {kr} |"
        f" {len(mut['uncovered_boundary_crates'])} boundary crates |"
    )
    lines.append(
        "| Assurance | Property / model-check suites |"
        f" {iv['property_suite_count']} proptest ({iv['property_test_count']}"
        f" tests), {iv['model_check_suite_count']} stateright |"
        f" {iv['property_crates']['total'] - iv['property_crates']['covered']}"
        " crates |"
    )
    lines.append(
        f"| Assurance | UI invariants | {iv['ui_invariant_suite_count']}"
        f" suites, {iv['ui_invariant_tag_count']} `[INV-*]` tags | - |"
    )
    vm = iv["ui_variant_matrix"]
    lines.append(
        f"| Assurance | UI variant matrix (2x2x5) | {_fmt_m(vm)} |"
        f" {vm['total'] - vm['covered']} cells |"
    )
    pv = iv["protocol_variants"]
    lines.append(
        "| Assurance | Protocol fake harnesses |"
        f" {pv['fake_harness_count']}/{pv['total']}"
        f" ({pv['fake_harness_pct'] or 0.0:.2f}%) |"
        f" {len(pv['missing_fake_harness'])} crates |"
    )

  cf = report.get("changed_files")
  if cf and cf["checked_count"] > 0:
    lines.extend([
        "",
        f"### Changed-File Coverage ({cf['checked_count']} file(s))",
        "",
        "| Status | File | Line Coverage | Floor | Result |",
        "| :--- | :--- | :--- | :--- | :--- |",
    ])
    for f in cf["files"]:
      lines.append(
          f"| {f['status']} | `{f['path']}` | {_fmt_m(f['lines'])} |"
          f" {f['min_line_pct']:.2f}% | {'PASS' if f['ok'] else 'FAIL'} |"
      )

  errs = report.get("ratchet", {}).get("failures", [])
  if errs:
    lines.extend(["", "### Ratchet Failures", ""])
    for e in errs:
      lines.append(f"- `{e}`")
  lines.append("")
  return "\n".join(lines)


def render_human(
    report: dict[str, Any], *, verbose: bool, compact: bool
) -> str:
  """Render a human-readable terminal summary of the coverage report."""
  if compact and report["ok"] and not verbose:
    parts: list[str] = []
    cli = report.get("cli")
    if cli and cli.get("subcommands"):
      sc = cli["subcommands"]
      parts.append(f"cli-cmds {sc['covered']}/{sc['total']}")
    surf = report.get("surface")
    if surf:
      parts.append(f"views {surf['views']['covered']}/{surf['views']['total']}")
      parts.append(
          "components"
          f" {surf['components']['covered']}/{surf['components']['total']}"
      )
      parts.append(
          f"rpc {surf['rpc_actions']['covered']}/{surf['rpc_actions']['total']}"
      )
      vm = surf.get("visual_matrix")
      if isinstance(vm, dict) and vm.get("active"):
        parts.append(
            f"visual-matrix web={vm['web_covered']}/{vm['total']}"
            f" ios={vm['ios_covered']}/{vm['total']}"
        )
    ass = report.get("assurance")
    if ass:
      iv = ass["invariants_and_variants"]
      parts.append(f"fuzz {ass['fuzz']['target_count']}")
      parts.append(f"proptest {iv['property_suite_count']}")
      parts.append(
          "variants"
          f" {iv['ui_variant_matrix']['covered']}/{iv['ui_variant_matrix']['total']}"
      )
    return (
        f"  ✓ Coverage surface & assurance ratchet passed ({', '.join(parts)})"
    )

  out = [f"=== [Coverage & Assurance] target={report['target_pct']:.1f}% ==="]
  lib = report.get("library")
  if lib:
    out.append(
        f"  Library ({lib['crate_count']} crates): "
        f"lines={_fmt_m(lib['lines'])}  "
        f"funcs={_fmt_m(lib['functions'])}  "
        f"regions={_fmt_m(lib['regions'])}  "
        f"branches={_fmt_m(lib['branches'])}"
    )
    if verbose:
      for c in sorted(
          lib["crates"], key=lambda x: (x["lines"]["pct"] or 0.0, x["crate"])
      ):
        out.append(
            f"    - {c['crate']:<28} lines={_fmt_m(c['lines']):<22} "
            f"funcs={_fmt_m(c['functions']):<18} regions={_fmt_m(c['regions'])}"
        )
  cli = report.get("cli")
  if cli and cli.get("code"):
    cc = cli["code"]
    out.append(
        "  CLI code (imp/): "
        f"lines={_fmt_m(cc['lines'])}  "
        f"funcs={_fmt_m(cc['functions'])}  "
        f"regions={_fmt_m(cc['regions'])}"
    )
  if cli and cli.get("subcommands"):
    sc = cli["subcommands"]
    hid = sc["hidden"]
    out.append(
        f"  CLI subcommands: public={_fmt_m(sc)}"
        f" (uncovered={sc['uncovered_count']})  hidden={_fmt_m(hid)}"
    )
    if verbose and sc["uncovered"]:
      out.append(f"    uncovered: {', '.join(sc['uncovered'])}")
  ui = report.get("ui")
  if ui:
    out.append(
        "  UI TS/JS (V8):   "
        f"lines={_fmt_m(ui['lines'])}  "
        f"funcs={_fmt_m(ui['functions'])}  "
        f"branches={_fmt_m(ui['branches'])}  "
        f"files={_fmt_m(ui['files'])}  "
        f"all_lines={_fmt_m(ui['all_files_lines'])}"
    )
  surf = report.get("surface")
  if surf:
    for k, lbl in (
        ("views", "UI views/blocks"),
        ("components", "UI components  "),
        ("rpc_actions", "UI RPC actions "),
    ):
      s = surf[k]
      out.append(
          f"  {lbl}: {_fmt_m(s)}  (unit={s['unit_covered']},"
          f" cdp={s['cdp_covered']}, uncovered={s['uncovered_count']})"
      )
      if verbose and s["uncovered"]:
        out.append(f"    uncovered: {', '.join(s['uncovered'])}")
    vm = surf.get("visual_matrix")
    if isinstance(vm, dict) and vm.get("active"):
      out.append(
          f"  Visual matrix  : web={vm['web_covered']}/{vm['total']}"
          f"  ios={vm['ios_covered']}/{vm['total']}"
          f"  (stale={len(vm.get('stale') or [])})"
      )
  ass = report.get("assurance")
  if ass:
    fz = ass["fuzz"]
    mut = ass["mutants"]
    iv = ass["invariants_and_variants"]
    if mut.get("outcomes") and mut["kill_rate_pct"] is not None:
      kr = (
          f"{mut['kill_rate_pct']:.2f}%"
          f" ({mut['outcomes']['caught']}/{mut['outcomes']['viable']})"
      )
    elif mut["tool_installed"]:
      kr = "not run (installed)"
    else:
      kr = "not run (cargo-mutants missing)"
    out.append(
        f"  Fuzz:            targets={fz['target_count']}  "
        f"boundaries={_fmt_m(fz['boundary_crates'])}  "
        f"uncovered={fz['uncovered_boundary_count']}"
    )
    out.append(
        f"  Mutants:         kill_rate={kr}  "
        f"boundaries={_fmt_m(mut['boundary_crates'])}"
    )
    vm = iv["ui_variant_matrix"]
    pv = iv["protocol_variants"]
    out.append(
        f"  Invariants:      proptest={iv['property_suite_count']}"
        f" ({iv['property_test_count']} tests) "
        f" stateright={iv['model_check_suite_count']} "
        f" ui_inv={iv['ui_invariant_suite_count']}"
        f" ({iv['ui_invariant_tag_count']} tags)  ui_matrix={_fmt_m(vm)} "
        f" proto_fakes={pv['fake_harness_count']}/{pv['total']}"
    )
  cf = report.get("changed_files")
  if cf is not None:
    out.append(
        f"  Changed files:   checked={cf['checked_count']}  "
        f"status={'PASS' if cf['ok'] else 'FAIL'}"
    )
  rat = report.get("ratchet", {})
  if rat.get("checked"):
    if rat["failures"]:
      out.append(
          f"  ✗ [coverage-ratchet] {len(rat['failures'])} regression(s):"
      )
      for f in rat["failures"]:
        out.append(f"      - {f}")
    else:
      out.append("  ✓ [coverage-ratchet] PASS (all measured bounds satisfied)")
  return "\n".join(out)


def _is_full_repo(root: Path) -> bool:
  return (
      (root / "tools" / "verify" / "arch_ratchet.toml").is_file()
      and (root / "clients" / "web" / "Cargo.toml").is_file()
      and (root / "imp" / "src" / "cli" / "mod.rs").is_file()
      and (root / "clients" / "web" / "dist" / "custom-elements.json").is_file()
  )


def _print_workspace_features(root: Path) -> int:
  """Print unified optional Cargo features for workspace coverage runs."""
  crates = {c.name: c for c in discover_workspace_crates(root)}
  feats: list[str] = []
  if (
      "impromptu_store" in crates
      and "sqlite" in crates["impromptu_store"].features
  ):
    feats.append("impromptu_store/sqlite")
  if (
      "impromptu_swarm" in crates
      and "store" in crates["impromptu_swarm"].features
  ):
    feats.append("impromptu_swarm/store")
  print(",".join(feats))
  return 0


def _print_property_targets(root: Path) -> int:
  crates = discover_workspace_crates(root)
  pkg_dirs = discover_package_dirs(root, crates)
  ui_roots = discover_ui_roots(root, pkg_dirs)
  ass = analyze_assurance(root, crates, ui_roots, cdp_dims={})
  for s in ass["invariants_and_variants"]["property_suites"]:
    print(f"{s['crate']}:{s['target']}")
  return 0


def _print_ui_unit_tests(root: Path) -> int:
  """Print pure-Node UI unit test files excluding browser/CDP suites."""
  crates = discover_workspace_crates(root)
  pkg_dirs = discover_package_dirs(root, crates)
  ui_roots = discover_ui_roots(root, pkg_dirs)
  # Exclude browser/CDP suites (by name or `--remote-debugging-port`) and
  # nested multi-mirror doctor suites (mirrors verify_ui_fast.sh).
  skip_names = frozenset({
      "core_runtime.test.ts",
      "m4e_cem_and_gate.test.ts",
      "w6_motion_120hz.test.ts",
      "theme_chrome.test.ts",
  })
  cands: list[Path] = []
  for uroot in ui_roots:
    for dp, dns, fns in os.walk(uroot):
      dns[:] = sorted(d for d in dns if d not in _SKIP_DIRS and d != "src")
      for fn in sorted(fns):
        if not fn.endswith(".test.ts"):
          continue
        if "_cdp" in fn or fn.endswith("cdp.test.ts") or fn in skip_names:
          continue
        cands.append(Path(dp, fn))
  texts = _read_many(cands)
  out = [
      p.relative_to(root).as_posix()
      for p in cands
      if "remote-debugging-port" not in texts[p]
  ]
  for rel in sorted(out):
    print(rel)
  return 0


def main(argv: list[str] | None = None) -> int:
  ap = argparse.ArgumentParser(description="Impromptu unified coverage engine")
  ap.add_argument("--root", required=True)
  ap.add_argument("--ratchet", default="")
  ap.add_argument("--lib", action="store_true")
  ap.add_argument("--cli", action="store_true")
  ap.add_argument("--ui", action="store_true")
  ap.add_argument("--surface", action="store_true")
  ap.add_argument("--assurance", action="store_true")
  ap.add_argument("--llvm-cov-json", default="")
  ap.add_argument("--ui-lcov", default="")
  ap.add_argument("--mutants-outcomes", default="")
  ap.add_argument("--diff-base", default="")
  ap.add_argument("--changed-files", default="")
  ap.add_argument("--check-ratchet", action="store_true")
  ap.add_argument("--update-ratchet", action="store_true")
  ap.add_argument("--from-doctor", action="store_true")
  ap.add_argument("--suite-failed", action="store_true")
  ap.add_argument("--json", action="store_true")
  ap.add_argument("--json-out", default="")
  ap.add_argument("--markdown-out", default="")
  ap.add_argument("-v", "--verbose", action="store_true")
  ap.add_argument(
      "--query",
      choices=("", "workspace-features", "property-targets", "ui-unit-tests"),
      default="",
  )
  args = ap.parse_args(argv)

  root = Path(args.root).resolve()
  if args.query == "workspace-features":
    return _print_workspace_features(root)
  if args.query == "property-targets":
    return _print_property_targets(root)
  if args.query == "ui-unit-tests":
    return _print_ui_unit_tests(root)

  ratchet_path = (
      Path(args.ratchet).resolve()
      if args.ratchet
      else (root / DEFAULT_RATCHET_REL)
  )

  if (
      args.from_doctor
      and not ratchet_path.is_file()
      and not _is_full_repo(root)
  ):
    return 0

  crates = discover_workspace_crates(root)
  pkg_dirs = discover_package_dirs(root, crates)
  ui_roots = discover_ui_roots(root, pkg_dirs)

  report: dict[str, Any] = {
      "schema_version": SCHEMA_VERSION,
      "generated_at_utc": (
          datetime.datetime.now(datetime.timezone.utc).strftime(
              "%Y-%m-%dT%H:%M:%SZ"
          )
      ),
      "target_pct": DEFAULT_TARGET_PCT,
      "ok": True,
  }

  rust_files: dict[str, dict[str, Any]] = {}
  ui_files: dict[str, dict[str, Any]] = {}

  if args.lib or args.cli:
    if not args.llvm_cov_json:
      print(
          "  ✗ [coverage] --llvm-cov-json required for --lib/--cli",
          file=sys.stderr,
      )
      return 2
    lib_rep, cli_code_rep, rust_files = parse_llvm_cov_json(
        Path(args.llvm_cov_json),
        root,
        crates,
        want_lib=args.lib,
        want_cli=args.cli,
    )
    if lib_rep is not None:
      report["library"] = lib_rep
    if cli_code_rep is not None:
      report.setdefault("cli", {})["code"] = cli_code_rep

  if args.ui:
    if not args.ui_lcov:
      print("  ✗ [coverage] --ui-lcov required for --ui", file=sys.stderr)
      return 2
    ui_rep, ui_files = parse_ui_lcov(Path(args.ui_lcov), root, ui_roots)
    report["ui"] = ui_rep

  cdp_dims: dict[str, tuple[set[str], set[str], set[str]]] | None = None
  if args.surface:
    cli_sub, surf_rep, cdp_dims = analyze_surface(
        root, crates, pkg_dirs, ui_roots, want_cdp_dims=args.assurance
    )
    report.setdefault("cli", {})["subcommands"] = cli_sub
    report["surface"] = surf_rep
  elif args.cli:
    cli_cmds = _parse_cli_subcommands(root)
    report.setdefault("cli", {})["subcommands"] = _match_cli_subcommands(
        root, cli_cmds
    )

  if args.assurance:
    mut_path = (
        Path(args.mutants_outcomes).resolve() if args.mutants_outcomes else None
    )
    report["assurance"] = analyze_assurance(
        root,
        crates,
        ui_roots,
        mutants_outcomes_path=mut_path,
        cdp_dims=cdp_dims,
    )

  ratchet_data: dict[str, Any] = {}
  if ratchet_path.is_file():
    ratchet_data = tomllib.loads(ratchet_path.read_text(encoding="utf-8"))
    if isinstance(ratchet_data.get("target"), (int, float)):
      report["target_pct"] = float(ratchet_data["target"])

  failures: list[str] = []
  if args.update_ratchet:
    ok, relaxations = update_ratchet(ratchet_path, report)
    if not ok:
      print(
          f"  ✗ [coverage-ratchet] refusing to relax {len(relaxations)}"
          " bound(s) "
          f"without {WAIVER_CHANGE_ENV}=1 and"
          f' {WAIVER_REASON_ENV}="{WAIVER_TOKEN} <reason>":',
          file=sys.stderr,
      )
      for r in relaxations:
        print(f"      - {r}", file=sys.stderr)
      return 1
    ratchet_data = tomllib.loads(ratchet_path.read_text(encoding="utf-8"))

  if args.diff_base or args.changed_files:
    entries = _collect_changed_entries(root, args.diff_base, args.changed_files)
    cf_rep = check_changed_files(
        root,
        crates,
        ui_roots,
        entries,
        rust_files,
        ui_files,
        ratchet_data,
        has_rust=bool(args.lib or args.cli),
        has_ui=bool(args.ui),
    )
    report["changed_files"] = cf_rep
    if args.check_ratchet:
      failures.extend(cf_rep["failures"])

  if args.check_ratchet:
    if not ratchet_path.is_file():
      failures.append(f"required coverage ratchet missing: {ratchet_path}")
    else:
      failures.extend(check_ratchet(report, ratchet_data))

  report["ratchet"] = {
      "path": str(ratchet_path),
      "checked": bool(args.check_ratchet),
      "updated": bool(args.update_ratchet),
      "ok": not failures,
      "failures": failures,
  }
  report["ok"] = (not failures) and (not args.suite_failed)
  report["suite_failed"] = bool(args.suite_failed)
  report["top_gaps"] = _build_top_gaps(report)

  if args.json_out:
    jp = Path(args.json_out)
    jp.parent.mkdir(parents=True, exist_ok=True)
    jp.write_text(
        json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )

  if args.markdown_out:
    mp = Path(args.markdown_out)
    mp.parent.mkdir(parents=True, exist_ok=True)
    with mp.open("a", encoding="utf-8") as fh:
      fh.write(render_markdown(report))

  if args.json:
    print(json.dumps(report, indent=2, sort_keys=True))
  else:
    print(render_human(report, verbose=args.verbose, compact=args.from_doctor))

  return 0 if report["ok"] else 1


if __name__ == "__main__":
  sys.exit(main())
