#!/usr/bin/env bash
# Tier 1 deterministic static UI performance ratchet (specs/instant-local-ui.md §6.1, OD-6 (A)).
# Zero network calls, zero temp files. Invoked by tools/verify/doctor.sh (--ui-only and --strict).
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

ROOT=""
RATCHET_PATH=""
BASE_PATH=""
VERBOSE="${PERF_RATCHET_VERBOSE:-0}"
JSON_MODE=0
PRINT_BASELINE=0
FROM_DOCTOR=0

usage() {
  cat <<'EOF'
Usage: tools/verify/perf_ratchet.sh [OPTIONS]

Checks monotonic UI byte/preload ratchets, the 9 structural anti-pattern bans
from specs/instant-local-ui.md §6.1, and the [ratchet-waiver] write-guard on
tools/verify/perf_ratchet.toml.

Options:
  --root <DIR>       Workspace root (defaults to parent of tools/verify/).
  --ratchet <PATH>   Ratchet TOML path (defaults to <root>/tools/verify/perf_ratchet.toml).
  --base <PATH>      Explicit base ratchet TOML for monotonic raise comparison
                     (also configurable via IMP_PERF_RATCHET_BASE).
  --verbose, -v      Print all measured values and every violation (no truncation).
  --json             Emit structured JSON report to stdout.
  --print-baseline   Print a perf_ratchet.toml pinned to current measured values.
  --from-doctor      Skip silently only on minimal fixture roots lacking
                     perf_ratchet.toml and (arch_ratchet.toml + clients/web/Cargo.toml)
                     with no VCS base.
  -h, --help         Show this help text.

Environment:
  IMPROMPTU_PERF_RATCHET_CHANGE=1
  IMPROMPTU_PERF_RATCHET_REASON="[ratchet-waiver] <justification>"
                     Required together to unlock raising any ceiling or expanding
                     an allowlist in tools/verify/perf_ratchet.toml (OD-6 (A)).
                     Monotonic tightening never requires a waiver.
  IMP_PERF_RATCHET_BASE
                     Optional path to a base perf_ratchet.toml for comparison.
  IMP_CHANGED_FILES  Optional newline/comma/semicolon-separated changed paths.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --root)
      [[ $# -ge 2 ]] || { echo "  ✗ --root requires a directory argument" >&2; exit 2; }
      ROOT="$2"
      shift 2
      ;;
    --ratchet)
      [[ $# -ge 2 ]] || { echo "  ✗ --ratchet requires a file argument" >&2; exit 2; }
      RATCHET_PATH="$2"
      shift 2
      ;;
    --base)
      [[ $# -ge 2 ]] || { echo "  ✗ --base requires a file argument" >&2; exit 2; }
      BASE_PATH="$2"
      shift 2
      ;;
    --verbose|-v)
      VERBOSE=1
      shift
      ;;
    --json)
      JSON_MODE=1
      shift
      ;;
    --print-baseline)
      PRINT_BASELINE=1
      shift
      ;;
    --from-doctor)
      FROM_DOCTOR=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "  ✗ Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -z "${ROOT}" ]]; then
  ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
else
  ROOT="$(cd "${ROOT}" && pwd)"
fi

PYTHON_BIN="${PYTHON3_BIN:-python3}"
if ! command -v "${PYTHON_BIN}" >/dev/null 2>&1; then
  echo "  ✗ Missing required binary in PATH: ${PYTHON_BIN}" >&2
  exit 1
fi
# When PYTHON3_BIN is unset, prefer /usr/bin/python3 over a PATH python3 linked
# against zlib-ng (e.g. Homebrew zlib-ng-compat), whose gzip -9 output differs
# slightly from the stock zlib baseline recorded in perf_ratchet.toml and CI.
if [[ -z "${PYTHON3_BIN:-}" && -x /usr/bin/python3 ]] \
  && "${PYTHON_BIN}" -c 'import sys, zlib; sys.exit(0 if "zlib-ng" in zlib.ZLIB_RUNTIME_VERSION else 1)' 2>/dev/null \
  && /usr/bin/python3 -c 'import sys, tomllib, zlib; sys.exit(0 if "zlib-ng" not in zlib.ZLIB_RUNTIME_VERSION else 1)' 2>/dev/null; then
  PYTHON_BIN="/usr/bin/python3"
fi

exec "${PYTHON_BIN}" - \
  "${ROOT}" \
  "${RATCHET_PATH}" \
  "${BASE_PATH}" \
  "${VERBOSE}" \
  "${JSON_MODE}" \
  "${PRINT_BASELINE}" \
  "${FROM_DOCTOR}" <<'PY'
from __future__ import annotations

from bisect import bisect_right
from collections import deque
from concurrent.futures import ThreadPoolExecutor
import gzip
import json
import math
import os
from pathlib import Path
import posixpath
import re
import shutil
import subprocess
import sys
import tomllib
from typing import Any, NamedTuple

root = Path(sys.argv[1]).resolve()
ratchet_arg = sys.argv[2].strip()
base_arg = sys.argv[3].strip() or os.environ.get("IMP_PERF_RATCHET_BASE", "").strip()
verbose = sys.argv[4] == "1"
json_mode = sys.argv[5] == "1"
print_baseline = sys.argv[6] == "1"
from_doctor = sys.argv[7] == "1"

DEFAULT_RATCHET_REL = "tools/verify/perf_ratchet.toml"
ratchet_path = Path(ratchet_arg).resolve() if ratchet_arg else (root / DEFAULT_RATCHET_REL)
try:
    ratchet_rel = ratchet_path.relative_to(root).as_posix()
except ValueError:
    ratchet_rel = DEFAULT_RATCHET_REL

WAIVER_CHANGE_ENV = "IMPROMPTU_PERF_RATCHET_CHANGE"
WAIVER_REASON_ENV = "IMPROMPTU_PERF_RATCHET_REASON"
WAIVER_TOKEN = "[ratchet-waiver]"

DEFAULT_POLICY = {
    "deterministic_slack_pct": 0,
    "timing_headroom_pct": 5,
    "auto_tighten_min_improvement_pct": 10,
    "max_store_query_limit": 200,
}
# Optional [policy] hysteresis keys for baselined gzip-9 byte metrics.
# Kept out of DEFAULT_POLICY so legacy base TOMLs without these keys still parse
# during monotonic comparison; values introduced against a legacy base are capped
# here unless unlocked with [ratchet-waiver], and once present in base any raise
# or removal requires [ratchet-waiver].
OPTIONAL_POLICY_CAPS: dict[str, int | float] = {
    "byte_hysteresis_pct": 1.5,
    "byte_hysteresis_min_bytes": 1024,
}
# Closed set of retired ratchet keys accepted strictly when parsing legacy base
# TOMLs (`allow_retired=True`) and skipped during monotonic comparison; rejected
# in active ratchet TOMLs so dead ceilings never linger silently.
RETIRED_KEYS: frozenset[tuple[str, str]] = frozenset({
    ("metrics", "workspace_js_gz_bytes"),
    ("policy", "new_plugin_allowance_gz_bytes"),
})
DEFAULT_TARGETS = {
    "cold_root_js_gz_bytes": 220 * 1024,
    "cold_root_css_gz_bytes": 40 * 1024,
    "cold_root_modulepreload_count": 6,
    "plugin_entry_gz_bytes": 60 * 1024,
    "plugin_lazy_chunk_gz_bytes": 80 * 1024,
}
REQUIRED_METRICS = (
    "cold_root_js_gz_bytes",
    "cold_root_css_gz_bytes",
    "cold_root_modulepreload_count",
)
BAN_KEYS = (
    "static_lazy_imports",
    "unbounded_store_reads",
    "raw_sync_or_interval_poll",
    "eager_plugin_init_reads",
    "unthumbnailed_or_unsized_media",
    "missing_row_containment",
    "unbounded_or_layout_animations",
    "forced_sync_layout",
    "untagged_get_api_routes",
)

DEFAULT_LAZY_UI_JS = frozenset({
    "ui/components/canvas_annotator.js",
    "ui/components/diff_view.js",
})
DEFAULT_LAZY_UI_CSS = frozenset({
    "ui/components/canvas_annotator.css",
    "ui/components/diff_view.css",
})
SKIP_DIRS = frozenset({"target", ".git", ".jj", "__pycache__", "node_modules", "tests", "gallery"})


class Finding(NamedTuple):
    loc: str
    detail: str


class VcsBase(NamedTuple):
    kind: str
    bin: str
    root: Path
    prefix: str
    rev: str
    status: str  # "unchanged" | "added" | "modified" | "deleted"


def _parse_env_changed() -> set[str]:
    out: set[str] = set()
    raw_env = os.environ.get("IMP_CHANGED_FILES", "").strip()
    if raw_env:
        for raw in re.split(r"[\n,;]+", raw_env):
            rel = raw.strip().removeprefix("./")
            if rel:
                out.add(rel)
    return out


def _find_nearest_vcs_root(start: Path) -> tuple[Path | None, bool, bool]:
    for p in (start, *start.parents):
        has_git = (p / ".git").exists()
        has_jj = (p / ".jj").exists()
        if has_git or has_jj:
            return p, has_git, has_jj
    return None, False, False


def _parse_jj_summary_for_rel(stdout: str, rel_prefix: str, target_rel: str) -> str:
    def _norm(raw: str) -> str:
        cleaned = re.sub(r"/+", "/", raw.strip()).removeprefix("./")
        if rel_prefix and cleaned.startswith(rel_prefix):
            cleaned = cleaned[len(rel_prefix):]
        return cleaned

    saw_base = False
    saw_new = False
    saw_del = False
    for line in stdout.splitlines():
        if len(line) <= 2 or line[0] not in ("R", "C", "D", "M", "A") or line[1] != " ":
            continue
        kind = line[0]
        body = line[2:].strip()
        m_ren = re.match(r"^(.*)\{([^{}]*)\s*=>\s*([^{}]*)\}(.*)$", body)
        if m_ren:
            pre, old_s, new_s, post = m_ren.groups()
            old_p = _norm(f"{pre}{old_s}{post}")
            new_p = _norm(f"{pre}{new_s}{post}")
            if kind == "R" and old_p == target_rel:
                saw_base = True
                saw_del = True
            if new_p == target_rel:
                saw_new = True
        else:
            p = _norm(body)
            if p == target_rel:
                if kind == "M":
                    saw_base = True
                    saw_new = True
                elif kind == "D":
                    saw_base = True
                    saw_del = True
                elif kind in ("A", "C"):
                    saw_new = True
    if saw_base and saw_new:
        return "modified"
    if saw_base and saw_del:
        return "deleted"
    if saw_new:
        return "added"
    return "unchanged"


def _inspect_vcs_for_ratchet(target_rel: str) -> tuple[list[VcsBase], str | None]:
    """Mirrors tools/verify/doctor.sh:480-486, 579-728 for .git and .jj workspaces."""
    vcs_dir, has_git, has_jj = _find_nearest_vcs_root(root)
    if vcs_dir is None:
        return [], None

    bases: list[VcsBase] = []
    used: list[str] = []
    errs: list[str] = []

    if has_git:
        git_bin = shutil.which("git")
        if not git_bin:
            if not has_jj:
                errs.append(f".git workspace detected at {vcs_dir}, but `git` is not in PATH")
        else:
            top = subprocess.run(
                [git_bin, "-C", str(root), "rev-parse", "--show-toplevel"],
                capture_output=True,
                text=True,
            )
            if top.returncode != 0 or not top.stdout.strip():
                if not has_jj:
                    detail = (top.stderr or top.stdout).strip().splitlines()
                    errs.append(f"git rev-parse failed for {vcs_dir}: {detail[-1] if detail else f'rc={top.returncode}'}")
            else:
                git_root = Path(top.stdout.strip()).resolve()
                try:
                    rel_root = root.relative_to(git_root).as_posix()
                except ValueError:
                    rel_root = None
                if rel_root is None:
                    errs.append(f"workspace root {root} is outside git root {git_root}")
                else:
                    pref = "" if rel_root == "." else f"{rel_root}/"
                    spec = f"{pref}{target_rel}"
                    head = subprocess.run(
                        [git_bin, "-C", str(git_root), "rev-parse", "--verify", "HEAD"],
                        capture_output=True,
                        text=True,
                    )
                    if head.returncode == 0:
                        res = subprocess.run(
                            [git_bin, "-C", str(git_root), "diff", "--no-renames", "--name-status", "-z", "HEAD", "--", spec],
                            capture_output=True,
                        )
                        if res.returncode != 0:
                            detail = res.stderr.decode("utf-8", errors="ignore").strip().splitlines()
                            errs.append(f"`git diff` failed for {vcs_dir}: {detail[-1] if detail else f'rc={res.returncode}'}")
                        else:
                            toks = [t for t in res.stdout.split(b"\0") if t]
                            if len(toks) % 2 != 0:
                                errs.append(f"`git diff --name-status` returned malformed output for {vcs_dir}")
                            else:
                                status = "unchanged"
                                for ti in range(0, len(toks), 2):
                                    st = toks[ti].decode("utf-8", errors="ignore")
                                    gp = toks[ti + 1].decode("utf-8", errors="ignore")
                                    if gp == spec:
                                        if st.startswith("A"):
                                            status = "added"
                                        elif st.startswith("D"):
                                            status = "deleted"
                                        else:
                                            status = "modified"
                                if status == "unchanged":
                                    ls_res = subprocess.run(
                                        [git_bin, "-C", str(git_root), "ls-files", "-z", "--others", "--exclude-standard", "--", spec],
                                        capture_output=True,
                                    )
                                    if ls_res.returncode == 0 and spec.encode("utf-8") in ls_res.stdout.split(b"\0"):
                                        status = "added"
                                used.append("git")
                                bases.append(VcsBase("git", git_bin, git_root, pref, "HEAD", status))
                    else:
                        used.append("git")
                        bases.append(VcsBase("git", git_bin, git_root, pref, "", "added"))

    if has_jj:
        jj_bin = shutil.which("jj")
        if not jj_bin:
            if not used:
                errs.append(f".jj workspace detected at {vcs_dir}, but `jj` is not in PATH")
        else:
            try:
                rel_jj = root.relative_to(vcs_dir.resolve()).as_posix()
            except ValueError:
                rel_jj = "."
            rel_prefix = "" if rel_jj == "." else f"{rel_jj}/"
            jj_rev = "heads(::@ & immutable()) ~ root()"
            summary = subprocess.run(
                [jj_bin, "--no-pager", "--color=never", "diff", "--summary", "--from", jj_rev, "--to", "@", "--", target_rel],
                cwd=str(root),
                capture_output=True,
                text=True,
            )
            if summary.returncode != 0:
                jj_rev = "@-"
                summary = subprocess.run(
                    [jj_bin, "--no-pager", "--color=never", "diff", "--summary", "--", target_rel],
                    cwd=str(root),
                    capture_output=True,
                    text=True,
                )
            if summary.returncode != 0:
                detail = (summary.stderr or summary.stdout).strip().splitlines()
                errs.append(f"`jj diff --summary` failed for {vcs_dir}: {detail[-1] if detail else f'rc={summary.returncode}'}")
            else:
                status = _parse_jj_summary_for_rel(summary.stdout, rel_prefix, target_rel)
                used.append("jj")
                bases.append(VcsBase("jj", jj_bin, root, rel_prefix, jj_rev, status))

    return bases, ("; ".join(errs) if errs else None)


def _vcs_show_base_file(base: VcsBase, target_rel: str) -> tuple[str | None, str | None]:
    if base.kind == "jj":
        cmd = [base.bin, "--no-pager", "--color=never", "--ignore-working-copy", "file", "show", "-r", base.rev, "--", target_rel]
        res = subprocess.run(cmd, cwd=str(base.root), capture_output=True, text=True, errors="ignore")
    else:
        cmd = [base.bin, "-C", str(base.root), "show", f"{base.rev}:{base.prefix}{target_rel}"]
        res = subprocess.run(cmd, capture_output=True, text=True, errors="ignore")
    if res.returncode != 0:
        detail = (res.stderr or res.stdout).strip().splitlines()
        msg = detail[-1] if detail else f"rc={res.returncode}"
        return None, f"`{base.kind}` failed to read base revision `{base.rev}` for `{target_rel}`: {msg}"
    return res.stdout, None


def _check_waiver() -> tuple[bool, str, str]:
    opt_in = os.environ.get(WAIVER_CHANGE_ENV, "").strip() == "1"
    reason = os.environ.get(WAIVER_REASON_ENV, "").strip()
    has_token = WAIVER_TOKEN in reason
    has_body = bool(reason.replace(WAIVER_TOKEN, "").strip())
    if opt_in and has_token and has_body:
        return True, reason, ""
    if not opt_in:
        hint = f'{WAIVER_CHANGE_ENV}=1 and {WAIVER_REASON_ENV}="{WAIVER_TOKEN} <justification>"'
    elif not has_token:
        hint = f'{WAIVER_REASON_ENV} containing `{WAIVER_TOKEN}` and a non-empty justification'
    else:
        hint = f'a non-empty justification after `{WAIVER_TOKEN}` in {WAIVER_REASON_ENV}'
    return False, reason, hint


def _is_nonneg_num(val: Any) -> bool:
    return isinstance(val, (int, float)) and not isinstance(val, bool) and math.isfinite(val) and val >= 0


def _index_toml_lines(raw: str) -> dict[tuple[str, str], int]:
    """Maps (section, key) -> 1-based line number for actionable diagnostics."""
    out: dict[tuple[str, str], int] = {}
    sec = ""
    sec_re = re.compile(r"^\s*\[([A-Za-z0-9_.-]+)\]\s*(?:#.*)?$")
    kv_re = re.compile(r'^\s*(?:"([^"]+)"|([A-Za-z0-9_-]+))\s*=')
    for ln, line in enumerate(raw.splitlines(), 1):
        ms = sec_re.match(line)
        if ms:
            sec = ms.group(1)
            out.setdefault((sec, ""), ln)
            continue
        mk = kv_re.match(line)
        if mk:
            key = mk.group(1) if mk.group(1) is not None else mk.group(2)
            out[(sec, key)] = ln
    return out


def _parse_ratchet(
    raw: str,
    label: str,
    *,
    allow_retired: bool = False,
) -> tuple[dict[str, Any] | None, list[Finding]]:
    try:
        data = tomllib.loads(raw)
    except tomllib.TOMLDecodeError as exc:
        return None, [Finding(label, f"invalid TOML: {exc}")]

    errs: list[Finding] = []
    lines = _index_toml_lines(raw)

    def _loc(sec: str, key: str = "") -> str:
        ln = lines.get((sec, key)) or lines.get((sec, "")) or 1
        return f"{label}:{ln}"

    sv = data.get("schema_version")
    if isinstance(sv, bool) or sv != 1:
        errs.append(Finding(_loc("", "schema_version"), f"expected schema_version = 1, got {sv!r}"))

    def _check_num_table(sec: str, required: tuple[str, ...], optional_table: bool = False) -> dict[str, int | float]:
        tbl = data.get(sec)
        if tbl is None:
            if optional_table:
                return {}
            errs.append(Finding(_loc(sec), f"missing required [{sec}] table"))
            return {}
        if not isinstance(tbl, dict):
            errs.append(Finding(_loc(sec), f"[{sec}] must be a TOML table"))
            return {}
        out: dict[str, int | float] = {}
        for k in required:
            if k not in tbl:
                errs.append(Finding(_loc(sec), f"missing required key `{sec}.{k}`"))
        for k, v in tbl.items():
            if not allow_retired and (sec, str(k)) in RETIRED_KEYS:
                errs.append(
                    Finding(
                        _loc(sec, k),
                        f"`{sec}.{k}` has been retired; remove it from `{label}`",
                    )
                )
            elif not _is_nonneg_num(v):
                errs.append(Finding(_loc(sec, k), f"`{sec}.{k}` must be a non-negative number, got {v!r}"))
            else:
                out[str(k)] = v
        return out

    policy = _check_num_table("policy", tuple(DEFAULT_POLICY.keys()))
    targets = _check_num_table("targets", tuple(DEFAULT_TARGETS.keys()))
    metrics = _check_num_table("metrics", REQUIRED_METRICS)
    plugin_entry = _check_num_table("plugin_entry_gz_bytes", ())
    plugin_chunk = _check_num_table("plugin_lazy_chunk_gz_bytes", (), optional_table=True)
    legacy = _check_num_table("max_legacy_violations", BAN_KEYS)

    allow_tbl = data.get("allowlists", {})
    no_store_routes: list[str] = []
    if not isinstance(allow_tbl, dict):
        errs.append(Finding(_loc("allowlists"), "[allowlists] must be a TOML table"))
    else:
        raw_routes = allow_tbl.get("no_store_json_routes", [])
        if not isinstance(raw_routes, list) or not all(isinstance(x, str) and x.startswith("/api/") for x in raw_routes):
            errs.append(Finding(
                _loc("allowlists", "no_store_json_routes"),
                "`allowlists.no_store_json_routes` must be an array of `/api/...` strings",
            ))
        else:
            no_store_routes = list(raw_routes)

    if errs:
        return None, errs
    return {
        "schema_version": 1,
        "policy": policy,
        "targets": targets,
        "metrics": metrics,
        "plugin_entry_gz_bytes": plugin_entry,
        "plugin_lazy_chunk_gz_bytes": plugin_chunk,
        "max_legacy_violations": legacy,
        "no_store_json_routes": no_store_routes,
        "_lines": lines,
    }, []


# ---------------------------------------------------------------------------
# Fast comment stripping (preserves exact line numbers and string literals)
# ---------------------------------------------------------------------------

_C_COMMENT_OR_STR_RE = re.compile(
    r"""(?P<str>'[^'\\\n]*(?:\\.[^'\\\n]*)*'|"[^"\\\n]*(?:\\.[^"\\\n]*)*"|`[^`\\]*(?:\\.[^`\\]*)*`)|//[^\n]*|/\*[^*]*(?:\*(?!/)[^*]*)*\*/"""
)
_CSS_COMMENT_OR_STR_RE = re.compile(
    r"""(?P<str>'[^'\\]*(?:\\.[^'\\]*)*'|"[^"\\]*(?:\\.[^"\\]*)*")|/\*[^*]*(?:\*(?!/)[^*]*)*\*/"""
)
_RS_COMMENT_OR_STR_RE = re.compile(
    r"""(?P<str>(?<![A-Za-z0-9_])b?r(?P<rh>#*)"[\s\S]*?"(?P=rh)"""
    r'|(?<![A-Za-z0-9_])b?"[^"\\]*(?:\\[\s\S][^"\\]*)*"'
    r"""|(?<![A-Za-z0-9_])b?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\n])')"""
    r"""|//[^\n]*|/\*[^*]*(?:\*(?!/)[^*]*)*\*/"""
)
_NON_NL_RE = re.compile(r"[^\n]")


def _blank_comments(m: re.Match[str]) -> str:
    s = m.group("str")
    if s is not None:
        return s
    t = m.group(0)
    return _NON_NL_RE.sub(" ", t) if "\n" in t else " " * len(t)


def strip_ts_comments(src: str) -> str:
    if "//" not in src and "/*" not in src:
        return src
    return _C_COMMENT_OR_STR_RE.sub(_blank_comments, src)


def strip_css_comments(src: str) -> str:
    if "/*" not in src:
        return src
    return _CSS_COMMENT_OR_STR_RE.sub(_blank_comments, src)


def strip_rs_comments(src: str) -> str:
    if "//" not in src and "/*" not in src:
        return src
    return _RS_COMMENT_OR_STR_RE.sub(_blank_comments, src)


def _blank_strings_and_comments(src: str) -> str:
    """Replaces string contents and comments with spaces while keeping quotes/newlines."""
    def _rep(m: re.Match[str]) -> str:
        s = m.group("str")
        if s is not None and len(s) >= 2:
            inner = s[1:-1]
            mid = _NON_NL_RE.sub(" ", inner) if "\n" in inner else " " * len(inner)
            return s[0] + mid + s[-1]
        t = m.group(0)
        return _NON_NL_RE.sub(" ", t) if "\n" in t else " " * len(t)
    return _C_COMMENT_OR_STR_RE.sub(_rep, src)


def _blank_rs_strings(clean_src: str) -> str:
    """Replaces Rust string and char literal contents with spaces, preserving offsets/newlines."""
    def _rep(m: re.Match[str]) -> str:
        s = m.group(0)
        return _NON_NL_RE.sub(" ", s) if "\n" in s else " " * len(s)
    return _RS_COMMENT_OR_STR_RE.sub(_rep, clean_src)


def _line_starts(src: str) -> list[int]:
    starts = [0]
    idx = src.find("\n")
    while idx != -1:
        starts.append(idx + 1)
        idx = src.find("\n", idx + 1)
    return starts


def _line_of(starts: list[int], pos: int) -> int:
    return bisect_right(starts, pos)


def _is_word_start(src: str, pos: int) -> bool:
    if pos <= 0:
        return True
    ch = src[pos - 1]
    return not (ch.isalnum() or ch in ("_", "$"))


def _find_matching(masked: str, open_idx: int, open_ch: str, close_ch: str) -> int:
    """Finds matching closing delimiter in a comment/string-blanked buffer, or -1."""
    if open_idx < 0 or open_idx >= len(masked) or masked[open_idx] != open_ch:
        return -1
    depth = 1
    i = open_idx + 1
    n = len(masked)
    while i < n:
        no = masked.find(open_ch, i)
        nc = masked.find(close_ch, i)
        if nc == -1:
            return -1
        if no != -1 and no < nc:
            depth += 1
            i = no + 1
        else:
            depth -= 1
            if depth == 0:
                return nc
            i = nc + 1
    return -1


# ---------------------------------------------------------------------------
# Byte, cold `/` closure, and modulepreload measurements
# ---------------------------------------------------------------------------

_ESM_LINE_RE = re.compile(
    r"""(?m)^[ \t]*(?:"""
    r"""import[ \t]*(?!\(|type\b)(?:(?P<ibody>[^;()]*?)\bfrom[ \t]*)?(['"])(?P<ispec>[^'"\n]+)\2"""
    r"""|export[ \t]+(?:\{[^}]*\}|\*(?:[ \t]+as[ \t]+[A-Za-z_$][A-Za-z0-9_$]*)?)[ \t]*from[ \t]*(['"])(?P<espec>[^'"\n]+)\4"""
    r""")"""
)
_ESM_FAST_RE = re.compile(
    r"""(?:^|[;\n])[ \t]*(?:"""
    r"""import[ \t]*(?!\(|type\b)(?:(?P<ibody>[^;()]*?)\bfrom[ \t]*)?(['"])(?P<ispec>[^'"\n]+)\2"""
    r"""|export[ \t]+(?:\{[^}]*\}|\*(?:[ \t]+as[ \t]+[A-Za-z_$][A-Za-z0-9_$]*)?)[ \t]*from[ \t]*(['"])(?P<espec>[^'"\n]+)\4"""
    r""")"""
)


def _extract_static_esm_specs(js_src: str) -> list[str]:
    """Extracts static ESM import / re-export specifiers from compiled JS."""
    if "import" not in js_src and "export" not in js_src:
        return []
    pat = _ESM_FAST_RE if (";import" in js_src or ";export" in js_src or "; import" in js_src or "; export" in js_src) else _ESM_LINE_RE
    # Fast path: scan directly without copying/stripping the entire compiled bundle;
    # fall back to comment-stripped scan only if a match might sit inside a comment.
    out: list[str] = []
    seen: set[str] = set()
    need_strip = False
    for m in pat.finditer(js_src):
        pos = m.start()
        if js_src[pos:pos + 1] == ";":
            ln_start = js_src.rfind("\n", 0, pos) + 1
            if "//" in js_src[ln_start:pos]:
                need_strip = True
                break
        bc = js_src.rfind("/*", 0, pos)
        if bc != -1 and js_src.find("*/", bc + 2, pos) == -1:
            need_strip = True
            break
        spec = m.group("ispec") if m.group("ispec") is not None else m.group("espec")
        if spec not in seen:
            seen.add(spec)
            out.append(spec)
    if not need_strip:
        return out
    clean = strip_ts_comments(js_src)
    out.clear()
    seen.clear()
    for m in pat.finditer(clean):
        spec = m.group("ispec") if m.group("ispec") is not None else m.group("espec")
        if spec not in seen:
            seen.add(spec)
            out.append(spec)
    return out


def _parse_asset_pack_lazy(
    asset_pack_path: Path,
) -> tuple[set[str], set[str], bool, set[str], set[str], bool, bool]:
    """Reads lazy/extra UI slices, CSS scoping, and ESM/CSS packing flags from asset_pack.rs."""
    if not asset_pack_path.is_file():
        return set(DEFAULT_LAZY_UI_JS), set(DEFAULT_LAZY_UI_CSS), False, set(), set(), False, False
    raw = asset_pack_path.read_text(encoding="utf-8", errors="ignore")
    head = strip_rs_comments(raw[:16384]) if "LAZY_UI_JS" in raw[:16384] and "LAZY_UI_CSS" in raw[:16384] else strip_rs_comments(raw)
    consts = dict(re.findall(r'\bconst\s+([A-Z0-9_]+)\s*:\s*&str\s*=\s*"([^"]+)"\s*;', head))

    def _read_slice(name: str, fallback: frozenset[str]) -> set[str]:
        m = re.search(rf"\bconst\s+{name}\s*:\s*&\[&str\]\s*=\s*&\[([^\]]*)\]", head)
        if not m:
            return set(fallback)
        vals: set[str] = set()
        for tok in m.group(1).split(","):
            t = tok.strip()
            if not t:
                continue
            if t.startswith('"') and t.endswith('"'):
                vals.add(t[1:-1])
            elif t in consts:
                vals.add(consts[t])
        return vals or set(fallback)

    lazy_js = _read_slice("LAZY_UI_JS", DEFAULT_LAZY_UI_JS)
    lazy_css = _read_slice("LAZY_UI_CSS", DEFAULT_LAZY_UI_CSS)
    extra_js = _read_slice("EXTRA_UI_JS", frozenset())
    extra_css = _read_slice("EXTRA_UI_CSS", frozenset())
    has_esm_pack = "pack_ui_chunks(" in raw and "pack_plugin_chunks(" in raw
    has_css_minify = "append_minified_css_chunk(" in raw

    # Detect unconditional `for bundle in enabled_plugins { ... append_plugin_css(...); }`
    # (clients/web/src/asset_pack.rs:1408-1413) until active-route-only plugin CSS lands.
    all_plugin_css = False
    idx = raw.find("append_plugin_css(")
    if idx != -1:
        win = strip_rs_comments(raw[max(0, idx - 2048):idx + 2048])
        for m in re.finditer(r"\bfor\s+\w+\s+in\s+enabled_plugins\s*\{", win):
            end = _find_matching(win, m.end() - 1, "{", "}")
            if end != -1:
                body = win[m.end():end]
                if "append_plugin_css(" in body and not re.search(
                    r"\bactive_(?:plugin|plugins|route|name|page|bundle|idx)\b",
                    body,
                ):
                    all_plugin_css = True
                    break
    return lazy_js, lazy_css, all_plugin_css, extra_js, extra_css, has_esm_pack, has_css_minify


def _css_ident_like(ch: str) -> bool:
    return ch.isalnum() or ch in "_-.%" or ord(ch) >= 0x80


def _css_drop_space(prev: str, nxt: str) -> bool:
    if prev == ":" and nxt in ";})":
        return False
    if prev == "," and nxt == ")":
        return False
    return prev in "{};,>~:(" or nxt in "{};,>~)"


def _minify_css_bytes(data: bytes) -> bytes:
    """Mirrors `append_minified_css_chunk` in clients/web/src/asset_pack.rs."""
    if data.startswith(b"\xef\xbb\xbf"):
        data = data[3:]
    try:
        src = data.decode("utf-8")
    except UnicodeDecodeError:
        return b""
    out: list[str] = []
    n = len(src)
    i = 0
    pending_ws = False
    ws = " \t\r\n\x0c"
    while i < n:
        ch = src[i]
        if ch in ws:
            pending_ws = True
            i += 1
            continue
        if ch == "/" and i + 1 < n and src[i + 1] == "*":
            prev_ident = bool(out) and _css_ident_like(out[-1])
            end = src.find("*/", i + 2)
            i = n if end == -1 else end + 2
            if prev_ident and i < n and _css_ident_like(src[i]):
                pending_ws = True
            continue
        if pending_ws:
            if out and not _css_drop_space(out[-1], ch):
                out.append(" ")
            pending_ws = False
        if ch == "}" and out and out[-1] == ";":
            out.pop()
        if ch in ('"', "'"):
            q = ch
            out.append(ch)
            i += 1
            while i < n:
                c = src[i]
                out.append(c)
                i += 1
                if c == "\\" and i < n:
                    out.append(src[i])
                    i += 1
                elif c == q:
                    break
            continue
        if ch == "\\":
            out.append(ch)
            i += 1
            if i < n:
                out.append(src[i])
                i += 1
            continue
        if (
            i + 4 <= n
            and src[i:i + 4].lower() == "url("
            and not (out and _css_ident_like(out[-1]))
        ):
            j = i + 4
            while j < n and src[j] in ws:
                j += 1
            if j < n and src[j] not in ('"', "'"):
                while i < n:
                    c = src[i]
                    out.append(c)
                    i += 1
                    if c == "\\" and i < n:
                        out.append(src[i])
                        i += 1
                    elif c == ")":
                        break
                continue
        out.append(ch)
        i += 1
    return "".join(out).encode("utf-8")


def _resolve_ui_logical_js(lp: str) -> Path | None:
    if not lp.startswith("ui/"):
        return None
    parts = ["clients", "web"] + lp.split("/")[1:]
    cand = root / "/".join(parts[:-1] + ["dist", parts[-1]])
    if cand.is_file():
        return cand
    direct = root / "clients" / "web" / lp[len("ui/"):]
    if direct.is_file():
        return direct
    return None


def _ui_logical_from_dist_js(p: Path) -> str:
    """Inverts `_resolve_ui_logical_js` for `clients/web/.../dist/[sub/]file.{js,mjs}`."""
    rel = p.relative_to(root).as_posix()
    if rel.startswith("clients/web/"):
        rel = "ui/" + rel[len("clients/web/"):]
    parts = rel.split("/")
    for idx in range(len(parts) - 2, 0, -1):
        if parts[idx] == "dist":
            return "/".join(parts[:idx] + parts[idx + 1:])
    return rel


def _ui_wire_bucket_key(
    logical: str,
    standalone_id: str,
    extra_js: set[str],
    lazy_js: set[str],
) -> tuple[str, str]:
    """Maps a logical `ui/...` JS path to its `pack_ui_chunks` coarse wire bucket."""
    name = logical.rsplit("/", 1)[-1]
    stem = name[:-4] if name.endswith(".mjs") else name.removesuffix(".js")
    if (
        logical in lazy_js
        or logical in (
            "ui/boot.js",
            "ui/shell_boot.js",
            "ui/core/host/sse_worker.js",
        )
        or stem.endswith((".sw", ".worker"))
    ):
        return ("ui-standalone", standalone_id)
    if logical in extra_js:
        return ("ui-chunk", "components-extra")
    if logical.startswith("ui/theme/"):
        return ("ui-chunk", "theme")
    if logical.startswith("ui/core/"):
        return ("ui-chunk", "core")
    if logical.startswith("ui/components/"):
        return ("ui-chunk", "components-shell")
    return ("ui-standalone", standalone_id)


def _sum_packed_buckets_gz(
    buckets: dict[tuple[str, str], list[Path]],
    js_bytes: dict[Path, bytes],
    js_gz: dict[Path, int],
) -> int:
    """Computes total gzip-9 (mtime=0) bytes across packed coarse wire buckets."""
    total = 0
    for fps in buckets.values():
        if len(fps) == 1:
            p = fps[0]
            total += js_gz[p] if p in js_gz else _gz9_len(p.read_bytes())
        else:
            total += _gz9_len(
                b"\n".join(
                    js_bytes[p] if p in js_bytes else p.read_bytes()
                    for p in sorted(fps)
                )
            )
    return total


def _resolve_ui_logical_css(lp: str) -> Path | None:
    if lp in ("ui/theme.css", "ui/boot.css"):
        cand = root / "clients" / "web" / "dist" / lp.split("/", 1)[1]
        if cand.is_file():
            return cand
    direct = root / "clients" / "web" / lp[len("ui/"):] if lp.startswith("ui/") else root / lp
    return direct if direct.is_file() else None


def _resolve_bare_ui(spec: str) -> str | None:
    if spec == "@imp/theme":
        return "ui/theme/index.js"
    for pfx, target in (("@imp/core/", "ui/core/"), ("@imp/components/", "ui/components/")):
        if spec.startswith(pfx):
            tail = spec[len(pfx):]
            if tail and all(seg not in ("", ".", "..") for seg in tail.split("/")):
                return f"{target}{tail}" if tail.endswith((".js", ".mjs")) else f"{target}{tail}.js"
    return None


def _resolve_rel_posix(base_rel: str, spec: str) -> str | None:
    if not spec.startswith(("./", "../")):
        return None
    norm = posixpath.normpath(posixpath.join(posixpath.dirname(base_rel), spec))
    if norm.startswith("../") or norm == "..":
        return None
    if not norm.endswith((".js", ".mjs")):
        norm += ".js"
    return norm


def _discover_plugins(schema_errs: list[Finding]) -> list[dict[str, Any]]:
    plugin_cands: list[tuple[str, Path]] = []
    agent_dir = root / "agent"
    if agent_dir.is_dir() and not agent_dir.is_symlink():
        plugin_cands.append(("agents", agent_dir))
    plugins_dir = root / "packages"
    if plugins_dir.is_dir():
        plugin_cands.extend((p.name, p) for p in plugins_dir.iterdir())
    if not plugin_cands:
        return []
    out: list[dict[str, Any]] = []
    for pname, pdir in sorted(plugin_cands, key=lambda item: item[0]):
        if not pdir.is_dir() or pdir.is_symlink():
            continue
        ui_dir = pdir / "ui"
        if not ui_dir.is_dir():
            continue
        dist_dir = ui_dir / "dist"
        dist_js: list[Path] = []
        if dist_dir.is_dir():
            for dp, dns, fns in os.walk(dist_dir):
                dns[:] = sorted(d for d in dns if d not in SKIP_DIRS)
                for fn in sorted(fns):
                    if fn.endswith((".js", ".mjs")):
                        dist_js.append(Path(dp) / fn)
        manifest_p = pdir / "plugin.toml"
        enabled = True
        entry_rel = "ui/dist/index.js"
        styles: list[str] = []
        pages: list[dict[str, Any]] = []
        if manifest_p.is_file():
            mrel = manifest_p.relative_to(root).as_posix()
            try:
                md = tomllib.loads(manifest_p.read_text(encoding="utf-8"))
            except (tomllib.TOMLDecodeError, UnicodeDecodeError) as exc:
                schema_errs.append(Finding(f"{mrel}:1", f"failed to parse plugin manifest: {exc}"))
                continue
            plugin_cfg = md.get("plugin")
            if plugin_cfg is None:
                plugin_cfg = {}
            elif not isinstance(plugin_cfg, dict):
                schema_errs.append(Finding(f"{mrel}:1", "`[plugin]` must be a TOML table"))
                continue
            de = plugin_cfg.get("default_enabled", md.get("default_enabled", True))
            enabled = de is not False
            ui_raw = md.get("ui")
            if ui_raw is None:
                ui_cfg = {}
            elif isinstance(ui_raw, dict):
                ui_cfg = ui_raw
            else:
                schema_errs.append(Finding(f"{mrel}:1", "`[ui]` must be a TOML table"))
                continue
            if isinstance(ui_cfg.get("entry"), str) and ui_cfg["entry"].strip():
                entry_rel = ui_cfg["entry"].strip().removeprefix("./")
            if isinstance(ui_cfg.get("styles"), list):
                styles = [s.strip().removeprefix("./") for s in ui_cfg["styles"] if isinstance(s, str)]
            if isinstance(ui_cfg.get("pages"), list):
                pages = [pg for pg in ui_cfg["pages"] if isinstance(pg, dict)]
        if not styles:
            styles = [p.relative_to(pdir).as_posix() for p in sorted(ui_dir.glob("*.css")) if p.is_file()]
        has_boot = (pdir / "ui" / "dist" / "boot.js").is_file()
        has_entry = (pdir / entry_rel).is_file()
        out.append({
            "name": pname,
            "dir": pdir,
            "enabled": enabled,
            "dist_js": dist_js,
            "entry_rel": entry_rel,
            "has_entry": has_entry,
            "has_boot": has_boot,
            "styles": styles,
            "pages": pages,
        })
    return out


def _gz9_len(data: bytes) -> int:
    return len(gzip.compress(data, compresslevel=9, mtime=0))


def _measure_bundles(plugins: list[dict[str, Any]], schema_errs: list[Finding]) -> dict[str, Any]:
    ui_dir = root / "clients" / "web"
    ui_dist_js: list[Path] = []
    if ui_dir.is_dir():
        for dp, dns, fns in os.walk(ui_dir):
            dns[:] = sorted(d for d in dns if d not in SKIP_DIRS)
            dpath = Path(dp)
            if "dist" not in dpath.relative_to(ui_dir).parts:
                continue
            for fn in sorted(fns):
                if fn.endswith((".js", ".mjs")):
                    ui_dist_js.append(dpath / fn)

    all_js: list[Path] = list(ui_dist_js)
    for pl in plugins:
        all_js.extend(pl["dist_js"])

    js_bytes: dict[Path, bytes] = {}
    js_gz: dict[Path, int] = {}

    def _read_and_gz(p: Path) -> tuple[Path, bytes, int]:
        b = p.read_bytes()
        return p, b, _gz9_len(b)

    if len(all_js) >= 8:
        with ThreadPoolExecutor(max_workers=8) as pool:
            for p, b, gz in pool.map(_read_and_gz, all_js):
                js_bytes[p] = b
                js_gz[p] = gz
    else:
        for p in all_js:
            p, b, gz = _read_and_gz(p)
            js_bytes[p] = b
            js_gz[p] = gz

    specs_cache: dict[Path, list[str]] = {}

    def _specs_for(p: Path) -> list[str]:
        hit = specs_cache.get(p)
        if hit is None:
            raw = js_bytes[p] if p in js_bytes else p.read_bytes()
            hit = _extract_static_esm_specs(raw.decode("utf-8", errors="ignore"))
            specs_cache[p] = hit
        return hit

    def _plugin_dist_closure(pdir: Path, dist_set: set[Path], seeds: list[str]) -> set[Path]:
        seen_p: set[Path] = set()
        q: deque[str] = deque()
        for s in seeds:
            sp = pdir / s
            if sp in dist_set and sp not in seen_p:
                seen_p.add(sp)
                q.append(s)
        while q:
            cur_rel = q.popleft()
            for spec in _specs_for(pdir / cur_rel):
                nxt = _resolve_rel_posix(cur_rel, spec)
                if nxt is None:
                    continue
                np = pdir / nxt
                if np in dist_set and np not in seen_p:
                    seen_p.add(np)
                    q.append(nxt)
        return seen_p

    # Per-plugin ui/dist entry static-import closure (within the plugin's own ui/dist)
    # and max secondary (non-entry-closure) chunk.
    plugin_entry_gz: dict[str, int] = {}
    plugin_lazy_max_gz: dict[str, int] = {}
    plugin_lazy_max_file: dict[str, str] = {}
    plugin_pack_eager: dict[str, set[Path]] = {}
    for pl in plugins:
        if not pl["dist_js"]:
            continue
        pdir: Path = pl["dir"]
        dist_set = set(pl["dist_js"])
        seeds: list[str] = []
        if pl["has_boot"]:
            seeds.append("ui/dist/boot.js")
        if pl["has_entry"] and pl["entry_rel"] not in seeds:
            seeds.append(pl["entry_rel"])
        seen_p = _plugin_dist_closure(pdir, dist_set, seeds) if seeds else set(dist_set)
        # Mirror `pack_plugin_chunks`: pack only the primary-seeded eager closure
        # (`ui/dist/boot.js` when present, else declared entry) when >= 2 modules.
        if pl["has_boot"]:
            primary_eager = _plugin_dist_closure(pdir, dist_set, ["ui/dist/boot.js"])
        elif pl["has_entry"]:
            primary_eager = seen_p
        else:
            primary_eager = set()
        if len(primary_eager) >= 2:
            plugin_pack_eager[pl["name"]] = primary_eager
        plugin_entry_gz[pl["name"]] = sum(js_gz[p] for p in seen_p)
        max_gz = 0
        max_rel = ""
        for p in sorted(dist_set - seen_p):
            g = js_gz[p]
            if g > max_gz:
                max_gz = g
                max_rel = p.relative_to(root).as_posix()
        plugin_lazy_max_gz[pl["name"]] = max_gz
        if max_rel:
            plugin_lazy_max_file[pl["name"]] = max_rel

    # Cold `/` modulepreload + JS closure (mirrors collect_mvp_modulepreloads_for_route
    # in clients/web/src/asset_pack.rs:4960-5095).
    (
        lazy_js,
        lazy_css,
        all_plugin_css,
        extra_js,
        extra_css,
        has_esm_pack,
        has_css_minify,
    ) = _parse_asset_pack_lazy(ui_dir / "src" / "asset_pack.rs")

    if has_esm_pack:
        # Mirror `pack_ui_chunks` + `pack_plugin_chunks` coarse wire buckets across
        # every shipped JS file in `all_js` (exact 1:1 coverage, zero dropped or
        # double-counted files) so modular TS splitting is not penalized by per-file
        # gzip header/dictionary overhead.
        ws_buckets: dict[tuple[str, str], list[Path]] = {}
        for p in ui_dist_js:
            lp = _ui_logical_from_dist_js(p)
            bkey = _ui_wire_bucket_key(
                lp, p.relative_to(root).as_posix(), extra_js, lazy_js
            )
            ws_buckets.setdefault(bkey, []).append(p)
        for pl in plugins:
            if not pl["dist_js"]:
                continue
            eager = plugin_pack_eager.get(pl["name"], set())
            for p in pl["dist_js"]:
                bkey = (
                    (f"pl:{pl['name']}", "entry")
                    if p in eager
                    else (f"pl:{pl['name']}", p.relative_to(root).as_posix())
                )
                ws_buckets.setdefault(bkey, []).append(p)
        covered = [p for fps in ws_buckets.values() for p in fps]
        if len(covered) != len(all_js) or set(covered) != set(all_js):
            raise RuntimeError(
                f"workspace_js_gz_bytes bucket coverage mismatch: {len(covered)} vs {len(all_js)}"
            )
        workspace_js_gz = _sum_packed_buckets_gz(ws_buckets, js_bytes, js_gz)
    else:
        workspace_js_gz = sum(js_gz.values())
    manifest_keys: set[str] | None = None
    manifest_p = ui_dir / "dist" / "asset_manifest.json"
    if manifest_p.is_file():
        mrel = manifest_p.relative_to(root).as_posix()
        try:
            mj = json.loads(manifest_p.read_text(encoding="utf-8"))
        except (json.JSONDecodeError, UnicodeDecodeError) as exc:
            schema_errs.append(Finding(f"{mrel}:1", f"failed to parse asset manifest: {exc}"))
        else:
            if not isinstance(mj, dict):
                schema_errs.append(Finding(f"{mrel}:1", "asset manifest root must be a JSON object"))
            elif "assets" in mj and not isinstance(mj["assets"], dict):
                schema_errs.append(Finding(f"{mrel}:1", "asset manifest `assets` must be a JSON object"))
            elif isinstance(mj.get("assets"), dict):
                manifest_keys = set(mj["assets"].keys())

    enabled_plugins = [pl for pl in plugins if pl["enabled"]]
    shell_pl = next((pl for pl in enabled_plugins if pl["has_boot"]), None)

    # Resolve default active-route plugin by (default_priority, nav_order, page.id, plugin.name).
    page_cands: list[tuple[tuple[int, int, str, str], dict[str, Any], dict[str, Any]]] = []
    for pl in enabled_plugins:
        for pg in pl["pages"]:
            pid = str(pg.get("id", ""))
            if not pid:
                continue
            dp = pg.get("default_priority", 100)
            no = pg.get("nav_order", 100)
            key = (
                int(dp) if isinstance(dp, int) and not isinstance(dp, bool) else 100,
                int(no) if isinstance(no, int) and not isinstance(no, bool) else 100,
                pid,
                pl["name"],
            )
            page_cands.append((key, pl, pg))
    active_pl: dict[str, Any] | None = None
    if page_cands:
        _, best_pl, best_pg = min(page_cands, key=lambda x: x[0])
        if best_pg.get("mode", "module") == "module" and best_pl["has_entry"]:
            active_pl = best_pl

    pl_by_name = {pl["name"]: pl for pl in enabled_plugins}
    seen_nodes: set[tuple[str, str]] = set()
    closure_paths: list[Path] = []
    closure_nodes: list[tuple[str, str, Path]] = []
    bfs: deque[tuple[str, str, Path]] = deque()

    def _enqueue_ui(lp: str) -> None:
        if lp in lazy_js:
            return
        if manifest_keys is not None and lp not in manifest_keys:
            return
        node = ("ui", lp)
        if node in seen_nodes:
            return
        fp = _resolve_ui_logical_js(lp)
        if fp is None:
            return
        seen_nodes.add(node)
        closure_paths.append(fp)
        closure_nodes.append(("ui", lp, fp))
        bfs.append(("ui", lp, fp))

    def _enqueue_pl(pname: str, rel: str) -> None:
        pl = pl_by_name.get(pname)
        if pl is None:
            return
        node = (f"pl:{pname}", rel)
        if node in seen_nodes:
            return
        fp = pl["dir"] / rel
        if not fp.is_file():
            return
        seen_nodes.add(node)
        closure_paths.append(fp)
        closure_nodes.append((f"pl:{pname}", rel, fp))
        bfs.append((f"pl:{pname}", rel, fp))

    if shell_pl is not None:
        _enqueue_pl(shell_pl["name"], "ui/dist/boot.js")
    else:
        _enqueue_ui("ui/boot.js")
    if active_pl is not None and (shell_pl is None or active_pl["name"] != shell_pl["name"]):
        _enqueue_pl(active_pl["name"], active_pl["entry_rel"])

    while bfs:
        kind, cur_rel, fp = bfs.popleft()
        for spec in _specs_for(fp):
            bare = _resolve_bare_ui(spec)
            if bare is not None:
                _enqueue_ui(bare)
            else:
                nxt = _resolve_rel_posix(cur_rel, spec)
                if nxt is not None:
                    if kind == "ui":
                        _enqueue_ui(nxt)
                    else:
                        _enqueue_pl(kind[3:], nxt)

    uses_extra_ui = any(k == "ui" and r in extra_js for k, r, _ in closure_nodes)
    if has_esm_pack:
        # Mirror `pack_ui_chunks` + `pack_plugin_chunks` coarse wire buckets so
        # cold_root_modulepreload_count and cold_root_js_gz_bytes track packed chunks
        # (and immediately jump if cold `/` pulls `@imp/components-extra` or a new worker).
        buckets: dict[tuple[str, str], list[Path]] = {}
        for kind, cur_rel, fp in closure_nodes:
            if kind == "ui":
                bkey = _ui_wire_bucket_key(cur_rel, cur_rel, extra_js, lazy_js)
            elif cur_rel.startswith("ui/dist/"):
                bkey = (kind, "entry")
            else:
                bkey = (kind, cur_rel)
            buckets.setdefault(bkey, []).append(fp)
        cold_root_js_gz = _sum_packed_buckets_gz(buckets, js_bytes, js_gz)
        modulepreload_count = len(buckets)
    else:
        cold_root_js_gz = sum(js_gz[p] if p in js_gz else _gz9_len(p.read_bytes()) for p in closure_paths)
        modulepreload_count = len(closure_paths)
    # Also honor explicit <link rel="modulepreload"> tags in static shell/index HTML if larger.
    for html_name in ("index.html", "shell.html"):
        hp = ui_dir / "dist" / html_name
        if hp.is_file():
            htxt = hp.read_text(encoding="utf-8", errors="ignore")
            n_links = len(re.findall(r"""<link\b[^>]*\brel\s*=\s*['"]modulepreload['"]""", htxt, re.I))
            if n_links > modulepreload_count:
                modulepreload_count = n_links

    # Cold `/` CSS closure (mirrors ordered_ui_css_keys + per-plugin bundle.css in asset_pack.rs).
    ui_css_keys: list[str] = []
    if manifest_keys is not None:
        if "ui/theme.css" in manifest_keys:
            ui_css_keys.append("ui/theme.css")
            for extra in (
                "ui/theme/themes/warm-paper.css",
                "ui/theme/themes/terminal.css",
                "ui/theme/themes/terminal-one-dark.css",
                "ui/boot.css",
            ):
                if extra in manifest_keys:
                    ui_css_keys.append(extra)
            for k in sorted(manifest_keys):
                if k.startswith("ui/components/") and k.endswith(".css") and k not in lazy_css:
                    ui_css_keys.append(k)
    else:
        for lp in ("ui/theme.css", "ui/boot.css"):
            if _resolve_ui_logical_css(lp) is not None:
                ui_css_keys.append(lp)
        comp_dir = ui_dir / "components"
        if comp_dir.is_dir():
            for cp in sorted(comp_dir.glob("*.css")):
                lp = f"ui/components/{cp.name}"
                if lp not in lazy_css:
                    ui_css_keys.append(lp)

    def _read_css(p: Path) -> bytes:
        raw_css = p.read_bytes()
        return _minify_css_bytes(raw_css) if has_css_minify else raw_css

    ui_css_parts: list[bytes] = []
    ui_extra_css_parts: list[bytes] = []
    for lp in ui_css_keys:
        if lp in extra_css:
            if uses_extra_ui:
                cp = _resolve_ui_logical_css(lp)
                if cp is not None:
                    ui_extra_css_parts.append(_read_css(cp))
            continue
        cp = _resolve_ui_logical_css(lp)
        if cp is not None:
            ui_css_parts.append(_read_css(cp))
    cold_root_css_gz = _gz9_len(b"\n".join(ui_css_parts)) if ui_css_parts else 0
    if ui_extra_css_parts:
        cold_root_css_gz += _gz9_len(b"\n".join(ui_extra_css_parts))

    css_plugins: list[dict[str, Any]] = []
    if all_plugin_css:
        css_plugins = list(enabled_plugins)
    else:
        if shell_pl is not None:
            css_plugins.append(shell_pl)
        if active_pl is not None and (shell_pl is None or active_pl["name"] != shell_pl["name"]):
            css_plugins.append(active_pl)
    for pl in css_plugins:
        parts: list[bytes] = []
        for srel in pl["styles"]:
            sp = pl["dir"] / srel
            if sp.is_file():
                parts.append(_read_css(sp))
        if parts:
            cold_root_css_gz += _gz9_len(b"\n".join(parts))

    return {
        "metrics": {
            "workspace_js_gz_bytes": workspace_js_gz,
            "cold_root_js_gz_bytes": cold_root_js_gz,
            "cold_root_css_gz_bytes": cold_root_css_gz,
            "cold_root_modulepreload_count": modulepreload_count,
        },
        "plugin_entry_gz_bytes": plugin_entry_gz,
        "plugin_lazy_chunk_gz_bytes": plugin_lazy_max_gz,
        "plugin_lazy_chunk_max_file": plugin_lazy_max_file,
        "disk_plugins": set(plugin_entry_gz.keys()),
        "cold_root_css_all_plugins": all_plugin_css,
        "shell_plugin": shell_pl["name"] if shell_pl else None,
        "active_plugin": active_pl["name"] if active_pl else None,
    }


# ---------------------------------------------------------------------------
# 9 structural anti-pattern bans (specs/instant-local-ui.md §6.1)
# ---------------------------------------------------------------------------

def _walk_prod_files(tops: list[Path], exts: tuple[str, ...]) -> list[tuple[Path, str]]:
    out: list[tuple[Path, str]] = []
    for top in tops:
        if not top.is_dir():
            continue
        for dp, dns, fns in os.walk(top):
            dns[:] = sorted(d for d in dns if d not in SKIP_DIRS and d != "dist")
            dpath = Path(dp)
            for fn in sorted(fns):
                if not fn.endswith(exts):
                    continue
                if fn.endswith((".test.ts", ".spec.ts", ".d.ts", "_test.rs", "_tests.rs")):
                    continue
                p = dpath / fn
                out.append((p, p.relative_to(root).as_posix()))
    return out


_INT_CONST_RE = re.compile(
    r"(?m)const\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::\s*number\s*)?=\s*([0-9][0-9_]*)[ \t]*(?:as\s+const[ \t]*)?(?:;|,|//|$)"
)
_EXPORT_INT_CONST_RE = re.compile(
    r"(?m)^[ \t]*export\s+const\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::\s*number\s*)?=\s*([0-9][0-9_]*)[ \t]*(?:as\s+const[ \t]*)?(?:;|,|//|$)"
)
_LAZY_MOD_SPEC_RE = re.compile(
    r"^(?:\./|\.\./)(?:.*/)?(?:settings|feedback|omnibox)(?:\.(?:m?js|ts))?$"
)
# Hard-0 S9 sub-locks: `settings`/`feedback` lazy split (S3d) and `0` full-store `Edges`
# dump (`src: null, dst: null`, S5f) may never regress behind unrelated legacy-violation headroom.
_HARD_ZERO_LAZY_SPEC_DETAIL_RE = re.compile(
    r"^static import of lazy module `(?:\./|\.\./)(?:.*/)?(?:settings|feedback)(?:\.(?:m?js|ts))?` in `(?:boot|shell)\.ts`"
)
_HARD_ZERO_FULL_EDGES_DETAIL = "unbounded `Edges` read with both `src: null` and `dst: null`"
_INACTIVE_PLUGIN_SPEC_RE = re.compile(
    r"(?:(?:^|/)(?:packages|plugins)/([A-Za-z0-9_-]+)/ui(?:/|$)|^(?:\.\./)*(agent)/ui(?:/|$)|^\.\./\.\./([A-Za-z0-9_-]+)/ui(?:/|$)|^@imp/plugin-([A-Za-z0-9_-]+)(?:/|$))"
)
_TS_IMPORT_STMT_RE = re.compile(
    r"""(?:^|[;\n])\s*(?P<kw>import|export)\s+(?P<body>[^;]*?)\bfrom\s*(['"])(?P<spec>[^'"]+)\3"""
)
_TS_SIDE_IMPORT_RE = re.compile(r"""(?:^|[;\n])\s*import\s*(['"])(?P<spec>[^'"]+)\1""")
_EDGES_OBJ_RE = re.compile(r"\bEdges\s*(?::|\()\s*\{")
_REACTION_LIMIT_RE = re.compile(
    r"\bREACTION_QUERY_LIMIT\s*(?::\s*number\s*)?=\s*([0-9][0-9_]*)\b"
)
_STATE_QUERY_RE = re.compile(
    r"\bstate\??\.(?P<fn>query|queryTable)(?:!|\?\.)?\s*(?:<[^>()]*>\s*)?\("
)
_QUERY_TABLE_SAFE_RE = re.compile(r"\bqueryTableSafe\s*\(")
_NET_CALL_RE = re.compile(
    r"(?:\b(?:fetch|fetchImpl|fetchJson)\s*\(|\bclient\??\.(?:get|getJson|fetch|request)\s*\()"
)
_INIT_READ_RE = re.compile(
    r"(?:\b(?:fetch|fetchImpl|fetchJson)\s*\(|\bclient\??\.(?:get|getJson|fetch|request)\s*\(|\bstate\??\.(?:query|queryTable)(?:!|\?\.)?\s*\()"
)
_FN_DECL_RE = re.compile(
    r"(?:\bfunction\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?:<[^>()]*>)?\s*\("
    r"|\b(?:const|let)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::[^=;\n]+)?=\s*(?:async\s*)?(?:function\b[^{]*|\([^)]*\)\s*(?::(?:(?!=>)[^\n])+)?=>))"
)
_BADGE_INIT_PAT = (
    r"(?:init|mount|attach|create|register|setup|start|watch|refresh)[A-Za-z0-9_]*(?:NavBadge|NavSlot|NavPlugin|BadgeWatcher|BadgePoller|BadgeSync|BadgeController)[A-Za-z0-9_]*"
    r"|(?:init|mount|attach|register|setup|start|watch|refresh)[A-Za-z0-9_]*Badge[A-Za-z0-9_]*"
)
_BADGE_INIT_NAME_RE = re.compile(rf"^(?:{_BADGE_INIT_PAT})$")
_BADGE_INIT_QUICK_RE = re.compile(rf"(?:registerWorkbenchPlugin|{_BADGE_INIT_PAT})\b")
_SYNC_DIRECT_RE = re.compile(
    r"\bsync\??\.value\??\.lastSeq\b|\bsync\s*\(\s*\)\??\.lastSeq\b"
)
_SYNC_BARE_RE = re.compile(r"(?<![A-Za-z0-9_$.])sync\??\.lastSeq\b")
_SYNC_VAL_BIND_RE = re.compile(
    r"\b(?:const|let)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*[^;\n]*\bsync\??\.value\b"
)
_SYNC_PEEK_BIND_RE = re.compile(
    r"\b(?:const|let)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*[^;\n]*\bsync\??\.peek\s*\("
)
_SYNC_SUB_RE = re.compile(r"\bsync\??\.subscribe\s*\(")
_SET_INTERVAL_RE = re.compile(r"\bsetInterval\s*\(")
_BLOB_THUMB_RE = re.compile(r"[?&](?:thumb|w)=")
_HTML_IMG_SRC_RE = re.compile(r"""<img\b[^>]*\bsrc\s*=\s*(['"]?)([^'">\s]*?/api/blobs/[^'">\s]*)\1""", re.I)
_JS_SRC_BLOB_RE = re.compile(
    r"""(?:\.src\s*=\s*|setAttribute\s*\(\s*['"]src['"]\s*,\s*|\bsrc\s*:\s*)(['"`])([^'"`]*?/api/blobs/[^'"`]*)\1"""
)
_BLOB_VAR_RE = re.compile(
    r"""\b(?:const|let)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*[^;\n]*(['"`])([^'"`]*?/api/blobs/[^'"`]+)\2"""
)
_HTML_MEDIA_TAG_RE = re.compile(r"<(?P<tag>img|video)\b(?P<attrs>[^>]*)>", re.I)
_CREATE_MEDIA_RE = re.compile(r"""createElement\s*\(\s*['"](?P<tag>img|video)['"]\s*\)""")
_LAYOUT_READ_WORDS = ("offsetHeight", "scrollHeight", "getBoundingClientRect", "getComputedStyle")
_LAYOUT_READ_RE = re.compile(r"(?:offsetHeight|scrollHeight|getBoundingClientRect|getComputedStyle)\b")
_DOM_WRITE_RE = re.compile(
    r"(?:\.style(?:\.[A-Za-z_$][A-Za-z0-9_$]*\s*=(?!=)|\.setProperty\s*\(|\.removeProperty\s*\(|\.cssText\s*=(?!=))"
    r"|\.classList\.(?:add|remove|toggle|replace)\s*\("
    r"|\.className\s*=(?!=)"
    r"|\.(?:setAttribute|removeAttribute|toggleAttribute)\s*\("
    r"|\.(?:textContent|innerHTML|outerHTML|innerText)\s*=(?!=)"
    r"|\.(?:appendChild|append|prepend|insertBefore|replaceChildren|replaceChild|removeChild|remove)\s*\("
    r"|\.(?:scrollTop|scrollLeft)\s*=(?!=))"
)
_SCROLL_LISTENER_RE = re.compile(r"""addEventListener\s*\(\s*['"]scroll['"]\s*,""")
_ONSCROLL_RE = re.compile(r"\.onscroll\s*=\s*")
_SCROLL_FN_RE = re.compile(r"function\s+(?:onScroll|handleScroll)[A-Za-z0-9_]*\s*\(")
_LOOP_RE = re.compile(r"(?:for|while)\s*\(|do\s*\{|\.forEach\s*\(")
_RAF_RE = re.compile(r"\brequestAnimationFrame\s*\(")
_LAYOUT_ANIM_PROP_RE = re.compile(
    r"^(?:width|height|min-width|max-width|min-height|max-height|top|left|margin(?:-(?:top|right|bottom|left|inline|block)(?:-(?:start|end))?)?|padding(?:-(?:top|right|bottom|left|inline|block)(?:-(?:start|end))?)?)$"
)
_LAYOUT_TRANS_PROP_RE = re.compile(
    r"(?<![A-Za-z0-9_-])(?:"
    r"(?:min-|max-)?(?:width|height)|top|left|all"
    r"|margin(?:-(?:top|right|bottom|left|inline|block)(?:-(?:start|end))?)?"
    r"|padding(?:-(?:top|right|bottom|left|inline|block)(?:-(?:start|end))?)?"
    r")(?![A-Za-z0-9_-])"
)
_SPEC_ROW_CLASSES = (
    ".imp-feed-item",
    ".imp-message",
    ".imp-list-row",
    ".imp-table-row",
    ".swarm-msg",
    ".swarm-agent-row",
    ".tasks-row",
)
_SPEC_ROW_CLASS_RES = tuple(
    (rcls, re.compile(rf"(?:^|[\s>+~]){re.escape(rcls)}$"))
    for rcls in _SPEC_ROW_CLASSES
)
# Canonical repo-present scoped/class row selectors paired with the §6.1 list.
_CANONICAL_ROW_SELECTORS: tuple[tuple[str, str, str, re.Pattern[str]], ...] = tuple(
    (crel, scope_tok, target_sel, re.compile(rf"(?:^|[\s>+~]){re.escape(target_sel)}$"))
    for crel, scope_tok, target_sel in (
        ("clients/web/components/message.css", "imp-message", ":scope"),
        ("clients/web/components/list.css", "imp-list", "[data-list-managed]"),
        ("clients/web/components/table.css", "imp-table", "[data-part='row']"),
        ("packages/swarm/ui/feed.css", ".swarm-entry", ":scope"),
        ("packages/tasks/ui/tasks.css", "", ".imp-tasks-card"),
    )
)
# Temporarily accepts pre-M1 `run_conditional_json_for_*` and `build_*_etag_response`
# (plus `settings_private_etag_response` / `if_none_match_*`) helpers; narrow to
# `DomainRevTable` once M1 lands.
_ETAG_HELPER_RE = re.compile(
    r"\b(?:DomainRevTable|domain_rev_etag|domain_rev_json|run_conditional_json_for_[A-Za-z0-9_]+"
    r"|build_private_weak_etag_response|build_json_etag_response|settings_private_etag_response"
    r"|if_none_match_weak|if_none_match_hit)\b"
)
_NO_STORE_ANNOT_RE = re.compile(r"\bno_store_json\b")
_NON_JSON_HANDLER_RE = re.compile(
    r"\bSse\s*<|\bSse::new\b|text/event-stream|serve_blob\s*\(|build_blob_response\s*\(|text/html|\bHtml\s*<"
)
_CSS_TOK_RE = re.compile(r"""'(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*"|[{};]""")
_CSS_CLS_END_RE = re.compile(r"\.([A-Za-z0-9_-]+)$")
_CSS_ALLOWED_GATE_RE = re.compile(r"""\[data-busy\s*=\s*['"]?true['"]?\]|:focus-visible\b""")
_TS_SIMPLE_NEEDLES = (
    "REACTION_QUERY_LIMIT", "state.query", "state?.query", "queryTableSafe",
    "lastSeq", "setInterval", "/api/blobs/", "<img", "<video", "<IMG", "<VIDEO",
    "offsetHeight", "scrollHeight", "getBoundingClientRect", "getComputedStyle",
)


def _is_type_only_import_body(body: str) -> bool:
    b = body.strip()
    if b.startswith("type ") or b.startswith("type{"):
        return True
    if b.startswith("{") and b.endswith("}"):
        items = [it.strip() for it in b[1:-1].split(",") if it.strip()]
        return bool(items) and all(re.match(r"^type\s+[A-Za-z_$]", it) for it in items)
    return False


def _top_level_props(obj_clean: str, obj_masked: str) -> list[tuple[str, str]]:
    """Extracts top-level `key: value` pairs from the interior of `{ ... }`."""
    props: list[tuple[str, str]] = []
    depth = 0
    seg_start = 0
    n = len(obj_masked)
    segs: list[str] = []
    for i in range(n):
        ch = obj_masked[i]
        if ch in "{[(":
            depth += 1
        elif ch in "}])":
            depth = max(0, depth - 1)
        elif ch == "," and depth == 0:
            segs.append(obj_clean[seg_start:i])
            seg_start = i + 1
    segs.append(obj_clean[seg_start:])
    for seg in segs:
        s = seg.strip()
        if not s or s.startswith("..."):
            continue
        m = re.match(r"^([A-Za-z_$][A-Za-z0-9_$]*)\s*:\s*([\s\S]+)$", s)
        if m:
            props.append((m.group(1), m.group(2).strip()))
        elif re.fullmatch(r"[A-Za-z_$][A-Za-z0-9_$]*", s):
            props.append((s, s))
    return props


def _split_top_level_args(expr: str) -> list[str] | None:
    """Splits a comma-separated argument list at depth 0; returns None if unbalanced."""
    parts: list[str] = []
    depth = 0
    start = 0
    for i, ch in enumerate(expr):
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
            if depth < 0:
                return None
        elif ch == "," and depth == 0:
            parts.append(expr[start:i])
            start = i + 1
    if depth != 0:
        return None
    parts.append(expr[start:])
    return parts


def _resolve_int_bound(expr: str, consts: dict[str, int]) -> int | None:
    e = re.sub(r"\s+as\s+const\s*$", "", expr.strip())
    if re.fullmatch(r"[0-9][0-9_]*", e):
        return int(e.replace("_", ""))
    if e in consts:
        return consts[e]
    mm = re.fullmatch(r"Math\.min\s*\(([\s\S]+)\)", e)
    if mm:
        args = _split_top_level_args(mm.group(1))
        if args is None:
            return None
        bounds = []
        for arg in args:
            v = _resolve_int_bound(arg, consts)
            if v is not None:
                bounds.append(v)
        if bounds:
            return min(bounds)
    return None


def _index_ts_functions(clean: str, masked: str) -> list[tuple[str, int, int]]:
    """Returns (name, body_start, body_end) for named functions and arrow consts."""
    fns: list[tuple[str, int, int]] = []
    for m in _FN_DECL_RE.finditer(clean):
        name = m.group(1) or m.group(2)
        if not name:
            continue
        pos = m.end()
        if m.group(1):
            # Advance past parameter list `(...)` to opening `{`.
            close_p = _find_matching(masked, pos - 1, "(", ")")
            if close_p == -1:
                continue
            pos = close_p + 1
        elif m.group(0).endswith("=>"):
            # Distinguish block-bodied `=> { ... }` from expression-bodied `=> fn({ ... });`.
            p = pos
            while p < len(masked) and masked[p].isspace():
                p += 1
            if p < len(masked) and masked[p] == "{":
                end = _find_matching(masked, p, "{", "}")
                if end != -1:
                    fns.append((name, p + 1, end))
            else:
                semi = masked.find(";", p)
                if semi != -1:
                    fns.append((name, p, semi))
            continue
        # Find `{` before `;` (skipping overload/type signatures).
        brace = masked.find("{", pos)
        semi = masked.find(";", pos)
        if brace != -1 and (semi == -1 or brace < semi):
            # Skip inline object return types like `): { a: string } {` by checking if followed by `{`.
            end = _find_matching(masked, brace, "{", "}")
            if end == -1:
                continue
            nxt = end + 1
            while nxt < len(masked) and masked[nxt].isspace():
                nxt += 1
            if nxt < len(masked) and masked[nxt] == "{":
                end2 = _find_matching(masked, nxt, "{", "}")
                if end2 != -1:
                    brace, end = nxt, end2
            fns.append((name, brace + 1, end))
        elif m.group(2) and semi != -1:
            fns.append((name, pos, semi))
    return fns


def _raf_spans(masked: str, start: int, end: int) -> list[tuple[int, int]]:
    spans: list[tuple[int, int]] = []
    for m in _RAF_RE.finditer(masked, start, end):
        cp = _find_matching(masked, m.end() - 1, "(", ")")
        if cp != -1:
            spans.append((m.start(), cp))
    return spans


def _in_spans(pos: int, spans: list[tuple[int, int]]) -> bool:
    return any(a <= pos < b for a, b in spans)


def _has_layout_style_contain(val: str) -> bool:
    toks = set(val.lower().replace("!important", "").split())
    return "content" in toks or "strict" in toks or ("layout" in toks and "style" in toks)


def _read_texts_parallel(items: list[tuple[Path, str]]) -> list[tuple[str, str]]:
    def _rd(item: tuple[Path, str]) -> tuple[str, str]:
        return item[1], item[0].read_text(encoding="utf-8", errors="ignore")
    if len(items) >= 8:
        with ThreadPoolExecutor(max_workers=8) as pool:
            return list(pool.map(_rd, items))
    return [_rd(it) for it in items]


def _parse_css_rules(clean: str, starts: list[int]) -> list[tuple[tuple[str, ...], str, int, list[tuple[str, str, int]]]]:
    """Lightweight CSS block parser returning (ancestor_headers, header, line, [(prop, val, line)])."""
    rules: list[tuple[tuple[str, ...], str, int, list[tuple[str, str, int]]]] = []
    stack: list[tuple[str, int, list[tuple[str, str, int]]]] = []
    buf_start = 0

    def _flush_decl(seg_start: int, seg_end: int) -> None:
        if not stack:
            return
        raw = clean[seg_start:seg_end]
        if ":" not in raw:
            return
        prop, val = raw.split(":", 1)
        p = prop.strip().lower()
        v = val.strip()
        if p and v and not p.startswith("@") and " " not in p and "\n" not in p:
            ln = bisect_right(starts, seg_start + (len(raw) - len(raw.lstrip())))
            stack[-1][2].append((p, v, ln))

    for m in _CSS_TOK_RE.finditer(clean):
        tok = m.group(0)
        if len(tok) != 1:
            continue
        i = m.start()
        if tok == "{":
            hdr_raw = clean[buf_start:i]
            hdr = " ".join(hdr_raw.split())
            ln = bisect_right(starts, buf_start + (len(hdr_raw) - len(hdr_raw.lstrip())))
            stack.append((hdr, ln, []))
            buf_start = i + 1
        elif tok == ";":
            _flush_decl(buf_start, i)
            buf_start = i + 1
        else:
            _flush_decl(buf_start, i)
            if stack:
                hdr, ln, decls = stack.pop()
                ancestors = tuple(h for h, _, _ in stack)
                rules.append((ancestors, hdr, ln, decls))
            buf_start = i + 1
    return rules


def _strip_cfg_test_rs(raw: str, clean: str) -> tuple[str, str]:
    """Blanks `#[cfg(test)] mod ... { ... }` blocks while preserving line numbers."""
    if "cfg(test)" not in clean:
        return raw, clean
    spans: list[tuple[int, int]] = []
    for m in re.finditer(r"#\[\s*cfg\s*\(\s*test\s*\)\s*\]\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+[A-Za-z0-9_]+\s*\{", clean):
        end = _find_matching(clean, m.end() - 1, "{", "}")
        spans.append((m.start(), (end + 1) if end != -1 else len(clean)))
    if not spans:
        return raw, clean
    for a, b in reversed(spans):
        blank = _NON_NL_RE.sub(" ", clean[a:b])
        clean = clean[:a] + blank + clean[b:]
        raw = raw[:a] + blank + raw[b:]
    return raw, clean


def _scan_bans(
    plugins: list[dict[str, Any]],
    max_query_limit: int,
    no_store_allowlist: set[str],
    shell_plugin: str | None,
) -> dict[str, list[Finding]]:
    findings: dict[str, list[Finding]] = {k: [] for k in BAN_KEYS}

    ui_dir = root / "clients" / "web"
    ui_ts_tops = [ui_dir / sub for sub in ("theme", "core", "components", "shell")]
    pl_ui_tops = [pl["dir"] / "ui" for pl in plugins]

    css_files = _walk_prod_files(ui_ts_tops + pl_ui_tops, (".css",))
    ts_files = _walk_prod_files(ui_ts_tops + pl_ui_tops, (".ts",))
    rs_files = _walk_prod_files([ui_dir / "src"], (".rs",))
    all_raw = _read_texts_parallel(css_files + ts_files + rs_files)
    n_css = len(css_files)
    n_ts = len(ts_files)
    css_raw = all_raw[:n_css]
    ts_raw = all_raw[n_css:n_css + n_ts]
    rs_raw = all_raw[n_css + n_ts:]

    # --- CSS pass: bans #6 and #7 + collect sized CSS classes for ban #5 ---
    sized_css_classes: set[str] = set()
    class_dims: dict[str, set[str]] = {}
    canonical_row_rels = {c[0] for c in _CANONICAL_ROW_SELECTORS}
    for rel, raw in css_raw:
        clean = strip_css_comments(raw)
        starts = _line_starts(clean)
        rules = _parse_css_rules(clean, starts)
        check_rows = rel in canonical_row_rels or any(rc in clean for rc in _SPEC_ROW_CLASSES)
        check_anim = "infinite" in clean or "transition" in clean or "keyframes" in clean

        has_prm_pause = False
        row_seen: dict[str, int] = {}
        row_contained: set[str] = set()

        for ancestors, hdr, ln, decls in rules:
            anc_low = [a.lower() for a in ancestors]
            in_prm = check_anim and any(
                a.startswith("@media") and "prefers-reduced-motion" in a and "reduce" in a
                for a in anc_low
            )
            if in_prm:
                for prop, val, _ in decls:
                    vl = val.lower()
                    if (
                        (prop == "animation" and "none" in vl.split())
                        or (prop == "animation-play-state" and "paused" in vl)
                        or (prop == "animation-iteration-count" and re.search(r"\b1\b", vl))
                    ):
                        has_prm_pause = True

            # Record explicit CSS sizing on single class selectors (used by ban #5).
            is_style_rule = not hdr.startswith("@") and not any(a.startswith("@keyframes") for a in anc_low)
            if is_style_rule:
                for sel in hdr.split(","):
                    s = sel.strip()
                    mc = _CSS_CLS_END_RE.search(s)
                    if not mc:
                        continue
                    cls = mc.group(1)
                    for prop, val, _ in decls:
                        if prop == "aspect-ratio":
                            if val.lower().strip() not in ("auto", "initial", "unset"):
                                sized_css_classes.add(cls)
                        elif prop in ("width", "inline-size"):
                            if val.lower().strip() not in ("auto", "initial", "unset"):
                                class_dims.setdefault(cls, set()).add("w")
                        elif prop in ("height", "block-size"):
                            if val.lower().strip() not in ("auto", "initial", "unset"):
                                class_dims.setdefault(cls, set()).add("h")

            # Ban #6: row containment.
            if check_rows and is_style_rule:
                has_contain = any(prop == "contain" and _has_layout_style_contain(val) for prop, val, _ in decls)
                sels = [s.strip() for s in hdr.split(",") if s.strip()]
                for rcls, pat in _SPEC_ROW_CLASS_RES:
                    if rcls in hdr and any(pat.search(s) for s in sels):
                        row_seen.setdefault(rcls, ln)
                        if has_contain:
                            row_contained.add(rcls)
                for crel, scope_tok, target_sel, pat in _CANONICAL_ROW_SELECTORS:
                    if rel != crel:
                        continue
                    if scope_tok and not any(a.startswith("@scope") and scope_tok in a for a in ancestors):
                        continue
                    if any(pat.search(s) for s in sels):
                        label = f"@scope({scope_tok}) {target_sel}" if scope_tok else target_sel
                        row_seen.setdefault(label, ln)
                        if has_contain:
                            row_contained.add(label)

        for label, ln in sorted(row_seen.items(), key=lambda kv: (kv[1], kv[0])):
            if label not in row_contained:
                findings["missing_row_containment"].append(Finding(
                    f"{rel}:{ln}",
                    f"row selector `{label}` is missing `contain: layout style` (or `content`/`strict`)",
                ))

        # Ban #7: infinite animations & layout-triggering animated properties.
        if not check_anim:
            continue
        for ancestors, hdr, _ln, decls in rules:
            anc_low = [a.lower() for a in ancestors]
            in_kf = any(a.startswith("@keyframes") or a.startswith("@-webkit-keyframes") for a in anc_low)
            if in_kf:
                for prop, _val, dln in decls:
                    if _LAYOUT_ANIM_PROP_RE.match(prop):
                        findings["unbounded_or_layout_animations"].append(Finding(
                            f"{rel}:{dln}",
                            f"layout-triggering property `{prop}` animated inside `@keyframes`",
                        ))
                continue
            if hdr.startswith("@"):
                continue
            in_prm = any(
                a.startswith("@media") and "prefers-reduced-motion" in a and "reduce" in a
                for a in anc_low
            )
            sel_chain = " ".join(a for a in ancestors if not a.startswith("@")) + " " + hdr
            for prop, val, dln in decls:
                if prop not in ("animation", "animation-iteration-count", "transition", "transition-property"):
                    continue
                vl = val.lower()
                if not in_prm and (
                    (prop == "animation" and re.search(r"\binfinite\b", vl))
                    or (prop == "animation-iteration-count" and re.search(r"\binfinite\b", vl))
                ):
                    has_allowed_gate = bool(_CSS_ALLOWED_GATE_RE.search(sel_chain))
                    reasons: list[str] = []
                    if not has_allowed_gate:
                        reasons.append("outside `[data-busy='true']` / `:focus-visible`")
                    if not has_prm_pause:
                        reasons.append("missing `@media (prefers-reduced-motion: reduce)` pause rule")
                    if reasons:
                        findings["unbounded_or_layout_animations"].append(Finding(
                            f"{rel}:{dln}",
                            f"unbounded `infinite` animation ({'; '.join(reasons)})",
                        ))
                elif prop in ("transition", "transition-property"):
                    mt = _LAYOUT_TRANS_PROP_RE.search(vl)
                    if mt:
                        findings["unbounded_or_layout_animations"].append(Finding(
                            f"{rel}:{dln}",
                            f"layout-triggering property `{mt.group(0)}` in `{prop}`",
                        ))

    for cls, dims in class_dims.items():
        if "w" in dims and "h" in dims:
            sized_css_classes.add(cls)

    # --- TS pass: collect exported integer constants from already-loaded texts ---
    exported_consts: dict[str, int] = {}
    conflicting_exports: set[str] = set()
    for _rel, raw in ts_raw:
        if "export const " in raw:
            for m in _EXPORT_INT_CONST_RE.finditer(raw):
                cname = m.group(1)
                cval = int(m.group(2).replace("_", ""))
                if cname in conflicting_exports:
                    continue
                prev = exported_consts.get(cname)
                if prev is None:
                    exported_consts[cname] = cval
                elif prev != cval:
                    del exported_consts[cname]
                    conflicting_exports.add(cname)

    badge_words = ("registerWorkbenchPlugin", "Badge", "NavSlot", "NavPlugin")
    media_quotes = ("'img'", '"img"', "'video'", '"video"')
    for rel, raw in ts_raw:
        fname = rel.rsplit("/", 1)[-1]
        if fname not in ("boot.ts", "shell.ts"):
            hit = any(nd in raw for nd in _TS_SIMPLE_NEEDLES)
            if not hit and "Edges" in raw and _EDGES_OBJ_RE.search(raw):
                hit = True
            if not hit and "createElement" in raw and any(q in raw for q in media_quotes) and _CREATE_MEDIA_RE.search(raw):
                hit = True
            if not hit and rel.startswith(("packages/", "agent/ui/")) and any(w in raw for w in badge_words) and _BADGE_INIT_QUICK_RE.search(raw):
                hit = True
            if not hit:
                continue
        clean = strip_ts_comments(raw)
        starts = _line_starts(clean)
        raw_lines = raw.splitlines() if "/api/blobs/" in clean else []
        is_plugin = rel.startswith(("packages/", "agent/ui/"))
        own_plugin = "agents" if rel.startswith("agent/ui/") else (rel.split("/")[1] if is_plugin else "")
        masked_cache: str | None = None
        fns_cache: list[tuple[str, int, int]] | None = None

        def _masked() -> str:
            nonlocal masked_cache
            if masked_cache is None:
                masked_cache = _blank_strings_and_comments(raw)
            return masked_cache

        def _fns() -> list[tuple[str, int, int]]:
            nonlocal fns_cache
            if fns_cache is None:
                fns_cache = _index_ts_functions(clean, _masked())
            return fns_cache

        # Ban #1: static imports of lazy modules / inactive plugin entries from boot.ts / shell.ts.
        if fname in ("boot.ts", "shell.ts"):
            def _check_lazy_spec(spec: str, pos: int) -> None:
                if _LAZY_MOD_SPEC_RE.match(spec):
                    findings["static_lazy_imports"].append(Finding(
                        f"{rel}:{_line_of(starts, pos)}",
                        f"static import of lazy module `{spec}` in `{fname}`; use dynamic `import()`",
                    ))
                    return
                mp = _INACTIVE_PLUGIN_SPEC_RE.search(spec)
                if mp:
                    target_pl = mp.group(1) or ("agents" if mp.group(2) else None) or mp.group(3) or mp.group(4)
                    if target_pl and target_pl not in (own_plugin, shell_plugin or ""):
                        findings["static_lazy_imports"].append(Finding(
                            f"{rel}:{_line_of(starts, pos)}",
                            f"static import of inactive plugin `{target_pl}` (`{spec}`) in `{fname}`",
                        ))

            for m in _TS_IMPORT_STMT_RE.finditer(clean):
                body = m.group("body").strip()
                if m.group("kw") == "export" and not (body.startswith("{") or body.startswith("*")):
                    continue
                if m.group("kw") == "import" and "(" in body:
                    continue
                if _is_type_only_import_body(body):
                    continue
                _check_lazy_spec(m.group("spec"), m.start("spec"))
            for m in _TS_SIDE_IMPORT_RE.finditer(clean):
                _check_lazy_spec(m.group("spec"), m.start("spec"))

        # Ban #2: unbounded Store reads in UI TS.
        has_sq = "state.query" in clean or "state?.query" in clean
        has_edges = "Edges" in clean and bool(_EDGES_OBJ_RE.search(clean))
        if has_edges or "REACTION_QUERY_LIMIT" in clean or has_sq or "queryTableSafe" in clean:
            local_consts = dict(exported_consts)
            for mc in _INT_CONST_RE.finditer(clean):
                if _is_word_start(clean, mc.start()):
                    local_consts[mc.group(1)] = int(mc.group(2).replace("_", ""))

            for mr in _REACTION_LIMIT_RE.finditer(clean):
                val = int(mr.group(1).replace("_", ""))
                if val > max_query_limit:
                    findings["unbounded_store_reads"].append(Finding(
                        f"{rel}:{_line_of(starts, mr.start())}",
                        f"`REACTION_QUERY_LIMIT = {val}` exceeds max `{max_query_limit}`",
                    ))

            if "Edges" in clean:
                mk = _masked()
                for me in _EDGES_OBJ_RE.finditer(clean):
                    ob = me.end() - 1
                    cb = _find_matching(mk, ob, "{", "}")
                    if cb == -1:
                        continue
                    props = dict(_top_level_props(clean[ob + 1:cb], mk[ob + 1:cb]))
                    if props.get("src") == "null" and props.get("dst") == "null":
                        findings["unbounded_store_reads"].append(Finding(
                            f"{rel}:{_line_of(starts, me.start())}",
                            "unbounded `Edges` read with both `src: null` and `dst: null`",
                        ))

            def _check_query_obj(ob: int, pos: int, label: str, require_kind: bool) -> None:
                mk = _masked()
                cb = _find_matching(mk, ob, "{", "}")
                if cb == -1:
                    return
                props = dict(_top_level_props(clean[ob + 1:cb], mk[ob + 1:cb]))
                kind_raw = re.sub(r"\s+as\s+const\s*$", "", props.get("kind", "").strip()).strip("'\"")
                if require_kind and kind_raw not in ("nodes", "table"):
                    return
                lim_expr = props.get("limit")
                if lim_expr is None:
                    findings["unbounded_store_reads"].append(Finding(
                        f"{rel}:{_line_of(starts, pos)}",
                        f"`{label}` (`kind: '{kind_raw or 'table'}'`) missing explicit `limit <= {max_query_limit}`",
                    ))
                    return
                bound = _resolve_int_bound(lim_expr, local_consts)
                if bound is None or bound < 1 or bound > max_query_limit:
                    findings["unbounded_store_reads"].append(Finding(
                        f"{rel}:{_line_of(starts, pos)}",
                        f"`{label}` `limit: {lim_expr}` is not statically bounded to `1..={max_query_limit}`",
                    ))

            def _find_local_obj_decl(ident: str, before_pos: int) -> int:
                # Walk enclosing function bodies innermost-to-outermost (so nested
                # arrows see an outer `const spec = {...}`), ignoring declarations
                # inside disjoint sibling functions.
                all_fns = _fns()
                enclosing = sorted(
                    (bs for _fn_n, bs, be in all_fns if bs <= before_pos <= be),
                    reverse=True,
                )
                pat = re.compile(rf"\bconst\s+{re.escape(ident)}\s*(?::[^=;\n]+)?=\s*\{{")
                for scope_start in (enclosing if enclosing else [0]):
                    last = -1
                    for md in pat.finditer(clean, scope_start, before_pos):
                        mp = md.start()
                        if any(
                            bs <= mp <= be and not (bs <= before_pos <= be)
                            for _n, bs, be in all_fns
                        ):
                            continue
                        last = md.end() - 1
                    if last != -1:
                        return last
                return -1

            if has_sq:
                mk = _masked()
                for mq in _STATE_QUERY_RE.finditer(clean):
                    fn_name = mq.group("fn")
                    arg_i = mq.end()
                    while arg_i < len(clean) and clean[arg_i].isspace():
                        arg_i += 1
                    if arg_i < len(clean) and clean[arg_i] == "{":
                        _check_query_obj(arg_i, mq.start(), f"state.{fn_name}", require_kind=(fn_name == "query"))
                    else:
                        mi = re.match(r"([A-Za-z_$][A-Za-z0-9_$]*)\s*[,)]", clean[arg_i:])
                        if mi:
                            ident = mi.group(1)
                            ob = _find_local_obj_decl(ident, mq.start())
                            if ob != -1:
                                _check_query_obj(ob, mq.start(), f"state.{fn_name}({ident})", require_kind=(fn_name == "query"))
                            elif fn_name == "query":
                                # Check if `ident` is a parameter of an enclosing local wrapper and inspect its call sites.
                                findings["unbounded_store_reads"].append(Finding(
                                    f"{rel}:{_line_of(starts, mq.start())}",
                                    f"`state.query({ident})` has no statically bounded `limit <= {max_query_limit}`",
                                ))

            if "queryTableSafe" in clean:
                mk = _masked()
                for mq in _QUERY_TABLE_SAFE_RE.finditer(clean):
                    # Skip function declaration `function queryTableSafe(`.
                    if clean[max(0, mq.start() - 12):mq.start()].rstrip().endswith("function"):
                        continue
                    cp = _find_matching(mk, mq.end() - 1, "(", ")")
                    if cp == -1:
                        continue
                    comma = mk.find(",", mq.end(), cp)
                    if comma == -1:
                        continue
                    arg_i = comma + 1
                    while arg_i < cp and clean[arg_i].isspace():
                        arg_i += 1
                    if arg_i < cp and clean[arg_i] == "{":
                        _check_query_obj(arg_i, mq.start(), "queryTableSafe", require_kind=False)

        # Ban #3: raw global `sync.lastSeq` subscriptions & raw `setInterval` network polling in plugin UIs.
        if is_plugin and ("lastSeq" in clean or "setInterval" in clean):
            if "lastSeq" in clean:
                seen_sync_lines: set[int] = set()
                for ms in _SYNC_DIRECT_RE.finditer(clean):
                    ln = _line_of(starts, ms.start())
                    if ln not in seen_sync_lines:
                        seen_sync_lines.add(ln)
                        findings["raw_sync_or_interval_poll"].append(Finding(
                            f"{rel}:{ln}",
                            "reactive subscription to raw global `sync.value.lastSeq`; use scoped domain events/revisions",
                        ))
                mk = _masked()
                for ms in _SYNC_SUB_RE.finditer(clean):
                    cp = _find_matching(mk, ms.end() - 1, "(", ")")
                    if cp != -1 and "lastSeq" in clean[ms.end():cp]:
                        ln = _line_of(starts, ms.start())
                        if ln not in seen_sync_lines:
                            seen_sync_lines.add(ln)
                            findings["raw_sync_or_interval_poll"].append(Finding(
                                f"{rel}:{ln}",
                                "`sync.subscribe(...)` reads raw global `lastSeq`",
                            ))
                # Track local `const x = ...sync.value` -> `x.lastSeq` within the same block (up to 40 lines).
                for mb in _SYNC_VAL_BIND_RE.finditer(clean):
                    var = mb.group(1)
                    b_ln = _line_of(starts, mb.start())
                    win_end = starts[min(len(starts) - 1, b_ln + 39)] if b_ln + 39 < len(starts) else len(clean)
                    # Clamp to end of enclosing brace block.
                    depth = 0
                    for k in range(mb.end(), win_end):
                        ch = mk[k]
                        if ch == "{":
                            depth += 1
                        elif ch == "}":
                            if depth == 0:
                                win_end = k
                                break
                            depth -= 1
                    for mu in re.finditer(rf"\b{re.escape(var)}\??\.lastSeq\b", clean[mb.end():win_end]):
                        ln = _line_of(starts, mb.end() + mu.start())
                        if ln not in seen_sync_lines:
                            seen_sync_lines.add(ln)
                            findings["raw_sync_or_interval_poll"].append(Finding(
                                f"{rel}:{ln}",
                                f"reactive subscription to raw global `sync.lastSeq` via `{var}` (bound from `sync.value` at line {b_ln})",
                            ))
                # Also catch bare `sync.lastSeq` / `sync?.lastSeq` inside `effect(` / `computed(` unless bound from `.peek()`.
                peek_sync_lines = {
                    _line_of(starts, mp.start())
                    for mp in _SYNC_PEEK_BIND_RE.finditer(clean)
                    if mp.group(1) == "sync"
                }
                for me in re.finditer(r"\b(?:effect|computed)\s*\(", clean):
                    cp = _find_matching(mk, me.end() - 1, "(", ")")
                    if cp == -1:
                        continue
                    e_ln = _line_of(starts, me.start())
                    for mu in _SYNC_BARE_RE.finditer(clean, me.end(), cp):
                        ln = _line_of(starts, mu.start())
                        if ln in seen_sync_lines:
                            continue
                        if any(e_ln <= pln <= ln for pln in peek_sync_lines):
                            continue
                        seen_sync_lines.add(ln)
                        findings["raw_sync_or_interval_poll"].append(Finding(
                            f"{rel}:{ln}",
                            "reactive subscription to raw global `sync.lastSeq` inside `effect`/`computed`",
                        ))

            if "setInterval" in clean:
                mk = _masked()
                net_fns: set[str] | None = None
                for mi in _SET_INTERVAL_RE.finditer(clean):
                    cp = _find_matching(mk, mi.end() - 1, "(", ")")
                    if cp == -1:
                        continue
                    body = clean[mi.end():cp]
                    mn = _NET_CALL_RE.search(body)
                    if mn:
                        findings["raw_sync_or_interval_poll"].append(Finding(
                            f"{rel}:{_line_of(starts, mi.start())}",
                            f"raw `setInterval` network polling (`{mn.group(0).strip()}`)",
                        ))
                        continue
                    if net_fns is None:
                        net_fns = {
                            fn_n for fn_n, bs, be in _fns()
                            if _NET_CALL_RE.search(clean[bs:be])
                        }
                    mbare = re.match(r"^\s*([A-Za-z_$][A-Za-z0-9_$]*)\s*(?:,|$)", body)
                    called = [mbare.group(1)] if (mbare and mbare.group(1) in net_fns) else []
                    if not called:
                        called = [
                            mc.group(1)
                            for mc in re.finditer(r"\b([A-Za-z_$][A-Za-z0-9_$]*)\s*\(", body)
                            if mc.group(1) in net_fns
                        ]
                    if called:
                        findings["raw_sync_or_interval_poll"].append(Finding(
                            f"{rel}:{_line_of(starts, mi.start())}",
                            f"raw `setInterval` network polling via `{called[0]}()`",
                        ))

        # Ban #4: registerWorkbenchPlugin / nav-badge initializers calling fetch/client.get/state.query.
        if is_plugin and any(w in clean for w in badge_words) and _BADGE_INIT_QUICK_RE.search(clean):
            all_fns = _fns()
            read_fns = {
                fn_n for fn_n, bs, be in all_fns
                if _INIT_READ_RE.search(clean[bs:be])
            }
            seen_init_lines: set[int] = set()
            for fn_n, bs, be in all_fns:
                if fn_n != "registerWorkbenchPlugin" and not _BADGE_INIT_NAME_RE.match(fn_n):
                    continue
                body = clean[bs:be]
                for mr in _INIT_READ_RE.finditer(body):
                    ln = _line_of(starts, bs + mr.start())
                    if ln not in seen_init_lines:
                        seen_init_lines.add(ln)
                        findings["eager_plugin_init_reads"].append(Finding(
                            f"{rel}:{ln}",
                            f"`{fn_n}` calls `{mr.group(0).strip()}`; badges must read `chrome_summary` declaratively",
                        ))
                for mc in re.finditer(r"\b([A-Za-z_$][A-Za-z0-9_$]*)\s*\(", body):
                    callee = mc.group(1)
                    if callee == fn_n or callee not in read_fns:
                        continue
                    # Skip nested declaration of the helper itself (e.g. `function foo(`).
                    pre = body[max(0, mc.start() - 12):mc.start()].rstrip()
                    if pre.endswith("function") or pre.endswith("."):
                        continue
                    ln = _line_of(starts, bs + mc.start())
                    if ln not in seen_init_lines:
                        seen_init_lines.add(ln)
                        findings["eager_plugin_init_reads"].append(Finding(
                            f"{rel}:{ln}",
                            f"`{fn_n}` invokes `{callee}()` which calls `fetch`/`client.get`/`state.query`",
                        ))

        # Ban #5: unthumbnailed /api/blobs/ <img> src & unsized <img>/<video>.
        has_html_media = "<img" in clean or "<video" in clean or "<IMG" in clean or "<VIDEO" in clean
        has_ce_media = "createElement" in clean and any(q in clean for q in media_quotes)
        if "/api/blobs/" in clean or has_html_media or has_ce_media:
            def _is_lightbox_or_download(pos: int, ln: int) -> bool:
                raw_ln = raw_lines[ln - 1] if 0 < ln <= len(raw_lines) else ""
                if re.search(r"perf-ratchet:\s*(?:lightbox|download)\b", raw_ln, re.I):
                    return True
                for fn_n, bs, be in _fns():
                    if bs <= pos <= be and re.search(r"lightbox|download", fn_n, re.I):
                        return True
                return False

            if "/api/blobs/" in clean:
                seen_blob_lines: set[int] = set()
                for mh in _HTML_IMG_SRC_RE.finditer(clean):
                    url = mh.group(2)
                    if _BLOB_THUMB_RE.search(url):
                        continue
                    ln = _line_of(starts, mh.start())
                    if ln not in seen_blob_lines and not _is_lightbox_or_download(mh.start(), ln):
                        seen_blob_lines.add(ln)
                        findings["unthumbnailed_or_unsized_media"].append(Finding(
                            f"{rel}:{ln}",
                            "unthumbnailed `/api/blobs/` `<img src>` (add `?thumb=` or `?w=`, or move to lightbox/download handler)",
                        ))
                for mj in _JS_SRC_BLOB_RE.finditer(clean):
                    url = mj.group(2)
                    if _BLOB_THUMB_RE.search(url):
                        continue
                    ln = _line_of(starts, mj.start())
                    if ln not in seen_blob_lines and not _is_lightbox_or_download(mj.start(), ln):
                        seen_blob_lines.add(ln)
                        findings["unthumbnailed_or_unsized_media"].append(Finding(
                            f"{rel}:{ln}",
                            "unthumbnailed `/api/blobs/` `src` assignment (add `?thumb=` or `?w=`, or move to lightbox/download handler)",
                        ))
                for mv in _BLOB_VAR_RE.finditer(clean):
                    var, url = mv.group(1), mv.group(3)
                    if _BLOB_THUMB_RE.search(url):
                        continue
                    ln = _line_of(starts, mv.start())
                    win_end = starts[min(len(starts) - 1, ln + 6)] if ln + 6 < len(starts) else len(clean)
                    tail = clean[mv.end():win_end]
                    if re.search(
                        rf"(?:\.src\s*=\s*[^;\n]*\b{re.escape(var)}\b"
                        rf"|setAttribute\s*\(\s*['\"]src['\"]\s*,\s*[^)\n]*\b{re.escape(var)}\b"
                        rf"|!\[[^\]]*\]\(\$\{{{re.escape(var)}\}}\))",
                        tail,
                    ):
                        if ln not in seen_blob_lines and not _is_lightbox_or_download(mv.start(), ln):
                            seen_blob_lines.add(ln)
                            findings["unthumbnailed_or_unsized_media"].append(Finding(
                                f"{rel}:{ln}",
                                f"unthumbnailed `/api/blobs/` image URL via `{var}` (add `?thumb=` or `?w=`)",
                            ))

            for mt in _HTML_MEDIA_TAG_RE.finditer(clean):
                tag = mt.group("tag").lower()
                attrs = mt.group("attrs")
                has_ar = bool(re.search(r"aspect-ratio\s*:", attrs, re.I))
                has_w = bool(re.search(r"(?<![A-Za-z0-9_-])width\s*[:=]", attrs, re.I))
                has_h = bool(re.search(r"(?<![A-Za-z0-9_-])height\s*[:=]", attrs, re.I))
                mc = re.search(r"""\bclass\s*=\s*['"]([^'"]+)['"]""", attrs, re.I)
                has_css = bool(mc and any(c in sized_css_classes for c in mc.group(1).split()))
                if not (has_ar or (has_w and has_h) or has_css):
                    findings["unthumbnailed_or_unsized_media"].append(Finding(
                        f"{rel}:{_line_of(starts, mt.start())}",
                        f"`<{tag}>` missing explicit `width`+`height` or `aspect-ratio`",
                    ))

            for mc in _CREATE_MEDIA_RE.finditer(clean):
                if not _is_word_start(clean, mc.start()):
                    continue
                tag = mc.group("tag")
                ln = _line_of(starts, mc.start())
                win_start = starts[ln - 1]
                win_end = starts[min(len(starts) - 1, ln + 15)] if ln + 15 < len(starts) else len(clean)
                win = clean[win_start:win_end]
                has_ar = bool(re.search(r"\baspectRatio\b|aspect-ratio", win))
                has_w = bool(re.search(r"""(?:(?<![A-Za-z0-9_-])width\s*[:=]|setAttribute\s*\(\s*['"]width['"])""", win))
                has_h = bool(re.search(r"""(?:(?<![A-Za-z0-9_-])height\s*[:=]|setAttribute\s*\(\s*['"]height['"])""", win))
                has_css = False
                for mcls in re.finditer(r"""\bclassName\s*[:=]\s*['"]([^'"]+)['"]""", win):
                    if any(c in sized_css_classes for c in mcls.group(1).split()):
                        has_css = True
                        break
                if not (has_ar or (has_w and has_h) or has_css):
                    findings["unthumbnailed_or_unsized_media"].append(Finding(
                        f"{rel}:{ln}",
                        f"`createElement('{tag}')` missing explicit `width`+`height` or `aspect-ratio`",
                    ))

        # Ban #8: forced-synchronous-layout reads in scroll handlers or after DOM writes in a loop.
        if any(w in clean for w in _LAYOUT_READ_WORDS) and _LAYOUT_READ_RE.search(clean):
            mk = _masked()
            seen_fsl: set[tuple[int, str]] = set()

            def _scan_scroll_span(s_start: int, s_end: int) -> None:
                rafs = _raf_spans(mk, s_start, s_end)
                for mr in _LAYOUT_READ_RE.finditer(clean, s_start, s_end):
                    if not _is_word_start(clean, mr.start()) or _in_spans(mr.start(), rafs):
                        continue
                    ln = _line_of(starts, mr.start())
                    key = (ln, "scroll")
                    if key not in seen_fsl:
                        seen_fsl.add(key)
                        findings["forced_sync_layout"].append(Finding(
                            f"{rel}:{ln}",
                            f"forced-layout read `{mr.group(0)}` inside scroll handler (defer to `requestAnimationFrame`)",
                        ))

            if "'scroll'" in clean or '"scroll"' in clean:
                for ms in _SCROLL_LISTENER_RE.finditer(clean):
                    if ms.start() > 0 and (clean[ms.start() - 1].isalnum() or clean[ms.start() - 1] in ("_", "$")):
                        continue
                    op = clean.find("(", ms.start())
                    cp = _find_matching(mk, op, "(", ")")
                    if cp != -1:
                        mid = re.match(r"\s*([A-Za-z_$][A-Za-z0-9_$]*)\s*(?:,|$)", clean[ms.end():cp])
                        if mid:
                            target_fn = mid.group(1)
                            for fn_n, bs, be in _fns():
                                if fn_n == target_fn:
                                    _scan_scroll_span(bs, be)
                                    break
                        else:
                            _scan_scroll_span(ms.end(), cp)
            if ".onscroll" in clean:
                for ms in _ONSCROLL_RE.finditer(clean):
                    brace = mk.find("{", ms.end())
                    semi = mk.find(";", ms.end())
                    if brace != -1 and (semi == -1 or brace < semi):
                        cb = _find_matching(mk, brace, "{", "}")
                        if cb != -1:
                            _scan_scroll_span(brace + 1, cb)
            if "onScroll" in clean or "handleScroll" in clean:
                for ms in _SCROLL_FN_RE.finditer(clean):
                    if ms.start() > 0 and (clean[ms.start() - 1].isalnum() or clean[ms.start() - 1] in ("_", "$")):
                        continue
                    cp = _find_matching(mk, ms.end() - 1, "(", ")")
                    if cp != -1:
                        brace = mk.find("{", cp + 1)
                        if brace != -1:
                            cb = _find_matching(mk, brace, "{", "}")
                            if cb != -1:
                                _scan_scroll_span(brace + 1, cb)

            if not _DOM_WRITE_RE.search(mk):
                continue
            read_pos = [mr.start() for mr in _LAYOUT_READ_RE.finditer(mk)]
            if not read_pos:
                continue
            last_read = read_pos[-1]
            for ml in _LOOP_RE.finditer(mk, 0, last_read):
                tok = ml.group(0)
                if tok[0] != "." and ml.start() > 0:
                    prev_ch = mk[ml.start() - 1]
                    if prev_ch.isalnum() or prev_ch in ("_", "$", "."):
                        continue
                if tok.startswith("do"):
                    bs = ml.end() - 1
                    be = _find_matching(mk, bs, "{", "}")
                elif tok.startswith(".forEach"):
                    bs = ml.end() - 1
                    be = _find_matching(mk, bs, "(", ")")
                else:
                    cp = _find_matching(mk, ml.end() - 1, "(", ")")
                    if cp == -1:
                        continue
                    j = cp + 1
                    while j < len(mk) and mk[j].isspace():
                        j += 1
                    if j >= len(mk) or mk[j] != "{":
                        continue
                    bs = j
                    be = _find_matching(mk, bs, "{", "}")
                if be == -1:
                    continue
                # Quick skip if loop has no layout read at all.
                ri = bisect_right(read_pos, bs)
                if ri >= len(read_pos) or read_pos[ri] >= be:
                    continue
                mw = _DOM_WRITE_RE.search(mk, bs + 1, be)
                if mw is None:
                    continue
                rafs = _raf_spans(mk, bs + 1, be)
                # Ignore writes/reads inside nested rAF callbacks.
                first_write: int | None = None
                for mw_i in _DOM_WRITE_RE.finditer(mk, bs + 1, be):
                    if not _in_spans(mw_i.start(), rafs):
                        first_write = mw_i.start()
                        break
                if first_write is None:
                    continue
                for mr in _LAYOUT_READ_RE.finditer(mk, first_write + 1, be):
                    if not _is_word_start(mk, mr.start()) or _in_spans(mr.start(), rafs):
                        continue
                    ln = _line_of(starts, mr.start())
                    key = (ln, "loop")
                    if key not in seen_fsl:
                        seen_fsl.add(key)
                        w_ln = _line_of(starts, first_write)
                        findings["forced_sync_layout"].append(Finding(
                            f"{rel}:{ln}",
                            f"forced-layout read `{mr.group(0)}` after DOM write (line {w_ln}) in the same loop",
                        ))

    # --- Rust pass: ban #9 (GET /api/* JSON routes without conditional ETag or allowlisted no_store_json) ---
    rs_raw_map = dict(rs_raw)
    rs_parsed: dict[str, tuple[str, str]] = {}
    rs_indexed: set[str] = set()
    rs_fns: dict[str, list[tuple[str, str, str]]] = {}  # fn_name -> [(rel, raw_body, clean_body)]
    rs_fn_locs: dict[str, list[str]] = {}
    rs_fn_quick_re = re.compile(r"fn\s+([A-Za-z_][A-Za-z0-9_]*)\b")
    rs_special_words = (
        "etag", "DomainRevTable", "domain_rev_", "run_conditional_json_for_",
        "if_none_match", "Sse", "text/event-stream", "serve_blob",
        "build_blob_response", "text/html", "Html",
    )
    rs_special_files: set[str] = set()
    for rel, raw in rs_raw:
        if "fn " in raw:
            for name in set(rs_fn_quick_re.findall(raw)):
                rs_fn_locs.setdefault(name, []).append(rel)
        if any(w in raw for w in rs_special_words) and (
            _ETAG_HELPER_RE.search(raw) or _NON_JSON_HANDLER_RE.search(raw)
        ):
            rs_special_files.add(rel)
    rs_fn_re = re.compile(r"fn\s+([A-Za-z_][A-Za-z0-9_]*)\s*([<(])")

    def _get_rs_parsed(rel: str) -> tuple[str, str]:
        cached = rs_parsed.get(rel)
        if cached is None:
            raw = rs_raw_map[rel]
            cached = _strip_cfg_test_rs(raw, strip_rs_comments(raw))
            rs_parsed[rel] = cached
        return cached

    rs_masked: dict[str, str] = {}

    def _get_rs_masked(rel: str, clean_p: str) -> str:
        cached = rs_masked.get(rel)
        if cached is None:
            cached = _blank_rs_strings(clean_p)
            rs_masked[rel] = cached
        return cached

    def _lookup_rs_fn(name: str) -> list[tuple[str, str, str]]:
        for frel in rs_fn_locs.get(name, ()):
            if frel in rs_indexed:
                continue
            rs_indexed.add(frel)
            raw_p, clean_p = _get_rs_parsed(frel)
            masked_p = _get_rs_masked(frel, clean_p)
            for mf in rs_fn_re.finditer(masked_p):
                if not _is_word_start(masked_p, mf.start()):
                    continue
                op = mf.end() - 1
                if mf.group(2) == "<":
                    cg = _find_matching(masked_p, op, "<", ">")
                    if cg == -1:
                        continue
                    op = cg + 1
                    while op < len(masked_p) and masked_p[op].isspace():
                        op += 1
                    if op >= len(masked_p) or masked_p[op] != "(":
                        continue
                cp = _find_matching(masked_p, op, "(", ")")
                if cp == -1:
                    continue
                brace = masked_p.find("{", cp + 1)
                semi = masked_p.find(";", cp + 1)
                if brace == -1 or (semi != -1 and semi < brace):
                    continue
                cb = _find_matching(masked_p, brace, "{", "}")
                if cb == -1:
                    continue
                # Include signature + up to 2 preceding comment lines for annotations.
                sig_start = max(0, raw_p.rfind("\n", 0, max(0, raw_p.rfind("\n", 0, mf.start()))) + 1)
                rs_fns.setdefault(mf.group(1), []).append((frel, raw_p[sig_start:cb + 1], clean_p[mf.start():cb + 1]))
        return rs_fns.get(name, [])

    def _find_top_level_get(method_masked: str, method_clean: str) -> tuple[bool, re.Match[str] | None]:
        """Finds a depth-0 `get(...)` in an axum method router (ignores `map.get(...)` inside closures)."""
        depth = 0
        has_get = False
        n = len(method_masked)
        for i, ch in enumerate(method_masked):
            if ch in "([{":
                depth += 1
            elif ch in ")]}":
                depth -= 1
            elif depth == 0 and ch == "g" and method_masked.startswith("get", i) and _is_word_start(method_masked, i):
                j = i + 3
                while j < n and method_masked[j].isspace():
                    j += 1
                if j < n and method_masked[j] == "(":
                    has_get = True
                    mg = get_handler_re.match(method_clean, i)
                    if mg is not None:
                        return True, mg
        return has_get, None

    route_re = re.compile(r'\.route\s*\(\s*"(/api/[^"]*)"\s*,')
    get_handler_re = re.compile(r"get\s*\(\s*([A-Za-z0-9_:]+)\s*\)")
    for rel, raw in rs_raw:
        if ".route" not in raw or "/api/" not in raw:
            continue
        raw_p, clean_p = _get_rs_parsed(rel)
        if ".route" not in clean_p or "/api/" not in clean_p:
            continue
        masked_p = _get_rs_masked(rel, clean_p)
        starts = _line_starts(clean_p)
        raw_lines = raw_p.splitlines()
        for mr in route_re.finditer(clean_p):
            route_path = mr.group(1)
            op = masked_p.find("(", mr.start())
            if op == -1 or op > mr.end():
                continue
            cp = _find_matching(masked_p, op, "(", ")")
            if cp == -1:
                continue
            method_expr = clean_p[mr.end():cp]
            has_get, mg = _find_top_level_get(masked_p[mr.end():cp], method_expr)
            if not has_get:
                continue
            ln = _line_of(starts, mr.start())
            route_ctx = "\n".join(raw_lines[max(0, ln - 2):min(len(raw_lines), _line_of(starts, cp))])
            handler_raw = route_ctx
            handler_clean = method_expr
            handler_label = "<closure>"
            if mg:
                hpath = mg.group(1)
                handler_label = hpath
                hname = hpath.rsplit("::", 1)[-1]
                cands = _lookup_rs_fn(hname)
                chosen = None
                if "::" in hpath:
                    mod_seg = hpath.rsplit("::", 2)[-2]
                    chosen = next((c for c in cands if f"/{mod_seg}.rs" in c[0] or f"/{mod_seg}/" in c[0]), None)
                if chosen is None:
                    chosen = next((c for c in cands if c[0] == rel), None)
                if chosen is None:
                    chosen = next((c for c in cands if "pub" in c[1].split("{", 1)[0]), None)
                if chosen is None and cands:
                    chosen = cands[0]
                if chosen is not None:
                    handler_raw = route_ctx + "\n" + chosen[1]
                    handler_clean = chosen[2]

            if _ETAG_HELPER_RE.search(handler_clean):
                continue
            if _NO_STORE_ANNOT_RE.search(handler_raw) and route_path in no_store_allowlist:
                continue
            handler_sig = handler_clean.split("{", 1)[0]
            if _NON_JSON_HANDLER_RE.search(handler_clean) and "Json<" not in handler_sig:
                continue
            # Follow 1-hop helper call (e.g. thin wrapper delegating to `serve_blob`,
            # `Sse::new` stream builders, or a conditional ETag helper).
            is_etag = False
            is_non_json = False
            for cn in set(re.findall(r"\b([A-Za-z_][A-Za-z0-9_]*)\s*\(", handler_clean)):
                locs = rs_fn_locs.get(cn)
                if not locs or len(locs) > 4:
                    continue
                if not any(lr in rs_special_files for lr in locs):
                    continue
                for _, _, cbody in _lookup_rs_fn(cn):
                    csig = cbody.split("{", 1)[0]
                    if _ETAG_HELPER_RE.search(cbody):
                        is_etag = True
                    elif _NON_JSON_HANDLER_RE.search(cbody) and "Json<" not in csig and "Json<" not in handler_sig:
                        is_non_json = True
            if is_etag or is_non_json:
                continue
            findings["untagged_get_api_routes"].append(Finding(
                f"{rel}:{ln}",
                f"`GET {route_path}` (`{handler_label}`) lacks a conditional `ETag`/`DomainRevTable` helper or allowlisted `no_store_json` annotation",
            ))

    for k in BAN_KEYS:
        findings[k].sort(key=lambda f: (f.loc.rsplit(":", 1)[0], int(f.loc.rsplit(":", 1)[1]), f.detail))
    return findings


def _compare_ratchet_monotonic(
    base: dict[str, Any],
    cur: dict[str, Any],
    disk_plugins: set[str],
    source_label: str,
) -> list[Finding]:
    """Returns every ceiling raise, removed ceiling, or allowlist expansion vs base."""
    raises: list[Finding] = []
    lines: dict[tuple[str, str], int] = cur["_lines"]

    def _loc(sec: str, key: str = "") -> str:
        ln = lines.get((sec, key)) or lines.get((sec, "")) or 1
        return f"{ratchet_rel}:{ln}"

    base_entry_target = base["targets"]["plugin_entry_gz_bytes"]
    base_chunk_target = base["targets"]["plugin_lazy_chunk_gz_bytes"]
    cur_chunk_target = cur["targets"]["plugin_lazy_chunk_gz_bytes"]

    for sec in ("policy", "targets", "metrics", "max_legacy_violations"):
        bt = base[sec]
        ct = cur[sec]
        for k in sorted(bt.keys()):
            if (sec, k) in RETIRED_KEYS:
                continue
            if k not in ct:
                raises.append(Finding(_loc(sec), f"removed ceiling `{sec}.{k}` (was {bt[k]} in {source_label})"))
                continue
            bv, cv = bt[k], ct[k]
            if cv > bv:
                raises.append(Finding(
                    _loc(sec, k),
                    f"raised `{sec}.{k}` from {bv} to {cv} (+{cv - bv} vs {source_label})",
                ))

    for k, max_val in sorted(OPTIONAL_POLICY_CAPS.items()):
        if k not in base["policy"] and k in cur["policy"]:
            cv = cur["policy"][k]
            if cv > max_val:
                raises.append(Finding(
                    _loc("policy", k),
                    f"new `policy.{k} = {cv}` exceeds calibrated cap `{max_val}` (vs {source_label})",
                ))

    be = base["plugin_entry_gz_bytes"]
    ce = cur["plugin_entry_gz_bytes"]
    for p in sorted(be.keys()):
        if p not in ce:
            if p in disk_plugins:
                raises.append(Finding(
                    _loc("plugin_entry_gz_bytes"),
                    f"removed `plugin_entry_gz_bytes.{p}` (was {be[p]} in {source_label}) while `{'agent' if p == 'agents' else f'packages/{p}'}/ui/dist` still ships JS",
                ))
        elif ce[p] > be[p]:
            raises.append(Finding(
                _loc("plugin_entry_gz_bytes", p),
                f"raised `plugin_entry_gz_bytes.{p}` from {be[p]} to {ce[p]} (+{ce[p] - be[p]} vs {source_label})",
            ))
    for p in sorted(ce.keys() - be.keys()):
        if ce[p] > base_entry_target:
            raises.append(Finding(
                _loc("plugin_entry_gz_bytes", p),
                f"new `plugin_entry_gz_bytes.{p} = {ce[p]}` exceeds target `{base_entry_target}` (vs {source_label})",
            ))

    bc = base["plugin_lazy_chunk_gz_bytes"]
    cc = cur["plugin_lazy_chunk_gz_bytes"]
    for p in sorted(bc.keys()):
        if p not in cc:
            if p in disk_plugins and bc[p] < cur_chunk_target:
                raises.append(Finding(
                    _loc("plugin_lazy_chunk_gz_bytes"),
                    f"removed `plugin_lazy_chunk_gz_bytes.{p}` (was {bc[p]} < target {cur_chunk_target} in {source_label})",
                ))
        elif cc[p] > bc[p]:
            raises.append(Finding(
                _loc("plugin_lazy_chunk_gz_bytes", p),
                f"raised `plugin_lazy_chunk_gz_bytes.{p}` from {bc[p]} to {cc[p]} (+{cc[p] - bc[p]} vs {source_label})",
            ))
    for p in sorted(cc.keys() - bc.keys()):
        if cc[p] > base_chunk_target:
            raises.append(Finding(
                _loc("plugin_lazy_chunk_gz_bytes", p),
                f"new `plugin_lazy_chunk_gz_bytes.{p} = {cc[p]}` exceeds target `{base_chunk_target}` (vs {source_label})",
            ))

    added_routes = sorted(set(cur["no_store_json_routes"]) - set(base["no_store_json_routes"]))
    for r in added_routes:
        raises.append(Finding(
            _loc("allowlists", "no_store_json_routes"),
            f"added `{r}` to `allowlists.no_store_json_routes` (vs {source_label})",
        ))
    return raises


def _format_baseline_toml(bundles: dict[str, Any], bans: dict[str, list[Finding]]) -> str:
    m = bundles["metrics"]
    lines = [
        "# Monotonic OSS UI performance ratchet baseline (specs/instant-local-ui.md §6.1, OD-6 (A)).",
        "# Checked by `tools/verify/perf_ratchet.sh` (invoked by `tools/verify/doctor.sh`).",
        "# Deterministic counts and gzip-9 (mtime=0) byte ceilings carry 0% slack and may only",
        "# decrease toward [targets] as M0-M2 land. Raising any ceiling or expanding an allowlist",
        "# requires owner approval via:",
        f'#   {WAIVER_CHANGE_ENV}=1 {WAIVER_REASON_ENV}="{WAIVER_TOKEN} <reason>"',
        "schema_version = 1",
        "",
        "[policy]",
        "# OD-6 (A): 0% slack on deterministic counts (bounded byte hysteresis below),",
        "# 5% timing headroom (Tiers 2-4), auto-tighten proposed when a metric improves by >= 10%.",
        f"deterministic_slack_pct = {DEFAULT_POLICY['deterministic_slack_pct']}",
        "byte_hysteresis_pct = 0",
        "byte_hysteresis_min_bytes = 0",
        f"timing_headroom_pct = {DEFAULT_POLICY['timing_headroom_pct']}",
        f"auto_tighten_min_improvement_pct = {DEFAULT_POLICY['auto_tighten_min_improvement_pct']}",
        f"max_store_query_limit = {DEFAULT_POLICY['max_store_query_limit']}",
        "",
        "[targets]",
        "# End-state §6.1 budgets (enforced immediately for new plugins and lazy chunks).",
        f"cold_root_js_gz_bytes = {DEFAULT_TARGETS['cold_root_js_gz_bytes']}  # 220 KiB gz",
        f"cold_root_css_gz_bytes = {DEFAULT_TARGETS['cold_root_css_gz_bytes']}  # 40 KiB gz",
        f"cold_root_modulepreload_count = {DEFAULT_TARGETS['cold_root_modulepreload_count']}",
        f"plugin_entry_gz_bytes = {DEFAULT_TARGETS['plugin_entry_gz_bytes']}  # 60 KiB gz",
        f"plugin_lazy_chunk_gz_bytes = {DEFAULT_TARGETS['plugin_lazy_chunk_gz_bytes']}  # 80 KiB gz",
        "",
        "[metrics]",
        "# Current deterministic ceilings (gzip -9, mtime=0). Compatible with Flywheel RatchetFile.",
    ]
    for k in REQUIRED_METRICS:
        lines.append(f"{k} = {m[k]}")
    lines += [
        "",
        "[plugin_entry_gz_bytes]",
        "# Per-plugin ui/dist entry static-import closure (gzip -9, mtime=0, plugin-local files).",
        "# Shell plugin includes ui/dist/boot.js + declared [ui].entry (or ui/dist/index.js).",
    ]
    for k, v in sorted(bundles["plugin_entry_gz_bytes"].items()):
        lines.append(f"{k} = {v}")
    lines += [
        "",
        "[plugin_lazy_chunk_gz_bytes]",
        "# Optional per-plugin overrides for legacy secondary (non-entry) chunks above",
        "# targets.plugin_lazy_chunk_gz_bytes (80 KiB gz). Omitted plugins use the 80 KiB target.",
    ]
    for k, v in sorted(bundles["plugin_lazy_chunk_gz_bytes"].items()):
        if v > DEFAULT_TARGETS["plugin_lazy_chunk_gz_bytes"]:
            lines.append(f"{k} = {v}")
    lines += [
        "",
        "[max_legacy_violations]",
        "# Exact baseline counts for the 9 structural anti-pattern bans in §6.1 (target: 0 each).",
    ]
    for k in BAN_KEYS:
        lines.append(f"{k} = {len(bans[k])}")
    lines += [
        "",
        "[allowlists]",
        "# Explicit auth/nonce/one-shot GET /api/* routes permitted to carry `no_store_json`.",
        "# Adding an entry requires `[ratchet-waiver]`; removing an entry is monotonic tightening.",
        "no_store_json_routes = []",
        "",
    ]
    return "\n".join(lines)


def main() -> int:
    if print_baseline:
        schema_errs: list[Finding] = []
        plugins = _discover_plugins(schema_errs)
        bundles = _measure_bundles(plugins, schema_errs)
        if schema_errs:
            for f in schema_errs:
                print(f"  ✗ [perf-ratchet-schema] {f.loc}: {f.detail}", file=sys.stderr)
            return 1
        bans = _scan_bans(plugins, DEFAULT_POLICY["max_store_query_limit"], set(), bundles["shell_plugin"])
        sys.stdout.write(_format_baseline_toml(bundles, bans))
        return 0

    env_changed = _parse_env_changed()
    ratchet_exists = ratchet_path.is_file()

    if not ratchet_exists:
        is_full_ui_repo = (root / "tools" / "verify" / "arch_ratchet.toml").is_file() and (root / "clients" / "web" / "Cargo.toml").is_file()
        if from_doctor and not base_arg and ratchet_rel not in env_changed and not is_full_ui_repo:
            vcs_bases, vcs_err = _inspect_vcs_for_ratchet(ratchet_rel)
            if not vcs_err and not any(b.status in ("modified", "deleted") for b in vcs_bases):
                return 0
        msg = f"required write-protected performance ratchet `{ratchet_rel}` is missing"
        if json_mode:
            print(json.dumps({"ok": False, "errors": [{"category": "perf-ratchet-protected", "loc": ratchet_rel, "detail": msg}]}))
        else:
            print("=== [perf-ratchet] Checking UI performance ratchets (§6.1) ===")
            print(f"  ✗ [perf-ratchet-protected] {ratchet_rel}: {msg}")
        return 1

    raw_ratchet = ratchet_path.read_text(encoding="utf-8")
    cur, parse_errs = _parse_ratchet(raw_ratchet, ratchet_rel)
    if cur is None:
        if json_mode:
            print(json.dumps({"ok": False, "errors": [{"category": "perf-ratchet-schema", "loc": f.loc, "detail": f.detail} for f in parse_errs]}))
        else:
            print("=== [perf-ratchet] Checking UI performance ratchets (§6.1) ===")
            for f in parse_errs:
                print(f"  ✗ [perf-ratchet-schema] {f.loc}: {f.detail}")
        return 1

    # Overlap read-only VCS inspection (when no explicit --base) with bundle & ban scans.
    schema_errs = []
    plugins = _discover_plugins(schema_errs)
    vcs_bases: list[VcsBase] = []
    vcs_err: str | None = None
    if not base_arg:
        with ThreadPoolExecutor(max_workers=1) as bg:
            vf = bg.submit(_inspect_vcs_for_ratchet, ratchet_rel)
            bundles = _measure_bundles(plugins, schema_errs)
            bans = _scan_bans(
                plugins,
                int(cur["policy"]["max_store_query_limit"]),
                set(cur["no_store_json_routes"]),
                bundles["shell_plugin"],
            )
            vcs_bases, vcs_err = vf.result()
    else:
        bundles = _measure_bundles(plugins, schema_errs)
        bans = _scan_bans(
            plugins,
            int(cur["policy"]["max_store_query_limit"]),
            set(cur["no_store_json_routes"]),
            bundles["shell_plugin"],
        )

    failures: dict[str, list[Finding]] = {}
    warnings: list[str] = []
    tighten_candidates: list[str] = []

    def _fail(cat: str, loc: str, detail: str) -> None:
        failures.setdefault(cat, []).append(Finding(loc, detail))

    for f in schema_errs:
        _fail("perf-ratchet-schema", f.loc, f.detail)

    # 1. Owner-waiver monotonic write-guard (OD-6 (A)).
    waiver_ok, waiver_reason, waiver_hint = _check_waiver()
    guard_raises: list[Finding] = []
    if base_arg:
        bp = Path(base_arg)
        if not bp.is_file():
            guard_raises.append(Finding(ratchet_rel, f"explicit base ratchet `{base_arg}` does not exist"))
        else:
            base_cfg, b_errs = _parse_ratchet(bp.read_text(encoding="utf-8"), base_arg, allow_retired=True)
            if base_cfg is None:
                guard_raises.extend(Finding(ratchet_rel, f"failed to parse base ratchet {e.loc}: {e.detail}") for e in b_errs)
            else:
                guard_raises.extend(_compare_ratchet_monotonic(base_cfg, cur, bundles["disk_plugins"], f"base {base_arg}"))
    else:
        if vcs_err:
            guard_raises.append(Finding(ratchet_rel, f"failed to inspect pending VCS changes: {vcs_err}"))
        compared_any = False
        for vb in vcs_bases:
            if vb.status in ("modified", "deleted") and vb.rev:
                compared_any = True
                b_raw, b_err = _vcs_show_base_file(vb, ratchet_rel)
                if b_err or b_raw is None:
                    guard_raises.append(Finding(ratchet_rel, b_err or f"empty base from {vb.kind}"))
                else:
                    base_cfg, b_errs = _parse_ratchet(b_raw, f"{vb.kind}:{vb.rev}:{ratchet_rel}", allow_retired=True)
                    if base_cfg is None:
                        guard_raises.extend(Finding(ratchet_rel, f"failed to parse base ratchet {e.loc}: {e.detail}") for e in b_errs)
                    else:
                        guard_raises.extend(_compare_ratchet_monotonic(base_cfg, cur, bundles["disk_plugins"], f"{vb.kind} {vb.rev}"))
        if ratchet_rel in env_changed and not compared_any and not any(b.status == "added" for b in vcs_bases) and not vcs_err:
            guard_raises.append(Finding(
                ratchet_rel,
                f"`{ratchet_rel}` is listed in IMP_CHANGED_FILES with no VCS/IMP_PERF_RATCHET_BASE to prove monotonic tightening",
            ))

    if guard_raises:
        if waiver_ok:
            summary = "; ".join(f.detail for f in guard_raises[:4])
            if len(guard_raises) > 4:
                summary += f" (+{len(guard_raises) - 4} more)"
            warnings.append(
                f"perf-ratchet write-protection unlocked via {WAIVER_CHANGE_ENV}=1 ({summary}): {waiver_reason}"
            )
        else:
            for f in guard_raises:
                _fail(
                    "perf-ratchet-protected",
                    f.loc,
                    f"{f.detail}; tightening needs no waiver, raising requires owner approval via {waiver_hint}",
                )

    # 2. Cold `/` + per-plugin byte & modulepreload ratchets.
    # Baselined gzip-9 byte metrics get optional bounded hysteresis (warn in
    # (cap, hard], fail closed above hard); counts, unlisted new plugins, lazy
    # chunks, and hard-0 ceilings always keep strict 0 slack.
    lines = cur["_lines"]
    tighten_pct = float(cur["policy"]["auto_tighten_min_improvement_pct"])
    hyst_pct = float(cur["policy"].get("byte_hysteresis_pct", 0))
    hyst_min = float(cur["policy"].get("byte_hysteresis_min_bytes", 0))

    def _byte_hard_cap(
        cap: int | float,
        target_ceiling: int | float | None = None,
    ) -> int | float:
        if cap <= 0 or (hyst_pct <= 0 and hyst_min <= 0):
            return cap
        slack = max(math.ceil(cap * hyst_pct / 100.0), math.ceil(hyst_min))
        hard: int | float = cap + slack
        if target_ceiling is not None and cap <= target_ceiling:
            hard = min(hard, target_ceiling)
        return hard

    def _note_tighten(name: str, actual: int, cap: int | float) -> None:
        if cap > 0 and actual < cap:
            drop_pct = (cap - actual) * 100.0 / cap
            if drop_pct >= tighten_pct:
                tighten_candidates.append(f"{name}: {actual} vs ceiling {cap} (-{drop_pct:.1f}%)")

    for k in REQUIRED_METRICS:
        actual = bundles["metrics"][k]
        cap = cur["metrics"][k]
        hard = _byte_hard_cap(cap, cur["targets"].get(k)) if k.endswith("_gz_bytes") else cap
        ln = lines.get(("metrics", k), 1)
        if actual > hard:
            detail = (
                f"`metrics.{k}` is {actual}, exceeds hard ceiling {hard} (+{actual - hard}; soft baseline {cap}, +{actual - cap})"
                if hard > cap
                else f"`metrics.{k}` is {actual}, exceeds ceiling {cap} (+{actual - cap})"
            )
            _fail("perf-byte-ratchet", f"{ratchet_rel}:{ln}", detail)
        elif actual > cap:
            warnings.append(
                f"[perf-byte-hysteresis] {ratchet_rel}:{ln}: `metrics.{k}` is {actual}, exceeds soft baseline {cap} (+{actual - cap}), within hard ceiling {hard} ({hard - actual}B remaining)"
            )
        else:
            _note_tighten(f"metrics.{k}", actual, cap)

    entry_target = cur["targets"]["plugin_entry_gz_bytes"]
    chunk_target = cur["targets"]["plugin_lazy_chunk_gz_bytes"]
    for pname, actual in sorted(bundles["plugin_entry_gz_bytes"].items()):
        is_baselined = pname in cur["plugin_entry_gz_bytes"]
        cap = cur["plugin_entry_gz_bytes"][pname] if is_baselined else entry_target
        hard = _byte_hard_cap(cap, entry_target) if is_baselined else cap
        ln = lines.get(("plugin_entry_gz_bytes", pname), lines.get(("targets", "plugin_entry_gz_bytes"), 1))
        if actual > hard:
            detail = (
                f"plugin `{pname}` entry closure is {actual}B gz, exceeds hard ceiling {hard}B gz (+{actual - hard}B; soft baseline {cap}B gz, +{actual - cap}B; {ratchet_rel}:{ln})"
                if hard > cap
                else f"plugin `{pname}` entry closure is {actual}B gz, exceeds ceiling {cap}B gz (+{actual - cap}B; {ratchet_rel}:{ln})"
            )
            _fail("perf-byte-ratchet", f"{'agent' if pname == 'agents' else f'packages/{pname}'}/ui/dist:1", detail)
        elif actual > cap:
            warnings.append(
                f"[perf-byte-hysteresis] {'agent' if pname == 'agents' else f'packages/{pname}'}/ui/dist:1: plugin `{pname}` entry closure is {actual}B gz, exceeds soft baseline {cap}B gz (+{actual - cap}B), within hard ceiling {hard}B gz ({hard - actual}B remaining; {ratchet_rel}:{ln})"
            )
        elif is_baselined:
            _note_tighten(f"plugin_entry_gz_bytes.{pname}", actual, cap)

    for pname, actual in sorted(bundles["plugin_lazy_chunk_gz_bytes"].items()):
        cap = cur["plugin_lazy_chunk_gz_bytes"].get(pname, chunk_target)
        if actual > cap:
            cfile = bundles["plugin_lazy_chunk_max_file"].get(pname, f"{'agent' if pname == 'agents' else f'packages/{pname}'}/ui/dist")
            _fail(
                "perf-byte-ratchet",
                f"{cfile}:1",
                f"plugin `{pname}` lazy chunk is {actual}B gz, exceeds ceiling {cap}B gz (+{actual - cap}B)",
            )
        elif pname in cur["plugin_lazy_chunk_gz_bytes"]:
            _note_tighten(f"plugin_lazy_chunk_gz_bytes.{pname}", actual, cap)

    # 3. 9 structural anti-pattern bans (0 new violations above max_legacy_violations).
    for k in BAN_KEYS:
        items = bans[k]
        actual = len(items)
        cap = int(cur["max_legacy_violations"][k])
        ln = lines.get(("max_legacy_violations", k), 1)
        if actual > cap:
            _fail(
                f"perf-ban:{k}",
                f"{ratchet_rel}:{ln}",
                f"`{k}` has {actual} violation(s), exceeds `max_legacy_violations.{k} = {cap}` (+{actual - cap})",
            )
            for it in items:
                _fail(f"perf-ban:{k}", it.loc, it.detail)
        else:
            _note_tighten(f"max_legacy_violations.{k}", actual, cap)

    # 3b. Hard-0 S9 sub-locks: fail closed even if aggregate `max_legacy_violations` has headroom.
    if int(cur["max_legacy_violations"]["static_lazy_imports"]) >= len(bans["static_lazy_imports"]):
        for it in bans["static_lazy_imports"]:
            if _HARD_ZERO_LAZY_SPEC_DETAIL_RE.search(it.detail):
                _fail(
                    "perf-ban:static_lazy_imports",
                    it.loc,
                    f"{it.detail} (hard-0 lock: `settings`/`feedback` must remain lazy dynamic `import()`)",
                )
    if int(cur["max_legacy_violations"]["unbounded_store_reads"]) >= len(bans["unbounded_store_reads"]):
        for it in bans["unbounded_store_reads"]:
            if it.detail == _HARD_ZERO_FULL_EDGES_DETAIL:
                _fail(
                    "perf-ban:unbounded_store_reads",
                    it.loc,
                    f"{it.detail} (hard-0 lock: full-store `Edges` dumps are forbidden; use scoped incident edges)",
                )

    ok = not failures
    if json_mode:
        print(json.dumps({
            "ok": ok,
            "metrics": bundles["metrics"],
            "plugin_entry_gz_bytes": bundles["plugin_entry_gz_bytes"],
            "plugin_lazy_chunk_gz_bytes": bundles["plugin_lazy_chunk_gz_bytes"],
            "violation_counts": {k: len(bans[k]) for k in BAN_KEYS},
            "violations": {k: [{"loc": f.loc, "detail": f.detail} for f in bans[k]] for k in BAN_KEYS} if verbose or not ok else {},
            "warnings": warnings,
            "tighten_candidates": tighten_candidates,
            "errors": [
                {"category": cat, "loc": f.loc, "detail": f.detail}
                for cat, items in failures.items()
                for f in items
            ],
        }, indent=2))
        return 0 if ok else 1

    print("=== [perf-ratchet] Checking UI performance ratchets (§6.1) ===")
    for w in warnings:
        print(f"  ⚠ {w}")
    if verbose:
        m = bundles["metrics"]
        print(
            f"  · workspace_js={m['workspace_js_gz_bytes']}B gz (info), "
            f"cold_js={m['cold_root_js_gz_bytes']}B gz, "
            f"cold_css={m['cold_root_css_gz_bytes']}B gz, "
            f"modulepreloads={m['cold_root_modulepreload_count']}"
        )
        for k in BAN_KEYS:
            print(f"  · {k}: {len(bans[k])}/{int(cur['max_legacy_violations'][k])}")
            for it in bans[k]:
                print(f"      - {it.loc}: {it.detail}")
    if tighten_candidates:
        lim_t = len(tighten_candidates) if verbose else min(5, len(tighten_candidates))
        for tc in tighten_candidates[:lim_t]:
            print(f"  ℹ tighten candidate (>={tighten_pct:g}% improvement): {tc}")
        if len(tighten_candidates) > lim_t:
            print(f"  ℹ ... and {len(tighten_candidates) - lim_t} more (run with -v)")

    if ok:
        print("  ✓ UI performance ratchet (§6.1) passed")
        return 0

    for cat, items in failures.items():
        print(f"  ✗ [{cat}] {len(items)} finding(s):")
        lim = len(items) if verbose else min(12, len(items))
        for it in items[:lim]:
            print(f"      - {it.loc}: {it.detail}")
        if len(items) > lim:
            print(f"      ... and {len(items) - lim} more (run `tools/verify/perf_ratchet.sh -v`)")
    return 1


if __name__ == "__main__":
    sys.exit(main())
PY
