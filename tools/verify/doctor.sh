#!/usr/bin/env bash
# Stage 0: Portable OSS environment, boundary, frontend, & hygiene check
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

VERBOSE=0
STRICT_ARCH="${STRICT_ARCH:-1}"
UI_ONLY=0
SKIP_BUILD_FE=0
CHANGED_ONLY=0
EXPLICIT_FILES_SET=0
EXPLICIT_FILES=()
ROOT=""

usage() {
  cat <<'EOF'
Usage: tools/verify/doctor.sh [--root <DIR>] [--verbose|-v] [--strict] [--ui-only] [--skip-build-fe] [--changed-only|--diff] [--files <LIST>] [-h|--help]

Stage 0 portable health, boundary, frontend, and structural hygiene checks.
  --ui-only              Run only frontend/UI hygiene, bundle, token, DAG, CEM, and UI skill checks (<3s).
  --skip-build-fe        Skip nested clients/web/scripts/build_frontend.sh --check (when caller just ran build_frontend.sh).
  --changed-only, --diff Fast inner-loop mode: run only gates relevant to modified files (via --files,
                         IMP_CHANGED_FILES, git, jj, or monorepo workspace manifest). Automatically falls
                         back to full --strict when VCS metadata is unavailable or when tools/verify/, core/,
                         imp/, .github/, or root Cargo.toml/Cargo.lock/BUILD are touched.
  --files <LIST>         Explicit comma/semicolon/newline-separated changed paths (repeatable; implies
                         --changed-only).
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --root)
      if [[ $# -lt 2 ]]; then
        echo "  ✗ --root requires a directory argument" >&2
        exit 2
      fi
      ROOT="$2"
      shift 2
      ;;
    --verbose|-v)
      VERBOSE=1
      shift
      ;;
    --strict)
      STRICT_ARCH=1
      shift
      ;;
    --ui-only)
      UI_ONLY=1
      shift
      ;;
    --skip-build-fe)
      SKIP_BUILD_FE=1
      shift
      ;;
    --changed-only|--diff)
      CHANGED_ONLY=1
      shift
      ;;
    --files)
      if [[ $# -lt 2 ]]; then
        echo "  ✗ --files requires a path or comma-separated list" >&2
        exit 2
      fi
      EXPLICIT_FILES_SET=1
      EXPLICIT_FILES+=("$2")
      CHANGED_ONLY=1
      shift 2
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
# When PYTHON3_BIN is unset, prefer /usr/bin/python3 over a PATH python3 linked
# against zlib-ng (e.g. Homebrew zlib-ng-compat), whose zlib/gzip level-9 bytes
# differ from the stock zlib baselines (AppIcon.png IDAT and gzip budgets).
if [[ -z "${PYTHON3_BIN:-}" && -x /usr/bin/python3 ]] \
  && command -v "${PYTHON_BIN}" >/dev/null 2>&1 \
  && "${PYTHON_BIN}" -c 'import sys, zlib; sys.exit(0 if "zlib-ng" in zlib.ZLIB_RUNTIME_VERSION else 1)' 2>/dev/null \
  && /usr/bin/python3 -c 'import sys, tomllib, zlib; sys.exit(0 if "zlib-ng" not in zlib.ZLIB_RUNTIME_VERSION else 1)' 2>/dev/null; then
  PYTHON_BIN="/usr/bin/python3"
fi

DOCTOR_DIFF_SCOPED=0
DOCTOR_RUN_UI=1
DOCTOR_RUN_RUST=1
DOCTOR_RUN_DOCS=1
DOCTOR_RUN_ARCH=1
DOCTOR_RUN_PERF=1
DOCTOR_RUN_MOBILE=1
DOCTOR_HAS_DELETED=0
DOCTOR_TOUCHED_ARCH_SRC=0
DOCTOR_CHANGED_FILES=""
DOCTOR_DIFF_FILE=""
DOCTOR_SCOPE_NOTE=""

_doctor_find_ancestor() {
  local dir="$1"
  local marker="$2"
  while true; do
    if [[ -e "${dir}/${marker}" ]]; then
      printf '%s\n' "${dir}"
      return 0
    fi
    [[ "${dir}" == "/" ]] && return 1
    dir="$(dirname "${dir}")"
  done
}

_doctor_norm_paths() {
  local raw=""
  while IFS= read -r raw || [[ -n "${raw}" ]]; do
    raw="${raw%$'\r'}"
    raw="${raw#"${raw%%[![:space:]]*}"}"
    raw="${raw%"${raw##*[![:space:]]}"}"
    [[ -z "${raw}" ]] && continue
    if [[ "${raw}" == "${ROOT}/"* ]]; then
      raw="${raw#"${ROOT}/"}"
    fi
    while [[ "${raw}" == ./* ]]; do
      raw="${raw#./}"
    done
    [[ -z "${raw}" ]] && continue
    printf '%s\n' "${raw}"
  done | LC_ALL=C sort -u
}

_doctor_detect_changed_files() {
  if [[ "${EXPLICIT_FILES_SET}" == "1" ]]; then
    local joined="" item="" out=""
    for item in "${EXPLICIT_FILES[@]+"${EXPLICIT_FILES[@]}"}"; do
      joined+="${item}"$'\n'
    done
    out="$(printf '%s' "${joined}" | tr ',;' '\n\n' | _doctor_norm_paths)"
    [[ -n "${out}" ]] || return 1
    printf '%s\n' "${out}"
    return 0
  fi
  if [[ -n "${IMP_CHANGED_FILES:-}" ]]; then
    local out=""
    out="$(printf '%s\n' "${IMP_CHANGED_FILES}" | tr ',;' '\n\n' | _doctor_norm_paths)"
    [[ -n "${out}" ]] || return 1
    printf '%s\n' "${out}"
    return 0
  fi
  local vcs_root=""
  if [[ -e "${ROOT}/.git" ]]; then
    command -v git >/dev/null 2>&1 || return 1
    local diff_out="" untracked_out=""
    if git -C "${ROOT}" rev-parse --verify HEAD >/dev/null 2>&1; then
      diff_out="$(git -C "${ROOT}" diff --no-renames --name-only HEAD 2>/dev/null)" || return 1
    else
      diff_out="$(git -C "${ROOT}" diff --no-renames --cached --name-only 2>/dev/null)" || return 1
    fi
    untracked_out="$(git -C "${ROOT}" ls-files --others --exclude-standard 2>/dev/null)" || return 1
    printf '%s\n%s\n' "${diff_out}" "${untracked_out}" | _doctor_norm_paths
    return 0
  fi
  if vcs_root="$(_doctor_find_ancestor "${ROOT}" ".jj")"; then
    command -v jj >/dev/null 2>&1 || return 1
    local jj_out=""
    if ! jj_out="$(cd "${ROOT}" && jj --no-pager --color=never diff --summary --from 'heads(::@ & immutable()) ~ root()' --to @ -- . 2>/dev/null)"; then
      jj_out="$(cd "${ROOT}" && jj --no-pager --color=never diff --summary -- . 2>/dev/null)" || return 1
    fi
    local rel_prefix=""
    if [[ "${ROOT}" != "${vcs_root}" && "${ROOT}" == "${vcs_root}/"* ]]; then
      rel_prefix="${ROOT#"${vcs_root}/"}/"
    fi
    printf '%s\n' "${jj_out}" \
      | sed -nE 's/^[RCDMA] (.*)\{([^{}]*) => ([^{}]*)\}(.*)$/\1\2\4\n\1\3\4/p; s/^[RCDMA] ([^{}]+)$/\1/p' \
      | sed -e 's|//|/|g' \
      | while IFS= read -r p; do
          if [[ -n "${rel_prefix}" && "${p}" == "${rel_prefix}"* ]]; then
            p="${p#"${rel_prefix}"}"
          fi
          printf '%s\n' "${p}"
        done \
      | _doctor_norm_paths
    return 0
  fi
  local int_vcs=".c""itc"
  if vcs_root="$(_doctor_find_ancestor "${ROOT}" "${int_vcs}")"; then
    local manifest="${vcs_root}/${int_vcs}/manifest"
    [[ -f "${manifest}" && -r "${manifest}" ]] || return 1
    local rel_root=""
    if [[ "${ROOT}" != "${vcs_root}" && "${ROOT}" == "${vcs_root}/"* ]]; then
      rel_root="${ROOT#"${vcs_root}/"}/"
    fi
    local depot_prefix="//de""pot/${rel_root}"
    local kind="" res_id="" rel_p=""
    while IFS=$'\t' read -r kind res_id _rest || [[ -n "${kind}" ]]; do
      [[ -z "${kind}" || "${kind}" == "ANNOTATION" || "${kind}" == "DIRECTORY" ]] && continue
      [[ "${res_id}" == "${depot_prefix}"* ]] || continue
      rel_p="${res_id#"${depot_prefix}"}"
      case "${rel_p}" in
        ""|__pycache__/*.pyc|*/__pycache__/*.pyc|target/*|*/target/*) continue ;;
      esac
      printf '%s\n' "${rel_p}"
    done < "${manifest}" | _doctor_norm_paths
    return 0
  fi
  return 1
}

if [[ "${CHANGED_ONLY}" == "1" && "${UI_ONLY}" == "0" ]]; then
  _doc_int_dir="goo""gle"
  if DOCTOR_CHANGED_FILES="$(_doctor_detect_changed_files)"; then
    if [[ -z "${DOCTOR_CHANGED_FILES}" ]]; then
      echo "=== [doctor] Checking Impromptu OSS environment & boundaries (--changed-only) ==="
      if [[ ! -f "${ROOT}/Cargo.toml" ]]; then
        echo "  ✗ Workspace Cargo.toml not found at ${ROOT}" >&2
        exit 1
      fi
      echo "  ✓ [doctor] --changed-only: 0 changed files detected; skipping subsystem gates"
      exit 0
    fi
    _doc_fallback=""
    _need_ui=0
    _need_rust=0
    _need_docs=0
    _need_arch=0
    _need_mobile=0
    _doc_count=0
    while IFS= read -r _cf; do
      [[ -z "${_cf}" ]] && continue
      _doc_count=$((_doc_count + 1))
      case "${_cf}" in
        packages/services/src/contracts/arch*.rs|packages/services/src/blocks.rs|packages/services/src/shortcuts.rs|packages/services/src/shortcuts/*.rs|packages/services/Cargo.toml|clients/web/manifest/src/*|clients/web/manifest/Cargo.toml|imp/src/cli/inspect.rs)
          DOCTOR_TOUCHED_ARCH_SRC=1
          ;;
      esac
      [[ -n "${_doc_fallback}" ]] && continue
      case "${_cf}" in
        /*|..|../*|*/../*|*/..)
          _doc_fallback="path outside root (${_cf})"
          continue
          ;;
        tools/verify|tools/verify/*|Cargo.toml|Cargo.lock|BUILD|BUILD.bazel|core|core/*|imp|imp/*|.github|.github/*|packages/swarm/src/review_gate.rs|tools/eval/src/skill_suite.rs)
          _doc_fallback="touched ${_cf}"
          continue
          ;;
      esac
      if [[ "${_cf}" != */* ]]; then
        case "${_cf}" in
          AGENTS.md|ARCHITECTURE.md|README.md|LICENSE|CONTRIBUTING.md|CHANGELOG.md|SECURITY.md|install.sh|tsconfig*.json|package.json|package-lock.json|npm-shrinkwrap.json|pnpm-lock.yaml|pnpm-workspace.yaml|yarn.lock|bun.lock|bun.lockb|*.md|*.orig|*.rej) ;;
          *)
            _doc_fallback="touched root file ${_cf}"
            continue
            ;;
        esac
      fi
      _matched=0
      if [[ ! -e "${ROOT}/${_cf}" && ! -L "${ROOT}/${_cf}" ]]; then
        DOCTOR_HAS_DELETED=1
        _need_docs=1
      fi
      case "${_cf}" in
        clients/web/*|agent/ui/*|packages/*/ui/*|*/plugins/*/ui/*|clients/mobile/*|tsconfig*.json|*/plugin.toml|packages/workbench/*|packages/flywheel/skills/flywheel/references/ui*|skills/README.md|specs/visual-style.md|package.json|*/package.json|package-lock.json|*/package-lock.json|npm-shrinkwrap.json|*/npm-shrinkwrap.json|pnpm-lock.yaml|*/pnpm-lock.yaml|pnpm-workspace.yaml|*/pnpm-workspace.yaml|yarn.lock|*/yarn.lock|bun.lock|*/bun.lock|bun.lockb|*/bun.lockb|node_modules|node_modules/*|*/node_modules/*|*.ts|*.tsx|*.mts|*.cts|*.js|*.mjs|*.cjs|*.jsx|*.css|*.html|*.svg)
          _need_ui=1
          _matched=1
          ;;
      esac
      case "${_cf}" in
        clients/mobile/*|clients/web/theme/*|clients/web/static/*|clients/web/src/logo.rs)
          _need_mobile=1
          _matched=1
          ;;
      esac
      case "${_cf}" in
        *.rs|*/Cargo.toml|*/BUILD|*/BUILD.bazel|*/plugin.toml|state/*/src/*|state/*/tests/*|state/*/verifiers/*|agent/src/*|agent/tests/*|agent/verifiers/*|packages/*/src/*|packages/*/tests/*|packages/*/verifiers/*|tools/eval/*|clients/mobile/push-relay/*|clients/web/src/*|clients/web/manifest/*|clients/web/Cargo.toml|clients/web/BUILD|clients/web/embedded_assets/*|clients/web/skills/construct-view/*|clients/mobile/rust/*|*/plugins/*/src/*|*/plugins/*/tests/*)
          _need_rust=1
          _need_arch=1
          _matched=1
          ;;
      esac
      case "${_cf}" in
        ARCHITECTURE.md|packages/README.md|state/README.md|agent/README.md)
          _need_arch=1
          ;;
      esac
      case "${_cf}" in
        *.md|*.markdown|*.rst|*.txt|specs/*|skills/*|agent/profiles/*|tools/scripts/*|*/skills/*|*.sh|*.py|*.bzl|*.orig|*.rej|LICENSE)
          _need_docs=1
          _matched=1
          ;;
      esac
      if [[ "${_matched}" == "0" ]]; then
        if [[ "${_cf}" == "${_doc_int_dir}/"* ]]; then
          _need_docs=1
        else
          _doc_fallback="unclassified path ${_cf}"
          continue
        fi
      fi
    done <<< "${DOCTOR_CHANGED_FILES}"
    if [[ -n "${_doc_fallback}" ]]; then
      STRICT_ARCH=1
      DOCTOR_DIFF_SCOPED=0
      DOCTOR_SCOPE_NOTE="  [doctor] --changed-only: ${_doc_fallback}; falling back to full --strict"
    else
      DOCTOR_DIFF_SCOPED=1
      DOCTOR_RUN_UI="${_need_ui}"
      DOCTOR_RUN_RUST="${_need_rust}"
      DOCTOR_RUN_DOCS="${_need_docs}"
      DOCTOR_RUN_ARCH="${_need_arch}"
      DOCTOR_RUN_PERF="${_need_ui}"
      DOCTOR_RUN_MOBILE="${_need_mobile}"
      if [[ "${_need_ui}" == "1" && "${_need_rust}" == "0" && "${_need_docs}" == "0" && "${_need_arch}" == "0" && "${_need_mobile}" == "0" ]]; then
        UI_ONLY=1
      fi
      _doc_tmp_base="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
      mkdir -p "${_doc_tmp_base}"
      DOCTOR_DIFF_FILE="$(mktemp "${_doc_tmp_base}/imp_doctor_diff.XXXXXX")"
      trap 'rm -f "${DOCTOR_DIFF_FILE}"' EXIT
      printf '%s\n' "${DOCTOR_CHANGED_FILES}" > "${DOCTOR_DIFF_FILE}"
      DOCTOR_SCOPE_NOTE="  [doctor] --changed-only: ${_doc_count} file(s) (ui=${DOCTOR_RUN_UI} rust=${DOCTOR_RUN_RUST} docs=${DOCTOR_RUN_DOCS} arch=${DOCTOR_RUN_ARCH} perf=${DOCTOR_RUN_PERF} mobile=${DOCTOR_RUN_MOBILE})"
    fi
  else
    STRICT_ARCH=1
    DOCTOR_DIFF_SCOPED=0
    DOCTOR_SCOPE_NOTE="  [doctor] --changed-only: no changed-file metadata available; falling back to full --strict"
  fi
fi

_run_doctor_python() {
  if [[ "${DOCTOR_RUN_UI}" == "1" ]]; then
    "${PYTHON_BIN}" - "$@"
  else
    awk '
      /^# @doctor-section:ui-begin$/ { if (skip) { exit 2 } skip = 1; print ""; next }
      /^# @doctor-section:ui-end$/   { if (!skip) { exit 2 } skip = 0; print ""; next }
      skip { print ""; next }
      { print }
      END { if (skip) exit 2 }
    ' | "${PYTHON_BIN}" - "$@"
  fi
}

if [[ "${UI_ONLY}" == "1" ]]; then
  echo "=== [doctor] Checking Impromptu UI frontend & hygiene (--ui-only) ==="
  [[ -n "${DOCTOR_SCOPE_NOTE}" ]] && echo "${DOCTOR_SCOPE_NOTE}"
  if ! command -v "${PYTHON_BIN}" >/dev/null 2>&1; then
    echo "  ✗ Missing required binary in PATH: ${PYTHON_BIN}" >&2
    exit 1
  fi
else
  echo "=== [doctor] Checking Impromptu OSS environment & boundaries ==="
  [[ -n "${DOCTOR_SCOPE_NOTE}" ]] && echo "${DOCTOR_SCOPE_NOTE}"

  for bin in cargo "${PYTHON_BIN}"; do
    if ! command -v "${bin}" >/dev/null 2>&1; then
      echo "  ✗ Missing required binary in PATH: ${bin}" >&2
      exit 1
    fi
  done
  echo "  ✓ cargo and python3 available"

  for req in README.md doctor.sh compile.sh test.sh mutants.sh; do
    if [[ ! -s "${SCRIPT_DIR}/${req}" ]]; then
      echo "  ✗ Missing or empty verifier file: ${SCRIPT_DIR}/${req}" >&2
      exit 1
    fi
  done
  echo "  ✓ All 5 verifier files present under ${SCRIPT_DIR}"

  if [[ ! -f "${ROOT}/Cargo.toml" ]]; then
    echo "  ✗ Workspace Cargo.toml not found at ${ROOT}" >&2
    exit 1
  fi
  echo "  ✓ Workspace root verified: ${ROOT}"

  # Scan production src/ directories for forbidden test doubles (Mock* / MOCK_).
  SRC_DIRS=()
  if [[ "${DOCTOR_DIFF_SCOPED}" == "1" ]]; then
    while IFS= read -r _cf; do
      [[ -z "${_cf}" ]] && continue
      case "${_cf}" in
        core/src/*|imp/src/*|agent/src/*|tools/eval/src/*|tools/fuzz/src/*|clients/web/src/*|clients/web/manifest/src/*|clients/mobile/src/*|clients/mobile/push-relay/src/*|state/*/src/*|packages/*/src/*)
          [[ -f "${ROOT}/${_cf}" ]] && SRC_DIRS+=("${ROOT}/${_cf}")
          ;;
      esac
    done <<< "${DOCTOR_CHANGED_FILES}"
  else
    for d in "${ROOT}/core/src" "${ROOT}/imp/src" "${ROOT}/agent/src" "${ROOT}/tools/eval/src" "${ROOT}/tools/fuzz/src" "${ROOT}/clients/web/src" "${ROOT}/clients/web/manifest/src" "${ROOT}/clients/mobile/src" "${ROOT}/clients/mobile/push-relay/src"; do
      [[ -d "${d}" ]] && SRC_DIRS+=("${d}")
    done
    for d in "${ROOT}"/state/*/src "${ROOT}"/packages/*/src; do
      [[ -d "${d}" ]] && SRC_DIRS+=("${d}")
    done
  fi
  if [[ ${#SRC_DIRS[@]} -gt 0 ]] && grep -rnE "Mock[A-Za-z0-9_]*|MOCK_" "${SRC_DIRS[@]}" >/dev/null 2>&1; then
    echo "  ✗ Forbidden Mock*/MOCK_ test doubles found in production src/:" >&2
    grep -rnE "Mock[A-Za-z0-9_]*|MOCK_" "${SRC_DIRS[@]}" >&2
    exit 1
  fi
  echo "  ✓ Zero Mock*/MOCK_ test doubles in production {core,imp,state/*,agent,packages/*,tools/eval,tools/fuzz,clients/web,clients/web/manifest,clients/mobile,clients/mobile/push-relay}/src"
fi

_run_doctor_python "${ROOT}" "${VERBOSE}" "${STRICT_ARCH}" "${SCRIPT_DIR}" "${UI_ONLY}" "${SKIP_BUILD_FE}" \
  "${DOCTOR_DIFF_SCOPED}" "${DOCTOR_DIFF_FILE}" "${DOCTOR_RUN_UI}" "${DOCTOR_RUN_RUST}" "${DOCTOR_RUN_DOCS}" "${DOCTOR_RUN_MOBILE}" "${DOCTOR_HAS_DELETED}" <<'PY'
import os
import sys

# doctor.sh is a strictly read-only single-pass audit; install repo-scoped
# os.scandir memoization before importing glob/pathlib so repeated gate passes
# reuse cached DirEntry records across Python 3.13+ without touching private
# stdlib internals.
_root_str = os.path.realpath(sys.argv[1])
_root_prefix = _root_str if _root_str.endswith(os.sep) else _root_str + os.sep
_orig_os_scandir = getattr(os, "_doctor_orig_scandir", os.scandir)
os._doctor_orig_scandir = _orig_os_scandir
_SCANDIR_CACHE: dict[str, tuple[os.DirEntry, ...] | tuple[type[OSError], int | None, str | None]] = {}
_DIRENTRY_CACHE: dict[str, os.DirEntry] = {}


class _CachedScandirIter:
    __slots__ = ("_it",)

    def __init__(self, entries: tuple[os.DirEntry, ...]) -> None:
        self._it = iter(entries)

    def __iter__(self):
        return self._it

    def __next__(self) -> os.DirEntry:
        return next(self._it)

    def __enter__(self):
        return self

    def __exit__(self, *_exc) -> bool:
        return False

    def close(self) -> None:
        pass


def _cached_scandir(path="."):
    if path is None or isinstance(path, int):
        return _orig_os_scandir(path)
    p = os.fspath(path)
    if not isinstance(p, str) or not p:
        return _orig_os_scandir(path)
    norm = p.rstrip(os.sep) or os.sep
    if norm != _root_str and not norm.startswith(_root_prefix):
        return _orig_os_scandir(path)
    hit = _SCANDIR_CACHE.get(norm)
    if hit is not None:
        if hit and isinstance(hit[0], type):
            raise hit[0](hit[1], hit[2], p)
        return _CachedScandirIter(hit)
    try:
        with _orig_os_scandir(norm) as it:
            entries = tuple(it)
    except (FileNotFoundError, NotADirectoryError) as exc:
        _SCANDIR_CACHE[norm] = (type(exc), exc.errno, exc.strerror)
        raise
    for ent in entries:
        _DIRENTRY_CACHE.setdefault(ent.path, ent)
    _SCANDIR_CACHE[norm] = entries
    return _CachedScandirIter(entries)


os.scandir = _cached_scandir

import datetime
import functools
import glob as pyglob
import gzip
import json
import re
import shlex
import shutil
import subprocess
from pathlib import Path
from typing import NamedTuple

try:
    import tomllib
except ImportError:
    tomllib = None

root = Path(sys.argv[1]).resolve()
verbose = sys.argv[2] == "1"
strict_arch = sys.argv[3] == "1"
ui_only = len(sys.argv) > 5 and sys.argv[5] == "1"
skip_build_fe = len(sys.argv) > 6 and sys.argv[6] == "1"
diff_scoped = len(sys.argv) > 7 and sys.argv[7] == "1"
_diff_file_arg = sys.argv[8] if len(sys.argv) > 8 else ""
run_ui = True if len(sys.argv) <= 9 else sys.argv[9] == "1"
run_rust = (not ui_only) and (True if len(sys.argv) <= 10 else sys.argv[10] == "1")
run_docs = (not ui_only) and (True if len(sys.argv) <= 11 else sys.argv[11] == "1")
run_mobile = (not ui_only) and (True if len(sys.argv) <= 12 else sys.argv[12] == "1")
diff_has_deleted = len(sys.argv) > 13 and sys.argv[13] == "1"
_diff_files: frozenset[str] = frozenset()
if diff_scoped and _diff_file_arg:
    with open(_diff_file_arg, "r", encoding="utf-8", errors="ignore") as _dfh:
        _diff_files = frozenset(ln.strip() for ln in _dfh if ln.strip())


def _diff_touches_prefix(*prefixes: str) -> bool:
    if not diff_scoped:
        return True
    return any(f.startswith(prefixes) for f in _diff_files)


def _diff_any_touched_contains(needle: str, *, casefold: bool = False, path_filter=None) -> bool:
    if not diff_scoped:
        return True
    want = needle.lower() if casefold else needle
    for rel in _diff_files:
        if path_filter is not None and not path_filter(rel):
            continue
        fp = root / rel
        if not fp.is_file() or fp.is_symlink():
            continue
        try:
            txt = fp.read_text(encoding="utf-8", errors="ignore")
        except OSError:
            continue
        if want in (txt.lower() if casefold else txt):
            return True
    return False

# Also memoize Path stat/type/read calls in-process so repeated gate passes
# avoid redundant filesystem opens and lstat calls.
_MAX_CACHED_FILE_BYTES = 8 * 1024 * 1024
_root_str = os.fspath(root)
_root_prefix = _root_str if _root_str.endswith(os.sep) else _root_str + os.sep
_orig_path_stat = getattr(Path, "_doctor_orig_stat", Path.stat)
_orig_path_is_file = getattr(Path, "_doctor_orig_is_file", Path.is_file)
_orig_path_is_dir = getattr(Path, "_doctor_orig_is_dir", Path.is_dir)
_orig_path_is_symlink = getattr(Path, "_doctor_orig_is_symlink", Path.is_symlink)
_orig_path_read_bytes = getattr(Path, "_doctor_orig_read_bytes", Path.read_bytes)
_orig_path_read_text = getattr(Path, "_doctor_orig_read_text", Path.read_text)
Path._doctor_orig_stat = _orig_path_stat
Path._doctor_orig_is_file = _orig_path_is_file
Path._doctor_orig_is_dir = _orig_path_is_dir
Path._doctor_orig_is_symlink = _orig_path_is_symlink
Path._doctor_orig_read_bytes = _orig_path_read_bytes
Path._doctor_orig_read_text = _orig_path_read_text
_STAT_CACHE: dict[tuple[str, bool], os.stat_result | tuple[type[OSError], int | None, str | None]] = {}
_BYTES_CACHE: dict[str, bytes] = {}
_TEXT_CACHE: dict[tuple[str, str], str] = {}


def _known_absent_in_scandir(p: str) -> bool:
    if not p.startswith(_root_prefix):
        return False
    parent, name = os.path.split(p)
    if not name or name in (".", ".."):
        return False
    hit = _SCANDIR_CACHE.get(parent)
    return (
        hit is not None
        and not (hit and isinstance(hit[0], type))
        and os.path.join(parent, name) == p
        and p not in _DIRENTRY_CACHE
    )


def _cached_path_is_symlink(self: Path) -> bool:
    p = os.fspath(self)
    ent = _DIRENTRY_CACHE.get(p)
    if ent is not None:
        try:
            return ent.is_symlink()
        except OSError:
            return _orig_path_is_symlink(self)
    if _known_absent_in_scandir(p):
        return False
    return _orig_path_is_symlink(self)


def _cached_path_is_file(self: Path, *, follow_symlinks: bool = True) -> bool:
    p = os.fspath(self)
    ent = _DIRENTRY_CACHE.get(p)
    if ent is not None:
        try:
            return ent.is_file(follow_symlinks=follow_symlinks)
        except OSError:
            pass
    elif _known_absent_in_scandir(p):
        return False
    return _orig_path_is_file(self) if follow_symlinks else _orig_path_is_file(self, follow_symlinks=False)


def _cached_path_is_dir(self: Path, *, follow_symlinks: bool = True) -> bool:
    p = os.fspath(self)
    ent = _DIRENTRY_CACHE.get(p)
    if ent is not None:
        try:
            return ent.is_dir(follow_symlinks=follow_symlinks)
        except OSError:
            pass
    elif _known_absent_in_scandir(p):
        return False
    return _orig_path_is_dir(self) if follow_symlinks else _orig_path_is_dir(self, follow_symlinks=False)


def _prefetch_bytes(paths) -> None:
    missing = list(dict.fromkeys(os.fspath(p) for p in paths if os.fspath(p) not in _BYTES_CACHE))
    if len(missing) < 16:
        return
    from concurrent.futures import ThreadPoolExecutor

    workers = min(8, (len(missing) + 7) // 8)

    def _load_chunk(chunk: list[str]) -> None:
        for sp in chunk:
            if sp in _BYTES_CACHE:
                continue
            try:
                with open(sp, "rb") as fh:
                    data = fh.read(_MAX_CACHED_FILE_BYTES + 1)
            except OSError:
                continue
            if len(data) <= _MAX_CACHED_FILE_BYTES:
                _BYTES_CACHE[sp] = data

    with ThreadPoolExecutor(max_workers=workers) as ex:
        list(ex.map(_load_chunk, (missing[i::workers] for i in range(workers))))


def _cached_path_stat(self: Path, *, follow_symlinks: bool = True) -> os.stat_result:
    key = (os.fspath(self), follow_symlinks)
    hit = _STAT_CACHE.get(key)
    if hit is not None:
        if not isinstance(hit, os.stat_result):
            raise hit[0](hit[1], hit[2], key[0])
        return hit
    try:
        res = _orig_path_stat(self, follow_symlinks=follow_symlinks)
    except (FileNotFoundError, NotADirectoryError) as exc:
        _STAT_CACHE[key] = (type(exc), exc.errno, exc.strerror)
        raise
    _STAT_CACHE[key] = res
    return res


def _cached_path_read_bytes(self: Path) -> bytes:
    key = os.fspath(self)
    hit = _BYTES_CACHE.get(key)
    if hit is not None:
        return hit
    data = _orig_path_read_bytes(self)
    if len(data) <= _MAX_CACHED_FILE_BYTES:
        _BYTES_CACHE[key] = data
    return data


def _cached_path_read_text(self: Path, encoding=None, errors=None, **kwargs) -> str:
    if kwargs or encoding not in ("utf-8", "utf8"):
        return _orig_path_read_text(self, encoding=encoding, errors=errors, **kwargs)
    err_mode = "strict" if errors is None else errors
    key = os.fspath(self)
    tkey = (key, err_mode)
    hit = _TEXT_CACHE.get(tkey)
    if hit is not None:
        return hit
    raw = _cached_path_read_bytes(self)
    if err_mode in ("strict", "ignore"):
        try:
            txt = raw.decode("utf-8", "strict")
            strict_ok = True
        except UnicodeDecodeError:
            if err_mode == "strict":
                raise
            txt = raw.decode("utf-8", "ignore")
            strict_ok = False
    else:
        txt = raw.decode("utf-8", err_mode)
        strict_ok = False
    if "\r" in txt:
        txt = txt.replace("\r\n", "\n").replace("\r", "\n")
    if len(raw) <= _MAX_CACHED_FILE_BYTES:
        _TEXT_CACHE[tkey] = txt
        if strict_ok:
            _TEXT_CACHE[(key, "strict")] = txt
            _TEXT_CACHE[(key, "ignore")] = txt
    return txt


Path.stat = _cached_path_stat
Path.is_file = _cached_path_is_file
Path.is_dir = _cached_path_is_dir
Path.is_symlink = _cached_path_is_symlink
Path.read_bytes = _cached_path_read_bytes
Path.read_text = _cached_path_read_text

core_dir = root / "core"
imp_dir = root / "imp"
plugins_dir = root / "packages"
state_dir = root / "state"
store_dir = state_dir / "store"
agent_dir = root / "agent"
ui_dir = root / "clients" / "web"
eval_dir = root / "tools" / "eval"
mobile_dir = root / "clients" / "mobile"
push_relay_dir = mobile_dir / "push-relay"

errors: list[str] = []
arch_findings: list[tuple[str, str, str]] = []
arch_warnings: list[tuple[str, str, str]] = []


def add_finding(cat: str, loc: str, detail: str) -> None:
    arch_findings.append((cat, loc, detail))


def add_warning(cat: str, loc: str, detail: str) -> None:
    arch_warnings.append((cat, loc, detail))


_W0_UNBUNDLING_DEFAULTS: dict[str, int] = {
    "oss_plugin_edges_total": 64,
    "oss_l2_sibling_dep_edges": 4,
    "oss_plugin_edges_to_turn": 26,
    "oss_plugin_edges_to_store": 21,
    "oss_plugin_edges_to_agents": 10,
    "oss_plugin_edges_to_models": 4,
    "oss_plugin_edges_to_permissions": 2,
    "oss_plugin_edges_to_shell": 2,
    "oss_plugin_edges_to_knowledge": 1,
    "oss_plugin_ui_include_macros": 147,
    "oss_cross_plugin_ts_imports": 0,
}


def _load_unbundling_ratchets(ws_root: Path) -> dict[str, int]:
    ceilings = dict(_W0_UNBUNDLING_DEFAULTS)
    ratchet_path = ws_root / "tools" / "verify" / "arch_ratchet.toml"
    if not ratchet_path.is_file():
        return ceilings
    raw_txt = ratchet_path.read_text(encoding="utf-8", errors="ignore")
    section_vals: dict[str, object] = {}
    if tomllib is not None:
        try:
            parsed = tomllib.loads(raw_txt)
            raw_sec = parsed.get("unbundling_ratchets")
            if raw_sec is not None:
                if not isinstance(raw_sec, dict):
                    add_finding(
                        "boundary-ratchet-ceiling",
                        "tools/verify/arch_ratchet.toml",
                        "[unbundling_ratchets] must be a TOML table",
                    )
                    return ceilings
                section_vals = raw_sec
        except Exception as exc:
            add_finding(
                "boundary-ratchet-ceiling",
                "tools/verify/arch_ratchet.toml",
                f"failed to parse tools/verify/arch_ratchet.toml: {exc}",
            )
            return ceilings
    else:
        in_sec = False
        for line in raw_txt.splitlines():
            s = line.split("#", 1)[0].strip()
            if not s:
                continue
            if s.startswith("["):
                in_sec = s == "[unbundling_ratchets]"
                continue
            if in_sec and "=" in s:
                k, v = (part.strip() for part in s.split("=", 1))
                try:
                    section_vals[k] = int(v)
                except ValueError:
                    section_vals[k] = v
    for k, w0_max in _W0_UNBUNDLING_DEFAULTS.items():
        if k not in section_vals:
            continue
        val = section_vals[k]
        if not isinstance(val, int) or isinstance(val, bool) or val < 0:
            add_finding(
                "boundary-ratchet-ceiling",
                "tools/verify/arch_ratchet.toml",
                f"[unbundling_ratchets].{k} must be a non-negative integer (got {val!r})",
            )
            continue
        if val > w0_max:
            add_finding(
                "boundary-ratchet-ceiling",
                "tools/verify/arch_ratchet.toml",
                f"[unbundling_ratchets].{k}={val} exceeds locked W0 monotonic ceiling {w0_max}",
            )
            continue
        ceilings[k] = val
    return ceilings


_UNBUNDLING_RATCHETS = _load_unbundling_ratchets(root)


def strip_line_comment(line: str) -> str:
    if "//" not in line:
        return line
    quote: str | None = None
    i = 0
    n = len(line)
    while i < n:
        ch = line[i]
        if quote is not None:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == quote:
                quote = None
            i += 1
            continue
        if ch in ('"', "'", "`"):
            quote = ch
            i += 1
            continue
        if ch == "/" and i + 1 < n and line[i + 1] == "/":
            return line[:i]
        i += 1
    return line


def parse_cargo_deps(cargo_path: Path, *, include_dev: bool = False) -> set[str]:
    if not cargo_path.is_file():
        return set()
    raw = cargo_path.read_text(encoding="utf-8")
    sections = ("dependencies", "build-dependencies") + (("dev-dependencies",) if include_dev else ())
    if tomllib is not None:
        data = tomllib.loads(raw)
        out: set[str] = set()

        def _add_tbl(tbl: object) -> None:
            if not isinstance(tbl, dict):
                return
            for k, v in tbl.items():
                out.add(str(k))
                if isinstance(v, dict) and isinstance(v.get("package"), str):
                    out.add(v["package"])

        for sec in sections:
            _add_tbl(data.get(sec))
        targets = data.get("target")
        if isinstance(targets, dict):
            for tcfg in targets.values():
                if isinstance(tcfg, dict):
                    for sec in sections:
                        _add_tbl(tcfg.get(sec))
        return out
    deps: set[str] = set()
    in_deps = False
    for line in raw.splitlines():
        s = line.split("#", 1)[0].strip()
        if not s:
            continue
        if s.startswith("["):
            in_deps = s in {f"[{sec}]" for sec in sections}
            continue
        if in_deps and "=" in s:
            deps.add(s.split("=", 1)[0].strip())
    return deps


_RUST_TOK_RE = re.compile(r'//|/\*|b?r#*"|b"|["\']')
_RUST_BLOCK_RE = re.compile(r"/\*|\*/")
_RUST_STR_RE = re.compile(r'["\\]')


def _blank_preserving_nl(seg: str) -> str:
    return "\n".join(" " * len(part) for part in seg.split("\n")) if "\n" in seg else " " * len(seg)


def _strip_rust_views(
    text: str, *, need_no_comments: bool = False, keep_chars: bool = False
) -> tuple[str, str]:
    """Return (no_comments, clean) masking comments/literals while preserving exact offsets."""
    cl_out: list[str] = []
    nc_out: list[str] = []
    n = len(text)
    i = 0
    block_depth = 0
    while i < n:
        if block_depth > 0:
            m = _RUST_BLOCK_RE.search(text, i)
            if m is None:
                b = _blank_preserving_nl(text[i:])
                cl_out.append(b)
                if need_no_comments:
                    nc_out.append(b)
                break
            block_depth += 1 if m.group(0) == "/*" else -1
            b = _blank_preserving_nl(text[i : m.end()])
            cl_out.append(b)
            if need_no_comments:
                nc_out.append(b)
            i = m.end()
            continue
        m = _RUST_TOK_RE.search(text, i)
        if m is None:
            seg = text[i:]
            cl_out.append(seg)
            if need_no_comments:
                nc_out.append(seg)
            break
        s = m.start()
        if s > i:
            seg = text[i:s]
            cl_out.append(seg)
            if need_no_comments:
                nc_out.append(seg)
        tok = m.group(0)
        if tok == "//":
            nl = text.find("\n", s + 2)
            end = n if nl == -1 else nl
            b = " " * (end - s)
            cl_out.append(b)
            if need_no_comments:
                nc_out.append(b)
            i = end
        elif tok == "/*":
            block_depth = 1
            cl_out.append("  ")
            if need_no_comments:
                nc_out.append("  ")
            i = s + 2
        elif tok[0] in ("r", "b") and s > 0 and (text[s - 1].isalnum() or text[s - 1] == "_"):
            seg = text[s : m.end() - 1]
            cl_out.append(seg)
            if need_no_comments:
                nc_out.append(seg)
            i = m.end() - 1
        elif tok.endswith('"') and "r" in tok:
            hashes = tok.count("#")
            end_seq = '"' + ("#" * hashes)
            idx = text.find(end_seq, m.end())
            end = n if idx == -1 else idx + len(end_seq)
            seg = text[s:end]
            cl_out.append(_blank_preserving_nl(seg))
            if need_no_comments:
                nc_out.append(seg)
            i = end
        elif tok in ('"', 'b"'):
            pos = m.end()
            while pos < n:
                ms = _RUST_STR_RE.search(text, pos)
                if ms is None:
                    pos = n
                    break
                if ms.group(0) == "\\":
                    pos = min(n, ms.start() + 2)
                else:
                    pos = ms.start() + 1
                    break
            seg = text[s:pos]
            cl_out.append(_blank_preserving_nl(seg))
            if need_no_comments:
                nc_out.append(seg)
            i = pos
        else:
            if s + 1 < n and text[s + 1] == "\\":
                end = text.find("'", s + 2)
                if end != -1 and end - s <= 10 and "\n" not in text[s:end]:
                    b = " " * (end - s + 1)
                    cl_out.append(b)
                    if need_no_comments:
                        nc_out.append(text[s : end + 1] if keep_chars else b)
                    i = end + 1
                    continue
            elif s + 2 < n and text[s + 2] == "'" and text[s + 1] != "\n":
                cl_out.append("   ")
                if need_no_comments:
                    nc_out.append(text[s : s + 3] if keep_chars else "   ")
                i = s + 3
                continue
            cl_out.append("'")
            if need_no_comments:
                nc_out.append("'")
            i = s + 1
    return ("".join(nc_out) if need_no_comments else ""), "".join(cl_out)


def strip_rust_literals_and_comments(text: str) -> str:
    """Mask comments, string literals, and char literals while preserving line numbers."""
    return _strip_rust_views(text)[1]


_CFG_TEST_RE = re.compile(r"#\[\s*cfg\([^)]*\btest\b[^)]*\)\s*\]")


def cfg_test_line_mask(clean_lines: list[str]) -> list[bool]:
    mask = [False] * len(clean_lines)
    i = 0
    while i < len(clean_lines):
        line = clean_lines[i]
        if "cfg(" in line and "test" in line and "#[" in line and _CFG_TEST_RE.search(line):
            brace = 0
            seen_open = False
            j = i
            while j < len(clean_lines):
                mask[j] = True
                for ch in clean_lines[j]:
                    if ch == "{":
                        brace += 1
                        seen_open = True
                    elif ch == "}":
                        brace -= 1
                if seen_open and brace <= 0:
                    break
                if not seen_open and ";" in clean_lines[j] and brace == 0:
                    break
                j += 1
            i = j + 1
            continue
        i += 1
    return mask


def is_test_rs_file(rel: str) -> bool:
    return "/tests/" in rel or rel.endswith("_test.rs") or rel.endswith("_tests.rs")


def walk_files(tops: tuple[Path, ...], exts: tuple[str, ...]):
    skip = {"target", ".git", "__pycache__", "node_modules"}
    for top in tops:
        if not top.exists():
            continue
        for dirpath, dirnames, filenames in os.walk(top):
            dp = Path(dirpath)
            dirnames[:] = sorted(d for d in dirnames if d not in skip)
            for fname in sorted(filenames):
                if not fname.endswith(exts):
                    continue
                p = dp / fname
                if p.suffix in exts:
                    yield p, p.relative_to(root).as_posix()


oss_tops = (core_dir, imp_dir, state_dir, agent_dir, plugins_dir, eval_dir, ui_dir, mobile_dir)


def _compute_scoped_crate_tops() -> tuple[Path, ...]:
    if not diff_scoped:
        return oss_tops
    if not run_rust:
        return ()
    chosen: set[Path] = set()
    for rel in _diff_files:
        parts = rel.split("/")
        if parts[0] == "packages" and len(parts) >= 2:
            chosen.add(plugins_dir / parts[1])
        elif parts[0] == "state" and len(parts) >= 2:
            chosen.add(state_dir / parts[1])
        elif parts[0] == "tools" and len(parts) >= 2 and parts[1] == "eval":
            chosen.add(eval_dir)
        elif parts[0] == "clients" and len(parts) >= 2 and parts[1] in ("web", "mobile"):
            chosen.add(root / "clients" / parts[1])
        elif parts[0] in ("core", "imp", "agent"):
            chosen.add(root / parts[0])
    # Keep #15b view-safety-parity paired across packages/views, clients/web/manifest/src, and clients/web/src/surface_verify.rs.
    if _diff_touches_prefix("packages/views/", "clients/web/src/", "clients/web/manifest/src/", "clients/web/skills/construct-view/"):
        chosen.add(plugins_dir / "views")
        chosen.add(ui_dir)
    return tuple(sorted((p for p in chosen if p.is_dir()), key=lambda p: p.as_posix()))


_scoped_rust_tops = _compute_scoped_crate_tops()


def _scoped_tops(tops: tuple[Path, ...]) -> tuple[Path, ...]:
    if not diff_scoped:
        return tops
    out: list[Path] = []
    for top in tops:
        if top in (plugins_dir, state_dir):
            for st in _scoped_rust_tops:
                if st.parent == top:
                    out.append(st)
        elif top in _scoped_rust_tops or (top.is_dir() and any(st in top.parents for st in _scoped_rust_tops)):
            out.append(top)
    return tuple(out)


def _scoped_walk_files(tops: tuple[Path, ...], exts: tuple[str, ...]):
    if not diff_scoped:
        yield from walk_files(tops, exts)
        return
    skip = {"target", ".git", "__pycache__", "node_modules"}
    prefixes = tuple(f"{t.relative_to(root).as_posix()}/" for t in tops)
    for rel in sorted(_diff_files):
        if not rel.startswith(prefixes) or not rel.endswith(exts):
            continue
        if any(seg in skip for seg in rel.split("/")[:-1]):
            continue
        p = root / rel
        if p.is_file() and p.suffix in exts:
            yield p, rel

# Write-protection gate for deterministic UI invariant suites (runs in both full and --ui-only modes).
UI_INVARIANT_FILE_RE = re.compile(r"^clients/web/tests/invariants[^/]*\.test\.ts$")
UI_INVARIANT_CHANGE_ENV = "IMPROMPTU_UI_INVARIANT_CHANGE"
UI_INVARIANT_REASON_ENV = "IMPROMPTU_UI_INVARIANT_REASON"


def _find_nearest_vcs_root(start: Path) -> tuple[Path | None, bool, bool]:
    for p in (start, *start.parents):
        has_git = (p / ".git").exists()
        has_jj = (p / ".jj").exists()
        if has_git or has_jj:
            return p, has_git, has_jj
    return None, False, False


_OSS_RESERVED_TOP_DIRS = frozenset({
    "agent", "agents", "clients", "core", "dist", "docs", "eval", "imp", "mobile", "node_modules",
    "packages", "scripts", "skills", "specs", "state", "target", "todo", "tools", "ui", "verifiers",
})


def _discover_stack_dirs(ws_root: Path) -> list[Path]:
    """Discover optional downstream stack dirs without hardcoding vendor names.

    Mirrors `discover_stack_dirs` in packages/services/src/contracts/arch.rs and
    `discover_stack_toolchain` in clients/web/scripts/build_frontend.sh.
    """
    out: list[Path] = []
    for entry in sorted(ws_root.iterdir(), key=lambda p: p.name):
        name = entry.name
        if name.startswith((".", "bazel-")) or name in _OSS_RESERVED_TOP_DIRS:
            continue
        if entry.is_symlink() or not entry.is_dir():
            continue
        if (entry / "plugins").is_dir() or (entry / "verifiers" / "arch_ratchet.toml").is_file():
            out.append(entry)
    return out


def _discover_probe_src_dirs(ws_root: Path) -> tuple[list[str], list[str]]:
    """Return (existing_dirs, vcs_specs) for OSS and `<stack>/deploy/src` probe callers."""
    existing: list[str] = []
    vcs_specs: list[str] = []
    for cand_rel in ("imp/src", "packages/flywheel/src"):
        if (ws_root / cand_rel).is_dir():
            existing.append(cand_rel)
            vcs_specs.append(cand_rel)
    for sdir in _discover_stack_dirs(ws_root):
        deploy_dir = sdir / "deploy"
        if not deploy_dir.is_dir() or deploy_dir.is_symlink():
            continue
        src_dir = deploy_dir / "src"
        if src_dir.is_symlink():
            continue
        rel = src_dir.relative_to(ws_root).as_posix()
        # Keep in vcs_specs even if src/ was deleted in the pending change.
        vcs_specs.append(rel)
        if src_dir.is_dir():
            existing.append(rel)
    return existing, vcs_specs


def _parse_jj_summary(stdout: str, rel_prefix: str) -> tuple[set[str], set[str]]:
    def _norm(raw: str) -> str:
        cleaned = re.sub(r"/+", "/", raw.strip()).removeprefix("./")
        if rel_prefix and cleaned.startswith(rel_prefix):
            cleaned = cleaned[len(rel_prefix):]
        return cleaned

    out: set[str] = set()
    base_out: set[str] = set()
    for line in stdout.splitlines():
        if len(line) <= 2 or line[0] not in ("R", "C", "D", "M", "A") or line[1] != " ":
            continue
        kind = line[0]
        body = line[2:].strip()
        m_ren = re.match(r"^(.*)\{([^{}]*)\s*=>\s*([^{}]*)\}(.*)$", body)
        if m_ren:
            pre, old_s, new_s, post = m_ren.groups()
            if kind == "R":
                old_p = _norm(f"{pre}{old_s}{post}")
                if old_p:
                    out.add(old_p)
                    base_out.add(old_p)
            new_p = _norm(f"{pre}{new_s}{post}")
            if new_p:
                out.add(new_p)
        else:
            p = _norm(body)
            if p:
                out.add(p)
                if kind in ("M", "D"):
                    base_out.add(p)
    return out, base_out


class _VcsBase(NamedTuple):
    kind: str
    bin: str
    root: Path
    prefix: str
    rev: str
    base_changed: set[str]


def _collect_vcs_changed(
    specs: tuple[str, ...],
) -> tuple[str | None, set[str], str | None, list[_VcsBase]]:
    """Collects pending root-relative changes for `specs` in `.git` and/or `.jj` workspaces.

    Supports non-colocated and ancestor-directory `.jj` workspaces and fails closed
    (returning a non-empty error string) when a detected VCS cannot be queried.
    Also returns per-backend base-revision descriptors listing changed paths that
    existed in the base revision (excluding newly added, copied, and untracked files).
    """
    vcs_dir, has_git, has_jj = _find_nearest_vcs_root(root)
    if vcs_dir is None:
        return None, set(), None, []

    changed: set[str] = set()
    used: list[str] = []
    vcs_errors: list[str] = []
    bases: list[_VcsBase] = []

    if has_git:
        git_bin = shutil.which("git")
        if not git_bin:
            if not has_jj:
                vcs_errors.append(f".git workspace detected at {vcs_dir}, but `git` is not in PATH")
        else:
            top = subprocess.run([git_bin, "-C", str(root), "rev-parse", "--show-toplevel"], capture_output=True, text=True)
            if top.returncode != 0 or not top.stdout.strip():
                if not has_jj:
                    detail = (top.stderr or top.stdout).strip().splitlines()
                    msg = detail[-1] if detail else f"rc={top.returncode}"
                    vcs_errors.append(f"git rev-parse failed for {vcs_dir}: {msg}")
            else:
                git_root = Path(top.stdout.strip()).resolve()
                try:
                    rel_root = root.relative_to(git_root).as_posix()
                except ValueError:
                    rel_root = None
                if rel_root is None:
                    vcs_errors.append(f"workspace root {root} is outside git root {git_root}")
                else:
                    pathspecs = [s if rel_root == "." else f"{rel_root}/{s}" for s in specs]
                    pref = "" if rel_root == "." else f"{rel_root}/"
                    head = subprocess.run(
                        [git_bin, "-C", str(git_root), "rev-parse", "--verify", "HEAD"],
                        capture_output=True,
                        text=True,
                    )
                    has_head = head.returncode == 0
                    cmds = (
                        (
                            True,
                            [git_bin, "-C", str(git_root), "diff", "--no-renames", "--name-status", "-z", "HEAD", "--", *pathspecs],
                        )
                        if has_head
                        else (
                            False,
                            [git_bin, "-C", str(git_root), "diff", "--no-renames", "--cached", "--name-only", "-z", "--", *pathspecs],
                        ),
                        (False, [git_bin, "-C", str(git_root), "ls-files", "-z", "--others", "--exclude-standard", "--", *pathspecs]),
                    )
                    git_ok = True
                    git_base_changed: set[str] = set()
                    for is_name_status, cmd in cmds:
                        res = subprocess.run(cmd, capture_output=True)
                        if res.returncode != 0:
                            git_ok = False
                            err_txt = res.stderr.decode("utf-8", errors="ignore").strip().splitlines()
                            msg = err_txt[-1] if err_txt else f"rc={res.returncode}"
                            vcs_errors.append(f"`git {cmd[3]}` failed for {vcs_dir}: {msg}")
                            break
                        if is_name_status:
                            toks = [t for t in res.stdout.split(b"\0") if t]
                            if len(toks) % 2 != 0:
                                git_ok = False
                                vcs_errors.append(f"`git diff --name-status` returned malformed output for {vcs_dir}")
                                break
                            for ti in range(0, len(toks), 2):
                                st = toks[ti].decode("utf-8", errors="ignore")
                                gp = toks[ti + 1].decode("utf-8", errors="ignore")
                                if not pref or gp.startswith(pref):
                                    rel_p = gp[len(pref):]
                                    changed.add(rel_p)
                                    if not st.startswith("A"):
                                        git_base_changed.add(rel_p)
                        else:
                            for raw in res.stdout.split(b"\0"):
                                if not raw:
                                    continue
                                gp = raw.decode("utf-8", errors="ignore")
                                if not pref or gp.startswith(pref):
                                    changed.add(gp[len(pref):])
                    if git_ok:
                        used.append("git")
                        if has_head:
                            bases.append(_VcsBase("git", git_bin, git_root, pref, "HEAD", git_base_changed))

    if has_jj:
        jj_bin = shutil.which("jj")
        if not jj_bin:
            if not used:
                vcs_errors.append(f".jj workspace detected at {vcs_dir}, but `jj` is not in PATH")
        else:
            try:
                rel_jj = root.relative_to(vcs_dir.resolve()).as_posix()
            except ValueError:
                rel_jj = "."
            rel_prefix = "" if rel_jj == "." else f"{rel_jj}/"
            # Compare against the nearest non-root immutable ancestor so stacked mutable
            # commits are caught; fall back to `@` vs its parent(s) in local repos whose
            # only immutable commit is `root()` (or when `@` merges multiple immutable heads).
            jj_rev = "heads(::@ & immutable()) ~ root()"
            summary = subprocess.run(
                [
                    jj_bin,
                    "--no-pager",
                    "--color=never",
                    "diff",
                    "--summary",
                    "--from",
                    jj_rev,
                    "--to",
                    "@",
                    "--",
                    *specs,
                ],
                cwd=str(root),
                capture_output=True,
                text=True,
            )
            if summary.returncode != 0:
                jj_rev = "@-"
                summary = subprocess.run(
                    [jj_bin, "--no-pager", "--color=never", "diff", "--summary", "--", *specs],
                    cwd=str(root),
                    capture_output=True,
                    text=True,
                )
            if summary.returncode != 0:
                detail = (summary.stderr or summary.stdout).strip().splitlines()
                msg = detail[-1] if detail else f"rc={summary.returncode}"
                vcs_errors.append(f"`jj diff --summary` failed for {vcs_dir}: {msg}")
            else:
                jj_changed, jj_base_changed = _parse_jj_summary(summary.stdout, rel_prefix)
                changed.update(jj_changed)
                used.append("jj")
                bases.append(_VcsBase("jj", jj_bin, root, rel_prefix, jj_rev, jj_base_changed))

    if vcs_errors:
        return ("+".join(used) if used else None), changed, "; ".join(vcs_errors), bases
    return ("+".join(used) if used else None), changed, None, bases


_PROTECTED_ROOTS = ("core", "imp")
_ui_src_dir = ui_dir / "src"
_has_ui_router = (
    (_ui_src_dir / "api.rs").is_file()
    or (_ui_src_dir / "server.rs").is_file()
    or ((ui_dir / "Cargo.toml").is_file() and _ui_src_dir.is_dir())
)
_probe_src_dirs, _probe_vcs_specs = _discover_probe_src_dirs(root) if _has_ui_router else ([], [])
_vcs_spec_list = ["clients/web/tests"] if ui_only else ["clients/web/tests", *_PROTECTED_ROOTS]
if _has_ui_router and _probe_vcs_specs:
    _vcs_spec_list.append("clients/web/src")
    for _ps in _probe_vcs_specs:
        if not ui_only and _ps == "imp/src":
            continue
        _vcs_spec_list.append(_ps)
from concurrent.futures import ThreadPoolExecutor as _DoctorPool

_vcs_specs = tuple(_vcs_spec_list)
# Overlap read-only external VCS, gen_cem.ts, and scroll_contract.test.ts subprocesses with Python scans.
_bg_pool = _DoctorPool(max_workers=3)
_vcs_future = _bg_pool.submit(_collect_vcs_changed, _vcs_specs)
_vcs_resolved = False
_pending_vcs_kind: str | None = None
_pending_vcs_changed: set[str] = set()
_pending_vcs_err: str | None = None
_pending_vcs_bases: list[_VcsBase] = []
_cem_future = None
_cem_finding_idx = 0
_scroll_future = None
_scroll_finding_idx = 0


def _collect_pending_ui_invariant_changes() -> tuple[list[str], str | None]:
    candidates: set[str] = set()
    env_changed = os.environ.get("IMP_CHANGED_FILES", "").strip()
    if env_changed:
        for raw in re.split(r"[\n,;]+", env_changed):
            rel = raw.strip().removeprefix("./")
            if rel:
                candidates.add(rel)
    if diff_scoped:
        candidates.update(_diff_files)
    candidates.update(_pending_vcs_changed)
    return sorted(rel for rel in candidates if UI_INVARIANT_FILE_RE.match(rel)), _pending_vcs_err


def _resolve_pending_vcs() -> None:
    global _vcs_resolved, _pending_vcs_kind, _pending_vcs_changed, _pending_vcs_err, _pending_vcs_bases, _cem_finding_idx, _scroll_finding_idx
    if _vcs_resolved:
        return
    _vcs_resolved = True
    _pending_vcs_kind, _pending_vcs_changed, _pending_vcs_err, _pending_vcs_bases = _vcs_future.result()
    _changed_ui_invariants, _ui_inv_vcs_err = _collect_pending_ui_invariant_changes()
    _inv_opt_in = os.environ.get(UI_INVARIANT_CHANGE_ENV, "").strip() == "1"
    _inv_reason = os.environ.get(UI_INVARIANT_REASON_ENV, "").strip()
    _inv_findings: list[tuple[str, str, str]] = []
    if _ui_inv_vcs_err and not (_inv_opt_in and _inv_reason):
        _inv_findings.append(("ui-invariant-protected", "clients/web/tests", f"failed to inspect pending VCS changes: {_ui_inv_vcs_err}"))
    if _changed_ui_invariants:
        if _inv_opt_in and _inv_reason:
            print(
                f"  ⚠ UI invariant write-protection unlocked via {UI_INVARIANT_CHANGE_ENV}=1 "
                f"({', '.join(_changed_ui_invariants)}): {_inv_reason}"
            )
        else:
            _missing = (
                f"{UI_INVARIANT_REASON_ENV}=\"<justification>\""
                if _inv_opt_in
                else f"{UI_INVARIANT_CHANGE_ENV}=1 and {UI_INVARIANT_REASON_ENV}=\"<justification>\""
            )
            for _rel in _changed_ui_invariants:
                _inv_findings.append((
                    "ui-invariant-protected",
                    _rel,
                    f"write-protected UI invariant test modified/added/deleted; modify only when explicitly "
                    f"changing the feature or adding a new invariant without weakening existing ones, and set "
                    f"{_missing} (always requires 1/1 review)",
                ))
    if _inv_findings:
        arch_findings[0:0] = _inv_findings
        _cem_finding_idx += len(_inv_findings)
        _scroll_finding_idx += len(_inv_findings)

if not ui_only:
    # 1. Retired paths & banned *Plugin suffix
    for retired in (
        "host", "docs", "todo", "TODO.md",
        "core/src/plugins", "core/src/config",
        "core/src/process.rs", "core/src/policy.rs", "core/src/policy_resources.rs",
        "core/src/resources.rs", "core/src/input.rs", "core/src/tools.rs", "core/src/turn.rs",
        "core/src/model.rs", "core/src/cli.rs", "core/src/bin",
        "plugins/tools",
        "clients/web/sdk", "clients/web/tmux", "clients/web/src/tmux_ui", "clients/web/layouts", "clients/web/assets",
        "clients/web/widgets", "clients/web/presets", "clients/web/types",
        "clients/web/core/workspace", "clients/web/core/selection_bus", "clients/web/core/sse_mux",
        "clients/web/core/store_client.ts", "clients/web/core/view_spec.ts",
        "clients/web/src/api_windows.rs", "clients/web/src/command_palette_widget.rs", "clients/web/src/models_widget.rs",
    ):
        if (root / retired).exists():
            errors.append(f"Retired legacy path still exists: {retired}")
    for legacy_compat in sorted(ui_dir.rglob("compat.css")) if (run_ui and ui_dir.is_dir()) else ():
        errors.append(f"Retired legacy compat.css still exists: {legacy_compat.relative_to(root).as_posix()}")
    for legacy_plug_assets in (([agent_dir / "assets"] if (agent_dir / "assets").exists() else []) + (sorted(plugins_dir.glob("*/assets")) if plugins_dir.is_dir() else [])) if run_ui else ():
        errors.append(f"Retired legacy plugin assets dir still exists: {legacy_plug_assets.relative_to(root).as_posix()}")
    for legacy_comp in sorted((ui_dir / "components").glob("legacy_*.ts")) if (run_ui and (ui_dir / "components").is_dir()) else ():
        errors.append(f"Retired legacy component shim still exists: {legacy_comp.relative_to(root).as_posix()}")

    banned_plugin_suffix = re.compile(
        r"\b(?:ProvidersPlugin|StorePlugin|ConfigPlugin|TurnPlugin|FsTools|ShellTools)\b"
    )
    pub_struct_plugin_re = re.compile(r"\bpub\s+struct\s+[A-Za-z0-9_]*Plugin\b")
    for p, rel in _scoped_walk_files(oss_tops, (".rs", ".md", ".toml")):
        raw_txt = p.read_text(encoding="utf-8", errors="ignore")
        has_plugin = "Plugin" in raw_txt
        if has_plugin or "Tools" in raw_txt:
            for lineno, line in enumerate(raw_txt.splitlines(), 1):
                if ("Plugin" in line or "Tools" in line) and banned_plugin_suffix.search(line):
                    errors.append(f"{rel}:{lineno}: banned legacy plugin/tools name: {line.strip()}")
        if has_plugin and rel.endswith(".rs") and "struct" in raw_txt:
            for lineno, line in enumerate(strip_rust_literals_and_comments(raw_txt).splitlines(), 1):
                if "Plugin" in line and pub_struct_plugin_re.search(line):
                    errors.append(f"{rel}:{lineno}: banned `pub struct *Plugin` suffix: {line.strip()}")

    # 2. Pure-traits core/ & host/ boundaries, intra-core isolation, & Cargo.toml dependency allowlists
    forbidden_core_imports = re.compile(
        r"\b(?:impromptu_(?!core\b)[a-z0-9_]+|rusqlite|async_trait|toml_edit|plugins::|crate::(?:process|policy|resources|input|tools|turn|model|skills|cron|net|observers|tape|compaction|loop_breaker|providers)|CronTickPayload|with_builtin_tools)\b"
    )
    forbidden_core_syms = re.compile(
        r"\b(?:Skills|Cron|NetEvents|ModelRouter|Providers|CompactingModel|LoopBreaker|Console|Telemetry|Tape|Model|Message|Part|ToolCall|ToolResult|ModelReply|StreamChunk|DoorClass|DoorVerdict|Llm|Token|Prompt|Completion|StatePatch|TurnDriver|ToolAuthorizer|StoreBackend)\b"
    )
    pure_core_banned_crates = re.compile(
        r"\b(?:rusqlite|axum|reqwest|tokio_postgres|tokio_tungstenite|image|nix|process_wrap|dirs|shellexpand|async_trait|toml_edit)\b"
    )
    _PURE_CORE_PREFIXES = (
        "core/src/state/",
        "core/src/agent/",
        "core/src/protocol/",
        "core/src/tool/",
        "core/src/pkg/",
    )
    _PURE_CORE_MODULES = ("state", "agent", "protocol", "tool", "pkg")
    _PURE_CORE_ALLOWED_EDGES = {
        "tool": frozenset(),
        "state": frozenset({"tool"}),
        "agent": frozenset({"tool"}),
        "protocol": frozenset({"tool"}),
        "pkg": frozenset({"agent", "tool"}),
    }

    def _collect_qualified_children(stripped_src: str, prefix: str) -> list[str]:
        out: list[str] = []
        needle = f"{prefix}::"
        n = len(stripped_src)
        idx = 0
        while True:
            pos = stripped_src.find(needle, idx)
            if pos < 0:
                break
            prev_ok = (
                pos == 0
                or not (stripped_src[pos - 1].isalnum() or stripped_src[pos - 1] in ("_", ":"))
                or (
                    pos >= 2
                    and stripped_src[pos - 2 : pos] == "::"
                    and (
                        pos == 2
                        or not (stripped_src[pos - 3].isalnum() or stripped_src[pos - 3] in ("_", ":"))
                    )
                )
            )
            cur = pos + len(needle)
            idx = cur
            if not prev_ok:
                continue
            while cur < n and stripped_src[cur].isspace():
                cur += 1
            if cur >= n:
                continue
            if stripped_src[cur] == "{":
                start = cur + 1
                depth = 1
                cur += 1
                while cur < n and depth > 0:
                    if stripped_src[cur] == "{":
                        depth += 1
                    elif stripped_src[cur] == "}":
                        depth -= 1
                    cur += 1
                if depth == 0:
                    inner = stripped_src[start : cur - 1]
                    d = 0
                    seg_start = 0
                    for i, ch in enumerate(inner):
                        if ch == "{":
                            d += 1
                        elif ch == "}":
                            d = max(0, d - 1)
                        elif ch == "," and d == 0:
                            seg = inner[seg_start:i].strip()
                            m = re.match(r"([A-Za-z0-9_]+)", seg)
                            if m:
                                out.append(m.group(1))
                            seg_start = i + 1
                    seg = inner[seg_start:].strip()
                    m = re.match(r"([A-Za-z0-9_]+)", seg)
                    if m:
                        out.append(m.group(1))
            else:
                m = re.match(r"([A-Za-z0-9_]+)", stripped_src[cur:])
                if m:
                    out.append(m.group(1))
        return out

    for banned_core_path in (
        "core/src/ui",
        "core/src/ui.rs",
        "core/src/skill",
        "core/src/skill.rs",
        "core/src/skills",
        "core/src/skills.rs",
    ):
        if (root / banned_core_path).exists():
            errors.append(f"Forbidden path in core/: {banned_core_path} (UI & skills belong outside core/; manifest metadata lives in core::pkg)")

    if (core_dir / "src").is_dir() and not diff_scoped:
        core_rs = sorted((core_dir / "src").rglob("*.rs"))
        if len(core_rs) > 128:
            errors.append(f"core/src/ has {len(core_rs)} .rs files (max 128)")
        for rs in core_rs:
            rel = rs.relative_to(root).as_posix()
            raw_rs = rs.read_text(encoding="utf-8")
            clean = strip_rust_literals_and_comments(raw_rs)
            for child in _collect_qualified_children(clean, "crate") + _collect_qualified_children(clean, "impromptu_core"):
                if child in ("ui", "skill", "skills"):
                    errors.append(f"{rel}: forbidden `core::{child}` reference")
            if re.search(r"(?m)^\s*(?:pub\s+)?mod\s+(?:ui|skill|skills)\s*;", clean):
                errors.append(f"{rel}: forbidden `mod ui`/`mod skill` declaration in core/src")

            owner = next((m for pfx, m in zip(_PURE_CORE_PREFIXES, _PURE_CORE_MODULES) if rel.startswith(pfx)), None)
            if owner is not None:
                for lineno, line in enumerate(clean.splitlines(), 1):
                    if forbidden_core_imports.search(line) or pure_core_banned_crates.search(line):
                        errors.append(f"{rel}:{lineno}: pure core::{owner} coupling/crate violation: {line.strip()}")
                for child in _collect_qualified_children(clean, "std"):
                    if child in ("fs", "net", "process"):
                        errors.append(f"{rel}: pure core::{owner} must not use `std::{child}`")
                for child in _collect_qualified_children(clean, "tokio"):
                    if child in ("fs", "net", "process", "io"):
                        errors.append(f"{rel}: pure core::{owner} must not use `tokio::{child}`")
                intra_refs = _collect_qualified_children(clean, "crate") + _collect_qualified_children(clean, "impromptu_core")
                _sub_rel = rel.removeprefix(f"core/src/{owner}/")
                _n_parts = len(_sub_rel.split("/"))
                _super_depth = _n_parts if _sub_rel.endswith("mod.rs") else _n_parts + 1
                intra_refs.extend(_collect_qualified_children(clean, "::".join(["super"] * _super_depth)))
                allowed_targets = _PURE_CORE_ALLOWED_EDGES[owner]
                for target in intra_refs:
                    if target != owner and target in _PURE_CORE_MODULES and target not in allowed_targets:
                        errors.append(f"{rel}: forbidden intra-core import `core::{owner}` -> `core::{target}`")
            else:
                if rel == "core/src/types.rs":
                    for child in _collect_qualified_children(clean, "std"):
                        if child in ("fs", "net", "process"):
                            errors.append(f"{rel}: pure core/src/types.rs must not use `std::{child}`")
                    for child in _collect_qualified_children(clean, "tokio"):
                        if child in ("fs", "net", "process", "io"):
                            errors.append(f"{rel}: pure core/src/types.rs must not use `tokio::{child}`")
                for lineno, line in enumerate(clean.splitlines(), 1):
                    # Allow the pure `Capability::Skills` enum variant in protocol.rs and prepare.rs only.
                    if rel == "core/src/plugin/protocol.rs":
                        check_line = re.sub(r"\b(?:Self::)?Skills\b", "", line)
                    elif rel == "core/src/plugin/prepare.rs":
                        check_line = re.sub(r"\bCapability::Skills\b", "", line)
                    else:
                        check_line = line
                    if forbidden_core_imports.search(check_line) or forbidden_core_syms.search(check_line):
                        errors.append(f"{rel}:{lineno}: core coupling violation: {line.strip()}")
    elif not (core_dir / "src").is_dir():
        errors.append("Missing core/src/")

    ALLOWED_CORE_DEPS = frozenset({
        "dirs", "json5", "nix", "process-wrap", "schemars",
        "serde", "serde_json", "sha2", "shellexpand", "tokio", "tokio-util", "toml",
    })
    core_deps = parse_cargo_deps(core_dir / "Cargo.toml")
    bad_core_deps = sorted(core_deps - ALLOWED_CORE_DEPS)
    if bad_core_deps:
        errors.append(f"core/Cargo.toml has disallowed dependencies {bad_core_deps} (allowed: {sorted(ALLOWED_CORE_DEPS)})")

    # 2b. Permanent ban on `host/` and any `impromptu_host` / `impromptu/host` reference in OSS code, Cargo.toml, or BUILD
    banned_host_ref_re = re.compile(r"\bimpromptu_host\b|impromptu/host[:/]|path\s*=\s*\"(?:\.\./)*host\"")
    for p, rel in _scoped_walk_files(oss_tops, (".rs", ".toml")):
        if rel == "imp/tests/architecture_test.rs":
            continue
        raw_txt = p.read_text(encoding="utf-8", errors="ignore")
        if "host" in raw_txt and banned_host_ref_re.search(raw_txt):
            errors.append(f"{rel}: forbidden reference to deleted `impromptu_host` / `host/` crate")
    for root_manifest in ("Cargo.toml", "BUILD"):
        rm = root / root_manifest
        if rm.is_file():
            rtxt = rm.read_text(encoding="utf-8", errors="ignore")
            if banned_host_ref_re.search(rtxt) or re.search(r'(?m)^\s*"host",?\s*$', rtxt):
                errors.append(f"{root_manifest}: forbidden reference to deleted `host/` crate")
    for top_b in _scoped_tops(oss_tops):
        if not top_b.is_dir():
            continue
        for bf in sorted(top_b.rglob("BUILD")):
            if any(part in ("target", "node_modules", ".git") for part in bf.parts):
                continue
            rel_b = bf.relative_to(root).as_posix()
            if banned_host_ref_re.search(bf.read_text(encoding="utf-8", errors="ignore")):
                errors.append(f"{rel_b}: forbidden reference to deleted `impromptu_host` / `host/` target")

    # 3. Self-contained plugins/* layout, domain boundaries, and README sync
    # Skip standalone v2 `package.toml` dirs (`packages/{imp,insights,media}`);
    # any `packages/<x>/` crate lacking `package.toml` stays in `self_plugins` and fails closed.
    all_package_crates = sorted(
        (
            d
            for d in (
                ([agent_dir] if agent_dir.is_dir() else [])
                + [
                    c
                    for _base in (plugins_dir, state_dir)
                    if _base.is_dir()
                    for c in _base.iterdir()
                    if c.is_dir() and c.name not in ("src", "tests", "target") and not c.name.startswith(".")
                ]
            )
            if (d / "Cargo.toml").is_file() or any(d.rglob("*.rs"))
        ),
        key=lambda p: p.relative_to(root).as_posix(),
    )
    self_plugins = [
        d for d in all_package_crates
        if not ((d / "package.toml").is_file() and not (d / "plugin.toml").is_file())
    ]
    pkg_self_plugins = [d for d in self_plugins if d.parent == plugins_dir]
    state_self_plugins = [d for d in self_plugins if d.parent == state_dir]
    if (root / "tools" / "verify" / "arch_ratchet.toml").is_file() and not self_plugins:
        errors.append("packages/: discovered 0 plugin.toml workspace crates (fail-closed)")
    if (root / "tools" / "verify" / "arch_ratchet.toml").is_file():
        _retired_tops = (
            ("plugins", "packages"),
            ("verifiers", "tools/verify"),
            ("eval", "tools/eval"),
            ("deploy", "tools/deploy"),
            ("scripts", "tools/scripts"),
            ("ui", "clients/web"),
            ("mobile", "clients/mobile"),
            ("agents", "agent/profiles"),
        )
        for _old_top, _new_top in _retired_tops:
            if (root / _old_top).exists() or (root / _old_top).is_symlink():
                errors.append(f"{_old_top}/: retired top-level {_old_top}/ directory exists; relocate into {_new_top}/")
        for _old_pkg, _new_pkg in (
            ("packages/store", "state/store"),
            ("packages/store_http", "state/http"),
            ("packages/postgres_store", "state/postgres"),
            ("packages/agents", "agent"),
        ):
            if (root / _old_pkg).exists() or (root / _old_pkg).is_symlink():
                errors.append(f"{_old_pkg}/: retired {_old_pkg}/ directory exists; relocate into {_new_pkg}/")
        _CANONICAL_OSS_TOP_DIRS = frozenset({
            "agent", "clients", "core", "imp", "packages",
            "skills", "specs", "state", "tools",
        })
        _IGNORED_TOP_DIRS = frozenset({"target", "dist", "node_modules", "__pycache__", "mutants.out"})
        _stack_top_names = {d.name for d in _discover_stack_dirs(root)}
        _retired_top_names = {old for old, _ in _retired_tops}
        _actual_oss_tops = {
            e.name
            for e in root.iterdir()
            if e.is_dir()
            and not e.name.startswith((".", "bazel-", "bla" + "ze-"))
            and e.name not in _IGNORED_TOP_DIRS
            and e.name not in _stack_top_names
        }
        _JUNK_TOP_DIRS = frozenset({"contracts", "utils", "util", "common", "helpers", "shared"})
        for _stray_top in sorted(_actual_oss_tops - _CANONICAL_OSS_TOP_DIRS - _retired_top_names):
            _tag = "[boundary-no-contracts-dir] " if _stray_top in _JUNK_TOP_DIRS else ""
            errors.append(
                f"{_tag}{_stray_top}/: unexpected top-level OSS directory; "
                f"canonical 9-dir OSS root is {sorted(_CANONICAL_OSS_TOP_DIRS)}"
            )
        if (root / "specs" / "feature-map.toml").is_file():
            for _miss_top in sorted(_CANONICAL_OSS_TOP_DIRS - _actual_oss_tops):
                errors.append(
                    f"{_miss_top}/: missing canonical top-level OSS directory "
                    f"(expected {sorted(_CANONICAL_OSS_TOP_DIRS)})"
                )

    for pdir in self_plugins:
        _prel = pdir.relative_to(root).as_posix()
        for req in ("src", "tests", "README.md", "Cargo.toml"):
            if not (pdir / req).exists():
                errors.append(f"Plugin {_prel}/ missing {req}")
        pcargo = pdir / "Cargo.toml"
        if pcargo.is_file():
            raw_pc = pcargo.read_text(encoding="utf-8")
            if tomllib is not None:
                pdata = tomllib.loads(raw_pc)
                all_pdeps = {
                    k
                    for sec in ("dependencies", "dev-dependencies", "build-dependencies")
                    if isinstance(pdata.get(sec), dict)
                    for k in pdata[sec]
                }
            else:
                all_pdeps = {"impromptu_host"} if re.search(r"(?m)^\s*impromptu_host\b", raw_pc) else set()
            if "impromptu_host" in all_pdeps:
                errors.append(f"{_prel}/Cargo.toml must not depend on impromptu_host")
        pbuild = pdir / "BUILD"
        if pbuild.is_file() and re.search(r"\bimpromptu_host\b|impromptu/host:", pbuild.read_text(encoding="utf-8")):
            errors.append(f"{_prel}/BUILD must not reference impromptu_host or //.../host:")

    # 3b. Single canonical ToolDecl & EmitMsg structs across OSS
    _canon_rs_files = list(_scoped_walk_files(oss_tops, (".rs",)))
    if diff_scoped:
        _proto_rel = "core/src/plugin/protocol.rs"
        _proto_p = root / _proto_rel
        if _proto_p.is_file() and all(r != _proto_rel for _, r in _canon_rs_files):
            _canon_rs_files.insert(0, (_proto_p, _proto_rel))
    for canon_struct in ("ToolDecl", "EmitMsg"):
        pat_cs = re.compile(rf"\bpub\s+struct\s+{canon_struct}\b")
        hits = []
        for p, rel in _canon_rs_files:
            _cs_raw = p.read_text(encoding="utf-8", errors="ignore")
            if canon_struct in _cs_raw and pat_cs.search(strip_rust_literals_and_comments(_cs_raw)):
                hits.append(rel)
        if hits != ["core/src/plugin/protocol.rs"]:
            errors.append(f"Expected single `pub struct {canon_struct}` in core/src/plugin/protocol.rs, got {hits}")

    if not (core_dir / "README.md").is_file() or (core_dir / "README.md").stat().st_size == 0:
        errors.append("Missing or empty core/README.md")
    else:
        rmd = (core_dir / "README.md").read_text(encoding="utf-8")
        for ref in ("packages/README.md", "imp/README.md", "src/lib.rs"):
            if ref not in rmd:
                errors.append(f"core/README.md missing reference to {ref}")

    if not (plugins_dir / "README.md").is_file() or (plugins_dir / "README.md").stat().st_size == 0:
        errors.append("Missing or empty packages/README.md")
    else:
        pmd = (plugins_dir / "README.md").read_text(encoding="utf-8")
        for legacy in ("peer_router", "EmitTarget", "CronTickPayload", "with_builtin_tools", "imp/PLUGINS.md", "ReplayDriver"):
            if legacy in pmd:
                errors.append(f"packages/README.md still references deleted legacy API/path: {legacy}")
        for pdir in pkg_self_plugins:
            if f"packages/{pdir.name}" not in pmd:
                errors.append(f"packages/README.md missing reference to packages/{pdir.name}/")
        for sym in ("Shell", "Fs", "Turn", "Cron", "NetEvents", "CompactionRuntime", "LoopBreaker", "Skills", "Console", "Telemetry", "Tracing", "Tape"):
            if sym not in pmd:
                errors.append(f"packages/README.md missing brief instruction for plugin {sym}")
        for linked in sorted(set(re.findall(r"(?:core|host|imp|state|agent|packages|plugins)/(?:[a-zA-Z0-9_-]+/)?(?:src|tests)/[a-zA-Z0-9_/]+\.rs", pmd))):
            if not (root / linked).is_file():
                errors.append(f"packages/README.md references non-existent path: {linked}")

    if state_self_plugins and ((state_dir / "README.md").is_file() or (root / "tools" / "verify" / "arch_ratchet.toml").is_file()):
        if not (state_dir / "README.md").is_file() or (state_dir / "README.md").stat().st_size == 0:
            errors.append("Missing or empty state/README.md")
        else:
            smd = (state_dir / "README.md").read_text(encoding="utf-8")
            for pdir in state_self_plugins:
                if f"state/{pdir.name}/" not in smd:
                    errors.append(f"state/README.md missing reference to state/{pdir.name}/")

    if not (imp_dir / "README.md").is_file() or (imp_dir / "README.md").stat().st_size == 0:
        errors.append("Missing or empty imp/README.md")
    else:
        amd = (imp_dir / "README.md").read_text(encoding="utf-8")
        for ref in ("core/README.md", "packages/README.md", "imp/src/lib.rs", "imp/src/lifecycle.rs", "imp/src/bin/imp.rs"):
            if ref not in amd:
                errors.append(f"imp/README.md missing reference to {ref}")

    # 4. Protected directories gate (fail-closed across both `.git` and `.jj` workspaces;
    #    structural doc/crate/path/allowlist drift is enforced deterministically in #11m-#11p
    #    instead of forcing boilerplate README.md edits on every code change).
    PROTECTED_ROOTS = _PROTECTED_ROOTS
    OWNER_APPROVAL_ENV = "IMPROMPTU_OWNER_APPROVED_CORE"
    OWNER_APPROVAL_IMP_ENV = "IMPROMPTU_OWNER_APPROVED_IMP"

    _resolve_pending_vcs()
    vcs_kind, changed_files, vcs_err = _pending_vcs_kind, _pending_vcs_changed, _pending_vcs_err
    if vcs_err:
        if os.environ.get(OWNER_APPROVAL_ENV) == "1":
            print(f"  ⚠ Protected paths gate unlocked via {OWNER_APPROVAL_ENV}=1 (VCS check skipped: {vcs_err})")
        else:
            errors.append(f"Protected paths gate (fail-closed): {vcs_err}")
    elif vcs_kind and changed_files:
        changed_protected = sorted(
            rel for rel in changed_files
            if any(rel == pr or rel.startswith(f"{pr}/") for pr in PROTECTED_ROOTS)
        )
        if changed_protected:
            touched = sorted({pr for rel in changed_protected for pr in PROTECTED_ROOTS if rel == pr or rel.startswith(f"{pr}/")})
            imp_approved = os.environ.get(OWNER_APPROVAL_IMP_ENV) == "1"
            if os.environ.get(OWNER_APPROVAL_ENV) == "1":
                print(f"  ⚠ Protected paths gate unlocked via {OWNER_APPROVAL_ENV}=1 ({', '.join(touched)})")
            elif touched == ["imp"] and imp_approved:
                print(f"  ⚠ Protected paths gate unlocked via {OWNER_APPROVAL_IMP_ENV}=1 (imp)")
            else:
                unapproved_roots = [pr for pr in touched if not (pr == "imp" and imp_approved)]
                unapproved_files = [
                    rel for rel in changed_protected
                    if any(rel == pr or rel.startswith(f"{pr}/") for pr in unapproved_roots)
                ]
                approval_hint = (
                    f"{OWNER_APPROVAL_IMP_ENV}=1 (or {OWNER_APPROVAL_ENV}=1)"
                    if unapproved_roots == ["imp"]
                    else f"{OWNER_APPROVAL_ENV}=1"
                )
                errors.append(
                    f"Protected paths gate: unapproved pending edits ({vcs_kind}) in {', '.join(unapproved_roots)} "
                    f"({', '.join(unapproved_files[:5])}); set {approval_hint} once approved"
                )

    if errors:
        for e in errors:
            print(f"  ✗ {e}", file=sys.stderr)
        sys.exit(1)

    print("  ✓ Core purity, plugin layout, protected-paths gate, & README checks passed")

    # 5. Structural hygiene & size checks across OSS Rust files
    rust_cache = []
    test_fn_locs: dict[str, list[tuple[str, int]]] = {}
    hygiene_errors: list[str] = []
    placeholder_re = re.compile(r"\b(?:unimplemented|todo)!\s*\(|TODO\(placeholder\)|FIXME\(stub\)")

    _test_attr_re = re.compile(r"#\[\s*(?:tokio::)?test(?:\([^)]*\))?\s*\]")
    _test_fn_re = re.compile(r"\b(?:async\s+)?fn\s+([a-zA-Z0-9_]+)\s*\(")
    _arg_call_re = re.compile(r"\.args?\(")
    _arg_secret_re = re.compile(r'"[^"]*(?:Authorization:|Bearer\s)')
    _touched_test_names: set[str] = set()
    _cached_rs_rels: set[str] = set()

    for p, rel in walk_files(_scoped_rust_tops, (".rs",)):
        _cached_rs_rels.add(rel)
        raw_text = p.read_text(encoding="utf-8")
        raw_lines = raw_text.splitlines()
        clean_lines = strip_rust_literals_and_comments(raw_text).splitlines()
        tmask = cfg_test_line_mask(clean_lines)
        is_test = is_test_rs_file(rel)
        rust_cache.append((rel, raw_lines, clean_lines, tmask, is_test))

        if "test" in raw_text and "#[" in raw_text:
            _is_touched_rs = diff_scoped and rel in _diff_files
            for idx, line in enumerate(clean_lines):
                if "test" in line and "#[" in line and _test_attr_re.search(line):
                    for j in range(idx + 1, min(len(clean_lines), idx + 6)):
                        m_fn = _test_fn_re.search(clean_lines[j])
                        if m_fn:
                            _tn = m_fn.group(1)
                            test_fn_locs.setdefault(_tn, []).append((rel, j + 1))
                            if _is_touched_rs:
                                _touched_test_names.add(_tn)
                            break

        if not is_test:
            _has_arg = ".arg" in raw_text
            _has_ph = any(k in raw_text for k in ("unimplemented!", "todo!", "TODO(placeholder)", "FIXME(stub)"))
            if _has_arg or _has_ph:
                for idx, raw_line in enumerate(raw_lines):
                    if tmask[idx]:
                        continue
                    if _has_arg and ".arg" in raw_line:
                        no_comment = strip_line_comment(raw_line)
                        if _arg_call_re.search(no_comment):
                            win = " ".join(strip_line_comment(l) for l in raw_lines[idx : min(len(raw_lines), idx + 4)])
                            tail = win.split(".arg", 1)[1].split(";", 1)[0]
                            if _arg_secret_re.search(tail):
                                hygiene_errors.append(f"{rel}:{idx + 1}: secret/Authorization passed in subprocess argv")
                    if _has_ph and placeholder_re.search(raw_line):
                        hygiene_errors.append(f"{rel}:{idx + 1}: banned placeholder (`unimplemented!`/`todo!`/stub) in production src/")

    if diff_scoped and _touched_test_names:
        # Still catch cross-crate duplicate #[test] names introduced by touched files.
        _dup_cand_paths: list[tuple[Path, str]] = []
        _rg_bin = shutil.which("rg")
        _grep_bin = shutil.which("grep")
        _dup_dirs = [str(t) for t in oss_tops if t.is_dir()]
        _dup_cmd = None
        if _rg_bin and _dup_dirs:
            _dup_cmd = [
                _rg_bin, "-lF", "--no-ignore", "-g", "*.rs",
                "-g", "!**/target/**", "-g", "!**/.git/**",
                "-g", "!**/__pycache__/**", "-g", "!**/node_modules/**",
                "-f", "-", *_dup_dirs,
            ]
        elif _grep_bin and _dup_dirs:
            _dup_cmd = [
                _grep_bin, "-rlF", "--include=*.rs",
                "--exclude-dir=target", "--exclude-dir=.git",
                "--exclude-dir=__pycache__", "--exclude-dir=node_modules",
                "-f", "-", *_dup_dirs,
            ]
        if _dup_cmd is not None:
            _gr = subprocess.run(
                _dup_cmd,
                input="\n".join(sorted(_touched_test_names)) + "\n",
                capture_output=True,
                text=True,
            )
            if _gr.returncode in (0, 1):
                for _gline in sorted(_gr.stdout.splitlines()):
                    if not _gline:
                        continue
                    _gp = Path(_gline)
                    _grel = _gp.relative_to(root).as_posix()
                    if _grel not in _cached_rs_rels:
                        _dup_cand_paths.append((_gp, _grel))
            else:
                _dup_cand_paths = [(p, r) for p, r in walk_files(oss_tops, (".rs",)) if r not in _cached_rs_rels]
        else:
            _dup_cand_paths = [(p, r) for p, r in walk_files(oss_tops, (".rs",)) if r not in _cached_rs_rels]
        for _dp_rs, _drel in _dup_cand_paths:
            _draw = _dp_rs.read_text(encoding="utf-8", errors="ignore")
            if "#[" not in _draw or "test" not in _draw or not any(n in _draw for n in _touched_test_names):
                continue
            _dcl = strip_rust_literals_and_comments(_draw).splitlines()
            for idx, line in enumerate(_dcl):
                if "test" in line and "#[" in line and _test_attr_re.search(line):
                    for j in range(idx + 1, min(len(_dcl), idx + 6)):
                        m_fn = _test_fn_re.search(_dcl[j])
                        if m_fn:
                            _tn = m_fn.group(1)
                            if _tn in _touched_test_names:
                                test_fn_locs.setdefault(_tn, []).append((_drel, j + 1))
                            break
    for tname, locs in sorted(test_fn_locs.items()):
        distinct = sorted({f for f, _ in locs})
        if len(distinct) > 1:
            hygiene_errors.append(f"duplicate test `{tname}` across files: " + ", ".join(f"{f}:{ln}" for f, ln in locs))

    # 5b (G2-OSS): 0-byte doc files, stray *.orig/*.rej artifacts, & bare mkdtemp()/hardcoded /tmp in OSS tests.
    oss_hygiene_skip = {"goo" + "gle", ".git", ".jj", ".ci" + "tc", "target", "node_modules", "__pycache__"}
    if diff_scoped:
        for rel in sorted(_diff_files):
            if any(seg in oss_hygiene_skip for seg in rel.split("/")[:-1]):
                continue
            p = root / rel
            if not p.is_file() or p.is_symlink():
                continue
            fn = p.name
            low = fn.lower()
            if low.endswith((".orig", ".rej")):
                hygiene_errors.append(f"{rel}: stray merge/patch artifact (`{p.suffix}`)")
                continue
            if p.suffix.lower() in (".md", ".markdown", ".rst", ".txt") and fn not in (".gitkeep", "__init__.py") and p.stat().st_size == 0:
                hygiene_errors.append(f"{rel}: 0-byte doc file (truncated or empty)")
    else:
        for dp, dns, fns in os.walk(root):
            dns[:] = sorted(d for d in dns if d not in oss_hygiene_skip)
            for fn in sorted(fns):
                low = fn.lower()
                is_stray = low.endswith((".orig", ".rej"))
                is_doc = low.endswith((".md", ".markdown", ".rst", ".txt")) and fn not in (".gitkeep", "__init__.py")
                if not is_stray and not is_doc:
                    continue
                p = Path(dp) / fn
                if not p.is_file() or p.is_symlink():
                    continue
                rel = p.relative_to(root).as_posix()
                if is_stray:
                    hygiene_errors.append(f"{rel}: stray merge/patch artifact (`{p.suffix}`)")
                elif p.stat().st_size == 0:
                    hygiene_errors.append(f"{rel}: 0-byte doc file (truncated or empty)")

    py_mkdtemp_re = re.compile(r"\btempfile\.mkdtemp\s*\(([^)]*)\)")
    rust_tmp_in_re = re.compile(r"\b(?:tempfile::tempdir_in|TempDir::new_in|fs::create_dir(?:_all)?)\s*\(\s*\"/tmp(?:/|\")")
    js_mkdtemp_tmp_re = re.compile(r"""\bmkdtemp(?:Sync)?\s*\(\s*(?:['"`]/tmp|path\.join\(\s*['"`]/tmp|os\.tmpdir\()""")
    tmp_env_tokens = ("SWARM_TMP_ROOT", "TEST_TMPDIR", "TMPDIR")

    def ignore_fn_line_mask(clean_lines: list[str]) -> list[bool]:
        mask = [False] * len(clean_lines)
        i = 0
        while i < len(clean_lines):
            if re.search(r"#\[\s*ignore\b", clean_lines[i]):
                brace = 0
                seen_open = False
                j = i
                while j < len(clean_lines):
                    mask[j] = True
                    for ch in clean_lines[j]:
                        if ch == "{":
                            brace += 1
                            seen_open = True
                        elif ch == "}":
                            brace -= 1
                    if seen_open and brace <= 0:
                        break
                    j += 1
                i = j + 1
                continue
            i += 1
        return mask


    for rel, raw_lines, clean_lines, tmask, is_test in rust_cache:
        if not any("mkdtemp" in l or "/tmp" in l for l in raw_lines):
            continue
        bare_mkdtemp_lines: list[int] = []
        file_sets_py_tempdir = any("tempfile.tempdir" in l and any(t in l for t in tmp_env_tokens) for l in raw_lines)
        has_ignore = any("ignore" in l for l in clean_lines)
        imask = ignore_fn_line_mask(clean_lines) if has_ignore else None
        for idx, raw_line in enumerate(raw_lines):
            if "mkdtemp" not in raw_line and "/tmp" not in raw_line:
                continue
            in_test_ctx = is_test or tmask[idx]
            if not in_test_ctx or (imask is not None and imask[idx]):
                continue
            if not file_sets_py_tempdir:
                for m_mk in py_mkdtemp_re.finditer(raw_line):
                    if "dir=" not in m_mk.group(1):
                        bare_mkdtemp_lines.append(idx + 1)
            code_line = strip_line_comment(raw_line)
            if rust_tmp_in_re.search(code_line) and not any(t in raw_line for t in tmp_env_tokens):
                hygiene_errors.append(
                    f"{rel}:{idx + 1}: hardcoded `/tmp` tempdir in test (honor SWARM_TMP_ROOT/TEST_TMPDIR or use tempfile::tempdir())"
                )
            if js_mkdtemp_tmp_re.search(code_line) and not any(t in raw_line for t in tmp_env_tokens):
                hygiene_errors.append(
                    f"{rel}:{idx + 1}: hardcoded `/tmp` JS mkdtemp in test (honor SWARM_TMP_ROOT/TEST_TMPDIR)"
                )
        if bare_mkdtemp_lines:
            hygiene_errors.append(
                f"{rel}:{bare_mkdtemp_lines[0]}: bare `tempfile.mkdtemp()` missing `dir=` honoring SWARM_TMP_ROOT|TEST_TMPDIR "
                f"({len(bare_mkdtemp_lines)} occurrence(s))"
            )

    for test_dir_rel in ("tools/verify", "clients/web/scripts", "tools/eval"):
        tdir = root / test_dir_rel
        if not tdir.is_dir():
            continue
        for p in sorted(tdir.rglob("*")):
            if not p.is_file() or p.is_symlink():
                continue
            rel = p.relative_to(root).as_posix()
            if p.suffix == ".py" and ("test" in p.name or "/tests/" in rel):
                raw_text = p.read_text(encoding="utf-8", errors="ignore")
                if "tempfile.tempdir" in raw_text and any(t in raw_text for t in tmp_env_tokens):
                    continue
                for idx, raw_line in enumerate(raw_text.splitlines(), 1):
                    if raw_line.lstrip().startswith("#"):
                        continue
                    for m_mk in py_mkdtemp_re.finditer(raw_line):
                        if "dir=" not in m_mk.group(1):
                            hygiene_errors.append(
                                f"{rel}:{idx}: bare `tempfile.mkdtemp()` missing `dir=` honoring SWARM_TMP_ROOT|TEST_TMPDIR"
                            )
            elif p.suffix == ".sh" and "test" in p.name:
                raw_text = p.read_text(encoding="utf-8", errors="ignore")
                has_tmp_base = any(t in raw_text for t in tmp_env_tokens)
                for idx, raw_line in enumerate(raw_text.splitlines(), 1):
                    if raw_line.lstrip().startswith("#"):
                        continue
                    if re.search(r"\bmktemp\s+-d\b", raw_line) and not has_tmp_base:
                        hygiene_errors.append(
                            f"{rel}:{idx}: bare `mktemp -d` in test script without SWARM_TMP_ROOT|TEST_TMPDIR|TMPDIR"
                        )

    if hygiene_errors:
        for e in hygiene_errors:
            print(f"  ✗ {e}", file=sys.stderr)
        sys.exit(1)

    print("  ✓ Hygiene hard checks passed (no argv secrets, placeholders, duplicate tests, 0-byte docs, *.orig/*.rej, or bare mkdtemp)")

    # 7. Cross-plugin & store boundary checks via Cargo.toml + source scans
    HELPER_LEAVES = frozenset({"store", "shell"})
    # `impromptu_turn` is the Layer-1 turn/tool contract leaf (DoorClass, FuncToolExt, ContextTurnExt,
    # ExecPlugins) replacing `impromptu_host` for `state/store`'s tool/hook registration surface.
    STORE_FORBIDDEN = frozenset({
        "impromptu", "impromptu_agents", "impromptu_gemini", "impromptu_grok", "impromptu_host", "impromptu_ui", "impromptu_eval", "impromptu_models", "impromptu_knowledge", "impromptu_feedback", "impromptu_flywheel", "impromptu_tasks", "impromptu_skills", "impromptu_speech2text",
        "impromptu_codemode", "impromptu_shell", "impromptu_fs", "impromptu_github", "impromptu_compaction", "impromptu_automations",
        "impromptu_mcp", "impromptu_net", "impromptu_permissions", "impromptu_services", "impromptu_swarm", "impromptu_tape",
        "impromptu_telemetry", "impromptu_workbench", "impromptu_workspace",
    })
    store_deps = parse_cargo_deps(store_dir / "Cargo.toml")
    bad_store = sorted(store_deps & STORE_FORBIDDEN)
    if bad_store:
        add_finding("boundary-store", "state/store/Cargo.toml", f"state/store must stay domain-agnostic; forbidden deps: {bad_store}")
    for retired_rel in ("plugins/store_proto", "plugins/tags", "packages/store_proto", "packages/tags"):
        if (root / retired_rel).exists():
            add_finding("boundary-store", retired_rel, f"{retired_rel} was consolidated into state/store/ and must not exist")

    # 7b. Zero rusqlite / clap / sqlite feature leaks in runtime crates & non-store plugins
    store_toml = (store_dir / "Cargo.toml").read_text(encoding="utf-8") if (store_dir / "Cargo.toml").is_file() else ""
    m_def = re.search(r"(?m)^default\s*=\s*\[([^\]]*)\]", store_toml)
    if not m_def or m_def.group(1).strip():
        add_finding("boundary-store-sqlite", "state/store/Cargo.toml", "state/store must declare `default = []` (zero default rusqlite/clap)")
    for gated_dep in ("rusqlite", "clap"):
        m_dep = re.search(rf"(?m)^{gated_dep}\s*=\s*\{{([^}}]*)\}}", store_toml)
        if m_dep and not re.search(r"optional\s*=\s*true", m_dep.group(1)):
            add_finding("boundary-store-sqlite", "state/store/Cargo.toml", f"state/store `{gated_dep}` must be `optional = true` gated behind `sqlite`")
        elif re.search(rf'(?m)^{gated_dep}\s*=\s*"', store_toml):
            add_finding("boundary-store-sqlite", "state/store/Cargo.toml", f"state/store `{gated_dep}` must be `optional = true` gated behind `sqlite`")
    for runtime_toml_rel in (
        "core/Cargo.toml",
        "imp/Cargo.toml",
        "clients/web/Cargo.toml",
        "tools/eval/Cargo.toml",
    ):
        tp = root / runtime_toml_rel
        if tp.is_file():
            rdeps = parse_cargo_deps(tp)
            if "rusqlite" in rdeps:
                add_finding("boundary-store-deps", runtime_toml_rel, "runtime crate must not depend on `rusqlite`")
    for runtime_build_rel in (
        "core/BUILD",
        "imp/BUILD",
        "clients/web/BUILD",
        "packages/skills/BUILD",
        "packages/services/BUILD",
        "packages/models/BUILD",
        "packages/swarm/BUILD",
    ):
        bp = root / runtime_build_rel
        if bp.is_file():
            btxt = bp.read_text(encoding="utf-8")
            banned_store_re = (
                r"rusqlite|impromptu_store_proto|impromptu_tags"
                if runtime_build_rel == "imp/BUILD"
                else r"rusqlite|impromptu_store_sqlite|impromptu_store_proto|impromptu_tags"
            )
            if re.search(banned_store_re, btxt):
                add_finding("boundary-store-deps", runtime_build_rel, f"runtime BUILD file must not depend on `{banned_store_re}`")

    # 7c. imp/ links 1P OSS plugins in-process strictly through `imp/src/builtins.rs` (over host::rpc),
    # never directly depending on rusqlite/retired crates or leaking SQLite symbols outside `builtins.rs`.
    for imp_manifest_rel in ("imp/Cargo.toml", "imp/BUILD"):
        mp = root / imp_manifest_rel
        if mp.is_file():
            mtxt = mp.read_text(encoding="utf-8")
            bad_imp = [
                c for c in ("impromptu_store_proto", "impromptu_tags", "rusqlite")
                if re.search(rf"\b{c}\b", mtxt)
            ]
            if bad_imp:
                add_finding("boundary-imp-plugins", imp_manifest_rel, f"imp/ must not depend on retired/raw-SQLite crates {bad_imp}")
            if imp_manifest_rel == "imp/Cargo.toml":
                if re.search(r"\bimpromptu_store_sqlite\b", mtxt):
                    add_finding("boundary-imp-plugins", imp_manifest_rel, "imp/Cargo.toml must not declare a duplicate `impromptu_store_sqlite` alias; enable `features = [\"sqlite\"]` on `impromptu_store` and isolate SQLite symbols to `imp/src/builtins.rs`")
            else:
                for line in mtxt.splitlines():
                    if re.match(r"^\s*impromptu_store\s*[.=]", line) and "sqlite" in line:
                        add_finding("boundary-imp-plugins", imp_manifest_rel, "imp/BUILD must keep `impromptu_store` on `default = []`; isolate SQLite to `impromptu_store_sqlite` for `imp/src/builtins.rs`")
    imp_builtins_only_crates = (
        "impromptu_agents", "impromptu_codemode", "impromptu_compaction", "impromptu_automations", "impromptu_feedback", "impromptu_flywheel", "impromptu_fs", "impromptu_gemini", "impromptu_github", "impromptu_grok",
        "impromptu_tasks", "impromptu_knowledge", "impromptu_mcp",
        "impromptu_net", "impromptu_permissions", "impromptu_shell", "impromptu_skills", "impromptu_speech2text", "impromptu_store_sqlite",
        "SqliteStoreOpener", "SqliteBackend", "DefaultStoreOpener", "open_sqlite_store",
        "open_sqlite_in_memory", "compact_sqlite_store", "temp_sqlite",
        "impromptu_tape", "impromptu_telemetry", "impromptu_workbench", "impromptu_workspace",
    )
    if (imp_dir / "src").is_dir() and not diff_scoped:
        for rs in sorted((imp_dir / "src").rglob("*.rs")):
            rel = rs.relative_to(root).as_posix()
            if rel == "imp/src/builtins.rs":
                continue
            clean = strip_rust_literals_and_comments(rs.read_text(encoding="utf-8"))
            leaked = [c for c in imp_builtins_only_crates if re.search(rf"\b{c}\b", clean)]
            if re.search(r"\bimpromptu_store::sqlite\b", clean):
                leaked.append("impromptu_store::sqlite")
            if leaked:
                add_finding("boundary-imp-plugins", rel, f"linked 1P plugin crates {leaked} may only be referenced from `imp/src/builtins.rs` (interact via host::rpc)")
    # 7d. Wave 3 invariants: supervisor/lifecycle & process-group/signal `nix` stay out of imp/ (termios allowed in imp/src/cli/secret.rs); packages/swarm keeps store-free default & zero *Plugin/Guard/Trigger/Rule/RulePack
    for retired_imp in ("imp/src/supervisor.rs", "imp/src/lifecycle.rs", "imp/src/lifecycle", "imp/tests/supervisor_test.rs", "imp/tests/lifecycle_test.rs", "imp/tests/node_watch_test.rs"):
        if (root / retired_imp).exists():
            add_finding("boundary-imp-swarm", retired_imp, f"{retired_imp} belongs in packages/swarm/ and must not exist in imp/")
    imp_src_dir = root / "imp/src"
    if imp_src_dir.is_dir() and not diff_scoped:
        for rs in sorted(imp_src_dir.rglob("*.rs")):
            rel_imp = rs.relative_to(root).as_posix()
            txt_imp = strip_rust_literals_and_comments(rs.read_text(encoding="utf-8"))
            if re.search(r"\b(?:nix::sys::signal|killpg|setpgid|setsid)\b|\bnix::unistd::fork\b", txt_imp):
                add_finding("boundary-imp-swarm", rel_imp, "imp/src must not use process-supervision/signal `nix` APIs (termios only in imp/src/cli/secret.rs)")
    swarm_cargo = root / "packages/swarm/Cargo.toml"
    if swarm_cargo.is_file():
        sctxt = swarm_cargo.read_text(encoding="utf-8")
        if not re.search(r"(?m)^\s*default\s*=\s*\[\s*\]\s*$", sctxt):
            add_finding("boundary-swarm-store-free", "packages/swarm/Cargo.toml", "packages/swarm must declare `default = []` (store-free Spawn)")
        sc_norm = sctxt.split("[dev-dependencies]", 1)[0]
        if re.search(r"(?m)^\s*impromptu_store\s*=", sc_norm):
            add_finding("boundary-swarm-store-free", "packages/swarm/Cargo.toml", "packages/swarm must have zero normal `impromptu_store` dependency (dev-dependencies only)")
        if re.search(r"\brusqlite\b", sctxt):
            add_finding("boundary-swarm-store-free", "packages/swarm/Cargo.toml", "packages/swarm must not depend on `rusqlite`")
    ssdir = root / "packages/swarm/src"
    if ssdir.is_dir() and _diff_touches_prefix("packages/swarm/src/"):
        for rs in sorted(ssdir.rglob("*.rs")):
            clean = strip_rust_literals_and_comments(rs.read_text(encoding="utf-8"))
            if (m := re.search(r"\bpub\s+(?:struct|enum|trait|type)\s+([A-Za-z0-9_]*(?:Plugin|Guard|Trigger|Rule|RulePack))\b", clean)):
                add_finding("boundary-swarm-naming", rs.relative_to(root).as_posix(), f"forbidden type name `{m.group(1)}` (use plain domain `core::Plugin` names)")
            if (m := re.search(r"\b(WorkspaceIsolator|IsolatedWorkspace)\b", clean)):
                add_finding("boundary-swarm-workspace", rs.relative_to(root).as_posix(), f"retired `{m.group(1)}` in packages/swarm/src (delegate opt-in workspace creation via `workspace_create` in packages/workspace/)")
    ui_inspect_rs = ui_dir / "src/api_inspect.rs"
    if ui_inspect_rs.is_file() and re.search(r"\bsimulate_scratch_commit\b", ui_inspect_rs.read_text(encoding="utf-8", errors="ignore")):
        add_finding("boundary-imp-plugins", "clients/web/src/api_inspect.rs", "clients/web/src/api_inspect.rs must call Store::simulate_scratch* RPC instead of direct simulate_scratch_commit")

    # Strict two-tier (`core/` + `plugins/`) + L1 substrate DAG & layer gate (`L1_SUBSTRATE_CRATES`),
    # plus Kahn topological cycle detection across all OSS + downstream workspace crates.
    L1_SUBSTRATE_CRATES = frozenset({
        "impromptu_turn",
        "impromptu_store",
        "impromptu_store_http",
        "impromptu_workspace",
        "impromptu_permissions",
        "impromptu_models",
        "impromptu_agents",
    })
    # Ratcheted legacy OSS L2->L2 edges (post-W1a = 3, plus 1 L1 workspace->turn = 4); no new
    # L2/L3 -> L2/L3 plugin-to-plugin dependency edges are permitted.
    LEGACY_L2_SIBLING_ALLOWLIST = frozenset({
        ("fs", "impromptu_shell"),
        ("services", "impromptu_shell"),
        ("swarm", "impromptu_knowledge"),
    })
    if (root / "contracts").exists():
        add_finding(
            "boundary-no-contracts-dir",
            "contracts",
            "top-level `contracts/` directory is forbidden; keep `core/` + `packages/` with wire schemas in L1 substrate (e.g. `packages/models::wire`)",
        )
    for _bad_top_dir in ("utils", "util", "common", "helpers", "shared"):
        if (root / _bad_top_dir).exists():
            add_finding(
                "boundary-no-contracts-dir",
                _bad_top_dir,
                f"top-level `{_bad_top_dir}/` junk drawer is forbidden; keep domain-free core dirs and self-contained packages",
            )
    models_cargo = root / "packages/models/Cargo.toml"
    if models_cargo.is_file():
        models_deps = parse_cargo_deps(models_cargo)
        if "reqwest" in models_deps:
            add_finding(
                "boundary-models-l1-deps",
                "packages/models/Cargo.toml",
                "L1 substrate `impromptu_models` must have zero normal `reqwest` dependency (provider HTTP transports live in peer plugins such as `packages/gemini/`)",
            )
        if "impromptu_telemetry" in models_deps:
            add_finding(
                "boundary-models-l1-deps",
                "packages/models/Cargo.toml",
                "L1 substrate `impromptu_models` must have zero normal `impromptu_telemetry` dependency",
            )
    for pdir in self_plugins:
        _prel = pdir.relative_to(root).as_posix()
        pdeps = parse_cargo_deps(pdir / "Cargo.toml")
        forbidden_high = (
            "impromptu",
            "impromptu_host",
            "impromptu_ui",
            "impromptu_ui_assets",
            "impromptu_eval",
            "impromptu_flywheel",
        )
        for high in forbidden_high:
            if high == f"impromptu_{pdir.name}":
                continue
            if high in pdeps:
                add_finding("boundary-plugin-coupling", f"{_prel}/Cargo.toml", f"lower-layer plugin depends on higher-layer `{high}`")
        if pdir.name in ("turn", "store", "workspace", "permissions") and "impromptu_models" in pdeps:
            add_finding(
                "boundary-plugin-coupling",
                f"{_prel}/Cargo.toml",
                f"lower L1 substrate `{_prel}` must not depend on `impromptu_models`",
            )
    models_internal_re = re.compile(
        r"\bimpromptu_models::(?:policy|advisor|router|virtual_model|auto_mode_judge|quota_io|oop_bin|QuotaGuard|Advisor|AdvisorTool|AdvisorConfig|AdvisorLedger|ModelAdvisor|ModelRouter|VirtualModelResolver|ToollessJudgeHandles)\b"
    )
    for pdir in ([agent_dir] if agent_dir.is_dir() else []) + [d for _b in (plugins_dir, state_dir) if _b.is_dir() for d in _b.iterdir()]:
        if not pdir.is_dir() or pdir.name == "models" or not (pdir / "src").is_dir():
            continue
        if diff_scoped and not _diff_touches_prefix(f"{pdir.relative_to(root).as_posix()}/src/"):
            continue
        for rs in sorted((pdir / "src").rglob("*.rs")):
            raw_rs = rs.read_text(encoding="utf-8", errors="ignore")
            if "impromptu_models" not in raw_rs:
                continue
            clean_rs = strip_rust_literals_and_comments(raw_rs)
            if "impromptu_models" in clean_rs and (mb := models_internal_re.search(clean_rs)):
                add_finding(
                    "boundary-models-wire-only",
                    rs.relative_to(root).as_posix(),
                    f"leaf plugin imports coordinator-internal `{mb.group(0)}` instead of `impromptu_models::wire` / public model contract",
                )

    def _collect_workspace_crate_graph(ws_root: Path) -> dict[str, tuple[Path, set[str]]]:
        manifests = [
            cpath
            for cpath in sorted(ws_root.rglob("Cargo.toml"))
            if not any(part in ("target", "node_modules", ".git", ".jj") for part in cpath.parts)
        ]
        pkgs: dict[str, tuple[Path, set[str]]] = {}
        for mp in manifests:
            raw = mp.read_text(encoding="utf-8")
            if tomllib is not None:
                data = tomllib.loads(raw)
                pkg = data.get("package", {})
                name = pkg.get("name") if isinstance(pkg, dict) else None
            else:
                m = re.search(r'(?ms)^\[package\].*?^\s*name\s*=\s*"([^"]+)"', raw)
                name = m.group(1) if m else None
            if not name:
                continue
            pkgs[name] = (mp, parse_cargo_deps(mp))
        return pkgs

    crate_graph = _collect_workspace_crate_graph(root)
    crate_names = set(crate_graph)
    if "impromptu_core" in crate_graph:
        core_ws_deps = sorted(crate_graph["impromptu_core"][1] & crate_names)
        if core_ws_deps:
            add_finding("boundary-core-deps", "core/Cargo.toml", f"impromptu_core must depend on 0 workspace crates, got {core_ws_deps}")
    if "impromptu_turn" in crate_graph:
        turn_ws_deps = sorted((crate_graph["impromptu_turn"][1] & crate_names) - {"impromptu_core"})
        if turn_ws_deps:
            add_finding("boundary-turn-leaf", "packages/turn/Cargo.toml", f"impromptu_turn may only depend on impromptu_core among workspace crates, got {turn_ws_deps}")
    if "impromptu_store" in crate_graph:
        store_ws_deps = sorted((crate_graph["impromptu_store"][1] & crate_names) - {"impromptu_core", "impromptu_turn"})
        if store_ws_deps:
            add_finding("boundary-store", "state/store/Cargo.toml", f"impromptu_store may only depend on impromptu_core/impromptu_turn among workspace crates, got {store_ws_deps}")
    if "impromptu_store_http" in crate_graph:
        store_http_ws_deps = sorted((crate_graph["impromptu_store_http"][1] & crate_names) - {"impromptu_core", "impromptu_store"})
        if store_http_ws_deps:
            add_finding("boundary-store-http", "state/http/Cargo.toml", f"impromptu_store_http (L1 substrate) may only depend on impromptu_core/impromptu_store among workspace crates, got {store_http_ws_deps}")
    if "impromptu_models" in crate_graph:
        models_ws_deps = sorted(
            (crate_graph["impromptu_models"][1] & crate_names)
            - {"impromptu_core", "impromptu_turn", "impromptu_store"}
        )
        if models_ws_deps:
            add_finding(
                "boundary-models-l1-deps",
                "packages/models/Cargo.toml",
                f"L1 substrate `impromptu_models` may only depend on core/turn/store among workspace crates, got {models_ws_deps}",
            )
    if "impromptu_permissions" in crate_graph:
        perm_deps = crate_graph["impromptu_permissions"][1]
        perm_ws_deps = sorted((perm_deps & crate_names) - {"impromptu_core"})
        if perm_ws_deps:
            add_finding("boundary-permissions-l1", "packages/permissions/Cargo.toml", f"impromptu_permissions (L1 substrate) may only depend on impromptu_core among workspace crates, got {perm_ws_deps}")
        perm_bad_ext = sorted(perm_deps & {"reqwest", "rusqlite", "hyper", "curl"})
        if perm_bad_ext:
            add_finding("boundary-permissions-l1", "packages/permissions/Cargo.toml", f"impromptu_permissions (L1 substrate) must stay reqwest/rusqlite-free, got {perm_bad_ext}")
    if "impromptu_agents" in crate_graph:
        agents_deps = crate_graph["impromptu_agents"][1]
        agents_allowed_ws = {"impromptu_core", "impromptu_store", "impromptu_turn", "impromptu_permissions", "impromptu_models"}
        agents_ws_deps = sorted((agents_deps & crate_names) - agents_allowed_ws)
        if agents_ws_deps:
            add_finding("boundary-agents-l1", "agent/Cargo.toml", f"impromptu_agents (L1 substrate) may only depend on impromptu_core + L1 substrate crates, got {agents_ws_deps}")
        agents_bad_ext = sorted(agents_deps & {"reqwest", "rusqlite", "hyper", "curl"})
        if agents_bad_ext:
            add_finding("boundary-agents-l1", "agent/Cargo.toml", f"impromptu_agents (L1 substrate) must stay reqwest/rusqlite-free, got {agents_bad_ext}")
    if "impromptu_ui_assets" in crate_graph:
        ui_asset_deps = sorted(crate_graph["impromptu_ui_assets"][1])
        if ui_asset_deps:
            add_finding("ui-assets-leaf-isolation", "clients/web/embedded_assets/Cargo.toml", f"impromptu_ui_assets must remain a 0-dependency leaf crate, got {ui_asset_deps}")
    if "impromptu_ui" in crate_graph:
        bad_ui_deps = sorted(crate_graph["impromptu_ui"][1] & {"impromptu", "impromptu_host", "impromptu_eval"})
        if bad_ui_deps:
            add_finding("boundary-plugin-coupling", "clients/web/Cargo.toml", f"impromptu_ui must not depend on higher-layer crates {bad_ui_deps}")
    if "impromptu_eval" in crate_graph:
        bad_eval_deps = sorted(crate_graph["impromptu_eval"][1] & {"impromptu", "impromptu_host", "impromptu_ui", "impromptu_ui_assets"})
        if bad_eval_deps:
            add_finding("boundary-plugin-coupling", "tools/eval/Cargo.toml", f"impromptu_eval must not depend on higher-layer crates {bad_eval_deps}")
    if "impromptu_workspace" in crate_graph:
        workspace_ws_deps = sorted(
            (crate_graph["impromptu_workspace"][1] & crate_names)
            - {"impromptu_core", "impromptu_turn"}
        )
        if workspace_ws_deps:
            add_finding(
                "boundary-workspace",
                "packages/workspace/Cargo.toml",
                f"impromptu_workspace may only depend on impromptu_core (+ legacy impromptu_turn) among workspace crates, got {workspace_ws_deps}",
            )
    plugin_pkg_names = {
        name
        for name, (mp, _) in crate_graph.items()
        if mp.parent == agent_dir or mp.parent.parent in (plugins_dir, state_dir)
    }
    plugin_pkg_to_dir = {
        name: ("agents" if mp.parent == agent_dir else mp.parent.name)
        for name, (mp, _) in crate_graph.items()
        if mp.parent == agent_dir or mp.parent.parent in (plugins_dir, state_dir)
    }
    plugin_dir_to_rel = {
        ("agents" if mp.parent == agent_dir else mp.parent.name): mp.parent.relative_to(root).as_posix()
        for _, (mp, _) in crate_graph.items()
        if mp.parent == agent_dir or mp.parent.parent in (plugins_dir, state_dir)
    }
    _oss_plugin_edges_total = 0
    _oss_plugin_edges_by_target: dict[str, int] = {}
    _oss_l2_sibling_edges_count = 1 if (root / "contracts").exists() else 0
    if models_cargo.is_file() and "reqwest" in parse_cargo_deps(models_cargo):
        _oss_l2_sibling_edges_count += 1
    permissions_cargo = root / "packages/permissions/Cargo.toml"
    if permissions_cargo.is_file() and "reqwest" in parse_cargo_deps(permissions_cargo):
        _oss_l2_sibling_edges_count += 1
    _l1_allowed_ws_deps: dict[str, frozenset[str]] = {
        "impromptu_turn": frozenset({"impromptu_core"}),
        "impromptu_workspace": frozenset({"impromptu_core"}),
        "impromptu_permissions": frozenset({"impromptu_core"}),
        "impromptu_store": frozenset({"impromptu_core", "impromptu_turn"}),
        "impromptu_store_http": frozenset({"impromptu_core", "impromptu_store"}),
        "impromptu_models": frozenset({"impromptu_core", "impromptu_turn", "impromptu_store"}),
        "impromptu_agents": frozenset({"impromptu_core", "impromptu_store", "impromptu_turn", "impromptu_permissions", "impromptu_models"}),
    }
    _ws_check_crates = plugin_pkg_names | {"impromptu_core", "impromptu", "impromptu_ui", "impromptu_eval"}
    for name, (mp, deps) in sorted(crate_graph.items()):
        if mp.parent != agent_dir and mp.parent.parent not in (plugins_dir, state_dir):
            continue
        pdir_name = mp.parent.name
        # Standalone v2 `package.toml` crates (`packages/{insights,media}`) stay enforced by
        # L2-sibling/UI-include/cross-package-TS gates below while `oss_plugin_edges_*` counts
        # the 34 `plugin.toml` crates (only `store_http -> store` remains).
        _is_v2_only_pkg = (mp.parent / "package.toml").is_file() and not (mp.parent / "plugin.toml").is_file()
        if not _is_v2_only_pkg:
            for dep in sorted(deps & plugin_pkg_names):
                if dep == name:
                    continue
                _oss_plugin_edges_total += 1
                _tdir = plugin_pkg_to_dir[dep]
                _oss_plugin_edges_by_target[_tdir] = _oss_plugin_edges_by_target.get(_tdir, 0) + 1
        if name in L1_SUBSTRATE_CRATES:
            _allowed_ws = _l1_allowed_ws_deps.get(name, frozenset())
            for dep in sorted(deps & _ws_check_crates):
                if dep != name and dep not in _allowed_ws:
                    _oss_l2_sibling_edges_count += 1
            continue
        for dep in sorted(deps & _ws_check_crates):
            if dep == name or dep == "impromptu_core":
                continue
            if dep not in plugin_pkg_names or dep not in L1_SUBSTRATE_CRATES:
                _oss_l2_sibling_edges_count += 1
        for dep in sorted(deps & plugin_pkg_names):
            if dep == name or dep in L1_SUBSTRATE_CRATES:
                continue
            if (pdir_name, dep) not in LEGACY_L2_SIBLING_ALLOWLIST:
                add_finding(
                    "boundary-l2-sibling-edge",
                    mp.relative_to(root).as_posix(),
                    f"disallowed L2/L3 sibling dependency `{name}` -> `{dep}` (only core + L1_SUBSTRATE_CRATES {sorted(L1_SUBSTRATE_CRATES)} allowed)",
                )

    if _oss_plugin_edges_total > _UNBUNDLING_RATCHETS["oss_plugin_edges_total"]:
        add_finding(
            "boundary-plugin-edge-ratchet",
            "packages/*/Cargo.toml",
            f"OSS plugin->plugin direct edges ({_oss_plugin_edges_total}) exceeds W0 monotonic ceiling ({_UNBUNDLING_RATCHETS['oss_plugin_edges_total']})",
        )
    if _oss_l2_sibling_edges_count > _UNBUNDLING_RATCHETS["oss_l2_sibling_dep_edges"]:
        add_finding(
            "boundary-plugin-edge-ratchet",
            "packages/*/Cargo.toml",
            f"OSS l2_sibling_dep_edges ({_oss_l2_sibling_edges_count}) exceeds W0 monotonic ceiling ({_UNBUNDLING_RATCHETS['oss_l2_sibling_dep_edges']})",
        )
    _expected_edge_targets = ("turn", "store", "agents", "models", "permissions", "shell", "knowledge")
    for _etgt in _expected_edge_targets:
        _ecnt = _oss_plugin_edges_by_target.get(_etgt, 0)
        _eceil = _UNBUNDLING_RATCHETS[f"oss_plugin_edges_to_{_etgt}"]
        if _ecnt > _eceil:
            add_finding(
                "boundary-plugin-edge-ratchet",
                "packages/*/Cargo.toml",
                f"OSS plugin->plugin edges targeting `{plugin_dir_to_rel.get(_etgt, f'packages/{_etgt}')}` ({_ecnt}) exceeds W0 monotonic ceiling ({_eceil})",
            )
    for _etgt, _ecnt in sorted(_oss_plugin_edges_by_target.items()):
        if _etgt not in _expected_edge_targets and _ecnt > 0:
            add_finding(
                "boundary-plugin-edge-ratchet",
                "packages/*/Cargo.toml",
                f"unexpected OSS plugin->plugin edge target `{plugin_dir_to_rel.get(_etgt, f'packages/{_etgt}')}` ({_ecnt} > 0)",
            )

    _UI_INCLUDE_RE = re.compile(r'\binclude_(?:str|bytes)!\s*\(\s*r?(#*)"([^"]+)"\1', re.S)
    _ui_include_count = 0
    for _pdir in all_package_crates:
        _psrc = _pdir / "src"
        if not _psrc.is_dir():
            continue
        for _rs in sorted(_psrc.rglob("*.rs")):
            if _rs.name == "tests.rs" or _rs.name.endswith(("_test.rs", "_tests.rs")):
                continue
            _raw_rs = _rs.read_text(encoding="utf-8", errors="ignore")
            if "include_str!" not in _raw_rs and "include_bytes!" not in _raw_rs:
                continue
            _nc_rs, _cl_rs = _strip_rust_views(_raw_rs, need_no_comments=True)
            _tmask = cfg_test_line_mask(_cl_rs.splitlines())
            for _m_inc in _UI_INCLUDE_RE.finditer(_nc_rs):
                _ln_idx = _nc_rs.count("\n", 0, _m_inc.start())
                if _ln_idx < len(_tmask) and _tmask[_ln_idx]:
                    continue
                _inc_arg = _m_inc.group(2)
                if "ui/" in _inc_arg or _inc_arg.endswith((".js", ".css", ".html", ".svg", ".view.json", ".layout.json")):
                    _ui_include_count += 1
    if _ui_include_count > _UNBUNDLING_RATCHETS["oss_plugin_ui_include_macros"]:
        add_finding(
            "boundary-ui-include-ratchet",
            "packages/*/src",
            f"UI-embedding include_str!/include_bytes! sites in packages/*/src ({_ui_include_count}) exceeds W0 monotonic ceiling ({_UNBUNDLING_RATCHETS['oss_plugin_ui_include_macros']})",
        )

    # Vendor-neutral OSS -> downstream stack isolation across Cargo.toml, BUILD, and Rust sources.
    _stack_names = [sd.name for sd in _discover_stack_dirs(root)]
    if _stack_names:
        _stack_pkgs = {
            name
            for name, (mp, _) in crate_graph.items()
            if mp.relative_to(root).parts and mp.relative_to(root).parts[0] in _stack_names
        }
        _stack_alt = "|".join(re.escape(sn) for sn in _stack_names)
        _stack_ident_alt = "|".join(re.escape(sn.replace("-", "_")) for sn in _stack_names)
        _stack_path_re = re.compile(rf"""path\s*=\s*["'](?:\.\./)*(?:{_stack_alt})(?:/|["'])""")
        _stack_build_re = re.compile(rf"""impromptu/(?:{_stack_alt})[:/]|["'](?:\.\./)+(?:{_stack_alt})/""")
        _stack_rs_re = re.compile(
            rf"""\b(?:use|extern\s+crate)\s+impromptu_(?:{_stack_ident_alt})\w*\b"""
            rf"""|\binclude(?:_str|_bytes)?!\s*\(\s*["'](?:\.\./)+(?:{_stack_alt})/"""
            rf"""|#\[\s*path\s*=\s*["'](?:\.\./)+(?:{_stack_alt})/"""
        )
        _root_ct = root / "Cargo.toml"
        _oss_manifests = ([_root_ct] if _root_ct.is_file() else []) + [
            mp for _, (mp, _) in sorted(crate_graph.items())
            if mp.relative_to(root).parts and mp.relative_to(root).parts[0] in ("core", "imp", "state", "agent", "packages", "clients", "tools")
        ]
        for _omp in _oss_manifests:
            _orel = _omp.relative_to(root).as_posix()
            _otxt = _omp.read_text(encoding="utf-8", errors="ignore")
            _odeps = parse_cargo_deps(_omp, include_dev=True)
            _bad_sdeps = sorted(
                d for d in _odeps
                if d in _stack_pkgs or any(d == f"impromptu_{sn.replace('-', '_')}" or d.startswith(f"impromptu_{sn.replace('-', '_')}_") for sn in _stack_names)
            )
            if _bad_sdeps:
                add_finding("boundary-oss-downstream", _orel, f"OSS crate must not depend on downstream stack crate(s) {_bad_sdeps}")
            if _stack_path_re.search(_otxt):
                add_finding("boundary-oss-downstream", _orel, "OSS Cargo.toml must not reference a downstream stack path")
        for _otop in _scoped_tops((core_dir, imp_dir, state_dir, agent_dir, plugins_dir, ui_dir, eval_dir, mobile_dir)):
            if not _otop.is_dir():
                continue
            for _obf in sorted(_otop.rglob("BUILD")):
                if any(part in ("target", "node_modules", ".git", ".jj") for part in _obf.parts):
                    continue
                _obtxt = _obf.read_text(encoding="utf-8", errors="ignore")
                if any(sn in _obtxt for sn in _stack_names) and _stack_build_re.search(_obtxt):
                    add_finding("boundary-oss-downstream", _obf.relative_to(root).as_posix(), "OSS BUILD must not depend on a downstream stack target")
        for _orp, _orrel in walk_files(_scoped_tops((core_dir, imp_dir, state_dir, agent_dir, plugins_dir, ui_dir, eval_dir, push_relay_dir)), (".rs",)):
            _ortxt = _orp.read_text(encoding="utf-8", errors="ignore")
            if not any(sn in _ortxt or sn.replace("-", "_") in _ortxt for sn in _stack_names):
                continue
            _ornc, _ = _strip_rust_views(_ortxt, need_no_comments=True)
            for _om in _stack_rs_re.finditer(_ornc):
                _oln = _ortxt.count("\n", 0, _om.start()) + 1
                add_finding("boundary-oss-downstream", f"{_orrel}:{_oln}", f"OSS Rust source must not import downstream stack (`{_om.group(0).strip()}`)")
    indegree: dict[str, int] = {name: 0 for name in crate_names}
    adj: dict[str, set[str]] = {name: set() for name in crate_names}
    for name, (_, deps) in crate_graph.items():
        for dep in deps & crate_names:
            if name not in adj[dep]:
                adj[dep].add(name)
                indegree[name] += 1
    queue = sorted(n for n, d in indegree.items() if d == 0)
    visited = 0
    while queue:
        cur = queue.pop(0)
        visited += 1
        for nxt in sorted(adj[cur]):
            indegree[nxt] -= 1
            if indegree[nxt] == 0:
                queue.append(nxt)
    if visited != len(crate_names):
        cyclic = sorted(n for n, d in indegree.items() if d > 0)
        first_rel = crate_graph[cyclic[0]][0].relative_to(root).as_posix()
        add_finding("plugin-dag-cycle", first_rel, f"cycle detected in workspace crate DAG across: {', '.join(cyclic)}")

    # 8. Thin imp CLI & Agent = core + plugins checks
    agent_impl_re = re.compile(r"\bimpl\b[^;]*\b(Model|Plugin|Func|Source)\s+for\b")
    agent_hook_re = re.compile(r"\.(on|observe|source|tool)\(")
    imp_wiring_dir = imp_dir / "src/wiring"
    imp_check_paths = ["imp/src/lib.rs", "imp/src/wiring.rs"]
    if imp_wiring_dir.is_dir():
        imp_check_paths.extend(
            p.relative_to(root).as_posix()
            for p in sorted(imp_wiring_dir.rglob("*.rs"))
            if p.name != "tests.rs"
        )
    for rel_rs in imp_check_paths:
        p = root / rel_rs
        if not p.is_file():
            continue
        clean = strip_rust_literals_and_comments(p.read_text(encoding="utf-8"))
        for lineno, line in enumerate(clean.splitlines(), 1):
            if (m := agent_impl_re.search(line)):
                add_finding("agent-composition", f"{rel_rs}:{lineno}", f"non-plugin `impl {m.group(1)} for` in {rel_rs}")
            if rel_rs == "imp/src/lib.rs" and (m := agent_hook_re.search(line)):
                add_finding("agent-composition", f"{rel_rs}:{lineno}", f"inline Context hook `.{m.group(1)}(` in {rel_rs}")

# Shared constants/lists referenced by both #10 (UI) and #11-#14 (kept outside
# `@doctor-section:ui-*` markers so DOCTOR_RUN_UI=0 skips UI checks cleanly).
plugin_ui_dirs = sorted(
    ([agent_dir / "ui"] if (agent_dir / "ui").is_dir() else [])
    + ([p for p in plugins_dir.glob("*/ui") if p.is_dir()] if plugins_dir.is_dir() else [])
) if run_ui else []
def _is_codegen_only_pkg_ui(pui: Path) -> bool:
    """True only for a v2 package `ui/` holding solely `imp pkg codegen`'s `types.gen.d.ts`."""
    dts = pui / "types.gen.d.ts"
    return (
        (pui.parent / "package.toml").is_file()
        and not (pui.parent / "plugin.toml").is_file()
        and dts.is_file()
        and not dts.is_symlink()
        and [e.name for e in pui.iterdir()] == ["types.gen.d.ts"]
    )
_mobile_guard_tops = (core_dir, imp_dir, state_dir, agent_dir, plugins_dir, ui_dir)
_mobile_guard_fe_files: list[tuple[Path, str]] = []
FORBIDDEN_NPM_FILES = frozenset({
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
})
_npm_reported: set[str] = set()
CORE_MODULE_BUDGET_GZ = 12 * 1024
CORE_MAIN_THREAD_BUDGET_GZ = 116 * 1024
CORE_TOTAL_BUDGET_GZ = 124 * 1024
_scoped_stack_dirs = [
    _sd for _sd in _discover_stack_dirs(root)
    if _diff_touches_prefix(f"{_sd.name}/")
]

# @doctor-section:ui-begin
# 10. Frontend TypeScript-only, @imp/* SDK DAG, supply-chain & feature-map sync (#10a-#10g)
# Start read-only gen_cem.ts --check and scroll_contract.test.ts early so Node
# overlaps #10-#14 Python scans; #10h still owns invalid-NODE_BIN findings,
# missing-node warnings, and finding order.
_early_cem_future = None
_early_scroll_future = None
_early_cem_node: str | None = None
_early_cem_script = ui_dir / "scripts" / "gen_cem.ts"
_early_scroll_script = ui_dir / "tests" / "scroll_contract.test.ts"
if (
    (ui_dir / "theme" / "tokens.css").is_file()
    and (ui_dir / "components").is_dir()
    and any((ui_dir / "components").glob("*.css"))
    and (_early_cem_script.is_file() or _early_scroll_script.is_file())
):
    _exp_node = os.environ.get("NODE_BIN")
    if _exp_node is not None and _exp_node != "":
        _exp_node_p = Path(_exp_node)
        if _exp_node_p.is_file() and os.access(_exp_node_p, os.X_OK):
            _early_cem_node = _exp_node
    else:
        _early_cem_node = shutil.which("node")
    if _early_cem_node and _early_cem_script.is_file():
        _early_cem_future = _bg_pool.submit(
            subprocess.run,
            [
                _early_cem_node,
                "--experimental-strip-types",
                "--no-warnings",
                str(_early_cem_script),
                "--check",
                "--root",
                str(root),
            ],
            capture_output=True,
            text=True,
        )
    if _early_cem_node and _early_scroll_script.is_file():
        _early_scroll_future = _bg_pool.submit(
            subprocess.run,
            [
                _early_cem_node,
                "--experimental-strip-types",
                "--no-warnings",
                str(_early_scroll_script),
            ],
            cwd=str(root),
            env={**os.environ, "IMP_SCROLL_CONTRACT_ROOT": str(root)},
            capture_output=True,
            text=True,
        )

fe_roots = [ui_dir] + ([agent_dir / "ui"] if (agent_dir / "ui").is_dir() else []) + (sorted(plugins_dir.glob("*/ui")) if plugins_dir.is_dir() else [])
_fe_js_entries: list[tuple[Path, str]] = []
for fe_root in fe_roots:
    if not fe_root.is_dir():
        continue
    for js_file in sorted(p for p in fe_root.rglob("*") if p.suffix in (".js", ".mjs", ".cjs", ".jsx") and p.is_file()):
        rel = js_file.relative_to(root).as_posix()
        if any(seg in rel.split("/") for seg in ("node_modules", "target")):
            continue
        if rel == "clients/web/tools/build_ui.mjs":
            continue
        _fe_js_entries.append((js_file, rel))
_mobile_guard_fe_files = [
    (_mp, _mrel)
    for _mp, _mrel in walk_files(_mobile_guard_tops, (".ts", ".tsx", ".js", ".mjs", ".cjs", ".css"))
    if "/dist/" not in f"/{_mrel}"
]
_ui_src_rs_files = sorted((ui_dir / "src").glob("*.rs"))
_prefetch_bytes(
    [p for p, rel in _fe_js_entries if p.suffix == ".js" and "/dist/" in f"/{rel}"]
    + [_mp for _mp, _ in _mobile_guard_fe_files]
    + _ui_src_rs_files
)
_TSC_GEN_HDR_RE = re.compile(r"^// Code generated by tsc from ([^\s]+\.ts)\. DO NOT EDIT\.$")
for js_file, rel in _fe_js_entries:
    if js_file.suffix == ".js" and "/dist/" in f"/{rel}":
        _js_txt = js_file.read_text(encoding="utf-8", errors="ignore")
        _nl = _js_txt.find("\n")
        hdr = ((_js_txt if _nl < 0 else _js_txt[:_nl]).splitlines()[:1] or [""])[0]
        if rel == "clients/web/dist/boot.js":
            if hdr != "// Code generated by tsc from clients/web/theme/index.ts (packed by build_frontend.sh). DO NOT EDIT.":
                add_finding("frontend-esm", rel, "clients/web/dist/boot.js missing build_frontend.sh generated header")
            continue
        m_gen = _TSC_GEN_HDR_RE.match(hdr)
        if not m_gen:
            add_finding("frontend-esm", rel, "dist/ JS artifact missing tsc generated header")
        elif not (root / m_gen.group(1)).is_file():
            add_finding("frontend-esm", rel, f"orphaned dist/ JS artifact; missing `{m_gen.group(1)}`")
        continue
    add_finding("frontend-esm", rel, "hand-authored frontend JS/JSX is forbidden; use TypeScript (.ts/.tsx)")

build_fe = root / "clients" / "web" / "scripts" / "build_frontend.sh"
if build_fe.is_file() and (root / "tsconfig.json").is_file() and not skip_build_fe:
    if os.environ.get("TSC_BIN") or shutil.which("tsc"):
        fe_res = subprocess.run(["bash", str(build_fe), "--check", "--root", str(root)], capture_output=True, text=True)
        if fe_res.returncode != 0:
            lines = (fe_res.stderr or fe_res.stdout or "build_frontend.sh --check failed").strip().splitlines()
            add_finding("frontend-esm", "tsconfig.json", lines[-1] if lines else "build_frontend.sh --check failed")

# 10a: zero `: any`, zero `window.__IMP_` or `window.IMP_*`/`window.TMUX_*` in pure core/components/theme and plugins/*/ui
_fe_ts_by_rel: dict[str, list[Path]] = {
    sub: sorted((root / sub).rglob("*.ts"))
    for sub in ("clients/web/core", "clients/web/components", "clients/web/theme", "clients/mobile/src")
    if (root / sub).is_dir()
}
_plugin_ui_ts_all: list[tuple[Path, str]] = [
    (p, p.relative_to(root).as_posix())
    for pui in plugin_ui_dirs
    for p in sorted(pui.rglob("*.ts"))
]
_plugin_ui_ts_prod = [
    (p, rel) for p, rel in _plugin_ui_ts_all if "/dist/" not in f"/{rel}" and "/tests/" not in f"/{rel}"
]
_TS_ANY_RE = re.compile(r":\s*any\b|\bas\s+any\b")
_TS_ANY_WORD_RE = re.compile(r"any\b")
_WIN_CORE_LEGACY_RE = re.compile(r"window\.(?:IMP_|TMUX_)")
_WIN_PLUGIN_LEGACY_RE = re.compile(r"window\.(?:__IMP_|IMP_|TMUX_)")


def _has_ts_any_candidate(txt: str) -> bool:
    if "any" not in txt:
        return False
    for m in _TS_ANY_WORD_RE.finditer(txt):
        j = m.start() - 1
        while j >= 0 and txt[j].isspace():
            j -= 1
        if j >= 0 and (txt[j] == ":" or (txt[j] == "s" and j >= 1 and txt[j - 1] == "a")):
            return True
    return False


for ts_root_rel in ("clients/web/core", "clients/web/components", "clients/web/theme", "clients/mobile/src"):
    for ts_file in _fe_ts_by_rel.get(ts_root_rel, ()):
        txt = ts_file.read_text(encoding="utf-8", errors="ignore")
        has_any = _has_ts_any_candidate(txt)
        check_win = ts_root_rel == "clients/web/core" and (
            "window.__IMP_" in txt or "window.IMP_" in txt or "window.TMUX_" in txt
        )
        if not has_any and not check_win:
            continue
        rel = ts_file.relative_to(root).as_posix()
        for lineno, line in enumerate(txt.splitlines(), 1):
            line_any = has_any and "any" in line
            line_win = check_win and "window." in line
            if not line_any and not line_win:
                continue
            code = strip_line_comment(line)
            if line_any and _TS_ANY_RE.search(code):
                add_finding("frontend-esm", f"{rel}:{lineno}", "forbidden `: any` / `as any` escape in frontend TypeScript")
            if line_win and "window.__IMP_" in code:
                add_finding("frontend-esm", f"{rel}:{lineno}", "forbidden `window.__IMP_` global in ESM core slice")
            if line_win and _WIN_CORE_LEGACY_RE.search(code):
                add_finding("frontend-esm", f"{rel}:{lineno}", "pure core layer must not touch `window.IMP_*` or `window.TMUX_*`")
for ts_file, rel in _plugin_ui_ts_prod:
    txt = ts_file.read_text(encoding="utf-8", errors="ignore")
    has_any = _has_ts_any_candidate(txt)
    check_win = "window.__IMP_" in txt or "window.IMP_" in txt or "window.TMUX_" in txt
    if not has_any and not check_win:
        continue
    for lineno, line in enumerate(txt.splitlines(), 1):
        line_any = has_any and "any" in line
        line_win = check_win and "window." in line
        if not line_any and not line_win:
            continue
        code = strip_line_comment(line)
        if line_any and _TS_ANY_RE.search(code):
            add_finding("frontend-esm", f"{rel}:{lineno}", "forbidden `: any` / `as any` escape in plugin UI TypeScript")
        if line_win and _WIN_PLUGIN_LEGACY_RE.search(code):
            add_finding("frontend-esm", f"{rel}:{lineno}", "plugin UI must not touch legacy `window.__IMP_` / `window.IMP_*` / `window.TMUX_*`")

# 10b: Layer DAG & pure core/components isolation + zero cross-plugin imports in plugins/*/ui
_DAG_FROM_RE = re.compile(r"""from\s+['"]([^'"]+)['"]""")
for sdk_rel in ("clients/web/components", "clients/web/core", "clients/web/theme"):
    is_core_layer = sdk_rel == "clients/web/core"
    for ts_file in _fe_ts_by_rel.get(sdk_rel, ()):
        txt = ts_file.read_text(encoding="utf-8", errors="ignore")
        has_from = "from" in txt and (
            "packages/" in txt or "plugins/" in txt or "agent/ui/" in txt or "widgets/" in txt or "assets/" in txt or "sdk/" in txt
        )
        has_non_core = not is_core_layer and (
            "window.__IMP_" in txt or "window.IMP" in txt or ("fetch(" in txt and "/api/" in txt)
        )
        if not has_from and not has_non_core:
            continue
        rel = ts_file.relative_to(root).as_posix()
        for lineno, line in enumerate(txt.splitlines(), 1):
            if "from" not in line and (is_core_layer or ("window." not in line and "fetch(" not in line)):
                continue
            code = strip_line_comment(line)
            if not is_core_layer:
                if "window.__IMP_" in code:
                    add_finding("frontend-dag", f"{rel}:{lineno}", "pure component/theme layer must not read `window.__IMP_`")
                if "window.IMP" in code and re.search(r"window\.IMP\b", code):
                    add_finding("frontend-dag", f"{rel}:{lineno}", "pure component/theme layer must not read `window.IMP`")
                if "fetch(" in code and re.search(r"""fetch\(\s*['"]/api/""", code):
                    add_finding("frontend-dag", f"{rel}:{lineno}", "pure component/theme layer must not call `/api/` directly")
            if "from" in code and (m_imp := _DAG_FROM_RE.search(code)):
                spec = m_imp.group(1)
                if "packages/" in spec or "plugins/" in spec or "agent/ui/" in spec or "widgets/" in spec or "assets/" in spec or "sdk/" in spec:
                    add_finding("frontend-dag", f"{rel}:{lineno}", f"Layer 2/3 pure core/component/theme must not import `{spec}`")
_TS_CROSS_PLUGIN_RE = re.compile(
    r"""(?:from\s+|^\s*import\s+|import\s*\(\s*|require\s*\(\s*|@import\s+(?:url\(\s*)?)['"]([^'"]+)['"]"""
)
_cross_plugin_ts_count = 0
for ts_file, rel in _plugin_ui_ts_prod:
    txt = ts_file.read_text(encoding="utf-8", errors="ignore")
    if "plugins/" not in txt and "packages/" not in txt and "agent/ui/" not in txt and not (".." in txt and ("/ui/" in txt or "/clients/web/" in txt)):
        continue
    for lineno, line in enumerate(txt.splitlines(), 1):
        code = strip_line_comment(line)
        for m_imp in _TS_CROSS_PLUGIN_RE.finditer(code):
            spec = m_imp.group(1)
            if "plugins/" in spec or "packages/" in spec or "agent/ui/" in spec or (spec.startswith("..") and ("/ui/" in spec or "/clients/web/" in spec)):
                _cross_plugin_ts_count += 1
                add_finding("frontend-dag", f"{rel}:{lineno}", f"plugin UI must not cross-import another plugin (`{spec}`)")
if _cross_plugin_ts_count > _UNBUNDLING_RATCHETS["oss_cross_plugin_ts_imports"]:
    add_finding(
        "boundary-cross-plugin-ts-ratchet",
        "packages/*/ui",
        f"cross-plugin TS imports ({_cross_plugin_ts_count}) exceeds W0 monotonic ceiling ({_UNBUNDLING_RATCHETS['oss_cross_plugin_ts_imports']})",
    )

# @doctor-section:ui-end

# 10b-mobile: clients/mobile/ sits outside the Cargo workspace; core/, imp/, packages/, and clients/web/ must never import from it.
_MOBILE_JS_IMPORT_RE = re.compile(
    r"""(?:from\s+|import\s+|import\s*\(\s*|require\s*\(\s*|@import\s+(?:url\(\s*)?)['"]([^'"]+)['"]"""
)
_MOBILE_SPEC_RE = re.compile(r"^(?:(?:\.\./)+(?:clients/)?mobile(?:/|$)|(?:clients/)?mobile/|@imp/mobile(?:/|$)|@capacitor/)")
_MOBILE_RS_IMPORT_RE = re.compile(
    r"""\b(?:use|extern\s+crate)\s+impromptu_mobile\b"""
    r"""|\binclude(?:_str|_bytes)?!\s*\(\s*["'](?:\.\./)+(?:clients/)?mobile/"""
    r"""|#\[\s*path\s*=\s*["'](?:\.\./)+(?:clients/)?mobile/"""
)
_MOBILE_TOML_DEP_RE = re.compile(
    r"""\bimpromptu_mobile\b|path\s*=\s*["'](?:\.\./)*(?:clients/)?mobile(?:/|["'])"""
)
_MOBILE_BUILD_DEP_RE = re.compile(r"""impromptu/(?:clients/)?mobile[:/]|["'](?:\.\./)+(?:clients/)?mobile/""")
for _mp, _mrel in _mobile_guard_fe_files:
    _mtxt = _mp.read_text(encoding="utf-8", errors="ignore")
    if "mobile" not in _mtxt and "@capacitor/" not in _mtxt:
        continue
    for _mln, _mline in enumerate(_mtxt.splitlines(), 1):
        if "mobile" not in _mline and "@capacitor/" not in _mline:
            continue
        _mcode = strip_line_comment(_mline)
        for _mm in _MOBILE_JS_IMPORT_RE.finditer(_mcode):
            _mspec = _mm.group(1)
            if _MOBILE_SPEC_RE.search(_mspec):
                add_finding("mobile-boundary", f"{_mrel}:{_mln}", f"core/imp/packages/ui must not import from clients/mobile/ (`{_mspec}`)")
if not ui_only:
    for _mp, _mrel in walk_files(_scoped_tops(_mobile_guard_tops), (".rs", ".toml")):
        _mtxt = _mp.read_text(encoding="utf-8", errors="ignore")
        if "mobile" not in _mtxt:
            continue
        _mrx = _MOBILE_RS_IMPORT_RE if _mrel.endswith(".rs") else _MOBILE_TOML_DEP_RE
        for _mln, _mline in enumerate(_mtxt.splitlines(), 1):
            _mcode = strip_line_comment(_mline) if _mrel.endswith(".rs") else _mline.split("#", 1)[0]
            if _mrx.search(_mcode):
                add_finding("mobile-boundary", f"{_mrel}:{_mln}", "core/imp/packages/ui must not import or depend on clients/mobile/")
    for _mtop in _scoped_tops(_mobile_guard_tops):
        if not _mtop.is_dir():
            continue
        for _mbf in sorted(_mtop.rglob("BUILD")):
            if any(part in ("target", "node_modules", ".git") for part in _mbf.parts):
                continue
            _mbtxt = _mbf.read_text(encoding="utf-8", errors="ignore")
            if "mobile" in _mbtxt and _MOBILE_BUILD_DEP_RE.search(_mbtxt):
                add_finding("mobile-boundary", _mbf.relative_to(root).as_posix(), "core/imp/packages/ui BUILD must not depend on clients/mobile/")
    _root_cargo_p = root / "Cargo.toml"
    if _root_cargo_p.is_file() and re.search(r'(?m)^\s*"(?:clients/)?mobile(?:/[^"]*)?",?\s*$', _root_cargo_p.read_text(encoding="utf-8", errors="ignore")):
        add_finding("mobile-boundary", "Cargo.toml", "clients/mobile/ must remain outside the Cargo workspace")

# 10b-push-relay: clients/mobile/push-relay/ is a standalone Cargo workspace outside root Cargo.toml;
# core/, imp/, packages/, and clients/web/ must never import it, and it must not depend on them.
_PUSH_RELAY_SPEC_RE = re.compile(r"^(?:(?:\.\./)+(?:clients/)?mobile/push-relay(?:/|$)|(?:clients/)?mobile/push-relay/|@imp/push-relay(?:/|$))")
_PUSH_RELAY_RS_IMPORT_RE = re.compile(
    r"""\b(?:use|extern\s+crate)\s+impromptu_push_relay\b"""
    r"""|\bimpromptu_push_relay::"""
    r"""|\binclude(?:_str|_bytes)?!\s*\(\s*["'](?:\.\./)+(?:clients/)?mobile/push-relay/"""
    r"""|#\[\s*path\s*=\s*["'](?:\.\./)+(?:clients/)?mobile/push-relay/"""
)
_PUSH_RELAY_TOML_DEP_RE = re.compile(
    r"""\bimpromptu_push_relay\b|path\s*=\s*["'](?:\.\./)*(?:clients/)?mobile/push-relay(?:/|["'])"""
)
_PUSH_RELAY_BUILD_DEP_RE = re.compile(r"""impromptu/(?:clients/)?mobile/push-relay[:/"']|["'](?:\.\./)+(?:clients/)?mobile/push-relay/""")
_PUSH_RELAY_REV_BUILD_RE = re.compile(
    r"""impromptu/(?:(?:core|imp|state|agent|packages|plugins|clients/web|ui|tools/eval|eval)[:/"']|(?:clients/)?mobile(?:[:"']|/(?!push-relay[:/"'])))"""
)
_PUSH_RELAY_REV_BUILD_REL_RE = re.compile(r"""["']((?:\.\./)+[^"']+)["']""")
_PUSH_RELAY_REV_RS_RE = re.compile(
    r"""\binclude(?:_str|_bytes)?!\s*\(\s*["']((?:\.\./)+[^"']+)["']"""
    r"""|#\[\s*path\s*=\s*["']((?:\.\./)+[^"']+)["']"""
)
_PUSH_RELAY_NORM = Path(os.path.normpath(push_relay_dir))


def _escapes_push_relay(base_dir: Path, rel_spec: str) -> bool:
    _norm = Path(os.path.normpath(base_dir / rel_spec))
    return _norm != _PUSH_RELAY_NORM and _PUSH_RELAY_NORM not in _norm.parents
_AUDITED_PUSH_RELAY_CRATES = frozenset({
    "async-trait", "axum", "base64", "bytes", "chacha20poly1305", "clap", "hex",
    "hmac", "http-body-util", "hyper", "hyper-util", "ipnet", "p256", "rand_core",
    "reqwest", "rsa", "serde", "serde_json", "sha2", "subtle", "tempfile",
    "tokio", "tower", "url", "zeroize",
})
for _mp, _mrel in _mobile_guard_fe_files:
    _mtxt = _mp.read_text(encoding="utf-8", errors="ignore")
    if "push-relay" not in _mtxt:
        continue
    for _mln, _mline in enumerate(_mtxt.splitlines(), 1):
        if "push-relay" not in _mline:
            continue
        _mcode = strip_line_comment(_mline)
        for _mm in _MOBILE_JS_IMPORT_RE.finditer(_mcode):
            _mspec = _mm.group(1)
            if _PUSH_RELAY_SPEC_RE.search(_mspec):
                add_finding("push-relay-boundary", f"{_mrel}:{_mln}", f"core/imp/packages/ui must not import from clients/mobile/push-relay/ (`{_mspec}`)")
if not ui_only:
    for _mp, _mrel in walk_files(_scoped_tops(_mobile_guard_tops), (".rs", ".toml")):
        _mtxt = _mp.read_text(encoding="utf-8", errors="ignore")
        if "push-relay" not in _mtxt and "push_relay" not in _mtxt:
            continue
        _mrx = _PUSH_RELAY_RS_IMPORT_RE if _mrel.endswith(".rs") else _PUSH_RELAY_TOML_DEP_RE
        for _mln, _mline in enumerate(_mtxt.splitlines(), 1):
            _mcode = strip_line_comment(_mline) if _mrel.endswith(".rs") else _mline.split("#", 1)[0]
            if _mrx.search(_mcode):
                add_finding("push-relay-boundary", f"{_mrel}:{_mln}", "core/imp/packages/ui must not import or depend on clients/mobile/push-relay/")
    for _mtop in _scoped_tops(_mobile_guard_tops):
        if not _mtop.is_dir():
            continue
        for _mbf in sorted(_mtop.rglob("BUILD")):
            if any(part in ("target", "node_modules", ".git") for part in _mbf.parts):
                continue
            _mbtxt = _mbf.read_text(encoding="utf-8", errors="ignore")
            if "push-relay" in _mbtxt and _PUSH_RELAY_BUILD_DEP_RE.search(_mbtxt):
                add_finding("push-relay-boundary", _mbf.relative_to(root).as_posix(), "core/imp/packages/ui BUILD must not depend on clients/mobile/push-relay/")
    _root_cargo_p = root / "Cargo.toml"
    if _root_cargo_p.is_file():
        _rc_txt = _root_cargo_p.read_text(encoding="utf-8", errors="ignore")
        _rc_has_pr = bool(_PUSH_RELAY_TOML_DEP_RE.search(_rc_txt))
        if tomllib is not None:
            try:
                _rc_ws = tomllib.loads(_rc_txt).get("workspace", {})
            except Exception:
                _rc_ws = {}
            if isinstance(_rc_ws, dict):
                for _mkey in ("members", "default-members"):
                    _mlist = _rc_ws.get(_mkey, [])
                    if isinstance(_mlist, list):
                        for _ment in _mlist:
                            if isinstance(_ment, str):
                                _mn = _ment.strip().strip("/")
                                if _mn == "clients/mobile/push-relay" or _mn.startswith("clients/mobile/push-relay/"):
                                    _rc_has_pr = True
                                elif any(
                                    _g.relative_to(root).parts[:3] == ("clients", "mobile", "push-relay")
                                    for _g in root.glob(_ment)
                                ):
                                    _rc_has_pr = True
        elif re.search(r'"(?:clients/)?mobile/push-relay(?:/[^"]*)?"', _rc_txt):
            _rc_has_pr = True
        if _rc_has_pr:
            add_finding("push-relay-boundary", "Cargo.toml", "clients/mobile/push-relay/ must remain outside the root Cargo workspace")
    _pr_cargo = push_relay_dir / "Cargo.toml"
    if _pr_cargo.is_file() and tomllib is not None:
        try:
            _pr_data = tomllib.loads(_pr_cargo.read_text(encoding="utf-8"))
        except Exception as exc:
            add_finding("push-relay-boundary", "clients/mobile/push-relay/Cargo.toml", f"failed to parse Cargo.toml: {exc}")
            _pr_data = None
        if isinstance(_pr_data, dict):
            _pr_ws = _pr_data.get("workspace")
            if not isinstance(_pr_ws, dict):
                add_finding("push-relay-boundary", "clients/mobile/push-relay/Cargo.toml", "clients/mobile/push-relay/Cargo.toml must declare a standalone [workspace] table")
            else:
                _pr_ws_deps = _pr_ws.get("dependencies", {})
                if isinstance(_pr_ws_deps, dict):
                    for _dk, _dv in sorted(_pr_ws_deps.items()):
                        _pkg = _dk
                        if isinstance(_dv, dict):
                            if "path" in _dv:
                                add_finding("push-relay-boundary", "clients/mobile/push-relay/Cargo.toml", f"standalone push-relay must not use path dependency `{_dk}`")
                            if "git" in _dv:
                                add_finding("push-relay-boundary", "clients/mobile/push-relay/Cargo.toml", f"push-relay dependency `{_dk}` must not use a `git` source")
                            if _dv.get("version") == "*":
                                add_finding("push-relay-boundary", "clients/mobile/push-relay/Cargo.toml", f"push-relay dependency `{_dk}` must not use wildcard version `*`")
                            if isinstance(_dv.get("package"), str) and _dv["package"]:
                                _pkg = _dv["package"]
                        elif isinstance(_dv, str) and _dv.strip() == "*":
                            add_finding("push-relay-boundary", "clients/mobile/push-relay/Cargo.toml", f"push-relay dependency `{_dk}` must not use wildcard version `*`")
                        if _pkg not in _AUDITED_PUSH_RELAY_CRATES:
                            add_finding("push-relay-boundary", "clients/mobile/push-relay/Cargo.toml", f"unaudited push-relay dependency `{_pkg}`")
            _pr_dep_containers: list[tuple[str, dict]] = [("", _pr_data)]
            _pr_targets = _pr_data.get("target")
            if isinstance(_pr_targets, dict):
                for _tname, _ttbl in sorted(_pr_targets.items()):
                    if isinstance(_ttbl, dict):
                        _pr_dep_containers.append((f"target.{_tname}.", _ttbl))
            for _prefix, _cont in _pr_dep_containers:
                for _sec in ("dependencies", "build-dependencies", "dev-dependencies"):
                    _stbl = _cont.get(_sec)
                    if isinstance(_stbl, dict):
                        for _dk, _dv in sorted(_stbl.items()):
                            if isinstance(_dv, dict) and "path" in _dv:
                                add_finding("push-relay-boundary", "clients/mobile/push-relay/Cargo.toml", f"standalone push-relay must not use path dependency `{_dk}` in [{_prefix}{_sec}]")
    if push_relay_dir.is_dir():
        for _pr_bf in sorted(push_relay_dir.rglob("BUILD")):
            if any(part in ("target", "node_modules", ".git") for part in _pr_bf.parts):
                continue
            _pr_btxt = _pr_bf.read_text(encoding="utf-8", errors="ignore")
            if _PUSH_RELAY_REV_BUILD_RE.search(_pr_btxt) or any(
                _escapes_push_relay(_pr_bf.parent, _rm.group(1))
                for _rm in _PUSH_RELAY_REV_BUILD_REL_RE.finditer(_pr_btxt)
            ):
                add_finding("push-relay-boundary", _pr_bf.relative_to(root).as_posix(), "clients/mobile/push-relay/ BUILD must not depend on core/imp/packages/ui/tools/eval/mobile")
        for _pr_rs, _pr_rel in walk_files((push_relay_dir,), (".rs",)):
            _pr_txt = _pr_rs.read_text(encoding="utf-8", errors="ignore")
            if "../" not in _pr_txt:
                continue
            for _pln, _pline in enumerate(_pr_txt.splitlines(), 1):
                if any(
                    _escapes_push_relay(_pr_rs.parent, _rm.group(1) or _rm.group(2))
                    for _rm in _PUSH_RELAY_REV_RS_RE.finditer(strip_line_comment(_pline))
                ):
                    add_finding("push-relay-boundary", f"{_pr_rel}:{_pln}", "clients/mobile/push-relay/ must not include files outside clients/mobile/push-relay/")

# @doctor-section:ui-begin
# 10d: token-and-primitive-purity (zero rogue tablists, zero !important, zero raw #hex in ESM slices + plugins/*/ui + clients/mobile/src)
TABLIST_ALLOW_FILES = frozenset({"clients/web/components/tabs.ts"})
# Also forbid raw native <select>/<option>/<optgroup> outside clients/web/components/select.ts.
SELECT_ALLOW_FILES = frozenset({"clients/web/components/select.ts"})
_RAW_SELECT_TS_RE = re.compile(
    r"""\bcreateElement\s*\(\s*['"`](?:select|option|optgroup)['"`]"""
    r"""|\bcreateElementNS\s*\([^,)]*,\s*['"`](?:select|option|optgroup)['"`]"""
    r"""|\b(?:el|makeEl|mk|h)\s*\(\s*(?:[^,()]+,\s*)?['"`](?:select|option|optgroup)['"`]"""
    r"""|\bnew\s+Option\s*\("""
    r"""|(?<![A-Za-z0-9_$])<(?:select|option|optgroup)(?=[\s/>])"""
    r"""|(?-i:<(?:select|option|optgroup)(?=[\s/>]))""",
    re.I,
)
_RAW_SELECT_HTML_RE = re.compile(r"<(?:select|option|optgroup)(?=[\s/>])", re.I)
_RAW_SELECT_STRIP_RE = re.compile(
    r"""//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`""",
    re.S,
)
_RAW_SELECT_TAGS = ("select", "option", "optgroup")
_RAW_SELECT_NEW_OPT_RE = re.compile(r"new\s+option\s*\(")
_RAW_SELECT_OPT_RAW_RE = re.compile(r"option\s*[(/]")
_RAW_SELECT_CLOSE_RE = re.compile(r"\*/")
_TABLIST_ROLE_RE = re.compile(r"""role\s*[:=]\s*['"]tablist['"]""")
_RAW_HEX_COLOR_RE = re.compile(r"#[0-9a-fA-F]{3,8}\b")


_RAW_SELECT_CALLERS = ("createelement", "makeel", "el", "mk", "h")


def _has_raw_select_candidate(fold: str, *, allow_comment_slash: bool) -> bool:
    n = len(fold)
    for tag in _RAW_SELECT_TAGS:
        if tag not in fold:
            continue
        tlen = len(tag) + 1
        for q in ("'", '"', "`"):
            needle = q + tag
            pos = fold.find(needle)
            while pos != -1:
                end = pos + tlen
                if end < n and fold[end] in "'\"`":
                    if allow_comment_slash:
                        return True
                    j = pos - 1
                    while j >= 0 and fold[j].isspace():
                        j -= 1
                    if j >= 0 and fold[j] in "(,":
                        if fold[j] == "," and "createelementns" in fold:
                            return True
                        lp = j if fold[j] == "(" else fold.rfind("(", 0, j)
                        if lp > 0:
                            k = lp - 1
                            while k >= 0 and fold[k].isspace():
                                k -= 1
                            if k >= 0:
                                for fn in _RAW_SELECT_CALLERS:
                                    if fold.endswith(fn, 0, k + 1):
                                        bi = k - len(fn)
                                        if (
                                            bi < 0
                                            or not fold[bi].isascii()
                                            or not (fold[bi].isalnum() or fold[bi] == "_")
                                        ):
                                            return True
                pos = fold.find(needle, pos + 1)
        lt_needle = "<" + tag
        pos = fold.find(lt_needle)
        while pos != -1:
            end = pos + tlen
            if end < n and (fold[end].isspace() or fold[end] in "/>"):
                return True
            pos = fold.find(lt_needle, pos + 1)
    if "option" in fold and "new" in fold:
        if allow_comment_slash:
            for m in _RAW_SELECT_OPT_RAW_RE.finditer(fold):
                ms = m.start()
                if ms > 0 and (fold[ms - 1].isspace() or fold[ms - 1] == "/"):
                    return True
        elif _RAW_SELECT_NEW_OPT_RE.search(fold):
            return True
    return False


_plugin_ui_ts_posix_prod = [
    p for p, _ in _plugin_ui_ts_all if "/dist/" not in p.as_posix() and "/tests/" not in p.as_posix()
]
for ts_file in sorted(
    [p for sub in ("clients/web/core", "clients/web/components", "clients/mobile/src") for p in _fe_ts_by_rel.get(sub, ())]
    + _plugin_ui_ts_posix_prod
):
    rel = ts_file.relative_to(root).as_posix()
    txt = ts_file.read_text(encoding="utf-8", errors="ignore")
    has_tab = rel not in TABLIST_ALLOW_FILES and "tablist" in txt
    has_imp = "!important" in txt
    has_hex = "#" in txt and _RAW_HEX_COLOR_RE.search(txt) is not None
    if has_tab or has_imp or has_hex:
        for lineno, line in enumerate(txt.splitlines(), 1):
            if "tablist" not in line and "!important" not in line and "#" not in line:
                continue
            code = strip_line_comment(line)
            if has_tab and "tablist" in code and _TABLIST_ROLE_RE.search(code):
                add_finding("token-and-primitive-purity", f"{rel}:{lineno}", "rogue `role=\"tablist\"` outside clients/web/components/tabs.ts")
            if has_imp and "!important" in code:
                add_finding("token-and-primitive-purity", f"{rel}:{lineno}", "forbidden `!important` in ESM UI source")
            if has_hex and "#" in code and _RAW_HEX_COLOR_RE.search(code):
                add_finding("token-and-primitive-purity", f"{rel}:{lineno}", "raw `#hex` color forbidden in ESM UI source; use `--imp-*` tokens")
    if rel not in SELECT_ALLOW_FILES and "/dist/" not in f"/{rel}" and "/tests/" not in f"/{rel}":
        may_glue = "*/" in txt and any(
            m.end() < len(txt) and (txt[m.end()].isalnum() or txt[m.end()] in "'\"`")
            for m in _RAW_SELECT_CLOSE_RE.finditer(txt)
        )
        if not may_glue:
            txt_fold = txt.lower() if txt.isascii() else txt.casefold()
            if not _has_raw_select_candidate(txt_fold, allow_comment_slash=True):
                continue
        txt_nc = _RAW_SELECT_STRIP_RE.sub(
            lambda m: ("\n" * m.group(0).count("\n")) if m.group(0).startswith("/") else m.group(0),
            txt,
        )
        txt_nc_fold = txt_nc.lower() if txt_nc.isascii() else txt_nc.casefold()
        if _has_raw_select_candidate(txt_nc_fold, allow_comment_slash=False):
            for ms in _RAW_SELECT_TS_RE.finditer(txt_nc):
                lineno = txt_nc.count("\n", 0, ms.start()) + 1
                add_finding(
                    "token-and-primitive-purity",
                    f"{rel}:{lineno}",
                    "raw native `<select>`/`<option>`/`<optgroup>` forbidden outside clients/web/components/select.ts; use `<imp-select>`",
                )
for html_file in sorted(
    [p for sub in ("clients/web/core", "clients/web/components") if (root / sub).is_dir() for p in (root / sub).rglob("*.html")]
    + [p for pui in plugin_ui_dirs for p in pui.rglob("*.html")]
):
    rel = html_file.relative_to(root).as_posix()
    if "/dist/" in f"/{rel}" or "/tests/" in f"/{rel}":
        continue
    html_nc = re.sub(
        r"<!--.*?-->",
        lambda m: "\n" * m.group(0).count("\n"),
        html_file.read_text(encoding="utf-8", errors="ignore"),
        flags=re.S,
    )
    for ms in _RAW_SELECT_HTML_RE.finditer(html_nc):
        lineno = html_nc.count("\n", 0, ms.start()) + 1
        add_finding(
            "token-and-primitive-purity",
            f"{rel}:{lineno}",
            "raw native `<select>`/`<option>`/`<optgroup>` forbidden outside clients/web/components/select.ts; use `<imp-select>`",
        )

# 10d-motion: 120Hz compositor-only CSS contract across v2 theme, components, gallery & plugins
_COMPOSITED_MOTION_PROPS = frozenset({
    "transform", "opacity", "clip-path", "filter", "translate", "scale", "rotate",
    "overlay", "display", "visibility", "none", "initial", "inherit", "unset", "revert", "revert-layer",
})
_MOTION_KEYWORDS = frozenset({
    "ease", "ease-in", "ease-out", "ease-in-out", "linear", "step-start", "step-end",
    "allow-discrete", "normal", "var", "cubic-bezier", "steps", "calc", "max", "min", "clamp",
})
_v2_motion_css = sorted(
    list((ui_dir / "theme").glob("*.css"))
    + list((ui_dir / "theme" / "themes").glob("*.css"))
    + list((ui_dir / "components").glob("*.css"))
    + list((ui_dir / "gallery").glob("*.css"))
    + list((agent_dir / "ui").glob("*.css"))
    + list((root / "packages").glob("*/ui/*.css"))
    + (list((mobile_dir / "src").rglob("*.css")) if (mobile_dir / "src").is_dir() else [])
)
def _strip_css_parens(src: str) -> str:
    buf, depth = [], 0
    for ch in src:
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth = max(0, depth - 1)
        elif depth == 0:
            buf.append(ch)
    return "".join(buf)

def _split_css_commas(src: str) -> list[str]:
    parts, buf, depth = [], [], 0
    for ch in src:
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth = max(0, depth - 1)
        if ch == "," and depth == 0:
            parts.append("".join(buf))
            buf = []
        else:
            buf.append(ch)
    parts.append("".join(buf))
    return parts

for css_path in _v2_motion_css:
    rel_css = css_path.relative_to(root).as_posix()
    if not css_path.is_file():
        continue
    css_nc = re.sub(
        r"/\*.*?\*/|\"(?:\\.|[^\"\\])*\"|'(?:\\.|[^'\\])*'",
        lambda m: "\n" * m.group(0).count("\n") if m.group(0).startswith("/*") else '""',
        css_path.read_text(encoding="utf-8", errors="ignore"),
        flags=re.S,
    )
    for mt in re.finditer(r"(?<![-\w])(transition(?:-property)?)\s*:\s*([^;{}]+)", css_nc):
        kind, val = mt.group(1), mt.group(2).strip()
        lineno = css_nc.count("\n", 0, mt.start()) + 1
        for clause in _split_css_commas(val):
            toks = [
                t for t in re.findall(r"(?<![0-9.\w-])(?:--[\w-]+|[A-Za-z][\w-]*)", _strip_css_parens(clause))
                if t.lower() not in _MOTION_KEYWORDS
            ]
            if kind == "transition" and not toks and clause.strip():
                add_finding(
                    "token-and-primitive-purity",
                    f"{rel_css}:{lineno}",
                    "implicit `transition: all` (missing explicit property) breaks 120Hz budget; name transform/opacity explicitly",
                )
                continue
            props = toks if kind == "transition-property" else toks[:1]
            for prop in props:
                pl = prop.lower()
                if kind == "transition-property" and pl == "none":
                    add_finding(
                        "token-and-primitive-purity",
                        f"{rel_css}:{lineno}",
                        "dead `transition-property: none`; remove the unused transition declaration",
                    )
                elif pl not in _COMPOSITED_MOTION_PROPS:
                    add_finding(
                        "token-and-primitive-purity",
                        f"{rel_css}:{lineno}",
                        f"non-composited `{kind}: {prop}` breaks 120Hz budget; animate only transform/opacity/clip-path/filter",
                    )
    for mk in re.finditer(r"@keyframes\s+([\w-]+)\s*\{((?:[^{}]|\{[^{}]*\})*)\}", css_nc):
        kf_name, kf_body = mk.group(1), mk.group(2)
        lineno = css_nc.count("\n", 0, mk.start()) + 1
        for mp in re.finditer(r"\{([^{}]*)\}", kf_body):
            for decl in mp.group(1).split(";"):
                if ":" not in decl:
                    continue
                kp = decl.split(":", 1)[0].strip().lower()
                if kp and kp not in _COMPOSITED_MOTION_PROPS:
                    add_finding(
                        "token-and-primitive-purity",
                        f"{rel_css}:{lineno}",
                        f"`@keyframes {kf_name}` animates non-composited property `{kp}` (only transform/opacity/clip-path/filter permitted)",
                    )
    if "steps" in css_nc:
        for ms in re.finditer(r"(?<![-\w])steps\s*\(", css_nc):
            lineno = css_nc.count("\n", 0, ms.start()) + 1
            add_finding("token-and-primitive-purity", f"{rel_css}:{lineno}", "quantized `steps()` timing function prohibited in 120Hz v2 CSS")
    if "backdrop-filter" in css_nc:
        for mb in re.finditer(r"(?<![-\w])(?:-webkit-)?backdrop-filter\s*:(?!\s*none\b)", css_nc):
            lineno = css_nc.count("\n", 0, mb.start()) + 1
            add_finding("token-and-primitive-purity", f"{rel_css}:{lineno}", "`backdrop-filter` prohibited in 120Hz v2 CSS (mobile 4x-CPU frame-drop hazard)")
    if "will-change" in css_nc:
        # Locate each will-change declaration directly and slice its enclosing
        # selector to avoid O(selector * body) backtracking on large CSS blocks.
        for mw in re.finditer(r"(?<![-\w])will-change\s*:\s*([^;{}]+)", css_nc):
            w_brace = css_nc.rfind("{", 0, mw.start())
            if w_brace == -1 or css_nc.rfind("}", 0, mw.start()) > w_brace:
                continue
            w_sel_start = max(
                css_nc.rfind("{", 0, w_brace),
                css_nc.rfind("}", 0, w_brace),
                css_nc.rfind(";", 0, w_brace),
            ) + 1
            if w_sel_start == w_brace:
                continue
            w_sel, w_val = css_nc[w_sel_start:w_brace].strip(), mw.group(1).strip().lower()
            if w_val not in ("auto", "initial", "unset", "revert", "revert-layer") and not re.search(
                r"data-(?:animating|dragging|swiping)|data-nav-state=['\"]exiting['\"]", w_sel
            ):
                lineno = css_nc.count("\n", 0, mw.start()) + 1
                add_finding("token-and-primitive-purity", f"{rel_css}:{lineno}", f"permanent unscoped `will-change: {w_val}` wastes GPU memory; scope strictly to transient animation/drag state")
    if "@scope" in css_nc:
        for msc in re.finditer(r"@scope\s*\([^)]*\)(?:\s*to\s*\([^)]*\))?\s*\{", css_nc):
            si, sd = len(css_nc), 1
            for mbr in re.finditer(r"[{}]", css_nc[msc.end():]):
                sd += 1 if mbr.group(0) == "{" else -1
                if sd == 0:
                    si = msc.end() + mbr.end()
                    break
            sc_body, sc_base = css_nc[msc.end():si - 1], css_nc.count("\n", 0, msc.end()) + 1
            if ":root" not in sc_body and "html" not in sc_body:
                continue
            for mrs in re.finditer(r"(?:^|(?<=[{};]))([^{};]+)\{", sc_body):
                sg = mrs.group(1).strip()
                if sg.startswith("@") or (":root" not in sg and "html" not in sg):
                    continue
                for sel in _split_css_commas(sg):
                    s = sel.strip()
                    if re.search(r"(?:^|[\s>+~])(?::root|html)(?![-\w])", s) and ":scope" not in s and "&" not in s:
                        lineno = sc_base + sc_body.count("\n", 0, mrs.start())
                        add_finding("token-and-primitive-purity", f"{rel_css}:{lineno}", f"dead `@scope` ancestor selector `{s}` (missing `:scope` or `&`; implicitly becomes `:where(:scope) :root...`)")

# 10d-density: deterministic high-density CSS contract (specs/visual-style.md).
# Monotonic legacy allowlists track out-of-scope/in-flight plugin debt only;
# remove entries as each plugin is compacted and never expand them.
_DENSITY_LEGACY_KICKERS: dict[str, frozenset[str]] = {}
_DENSITY_LEGACY_TINY_FONT: dict[str, frozenset[str]] = {}
_DENSITY_LEGACY_DESKTOP_TOUCH_ROWS: dict[str, frozenset[str]] = {}
_DENSITY_TOUCH_MEDIA_RE = re.compile(r"coarse|max-width|max-inline-size|width\s*<", re.I)
_DENSITY_KICKER_RE = re.compile(r"\.[a-z0-9_-]*(?:eyebrow|kicker)[a-z0-9_-]*", re.I)
_DENSITY_NESTED_CARD_RE = re.compile(
    r"(?:^|[\s>+~])(?:imp-state-card|\.[a-z0-9_-]*-card)(?![a-z0-9_-])[^,]*[\s>]+"
    r"(?:imp-state-card|\.[a-z0-9_-]*-card)(?![a-z0-9_-])",
    re.I,
)
_DENSITY_BADGE_SEL_RE = re.compile(r"(?:^|[\s>+~])(?:imp-badge|\.[a-z0-9_-]*-badge)(?![a-z0-9_-])", re.I)
_DENSITY_ROW_SEL_RE = re.compile(
    r"(?:^|[\s>+~])(?:imp-row|:scope\[data-disclosure\]|\.[a-z0-9_-]*-(?:row|option))(?![a-z0-9_-])",
    re.I,
)
_DENSITY_FONT_RE = re.compile(r"(?<![-\w])font-size\s*:\s*([0-9]*\.?[0-9]+)(px|rem|pt)\b", re.I)
_DENSITY_HEIGHT_DECL_RE = re.compile(r"^\s*(?:min-)?(?:block-size|height)\s*:\s*(.+)$", re.I)
_DENSITY_RAW_LEN_RE = re.compile(r"^([0-9]*\.?[0-9]+)(px|rem)\b", re.I)
_DENSITY_THICK_TRANS_BORDER_RE = re.compile(
    r"(?<![-\w])border(?:-(?:block|inline|top|right|bottom|left)(?:-(?:start|end))?)?\s*:\s*"
    r"([0-9]*\.?[0-9]+)px\s+solid\s+transparent\b",
    re.I,
)
_DENSITY_QUICK_RE = re.compile(
    r"eyebrow|kicker|data-density|-card|imp-state-card|badge|--imp-touch-min|font-size|padding-box",
    re.I,
)


def _iter_css_rules_linear(src: str) -> list[tuple[str, str, int, tuple[str, ...]]]:
    """Extracts (selector, direct_decls, line, ancestor_headers) in O(n)."""
    stack: list[tuple[str, int]] = []
    decls_stack: list[list[str]] = []
    out: list[tuple[str, str, int, tuple[str, ...]]] = []
    pos = 0
    line = 1
    for m in re.finditer(r"[{}]", src):
        chunk = src[pos : m.start()]
        chunk_nl = chunk.count("\n")
        if m.group(0) == "{":
            semi = chunk.rfind(";")
            if semi != -1 and decls_stack:
                decls_stack[-1].append(chunk[: semi + 1])
                hdr_raw = chunk[semi + 1 :]
            else:
                hdr_raw = chunk
            hdr = " ".join(hdr_raw.split())
            hdr_line = line + chunk_nl
            stack.append((hdr, hdr_line))
            decls_stack.append([])
        else:
            if decls_stack:
                decls_stack[-1].append(chunk)
                body = " ".join(decls_stack.pop()).strip()
                hdr, hdr_line = stack.pop()
                if hdr and not hdr.startswith("@") and ":" in body:
                    out.append((hdr, body, hdr_line, tuple(h for h, _ in stack)))
        line += chunk_nl
        pos = m.end()
    return out


for css_path in _v2_motion_css:
    if not css_path.is_file():
        continue
    rel_css = css_path.relative_to(root).as_posix()
    _d_raw = css_path.read_text(encoding="utf-8", errors="ignore")
    if not _DENSITY_QUICK_RE.search(_d_raw):
        continue
    _d_nc = re.sub(r"/\*.*?\*/", lambda m: "\n" * m.group(0).count("\n"), _d_raw, flags=re.S)
    _d_nc_safe = re.sub(
        r"\"(?:\\.|[^\"\\])*\"|'(?:\\.|[^'\\])*'",
        lambda m: m.group(0).replace("{", " ").replace("}", " ").replace(";", " "),
        _d_nc,
        flags=re.S,
    )
    _allow_kick = _DENSITY_LEGACY_KICKERS.get(rel_css, frozenset())
    _allow_font = _DENSITY_LEGACY_TINY_FONT.get(rel_css, frozenset())
    _allow_row = _DENSITY_LEGACY_DESKTOP_TOUCH_ROWS.get(rel_css, frozenset())
    for _sel, _body, _ln, _anc in _iter_css_rules_linear(_d_nc_safe):
        if "[data-density" in _sel:
            add_finding(
                "ui-density-budget",
                f"{rel_css}:{_ln}",
                f"stale `[data-density]` selector `{_sel}`; scale via numeric `--imp-density` (clients/web/theme/tokens.css)",
            )
        for _mk in _DENSITY_KICKER_RE.finditer(_sel):
            _kcls = _mk.group(0)
            if _kcls not in _allow_kick:
                add_finding(
                    "ui-density-budget",
                    f"{rel_css}:{_ln}",
                    f"decorative kicker/eyebrow selector `{_kcls}` is banned; place metadata inline",
                )
        _parts = [p.strip() for p in _split_css_commas(_sel) if p.strip()]
        for _part in _parts:
            if _DENSITY_NESTED_CARD_RE.search(_part):
                add_finding(
                    "ui-density-budget",
                    f"{rel_css}:{_ln}",
                    f"nested card selector `{_part}` is banned; use 1px hairline rows instead",
                )
        if "font-size" in _body and _sel not in _allow_font:
            for _mf in _DENSITY_FONT_RE.finditer(_body):
                _fv, _fu = float(_mf.group(1)), _mf.group(2).lower()
                _fpx = _fv if _fu == "px" else (_fv * 16.0 if _fu == "rem" else _fv * 4.0 / 3.0)
                if 0 < _fpx < 11.0:
                    add_finding(
                        "ui-density-budget",
                        f"{rel_css}:{_ln}",
                        f"raw `{_mf.group(0)}` ({_fpx:.2f}px) is below the 11px `--imp-fs-2xs` floor",
                    )
        _in_touch = rel_css.startswith("clients/mobile/") or any(_DENSITY_TOUCH_MEDIA_RE.search(a) for a in _anc)
        if "badge" in _sel or "--imp-touch-min" in _body:
            _decls = [d.strip() for d in _body.split(";") if d.strip()]
            for _part in _parts:
                if (
                    _DENSITY_BADGE_SEL_RE.search(_part)
                    and not re.search(r"btn|button|link|::", _part, re.I)
                ):
                    for _d in _decls:
                        _mh = _DENSITY_HEIGHT_DECL_RE.match(_d)
                        if not _mh:
                            continue
                        _hv = _mh.group(1).strip()
                        _ml = _DENSITY_RAW_LEN_RE.match(_hv)
                        _hpx = (
                            float(_ml.group(1)) * (16.0 if _ml.group(2).lower() == "rem" else 1.0)
                            if _ml
                            else 0.0
                        )
                        if "--imp-touch-min" in _hv or _hpx > 24.0:
                            add_finding(
                                "ui-density-budget",
                                f"{rel_css}:{_ln}",
                                f"read-only badge `{_part}` sets `{_d}` (keep badges 20-24px, never `--imp-touch-min`)",
                            )
                if (
                    not _in_touch
                    and "--imp-touch-min" in _body
                    and _part not in _allow_row
                    and _DENSITY_ROW_SEL_RE.search(_part)
                    and not re.search(r"::|max-block-size", _part, re.I)
                ):
                    _tail = re.split(r"[\s>+~]+", _part)[-1]
                    if _DENSITY_ROW_SEL_RE.search(_tail):
                        for _d in _decls:
                            if "--imp-touch-min" in _d and re.match(
                                r"^(?:(?:min-)?(?:block-size|height)|grid-template-rows)\s*:", _d, re.I
                            ):
                                add_finding(
                                    "ui-density-budget",
                                    f"{rel_css}:{_ln}",
                                    f"unconditional desktop `--imp-touch-min` on `{_part}` (`{_d}`); gate inside `@media (any-pointer: coarse)`",
                                )
        if "padding-box" in _body and "background-clip" in _body:
            _in_fc_none = any(re.search(r"forced-colors\s*:\s*none", a, re.I) for a in _anc)
            if not _in_fc_none:
                for _mb in _DENSITY_THICK_TRANS_BORDER_RE.finditer(_body):
                    if float(_mb.group(1)) > 2.0:
                        add_finding(
                            "ui-density-budget",
                            f"{rel_css}:{_ln}",
                            f"transparent-border `padding-box` hit ring `{_mb.group(0)}` must be gated inside `@media (forced-colors: none)`",
                        )

# 10d-scroll: deterministic static CSS scrollability contract (mirrors
# clients/web/tests/scroll_contract.test.ts and catches regressions even without node).
_SCROLL_SKIP_DIRS = frozenset({"dist", "tests", "__tests__", "gallery", "node_modules", "target"})
_SCROLL_Y_RE = re.compile(r"(?:^|[;\s])overflow(?:-y|-block)\s*:\s*(?:auto|scroll)\b", re.I)
_SCROLL_X_RE = re.compile(r"(?:^|[;\s])overflow(?:-x|-inline)\s*:\s*(?:auto|scroll)\b", re.I)
_SCROLL_SHORT_RE = re.compile(r"(?:^|[;\s])overflow\s*:\s*[^;]*\b(?:auto|scroll)\b", re.I)
_SCROLL_SHORT_MIX_RE = re.compile(
    r"(?:^|[;\s])overflow\s*:\s*(?:clip\s+(?:auto|scroll)|(?:auto|scroll)\s+clip)\b", re.I
)
_SCROLL_X_CLIP_RE = re.compile(r"(?:^|[;\s])overflow(?:-x|-inline)\s*:\s*clip\b", re.I)
_SCROLL_Y_CLIP_RE = re.compile(r"(?:^|[;\s])overflow(?:-y|-block)\s*:\s*clip\b", re.I)
_SCROLL_MIN_100_RE = re.compile(r"(?:^|[;\s])min-(?:block-size|height)\s*:\s*100%(?!\w)", re.I)
_SCROLL_MAX_H_RE = re.compile(r"(?:^|[;\s])max-(?:block-size|height)\s*:", re.I)
_SCROLL_OB_Y_CONTAIN_RE = re.compile(r"(?:^|[;\s])overscroll-behavior(?:-y|-block)\s*:\s*contain\b", re.I)
_SCROLL_OB_CONTAIN_RE = re.compile(
    r"(?:^|[;\s])overscroll-behavior\s*:\s*contain(?:\s+contain)?\s*(?:;|$)", re.I
)
_SCROLL_OB_Y_AUTO_RE = re.compile(r"(?:^|[;\s])overscroll-behavior(?:-y|-block)\s*:\s*auto\b", re.I)
_SCROLL_PAN_X_ONLY_RE = re.compile(r"(?:^|[;\s])touch-action\s*:\s*pan-x\s*(?:;|$)", re.I)
_SCROLL_BLANKET_SHRINK_RE = re.compile(r"(?:^|,)\s*:scope\s*>\s*(?:\*|:not\([^)]*\))\s*(?:,|$)")
_scroll_has_v2_theme = (ui_dir / "theme" / "tokens.css").is_file()
_scroll_css_roots = [ui_dir / "components"] + (
    [agent_dir / "ui"] if (agent_dir / "ui").is_dir() else []
) + (
    sorted(plugins_dir.glob("*/ui")) if plugins_dir.is_dir() else []
)
_scroll_css_files: list[Path] = []
for _sr in _scroll_css_roots:
    if not _sr.is_dir():
        continue
    for _cp in sorted(_sr.rglob("*.css")):
        if not _cp.is_file():
            continue
        if any(seg in _SCROLL_SKIP_DIRS for seg in _cp.relative_to(_sr).parts):
            continue
        _scroll_css_files.append(_cp)
for _cp in _scroll_css_files:
    _srel = _cp.relative_to(root).as_posix()
    _sraw = _cp.read_text(encoding="utf-8", errors="ignore")
    _is_plugin_css = _srel.startswith(("packages/", "agent/ui/"))
    _is_overlay_css = _srel in ("clients/web/components/drawer.css", "clients/web/components/sheet.css")
    if (
        "overflow" not in _sraw
        and not (_is_overlay_css and "flex-shrink" in _sraw)
        and not (_scroll_has_v2_theme and _is_plugin_css)
    ):
        continue
    _snc = re.sub(r"/\*.*?\*/", lambda m: "\n" * m.group(0).count("\n"), _sraw, flags=re.S)
    _snc_safe = re.sub(
        r"\"(?:\\.|[^\"\\])*\"|'(?:\\.|[^'\\])*'",
        lambda m: m.group(0).replace("{", " ").replace("}", " ").replace(";", " "),
        _snc,
        flags=re.S,
    )
    if _scroll_has_v2_theme and _is_plugin_css:
        _top_hdrs: list[str] = []
        _si = 0
        while _si < len(_snc_safe):
            _ob = _snc_safe.find("{", _si)
            if _ob < 0:
                break
            _top_hdrs.append(" ".join(_snc_safe[_si:_ob].split()))
            _depth = 1
            _cur = _ob + 1
            while _cur < len(_snc_safe) and _depth > 0:
                _ch = _snc_safe[_cur]
                if _ch == "{":
                    _depth += 1
                elif _ch == "}":
                    _depth -= 1
                _cur += 1
            _si = _cur
        if not _top_hdrs or any(h != "@layer widgets" for h in _top_hdrs):
            add_finding(
                "ui-scroll-contract",
                _srel,
                f"plugin CSS must live in `@layer widgets` (found {_top_hdrs[:3]})",
            )
    if "overflow" not in _snc_safe and not (_is_overlay_css and "flex-shrink" in _snc_safe):
        continue
    for _sel, _body, _ln, _anc in _iter_css_rules_linear(_snc_safe):
        if (
            _is_overlay_css
            and re.search(r"(?:^|[;\s])flex-shrink\s*:\s*0\b", _body, re.I)
            and _SCROLL_BLANKET_SHRINK_RE.search(_sel)
        ):
            add_finding(
                "ui-scroll-contract",
                f"{_srel}:{_ln}",
                f"blanket `flex-shrink: 0` on `{_sel}` traps slotted inner scroll bodies; "
                "scope to chrome and `[data-slot='header'|'actions'|'footer']`",
            )
        _hy = bool(_SCROLL_Y_RE.search(_body))
        _hx = bool(_SCROLL_X_RE.search(_body))
        _hs = bool(_SCROLL_SHORT_RE.search(_body))
        if (_hy or _hs) and _SCROLL_MIN_100_RE.search(_body) and _SCROLL_MAX_H_RE.search(_body):
            add_finding(
                "ui-scroll-contract",
                f"{_srel}:{_ln}",
                f"scroller `{_sel}` pairs `min-block-size`/`min-height: 100%` which "
                "defeats `max-block-size`/`max-height`",
            )
        if (
            _SCROLL_SHORT_MIX_RE.search(_body)
            or ((_hy or _hs) and _SCROLL_X_CLIP_RE.search(_body))
            or ((_hx or _hs) and _SCROLL_Y_CLIP_RE.search(_body))
        ):
            add_finding(
                "ui-scroll-contract",
                f"{_srel}:{_ln}",
                f"scroller `{_sel}` uses mixed `clip` and `auto|scroll`; use `hidden` on the cross axis",
            )
        if _hx and not _hy and not _hs:
            if _SCROLL_OB_Y_CONTAIN_RE.search(_body) or (
                _SCROLL_OB_CONTAIN_RE.search(_body) and not _SCROLL_OB_Y_AUTO_RE.search(_body)
            ):
                add_finding(
                    "ui-scroll-contract",
                    f"{_srel}:{_ln}",
                    f"horizontal-only scroller traps vertical scroll on `{_sel}`; "
                    "use `overscroll-behavior-x: contain; overscroll-behavior-y: auto`",
                )
            if _is_plugin_css and _SCROLL_PAN_X_ONLY_RE.search(_body):
                add_finding(
                    "ui-scroll-contract",
                    f"{_srel}:{_ln}",
                    f"horizontal-only scroller `{_sel}` uses `touch-action: pan-x`; "
                    "use `touch-action: pan-x pan-y` so vertical touch scrolling chains",
                )

# 10d-primitive-drift: deterministic shared-primitive reuse contract across
# production `plugins/*/ui/*.{ts,css}` (specs/visual-style.md §5.4 & §7).
# Frozen legacy allowlist is strictly downward-only (never add or raise caps;
# deleted files fail closed so stale entries cannot linger).
_UI_PRIMITIVE_DRIFT_MAX_TRANSITION_MS = 250.0
_UI_PRIMITIVE_DRIFT_LEGACY: dict[tuple[str, str], int] = {
    # Off-DOM foreignObject screenshot-clone top-layer hoisting in `hoistCaptureTopLayer` (count-capped; not a live overlay).
    ("packages/workbench/ui/feedback.ts", "fixed-overlay"): 2,
}
_PD_TS_JUMP_RE = re.compile(r"""//|/\*|["'`/]|[{}]""")
_PD_TS_JUMP_FLAT_RE = re.compile(r"""//|/\*|["'`/]""")
_PD_ASCII_LOWER = str.maketrans("ABCDEFGHIJKLMNOPQRSTUVWXYZ", "abcdefghijklmnopqrstuvwxyz")
_PD_TS_SIMPLE_RE = re.compile(
    r"""//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|`(?:\\.|[^`\\])*`""",
    re.S,
)
_PD_REGEX_PREV_KW = frozenset({
    "return", "throw", "case", "typeof", "void", "delete", "in", "of", "new", "yield", "await",
})
_PD_EL_FACTORY = r"(?:createElement|el|makeEl|mk|mkEl|h|dom)"
_PD_SEL_NEEDLES = (
    "'select'", '"select"', "`select`", "<select",
    "'option'", '"option"', "`option`", "<option",
    "'optgroup'", '"optgroup"', "`optgroup`", "<optgroup",
)
_PD_DLG_NEEDLES = ("'dialog'", '"dialog"', "`dialog`", "<dialog")
_PD_NEW_OPT_RE = re.compile(r"\bnew\s+option\s*\(", re.A)
_PD_RAW_SELECT_RE = re.compile(
    rf"""\b{_PD_EL_FACTORY}\s*\(\s*(?:[A-Za-z_$][\w$.]*\s*,\s*)?['"`](?:select|option|optgroup)['"`]"""
    r"""|\bcreateElementNS\s*\([^,)\n]*,\s*['"`](?:select|option|optgroup)['"`]"""
    r"""|\bnew\s+Option\s*\("""
    r"""|(?<![A-Za-z0-9_$])<(?:select|option|optgroup)(?=[\s/>])""",
    re.I | re.A,
)
_PD_RAW_DIALOG_RE = re.compile(
    rf"""\b{_PD_EL_FACTORY}\s*\(\s*(?:[A-Za-z_$][\w$.]*\s*,\s*)?['"`]dialog['"`]"""
    r"""|\bcreateElementNS\s*\([^,)\n]*,\s*['"`]dialog['"`]"""
    r"""|(?<![A-Za-z0-9_$])<dialog(?=[\s/>])""",
    re.I | re.A,
)
_PD_MODAL_QUICK_RE = re.compile(r"(?:alert|confirm|prompt)\s*(?:\?\.\s*)?\(", re.A)
_PD_WIN_MODAL_QUAL_RE = re.compile(
    r"""\b(?:window|globalThis|self)\s*\??\.\s*(alert|confirm|prompt)\s*(?:\?\.\s*)?\(""",
    re.A,
)
_PD_WIN_MODAL_BARE_RE = re.compile(r"""(?<![.\w$])(alert|confirm|prompt)\s*\(""", re.A)
_PD_WIN_MODAL_SKIP_PRE_RE = re.compile(r"""(?:\bfunction|\basync|\breadonly|\?\.)\s*$""", re.A)
_PD_ROLE_QUICK_RE = re.compile(
    r"""role['"`]?\s*[,:=]\s*\\?['"`](?:dialog|alertdialog|tooltip)\b""",
    re.I | re.A,
)
_PD_ROLE_SETATTR_RE = re.compile(
    r"""\b([A-Za-z_$][\w$]*)\s*\??\.\s*setAttribute\s*\(\s*['"`]role['"`]\s*,\s*['"`](dialog|alertdialog|tooltip)['"`]\s*\)""",
    re.I | re.A,
)
_PD_ROLE_PROP_RE = re.compile(
    r"""\b([A-Za-z_$][\w$]*)\s*\.\s*(?:role|ariaRole)\s*=\s*['"`](dialog|alertdialog|tooltip)['"`]""",
    re.I | re.A,
)
_PD_ROLE_OBJ_RE = re.compile(
    r"""[{,]\s*['"]?role['"]?\s*:\s*['"`](dialog|alertdialog|tooltip)['"`]""",
    re.I | re.A,
)
_PD_ROLE_HTML_RE = re.compile(
    r"""<([A-Za-z][A-Za-z0-9-]*)\b[^>`]*?\brole\s*=\s*\\?['"](dialog|alertdialog|tooltip)\\?['"]""",
    re.I | re.A,
)
_PD_FIXED_QUICK_RE = re.compile(r"""position['"`]?\s*[,:=]\s*\\?['"`]?fixed\b""", re.I | re.A)
_PD_TS_FIXED_RE = re.compile(
    r"""\b([A-Za-z_$][\w$]*)\s*\??\.\s*style\s*\??\.\s*(?:position\s*=\s*['"`]fixed['"`]|setProperty\s*\(\s*['"`]position['"`]\s*,\s*['"`]fixed['"`])"""
    r"""|\bcssText\s*[+]?=\s*['"`][^'"`]*\bposition\s*:\s*fixed\b"""
    r"""|<([A-Za-z][A-Za-z0-9-]*)\b[^>`]*?\bstyle\s*=\s*\\?['"][^'"`]*\bposition\s*:\s*fixed\b""",
    re.I | re.A,
)
_PD_TRANS_QUICK_RE = re.compile(
    r"""\.style\s*\??\.\s*(?:transition|setProperty\s*\(\s*['"`]transition)""",
    re.I | re.A,
)
_PD_MOTION_QUICK_RE = re.compile(r"""\b(?:slidePane|runPaneSlide|presence)\s*\(""", re.A)
_PD_TS_TRANS_STYLE_RE = re.compile(
    r"""\.style\s*\??\.\s*(?:(transition(?:Duration)?)\s*=\s*['"`]([^'"`]+)['"`]|setProperty\s*\(\s*['"`](transition(?:-duration)?)['"`]\s*,\s*['"`]([^'"`]+)['"`])""",
    re.I | re.A,
)
_PD_TS_MOTION_DUR_RE = re.compile(
    r"""\b(slidePane|runPaneSlide|presence)\s*\([^;]{0,240}?\b(durationMs|duration|maxExitMs)\s*:\s*(\d+(?:\.\d+)?)\b""",
    re.S | re.A,
)
_PD_CSS_STRIP_RE = re.compile(
    r"""/\*.*?\*/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'""",
    re.S,
)
_PD_CSS_TIME_RE = re.compile(r"(?<![-\w])(\d*\.?\d+)(ms|s)\b", re.I)
_PD_CSS_FIXED_RE = re.compile(r"(?<![-\w])position\s*:\s*fixed\b", re.I)
_PD_CSS_TRANS_RE = re.compile(r"(?<![-\w])(transition(?:-duration)?)\s*:\s*([^;{}]+)", re.I)
_PD_CSS_ANIM_RE = re.compile(r"(?<![-\w])(animation(?:-duration)?)\s*:\s*([^;{}]+)", re.I)
_PD_CSS_PANE_SEL_RE = re.compile(
    r"(?:^|[^a-z0-9])(?:imp-(?:pane|split|drawer|sheet|dialog|popover|toast|nav-stack)|pane|drawer|sheet|dialog|modal|popover|toast|slide)(?:$|[^a-z0-9])",
    re.I,
)
_PD_CSS_VISUALLY_HIDDEN = (
    re.compile(r"(?<![-\w])(?:inline-size|width)\s*:\s*1px\b", re.I),
    re.compile(r"(?<![-\w])(?:block-size|height)\s*:\s*1px\b", re.I),
    re.compile(r"(?<![-\w])opacity\s*:\s*0(?:\.0+)?\b", re.I),
    re.compile(r"(?<![-\w])pointer-events\s*:\s*none\b", re.I),
)


def _pd_can_start_regex(src: str, idx: int) -> bool:
    j = idx - 1
    while j >= 0 and src[j].isspace():
        j -= 1
    if j < 0:
        return True
    ch = src[j]
    if ch in "=(,[!:;&|?+-~^%*{<>":
        return True
    if ch.isalnum() or ch in "_$":
        k = j
        while k > 0 and (src[k - 1].isalnum() or src[k - 1] in "_$"):
            k -= 1
        return src[k : j + 1] in _PD_REGEX_PREV_KW
    return False


def _pd_scan_regex_end(src: str, idx: int) -> int:
    n = len(src)
    j = idx + 1
    in_cls = False
    while j < n:
        ch = src[j]
        if ch == "\n":
            return -1
        if ch == "\\":
            if j + 1 >= n or src[j + 1] == "\n":
                return -1
            j += 2
            continue
        if ch == "[":
            in_cls = True
        elif ch == "]" and in_cls:
            in_cls = False
        elif ch == "/" and not in_cls:
            j += 1
            while j < n and src[j].isalpha():
                j += 1
            return j
        j += 1
    return -1


def _pd_strip_ts(raw: str) -> tuple[str, str, list[tuple[int, int]]]:
    """Strips TS comments in O(n), returning (no_comments, no_strings, str_spans_in_nc)."""
    nc: list[str] = []
    ns: list[str] = []
    sr: list[tuple[int, int]] = []
    n = len(raw)
    nc_len = 0
    if "${" not in raw and "/'" not in raw and '/"' not in raw and "/`" not in raw and "/[" not in raw:
        pos = 0
        for m in _PD_TS_SIMPLE_RE.finditer(raw):
            s, e = m.start(), m.end()
            if s > pos:
                seg = raw[pos:s]
                nc.append(seg)
                ns.append(seg)
                nc_len += len(seg)
            tok = m.group(0)
            if tok[0] == "/":
                nl = "\n" * tok.count("\n")
                nc.append(nl)
                ns.append(nl)
                nc_len += len(nl)
            else:
                sr.append((nc_len, nc_len + len(tok)))
                nc.append(tok)
                nc_len += len(tok)
                ns.append(tok[0] + ("\n" * tok.count("\n")) + tok[0])
            pos = e
        if pos < n:
            tail = raw[pos:]
            nc.append(tail)
            ns.append(tail)
        return "".join(nc), "".join(ns), sr

    tpl_stack: list[int] = []
    brace_depth = 0
    i = 0
    seg_start = 0

    def _flush(end: int) -> None:
        nonlocal nc_len
        if end > seg_start:
            seg = raw[seg_start:end]
            nc.append(seg)
            ns.append(seg)
            nc_len += len(seg)

    def _scan_tpl(start: int, open_ch: str) -> int:
        nonlocal nc_len
        j = start + 1
        while j < n:
            c = raw[j]
            if c == "\\":
                j += 2
                continue
            if c == "`":
                tok = raw[start : j + 1]
                sr.append((nc_len, nc_len + len(tok)))
                nc.append(tok)
                nc_len += len(tok)
                ns.append(open_ch + ("\n" * tok.count("\n")) + "`")
                return j + 1
            if c == "$" and j + 1 < n and raw[j + 1] == "{":
                tok = raw[start : j + 2]
                sr.append((nc_len, nc_len + len(tok)))
                nc.append(tok)
                nc_len += len(tok)
                ns.append(open_ch + ("\n" * tok.count("\n")) + "${")
                tpl_stack.append(brace_depth)
                return j + 2
            j += 1
        tok = raw[start:]
        sr.append((nc_len, nc_len + len(tok)))
        nc.append(tok)
        nc_len += len(tok)
        ns.append(open_ch + ("\n" * tok.count("\n")))
        return n

    while True:
        m = (_PD_TS_JUMP_RE if tpl_stack else _PD_TS_JUMP_FLAT_RE).search(raw, i)
        if m is None:
            _flush(n)
            break
        s, t = m.start(), m.group(0)
        if t == "//":
            _flush(s)
            nl_i = raw.find("\n", s + 2)
            i = seg_start = n if nl_i == -1 else nl_i
        elif t == "/*":
            _flush(s)
            end_i = raw.find("*/", s + 2)
            end_i = n if end_i == -1 else end_i + 2
            nl = "\n" * raw.count("\n", s, end_i)
            nc.append(nl)
            ns.append(nl)
            nc_len += len(nl)
            i = seg_start = end_i
        elif t == "/":
            rx_end = _pd_scan_regex_end(raw, s) if _pd_can_start_regex(raw, s) else -1
            if rx_end != -1:
                _flush(s)
                nc.append("/ /")
                ns.append("/ /")
                nc_len += 3
                i = seg_start = rx_end
            else:
                i = s + 1
        elif t in ('"', "'"):
            _flush(s)
            j = s + 1
            while j < n:
                c = raw[j]
                if c == "\\":
                    j += 2
                    continue
                if c == t:
                    j += 1
                    break
                if c == "\n":
                    break
                j += 1
            tok = raw[s:j]
            sr.append((nc_len, nc_len + len(tok)))
            nc.append(tok)
            nc_len += len(tok)
            ns.append(t + ("\n" * tok.count("\n")) + t)
            i = seg_start = j
        elif t == "`":
            _flush(s)
            i = seg_start = _scan_tpl(s, "`")
        elif t == "{":
            brace_depth += 1
            i = s + 1
        else:
            if tpl_stack and brace_depth == tpl_stack[-1]:
                tpl_stack.pop()
                _flush(s)
                i = seg_start = _scan_tpl(s, "}")
            else:
                brace_depth = max(0, brace_depth - 1)
                i = s + 1
    return "".join(nc), "".join(ns), sr


def _pd_in_str(spans: list[tuple[int, int]], idx: int) -> bool:
    lo, hi = 0, len(spans) - 1
    while lo <= hi:
        mid = (lo + hi) >> 1
        a, b = spans[mid]
        if idx < a:
            hi = mid - 1
        elif idx >= b:
            lo = mid + 1
        else:
            return True
    return False


def _pd_slow_duration(prop: str, val: str) -> tuple[float, str]:
    dur_only = "duration" in prop.lower()
    for clause in _split_css_commas(val):
        times = list(_PD_CSS_TIME_RE.finditer(clause))
        for tm in (times if dur_only else times[:1]):
            ms = float(tm.group(1)) * (1000.0 if tm.group(2).lower() == "s" else 1.0)
            if ms > _UI_PRIMITIVE_DRIFT_MAX_TRANSITION_MS:
                return ms, tm.group(0)
    return 0.0, ""


_pd_hits: dict[tuple[str, str], list[tuple[int, str]]] = {}


def _pd_record(rel_p: str, rule: str, lineno: int, msg: str) -> None:
    _pd_hits.setdefault((rel_p, rule), []).append((lineno, msg))


def _pd_merge_windows(
    spans: list[tuple[int, int]], total: int, before: int, after: int
) -> list[tuple[int, int]]:
    if not spans:
        return []
    spans.sort()
    out: list[tuple[int, int]] = []
    for s, e in spans:
        lo = 0 if s <= before else s - before
        hi = total if e + after >= total else e + after
        if out and lo <= out[-1][1]:
            if hi > out[-1][1]:
                out[-1] = (out[-1][0], hi)
        else:
            out.append((lo, hi))
    return out


def _pd_find_needles(low: str, needles: tuple[str, ...]) -> list[tuple[int, int]]:
    spans: list[tuple[int, int]] = []
    for nd in needles:
        pos = low.find(nd)
        nlen = len(nd)
        while pos != -1:
            spans.append((pos, pos + nlen))
            pos = low.find(nd, pos + nlen)
    return spans


def _pd_is_hidden_1px_shim(ctx: str, vname: str) -> bool:
    vn = re.escape(vname)
    return (
        bool(re.search(rf"""\b{vn}\.setAttribute\(\s*['"]aria-hidden['"]\s*,\s*['"]true['"]\s*\)""", ctx, re.A))
        and bool(re.search(rf"""\b{vn}\.style\.pointerEvents\s*=\s*['"]none['"]""", ctx, re.A))
        and bool(re.search(rf"""\b{vn}\.style\.(?:inlineSize|width)\s*=\s*['"]1px['"]""", ctx, re.A))
        and bool(re.search(rf"""\b{vn}\.style\.(?:blockSize|height)\s*=\s*['"]1px['"]""", ctx, re.A))
    )


_PD_CSS_SCOPE_SELF_RE = re.compile(r"^:scope(?:\[[^\]]*\]|:[a-z-]+(?:\([^)]*\))?)*$", re.I | re.A)


def _pd_lower_same_len(s: str) -> str:
    low = s.lower()
    return low if len(low) == len(s) else s.translate(_PD_ASCII_LOWER)


_pd_raw_cache: dict[str, str] = {}
_pd_strip_cache: dict[str, tuple[str, str, list[tuple[int, int]]]] = {}

for _pd_ts, _pd_rel in _plugin_ui_ts_prod:
    if _pd_rel.endswith(".d.ts") or "/__tests__/" in f"/{_pd_rel}" or "/node_modules/" in f"/{_pd_rel}":
        continue
    _pd_raw = _pd_ts.read_text(encoding="utf-8", errors="ignore")
    _pd_raw_cache[_pd_rel] = _pd_raw
    _pd_low = _pd_raw.lower()
    _c_sel = (
        ("select" in _pd_low or "option" in _pd_low or "optgroup" in _pd_low)
        and (
            any(_k in _pd_low for _k in _PD_SEL_NEEDLES)
            or ("option" in _pd_low and bool(_PD_NEW_OPT_RE.search(_pd_low)))
        )
    )
    _c_dlg = "dialog" in _pd_low and any(_k in _pd_low for _k in _PD_DLG_NEEDLES)
    _c_mod = (
        ("alert" in _pd_raw or "confirm" in _pd_raw or "prompt" in _pd_raw)
        and bool(_PD_MODAL_QUICK_RE.search(_pd_raw))
    )
    _c_role = (
        ("dialog" in _pd_low or "tooltip" in _pd_low)
        and "role" in _pd_low
        and bool(_PD_ROLE_QUICK_RE.search(_pd_raw))
    )
    _c_fix = "fixed" in _pd_low and "position" in _pd_low and bool(_PD_FIXED_QUICK_RE.search(_pd_raw))
    _c_mot = (
        ("transition" in _pd_low and "style" in _pd_low and bool(_PD_TRANS_QUICK_RE.search(_pd_raw)))
        or (
            ("duration" in _pd_low or "maxexitms" in _pd_low)
            and bool(_PD_MOTION_QUICK_RE.search(_pd_raw))
        )
    )
    if not (_c_sel or _c_dlg or _c_mod or _c_role or _c_fix or _c_mot):
        continue
    _pd_nc, _pd_ns, _pd_sr = _pd_strip_ts(_pd_raw)
    _pd_strip_cache[_pd_rel] = (_pd_nc, _pd_ns, _pd_sr)
    _pd_nc_len = len(_pd_nc)
    _pd_nc_low = _pd_lower_same_len(_pd_nc) if (_c_sel or _c_dlg) else ""
    if _c_sel:
        _sel_spans = _pd_find_needles(_pd_nc_low, _PD_SEL_NEEDLES)
        if "option" in _pd_nc_low:
            _sel_spans.extend((_m.start(), _m.end()) for _m in _PD_NEW_OPT_RE.finditer(_pd_nc_low))
        for _lo, _hi in _pd_merge_windows(_sel_spans, _pd_nc_len, 256, 16):
            for _m in _PD_RAW_SELECT_RE.finditer(_pd_nc, _lo, _hi):
                if _m.group(0).startswith("<") != _pd_in_str(_pd_sr, _m.start()):
                    continue
                _pd_record(
                    _pd_rel,
                    "raw-select",
                    _pd_nc.count("\n", 0, _m.start()) + 1,
                    "raw native `<select>`/`<option>`/`<optgroup>` in plugin UI; reuse `<imp-select>` (`@imp/components/select`, specs/visual-style.md §7)",
                )
    if _c_dlg:
        _dlg_spans = _pd_find_needles(_pd_nc_low, _PD_DLG_NEEDLES)
        for _lo, _hi in _pd_merge_windows(_dlg_spans, _pd_nc_len, 256, 16):
            for _m in _PD_RAW_DIALOG_RE.finditer(_pd_nc, _lo, _hi):
                if _m.group(0).startswith("<") != _pd_in_str(_pd_sr, _m.start()):
                    continue
                _pd_record(
                    _pd_rel,
                    "raw-dialog",
                    _pd_nc.count("\n", 0, _m.start()) + 1,
                    "raw native `<dialog>` in plugin UI; reuse `<imp-dialog>`, `<imp-drawer>`, `<imp-sheet>`, or `<imp-confirm-gate>` (specs/visual-style.md §7)",
                )
    if _c_mod:
        _seen_modal_ends: set[int] = set()
        for _m in _PD_WIN_MODAL_QUAL_RE.finditer(_pd_ns):
            _seen_modal_ends.add(_m.end())
            _pd_record(
                _pd_rel,
                "window-modal",
                _pd_ns.count("\n", 0, _m.start()) + 1,
                f"blocking browser modal `window.{_m.group(1)}()` is banned; reuse `<imp-confirm-gate>`, `<imp-dialog>`, or `<imp-toast>` (specs/visual-style.md §7)",
            )
        for _m in _PD_WIN_MODAL_BARE_RE.finditer(_pd_ns):
            if _m.end() in _seen_modal_ends:
                continue
            _pre = _pd_ns[max(0, _m.start() - 32) : _m.start()]
            if _PD_WIN_MODAL_SKIP_PRE_RE.search(_pre):
                continue
            _pd_d, _pd_k = 1, _m.end()
            while _pd_k < len(_pd_ns) and _pd_d > 0:
                if _pd_ns[_pd_k] == "(":
                    _pd_d += 1
                elif _pd_ns[_pd_k] == ")":
                    _pd_d -= 1
                _pd_k += 1
            if not _pre.rstrip().endswith("?") and re.match(r"\s*(?::|\{)", _pd_ns[_pd_k : _pd_k + 16]):
                continue
            _pd_record(
                _pd_rel,
                "window-modal",
                _pd_ns.count("\n", 0, _m.start()) + 1,
                f"blocking browser modal `window.{_m.group(1)}()` is banned; reuse `<imp-confirm-gate>`, `<imp-dialog>`, or `<imp-toast>` (specs/visual-style.md §7)",
            )
    if _c_role:
        _pd_assign_cache: dict[str, list[tuple[int, bool]]] = {}

        def _pd_is_imp_el(vname: str, at_pos: int) -> bool:
            entries = _pd_assign_cache.get(vname)
            if entries is None:
                arx = re.compile(
                    rf"""\b{re.escape(vname)}\s*=\s*(?:[A-Za-z_$][\w$.]*\.)?(?:{_PD_EL_FACTORY}|createElementNS)\s*\(\s*(?:[^,()\n]+,\s*)?['"`]([A-Za-z][A-Za-z0-9-]*)['"`]""",
                    re.A,
                )
                entries = [
                    (am.start(), am.group(1).lower().startswith("imp-"))
                    for am in arx.finditer(_pd_nc)
                ]
                _pd_assign_cache[vname] = entries
            best = False
            for apos, is_imp in entries:
                if apos <= at_pos:
                    best = is_imp
                else:
                    break
            return best

        _role_spans = [(_m.start(), _m.end()) for _m in _PD_ROLE_QUICK_RE.finditer(_pd_nc)]
        for _lo, _hi in _pd_merge_windows(_role_spans, _pd_nc_len, 512, 32):
            for _rx in (_PD_ROLE_SETATTR_RE, _PD_ROLE_PROP_RE):
                for _m in _rx.finditer(_pd_nc, _lo, _hi):
                    if not _pd_in_str(_pd_sr, _m.start()) and not _pd_is_imp_el(_m.group(1), _m.start()):
                        _rname = _m.group(2).lower()
                        _pd_record(
                            _pd_rel,
                            "bespoke-overlay-role",
                            _pd_nc.count("\n", 0, _m.start()) + 1,
                            f"ad-hoc non-`<imp-*>` `role=\"{_rname}\"` on `{_m.group(1)}`; reuse `<imp-dialog>`, `<imp-drawer>`, `<imp-sheet>`, `<imp-popover>`, `<imp-confirm-gate>`, or `<imp-tooltip>` (specs/visual-style.md §7)",
                        )
            for _m in _PD_ROLE_OBJ_RE.finditer(_pd_nc, _lo, _hi):
                if not _pd_in_str(_pd_sr, _m.start()):
                    _rname = _m.group(1).lower()
                    _pd_record(
                        _pd_rel,
                        "bespoke-overlay-role",
                        _pd_nc.count("\n", 0, _m.start()) + 1,
                        f"ad-hoc non-`<imp-*>` `role=\"{_rname}\"` descriptor; reuse `<imp-dialog>`, `<imp-drawer>`, `<imp-sheet>`, `<imp-popover>`, or `<imp-tooltip>` (specs/visual-style.md §7)",
                    )
            for _m in _PD_ROLE_HTML_RE.finditer(_pd_nc, _lo, _hi):
                if _pd_in_str(_pd_sr, _m.start()) and not _m.group(1).lower().startswith("imp-"):
                    _rname = _m.group(2).lower()
                    _pd_record(
                        _pd_rel,
                        "bespoke-overlay-role",
                        _pd_nc.count("\n", 0, _m.start()) + 1,
                        f"ad-hoc non-`<imp-*>` `role=\"{_rname}\"` on `<{_m.group(1)}>`; reuse `<imp-dialog>`, `<imp-drawer>`, `<imp-sheet>`, `<imp-popover>`, or `<imp-tooltip>` (specs/visual-style.md §7)",
                    )
    if _c_fix:
        _fix_spans = [(_m.start(), _m.end()) for _m in _PD_FIXED_QUICK_RE.finditer(_pd_nc)]
        for _lo, _hi in _pd_merge_windows(_fix_spans, _pd_nc_len, 512, 16):
            for _m in _PD_TS_FIXED_RE.finditer(_pd_nc, _lo, _hi):
                _vname, _htag = _m.group(1), _m.group(2)
                if _htag:
                    if not _pd_in_str(_pd_sr, _m.start()) or _htag.lower().startswith("imp-"):
                        continue
                elif _pd_in_str(_pd_sr, _m.start()):
                    continue
                if _vname and _pd_is_hidden_1px_shim(
                    _pd_nc[max(0, _m.start() - 280) : min(_pd_nc_len, _m.end() + 360)],
                    _vname,
                ):
                    continue
                _pd_record(
                    _pd_rel,
                    "fixed-overlay",
                    _pd_nc.count("\n", 0, _m.start()) + 1,
                    "bespoke `position: fixed` overlay/toast wrapper in plugin UI; reuse `<imp-dialog>`, `<imp-drawer>`, `<imp-sheet>`, `<imp-popover>`, or `<imp-toast>` (specs/visual-style.md §7)",
                )
    if _c_mot:
        for _m in _PD_TS_TRANS_STYLE_RE.finditer(_pd_nc):
            if _pd_in_str(_pd_sr, _m.start()):
                continue
            _prop = _m.group(1) or _m.group(3) or "transition"
            _val = _m.group(2) or _m.group(4) or ""
            _ms, _tok = _pd_slow_duration(_prop, _val)
            if _ms > _UI_PRIMITIVE_DRIFT_MAX_TRANSITION_MS:
                _pd_record(
                    _pd_rel,
                    "slow-transition",
                    _pd_nc.count("\n", 0, _m.start()) + 1,
                    f"slow `{_prop}` duration `{_tok}` ({_ms:g}ms > 250ms budget); reuse `slidePane` / `--imp-duration-*` (specs/visual-style.md §5.4)",
                )
        for _m in _PD_TS_MOTION_DUR_RE.finditer(_pd_nc):
            if _pd_in_str(_pd_sr, _m.start()):
                continue
            _ms = float(_m.group(3))
            if _ms > _UI_PRIMITIVE_DRIFT_MAX_TRANSITION_MS:
                _pd_record(
                    _pd_rel,
                    "slow-transition",
                    _pd_nc.count("\n", 0, _m.start()) + 1,
                    f"slow `{_m.group(1)}` `{_m.group(2)}: {_m.group(3)}` ({_ms:g}ms > 250ms budget); keep pane/drawer/sheet transitions <= 250ms (specs/visual-style.md §5.4)",
                )

for _pd_pui in plugin_ui_dirs:
    for _pd_css in sorted(_pd_pui.rglob("*.css")):
        if not _pd_css.is_file():
            continue
        _pd_crel = _pd_css.relative_to(root).as_posix()
        if any(_seg in f"/{_pd_crel}" for _seg in ("/dist/", "/tests/", "/__tests__/", "/node_modules/")):
            continue
        _pd_craw = _pd_css.read_text(encoding="utf-8", errors="ignore")
        _pd_clow = _pd_craw.lower()
        _has_fix = "fixed" in _pd_clow
        _has_tr = "transition" in _pd_clow
        _has_an = "animation" in _pd_clow
        if not (_has_fix or _has_tr or _has_an):
            continue
        _pd_cnc = _PD_CSS_STRIP_RE.sub(
            lambda m: (
                ("\n" * m.group(0).count("\n"))
                if m.group(0).startswith("/*")
                else ('"' + ("\n" * m.group(0).count("\n")) + '"')
            ),
            _pd_craw,
        )
        for _sel, _body, _ln, _anc in _iter_css_rules_linear(_pd_cnc):
            if _has_fix and _PD_CSS_FIXED_RE.search(_body):
                if not all(_rx.search(_body) for _rx in _PD_CSS_VISUALLY_HIDDEN):
                    for _ in _PD_CSS_FIXED_RE.finditer(_body):
                        _pd_record(
                            _pd_crel,
                            "fixed-overlay",
                            _ln,
                            f"bespoke `position: fixed` rule `{_sel}` in plugin CSS; reuse `<imp-dialog>`, `<imp-drawer>`, `<imp-sheet>`, `<imp-popover>`, or `<imp-toast>` (specs/visual-style.md §7)",
                        )
            if _has_tr:
                for _m in _PD_CSS_TRANS_RE.finditer(_body):
                    _ms, _tok = _pd_slow_duration(_m.group(1), _m.group(2))
                    if _ms > _UI_PRIMITIVE_DRIFT_MAX_TRANSITION_MS:
                        _pd_record(
                            _pd_crel,
                            "slow-transition",
                            _ln,
                            f"slow `{_m.group(1)}` `{_tok}` ({_ms:g}ms > 250ms budget); reuse `--imp-duration-fast` / `--imp-duration-normal` / `slidePane` (specs/visual-style.md §5.4)",
                        )
            if _has_an:
                for _m in _PD_CSS_ANIM_RE.finditer(_body):
                    _ms, _tok = _pd_slow_duration(_m.group(1), _m.group(2))
                    if _ms <= _UI_PRIMITIVE_DRIFT_MAX_TRANSITION_MS:
                        continue
                    _is_pane_sel = bool(_PD_CSS_PANE_SEL_RE.search(_sel)) or (
                        any(_PD_CSS_SCOPE_SELF_RE.match(_p.strip()) for _p in _split_css_commas(_sel))
                        and any(_a.startswith("@scope") and _PD_CSS_PANE_SEL_RE.search(_a) for _a in _anc)
                    )
                    if _is_pane_sel:
                        _pd_record(
                            _pd_crel,
                            "slow-transition",
                            _ln,
                            f"slow pane/drawer/sheet `{_m.group(1)}` `{_tok}` on `{_sel}` ({_ms:g}ms > 250ms budget; specs/visual-style.md §5.4)",
                        )

for (_pd_rel, _pd_rule), _pd_items in sorted(_pd_hits.items()):
    _pd_cap = _UI_PRIMITIVE_DRIFT_LEGACY.get((_pd_rel, _pd_rule), 0)
    if _pd_cap == 0:
        for _pd_ln, _pd_msg in _pd_items:
            add_finding("ui-primitive-drift", f"{_pd_rel}:{_pd_ln}", _pd_msg)
    elif len(_pd_items) > _pd_cap:
        for _pd_ln, _pd_msg in _pd_items[_pd_cap:]:
            add_finding(
                "ui-primitive-drift",
                f"{_pd_rel}:{_pd_ln}",
                f"`{_pd_rule}` count ({len(_pd_items)}) exceeds frozen legacy baseline <= {_pd_cap}: {_pd_msg}",
            )

if (root / "specs" / "visual-style.md").is_file():
    for (_pd_rel, _pd_rule), _pd_cap in sorted(_UI_PRIMITIVE_DRIFT_LEGACY.items()):
        if _pd_cap <= 0:
            add_finding(
                "ui-primitive-drift",
                _pd_rel,
                f"stale non-positive legacy allowlist cap ({_pd_cap}) for `{_pd_rule}`; delete drained entries from `_UI_PRIMITIVE_DRIFT_LEGACY`",
            )
        elif not (root / _pd_rel).is_file():
            add_finding(
                "ui-primitive-drift",
                _pd_rel,
                f"stale legacy allowlist entry (`{_pd_rule}`: {_pd_cap}) references missing file `{_pd_rel}`; delete it from `_UI_PRIMITIVE_DRIFT_LEGACY`",
            )

# 10d-interaction: ui-interaction-contract (deterministic <1s static guard for
# overlay trigger/toggle anti-patterns in plugins/*/ui/ production TS; mirrors
# clients/web/skills/design-ui/references/interactions-and-motion.md section 3 and clients/web/tests/interaction_roundtrip.ts;
# zero legacy baseline).
_IC_REF_PAT = r"(?:this\.#?[A-Za-z_$][A-Za-z0-9_$]*|[A-Za-z_$][A-Za-z0-9_$]*)"
_IC_CREATE_OV_RE = re.compile(
    rf"""(?:(?:const|let|var)\s+)?({_IC_REF_PAT})\s*=\s*(?:\(\s*({_IC_REF_PAT})\s*=\s*)?"""
    r"""[^;\n=]*?\bcreateElement\(\s*['"](imp-menu|imp-popover)['"]\s*\)""",
    re.A,
)
_IC_CREATE_BTN_RE = re.compile(
    rf"""(?:(?:const|let|var)\s+)?({_IC_REF_PAT})\s*=\s*"""
    r"""[^;\n=]*?\bcreateElement\(\s*['"]imp-button['"]\s*\)""",
    re.A,
)
_IC_ASSIGN_RE = re.compile(
    rf"""(?<![A-Za-z0-9_$.])(?:(?:const|let|var)\s+)?({_IC_REF_PAT})"""
    rf"""(?:\s*:\s*[^=;\n]+?)?\s*=(?![=>])\s*({_IC_REF_PAT})!?\s*(?:[;,)\n]|$)""",
    re.A,
)
_IC_TRIGGER_SET_RE = re.compile(
    rf"""(?<![A-Za-z0-9_$.])({_IC_REF_PAT})\s*(?:\?\.|\.)\s*"""
    r"""(?:trigger\s*=(?![=>])\s*['"](manual|hover|click)['"]"""
    r"""|setAttribute\(\s*['"]trigger['"]\s*,\s*['"](manual|hover|click)['"]\s*\))"""
    rf"""|\b(?:setAttr|syncAttr)\(\s*({_IC_REF_PAT})\s*,\s*['"]trigger['"]\s*,\s*['"](manual|hover|click)['"]\s*\)""",
    re.A,
)
_IC_ANCHOR_SET_RE = re.compile(
    rf"""(?<![A-Za-z0-9_$.])({_IC_REF_PAT})\s*(?:\?\.|\.)\s*"""
    r"""(?:anchor\s*=(?![=>])\s*(?!null\b|undefined\b)"""
    r"""|setAttribute\(\s*['"]anchor['"]\s*,)"""
    rf"""|\b(?:setAttr|syncAttr)\(\s*({_IC_REF_PAT})\s*,\s*['"]anchor['"]\s*,""",
    re.A,
)
_IC_OV_CALL_RE = re.compile(
    rf"""(?<![A-Za-z0-9_$.])({_IC_REF_PAT})\s*(?:\?\.|\.)\s*"""
    r"""(?:(show|toggle)\(\s*([^)]*)\)|(open)\s*=(?![=>])\s*true\b)""",
    re.A,
)
_IC_CLICK_LISTENER_RE = re.compile(
    rf"""(?<![A-Za-z0-9_$.])({_IC_REF_PAT})\s*(?:\?\.|\.)\s*"""
    r"""addEventListener\(\s*['"](click|imp-action)['"]\s*,""",
    re.A,
)
_IC_STOP_ONLY_RE = re.compile(
    r"""^\s*(?:async\s+)?(?:\([^)]*\)|[A-Za-z_$][A-Za-z0-9_$]*)\s*=>\s*"""
    r"""\{?\s*(?:[A-Za-z_$][A-Za-z0-9_$]*\.(?:stopPropagation|stopImmediatePropagation|preventDefault)\(\)\s*;?\s*)+\}?"""
    r"""\s*(?:,|\))""",
    re.A,
)
_IC_CLOSE_CALL_RE = re.compile(
    r"""(?:\.(?:hide|close)\s*\(|\.open\s*=(?![=>])\s*false\b|\b_?(?:close|hide)[A-Z_][A-Za-z0-9_$]*\s*\()""",
    re.A,
)
_IC_ARIA_EXP_SET_RE = re.compile(
    r"""\b(?:setAttribute|setAttr|syncAttr)\(\s*"""
    r"""(?:[^,()]+,\s*)?['"]aria-expanded['"]\s*,\s*([^)]+)\)""",
    re.A,
)
_IC_ARIA_EXP_RM_RE = re.compile(
    r"""\bremoveAttribute\(\s*['"]aria-expanded['"]\s*\)""",
    re.A,
)
_IC_BTN_POPUP_RE = re.compile(
    rf"""(?<![A-Za-z0-9_$.])({_IC_REF_PAT})\s*(?:\?\.|\.)\s*setAttribute\(\s*"""
    r"""['"](aria-haspopup|aria-expanded)['"]\s*,\s*([^)]+)\)"""
    rf"""|\b(?:setAttr|syncAttr)\(\s*({_IC_REF_PAT})\s*,\s*"""
    r"""['"](aria-haspopup|aria-expanded)['"]\s*,\s*([^)]+)\)""",
    re.A,
)


def _ic_extract_callback(nc: str, sr: list[tuple[int, int]], start: int) -> tuple[int, int]:
    """Return [start, end) of the listener callback argument inside addEventListener."""
    n = len(nc)
    i = start
    depth_p = 0
    depth_b = 0
    depth_k = 0
    limit = min(n, start + 4000)
    while i < limit:
        ch = nc[i]
        if ch in "()[]{},":
            if not _pd_in_str(sr, i):
                if ch == "(":
                    depth_p += 1
                elif ch == ")":
                    if depth_p == 0 and depth_b == 0 and depth_k == 0:
                        return start, i
                    depth_p = max(0, depth_p - 1)
                elif ch == "{":
                    depth_b += 1
                elif ch == "}":
                    depth_b = max(0, depth_b - 1)
                elif ch == "[":
                    depth_k += 1
                elif ch == "]":
                    depth_k = max(0, depth_k - 1)
                elif ch == "," and depth_p == 0 and depth_b == 0 and depth_k == 0:
                    return start, i
        i += 1
    return start, limit


def _ic_has_toggle_guard(nc: str, names: set[str], lo: int, hi: int) -> bool:
    seg = nc[lo:hi]
    alt = "|".join(re.escape(nm) for nm in sorted(names, key=len, reverse=True))
    open_re = re.compile(rf"""(?<![A-Za-z0-9_$.])(?:{alt})\s*(?:\?\.|\.)\s*open\b""", re.A)
    for om in open_re.finditer(seg):
        tail = seg[om.end():min(len(seg), om.end() + 260)]
        if _IC_CLOSE_CALL_RE.search(tail):
            return True
    return False


_ic_hits: dict[tuple[str, str], list[tuple[int, str]]] = {}


def _ic_record(rel_p: str, rule: str, lineno: int, msg: str) -> None:
    _ic_hits.setdefault((rel_p, rule), []).append((lineno, msg))


_IC_OV_QUICK_RE = re.compile(r"""createElement\(\s*['"]imp-(?:menu|popover)['"]\s*\)""", re.A)
_IC_BTN_QUICK_RE = re.compile(r"""createElement\(\s*['"]imp-button['"]\s*\)""", re.A)
_IC_EXP_TRUE_QUICK_RE = re.compile(r"""['"]aria-expanded['"]\s*,\s*['"]true['"]\s*\)""", re.A)


def _ic_finditer_windows(
    pat: re.Pattern[str],
    nc: str,
    needles: tuple[str, ...],
    before: int,
    after: int,
):
    spans = _pd_find_needles(nc, needles)
    if not spans:
        return
    for lo, hi in _pd_merge_windows(spans, len(nc), before, after):
        yield from pat.finditer(nc, lo, hi)


for _ic_ts, _ic_rel in _plugin_ui_ts_prod:
    if _ic_rel.endswith(".d.ts") or "/__tests__/" in f"/{_ic_rel}" or "/node_modules/" in f"/{_ic_rel}":
        continue
    _ic_raw = _pd_raw_cache.get(_ic_rel)
    if _ic_raw is None:
        _ic_raw = _ic_ts.read_text(encoding="utf-8", errors="ignore")
    _has_ov = (
        ("imp-menu" in _ic_raw or "imp-popover" in _ic_raw)
        and "createElement" in _ic_raw
        and bool(_IC_OV_QUICK_RE.search(_ic_raw))
    )
    _has_exp = "aria-expanded" in _ic_raw and bool(_IC_EXP_TRUE_QUICK_RE.search(_ic_raw))
    _has_btn = (
        "imp-button" in _ic_raw
        and "createElement" in _ic_raw
        and "addEventListener" in _ic_raw
        and ("aria-expanded" in _ic_raw or "aria-haspopup" in _ic_raw)
        and bool(_IC_BTN_QUICK_RE.search(_ic_raw))
    )
    if not (_has_ov or _has_exp or _has_btn):
        continue
    _ic_cached = _pd_strip_cache.get(_ic_rel)
    if _ic_cached is None:
        _ic_cached = _pd_strip_ts(_ic_raw)
    _ic_nc, _ic_ns, _ic_sr = _ic_cached

    _ic_listeners: list[tuple[str, str, int, int, int]] | None = None

    def _ic_get_listeners() -> list[tuple[str, str, int, int, int]]:
        global _ic_listeners
        if _ic_listeners is None:
            _ic_listeners = []
            for _lm in _ic_finditer_windows(_IC_CLICK_LISTENER_RE, _ic_nc, ("addEventListener",), 64, 48):
                if _pd_in_str(_ic_sr, _lm.start()):
                    continue
                _cs, _ce = _ic_extract_callback(_ic_nc, _ic_sr, _lm.end())
                _ic_listeners.append((_lm.group(1), _lm.group(2), _lm.start(), _cs, _ce))
        return _ic_listeners

    if _has_ov:
        _ov_groups: list[tuple[str, set[str]]] = []
        for _cm in _ic_finditer_windows(_IC_CREATE_OV_RE, _ic_nc, ("imp-menu", "imp-popover"), 160, 16):
            if _pd_in_str(_ic_sr, _cm.start()):
                continue
            _names = {_cm.group(1)}
            if _cm.group(2):
                _names.add(_cm.group(2))
            _ov_groups.append((_cm.group(3), _names))
        if _ov_groups:
            for _kind, _names in _ov_groups:
                _frontier = set(_names)
                for _ in range(3):
                    if not _frontier:
                        break
                    _next_f: set[str] = set()
                    for _am in _ic_finditer_windows(_IC_ASSIGN_RE, _ic_nc, tuple(_frontier), 120, 64):
                        if _pd_in_str(_ic_sr, _am.start()):
                            continue
                        _lhs, _rhs = _am.group(1), _am.group(2)
                        if _lhs == _rhs or _rhs in ("null", "undefined", "true", "false"):
                            continue
                        if _rhs in _names and _lhs not in _names:
                            _names.add(_lhs)
                            _next_f.add(_lhs)
                        elif _lhs in _names and _rhs not in _names and _rhs.startswith("this."):
                            _names.add(_rhs)
                            _next_f.add(_rhs)
                    _frontier = _next_f
            _trig_by_name: dict[str, set[str]] = {}
            for _tm in _ic_finditer_windows(_IC_TRIGGER_SET_RE, _ic_nc, ("trigger",), 96, 48):
                if _pd_in_str(_ic_sr, _tm.start()):
                    continue
                _tn = _tm.group(1) or _tm.group(4)
                _tv = _tm.group(2) or _tm.group(3) or _tm.group(5)
                if _tn and _tv:
                    _trig_by_name.setdefault(_tn, set()).add(_tv)
            _anchored_names: set[str] = set()
            for _anm in _ic_finditer_windows(_IC_ANCHOR_SET_RE, _ic_nc, ("anchor",), 96, 32):
                if _pd_in_str(_ic_sr, _anm.start()):
                    continue
                _an = _anm.group(1) or _anm.group(2)
                if _an:
                    _anchored_names.add(_an)
            _name_to_group: dict[str, tuple[str, set[str], set[str], bool]] = {}
            for _kind, _names in _ov_groups:
                _modes: set[str] = set()
                for _nm in _names:
                    _modes.update(_trig_by_name.get(_nm, ()))
                _is_anc = any(_nm in _anchored_names for _nm in _names)
                for _nm in _names:
                    _name_to_group[_nm] = (_kind, _names, _modes, _is_anc)
            for _om in _ic_finditer_windows(_IC_OV_CALL_RE, _ic_nc, ("show(", "toggle(", ".open"), 64, 160):
                if _pd_in_str(_ic_sr, _om.start()):
                    continue
                _ref = _om.group(1)
                _grp = _name_to_group.get(_ref)
                if _grp is None:
                    continue
                _kind, _names, _modes, _is_anc = _grp
                _method = _om.group(2)
                _arg = (_om.group(3) or "").strip()
                _is_open_assign = _om.group(4) is not None
                _has_arg = bool(_method and _arg)
                _is_manual = "manual" in _modes
                _is_hover = _kind == "imp-popover" and "hover" in _modes
                _ln = _ic_nc.count("\n", 0, _om.start()) + 1
                if not (_is_manual or _is_hover):
                    if _has_arg or (_is_anc and (_method == "show" or _is_open_assign)):
                        _op = f"{_ref}.{_method}({_arg})" if _method else f"{_ref}.open = true"
                        _ic_record(
                            _ic_rel,
                            "missing-manual-trigger",
                            _ln,
                            f"imperative `{_op}` on `<{_kind}>` without `trigger=\"manual\"` "
                            f"risks double-toggling against the built-in anchor press listener "
                            f"(set `trigger = 'manual'` or use a declarative anchor only)",
                        )
                if _method == "toggle" or _is_hover:
                    continue
                _pos = _om.start()
                _in_cb = next(
                    ((_cs, _ce) for _, _, _, _cs, _ce in _ic_get_listeners() if _cs <= _pos < _ce),
                    None,
                )
                if _in_cb is not None:
                    if not _ic_has_toggle_guard(_ic_nc, _names, _in_cb[0], _in_cb[1]):
                        _ic_record(
                            _ic_rel,
                            "unguarded-overlay-show",
                            _ln,
                            f"click/imp-action handler opens `<{_kind}>` (`{_ref}`) without an "
                            f"`.open` + hide/close toggle guard (use `.toggle()` or close when already open)",
                        )
                elif _is_manual and _method == "show" and _has_arg:
                    _wlo = max(0, _pos - 3500)
                    _whi = min(len(_ic_nc), _pos + 1500)
                    if not _ic_has_toggle_guard(_ic_nc, _names, _wlo, _whi):
                        _ic_record(
                            _ic_rel,
                            "unguarded-overlay-show",
                            _ln,
                            f"manual `<{_kind}>` `{_ref}.show({_arg})` without an `.open` + "
                            f"hide/close toggle guard (use `.toggle(anchor)` or guard same-anchor close)",
                        )

    if _has_btn:
        _btn_names = {
            _bm.group(1)
            for _bm in _ic_finditer_windows(_IC_CREATE_BTN_RE, _ic_nc, ("imp-button",), 160, 16)
            if not _pd_in_str(_ic_sr, _bm.start())
        }
        if _btn_names:
            _popup_btns: set[str] = set()
            for _pm in _ic_finditer_windows(_IC_BTN_POPUP_RE, _ic_nc, ("aria-haspopup", "aria-expanded"), 96, 120):
                if _pd_in_str(_ic_sr, _pm.start()):
                    continue
                _bn = _pm.group(1) or _pm.group(4)
                _attr = _pm.group(2) or _pm.group(5)
                _val = (_pm.group(3) or _pm.group(6) or "").strip()
                if _bn in _btn_names and not (_attr == "aria-haspopup" and _val in ("'false'", '"false"')):
                    _popup_btns.add(_bn)
            if _popup_btns:
                _ls = _ic_get_listeners()
                _has_action = {_t for _t, _ev, _, _, _ in _ls if _ev == "imp-action"}
                for _t, _ev, _lpos, _cs, _ce in _ls:
                    if _ev != "click" or _t not in _popup_btns or _t in _has_action:
                        continue
                    if _IC_STOP_ONLY_RE.match(_ic_nc[_cs:min(len(_ic_nc), _ce + 1)]):
                        continue
                    _ic_record(
                        _ic_rel,
                        "imp-button-click-only-trigger",
                        _ic_nc.count("\n", 0, _lpos) + 1,
                        f"`<imp-button>` popup/disclosure trigger `{_t}` listens only to `click` "
                        f"(bind `imp-action` so Enter/Space activate it alongside pointer/touch)",
                    )

    if _has_exp:
        _true_lines: list[int] = []
        _has_reset = any(
            not _pd_in_str(_ic_sr, _rm.start())
            for _rm in _ic_finditer_windows(_IC_ARIA_EXP_RM_RE, _ic_nc, ("aria-expanded",), 32, 16)
        )
        for _em in _ic_finditer_windows(_IC_ARIA_EXP_SET_RE, _ic_nc, ("aria-expanded",), 96, 120):
            if _pd_in_str(_ic_sr, _em.start()):
                continue
            _val = _em.group(1).strip()
            if _val in ("'true'", '"true"'):
                _true_lines.append(_ic_nc.count("\n", 0, _em.start()) + 1)
            else:
                _has_reset = True
        if _true_lines and not _has_reset:
            for _ln in _true_lines:
                _ic_record(
                    _ic_rel,
                    "one-way-aria-expanded",
                    _ln,
                    "one-way `aria-expanded=\"true\"` with no matching `false`/dynamic reset "
                    "or `removeAttribute('aria-expanded')` in the same module",
                )

for (_ic_rel, _ic_rule), _ic_items in sorted(_ic_hits.items()):
    for _ic_ln, _ic_msg in _ic_items:
        add_finding("ui-interaction-contract", f"{_ic_rel}:{_ic_ln}", _ic_msg)

# 10d-decision-card: ui-decision-card-contract (deterministic static guard graduating
# 3x-repeated decision/triage-card feedback: no mobile display:none on decision-card
# context/subtitle lines, no unlabeled iconOnly buttons in decision-card action bars,
# and no bespoke re-implementations in adopted views; zero legacy baseline).
_DC_ADOPTED_VIEWS: dict[str, tuple[str, ...]] = {
    "packages/swarm/ui/brief.ts": (
        "setLabeledLine",
        ".sb-main",
        ".sb-acts",
        ".sb-ln",
        ".sb-k",
        ".sb-pkt",
        ".sb-pl",
    ),
    "packages/swarm/ui/brief_detail.ts": (
        "setLabeledLine",
        ".sb-main",
        ".sb-acts",
        ".sb-ln",
        ".sb-k",
        ".sb-pkt",
        ".sb-pl",
    ),
    "packages/flywheel/ui/flywheel_render.ts": (
        "setLabeledLine",
        "fw-att-k",
    ),
    "packages/tasks/ui/index.ts": (
        "setLabeledLine",
        "imp-tasks-decision-packet",
        "imp-tasks-decision-row",
        "imp-tasks-decision-key",
        "imp-tasks-decision-val",
    ),
}
_DC_LEGACY_SET_LABELED_LINE: frozenset[str] = frozenset()
_DC_MOBILE_MEDIA_RE = re.compile(
    r"@media\b[^;{]*(?:max-(?:width|inline-size)\s*:|(?:width|inline-size)\s*<=)",
    re.I | re.A,
)
_DC_DISPLAY_NONE_RE = re.compile(r"(?:^|[;\s])display\s*:\s*none\b", re.I | re.A)
_DC_CONTEXT_SEL_RE = re.compile(
    r"(?:"
    r"\.imp-decision-card-(?:line|title|meta|packet-line|packet-row|value)\b"
    r"|\bimp-decision-card\b[^\n,]*\[data-part\s*=\s*['\"]?(?:card-(?:origin|why|prompt|aux|title)|subtitle|packet-[a-z-]+)['\"]?\]"
    r"|\.sb-main\b[^\n,]*\[data-part\s*=\s*['\"]?(?:subtitle|card-(?:origin|why|prompt|aux))['\"]?\]"
    r"|\.sb-(?:ln|pl)\b"
    r"|\.fw-attention-(?:detail|fix|tradeoff)\b"
    r"|\.imp-tasks-triage-why\b"
    r"|\.imp-tasks-decision-(?:row|val|question)\b"
    r")",
    re.I | re.A,
)
_DC_INLINE_CSS_TPL_RE = re.compile(r"`([^`]*@media[^`]*)`", re.S | re.I)
_DC_ACTS_TOKEN_PAT = (
    r"(?:imp-decision-card-actions|card-actions|fw-row-actions|imp-tasks-triage-actions|decision-options)"
)
_DC_ACTS_VAR_RE = re.compile(
    rf"""(?:(?:const|let|var)\s+)?({_IC_REF_PAT})\s*=\s*[^;\n]*['"`][^'"`\n]*"""
    rf"""{_DC_ACTS_TOKEN_PAT}[^'"`\n]*['"`]""",
    re.A,
)
_DC_ACTS_CLS_RE = re.compile(
    rf"""({_IC_REF_PAT})\s*\.(?:className\s*=\s*['"`][^'"`\n]*{_DC_ACTS_TOKEN_PAT}"""
    rf"""|classList\.add\(\s*['"`]{_DC_ACTS_TOKEN_PAT}['"`])""",
    re.A,
)
_DC_BTN_ICON_ONLY_DEF_RE = re.compile(
    rf"""(?:(?:const|let|var)\s+)?({_IC_REF_PAT})\s*=\s*[^;\n]*\biconOnly\s*:\s*true\b""",
    re.A,
)
_DC_BTN_ICON_ONLY_SET_RE = re.compile(
    rf"""({_IC_REF_PAT})\s*(?:\?\.|\.)\s*(?:iconOnly\s*=\s*true\b"""
    r"""|setAttribute\(\s*['"`]icon-only['"`]"""
    r"""|toggleAttribute\(\s*['"`]icon-only['"`]\s*,\s*true\s*\))""",
    re.A,
)
_DC_HTML_ICON_ONLY_RE = re.compile(
    r"""(?:<imp-decision-card\b|imp-decision-card-actions|fw-row-actions|imp-tasks-triage-actions)[^`]{0,1200}<imp-button\b[^>]*\bicon-only\b""",
    re.I | re.S,
)
_DC_SET_LABELED_LINE_DEF_RE = re.compile(r"""\bfunction\s+setLabeledLine\s*\(""", re.A)


def _dc_enclosing_block(nc: str, sr: list[tuple[int, int]], pos: int) -> tuple[int, int]:
    depth = 0
    blk_s = -1
    for i in range(pos - 1, -1, -1):
        c = nc[i]
        if c not in "{}":
            continue
        if _pd_in_str(sr, i):
            continue
        if c == "}":
            depth += 1
        elif depth == 0:
            blk_s = i
            break
        else:
            depth -= 1
    if blk_s < 0:
        return (0, len(nc))
    depth = 1
    for i in range(blk_s + 1, len(nc)):
        c = nc[i]
        if c not in "{}":
            continue
        if _pd_in_str(sr, i):
            continue
        if c == "{":
            depth += 1
        else:
            depth -= 1
            if depth == 0:
                return (blk_s, i + 1)
    return (blk_s, len(nc))


def _dc_audit_css_text(rel_p: str, css_src: str, line_offset: int = 0) -> None:
    if "display" not in css_src.lower() or "none" not in css_src.lower():
        return
    clean = re.sub(r"/\*.*?\*/", lambda m: "\n" * m.group(0).count("\n"), css_src, flags=re.S)
    for _sel, _body, _ln, _anc in _iter_css_rules_linear(clean):
        if not any(_DC_MOBILE_MEDIA_RE.search(a) for a in _anc):
            continue
        if not _DC_DISPLAY_NONE_RE.search(_body):
            continue
        for _part in _split_css_commas(_sel):
            _p = _part.strip()
            if not _p or "[hidden]" in _p.lower():
                continue
            if _DC_CONTEXT_SEL_RE.search(_p):
                add_finding(
                    "ui-decision-card-contract",
                    f"{rel_p}:{line_offset + _ln}",
                    f"mobile `@media` rule hides decision-card context/subtitle selector `{_p}` via `display: none`; keep context lines visible",
                )


_dc_css_files: list[Path] = []
_dc_comp_css = ui_dir / "components" / "decision_card.css"
if _dc_comp_css.is_file():
    _dc_css_files.append(_dc_comp_css)
for _dc_pui in plugin_ui_dirs:
    for _dc_cp in sorted(_dc_pui.rglob("*.css")):
        if not _dc_cp.is_file():
            continue
        _dc_crel = _dc_cp.relative_to(root).as_posix()
        if any(_seg in f"/{_dc_crel}" for _seg in ("/dist/", "/tests/", "/__tests__/", "/node_modules/")):
            continue
        _dc_css_files.append(_dc_cp)
for _dc_cp in _dc_css_files:
    _dc_audit_css_text(
        _dc_cp.relative_to(root).as_posix(),
        _dc_cp.read_text(encoding="utf-8", errors="ignore"),
    )

_dc_ts_files: list[tuple[Path, str]] = []
_dc_comp_ts = ui_dir / "components" / "decision_card.ts"
if _dc_comp_ts.is_file():
    _dc_ts_files.append((_dc_comp_ts, "clients/web/components/decision_card.ts"))
_dc_ts_files.extend(_plugin_ui_ts_prod)
for _dc_ts, _dc_rel in _dc_ts_files:
    if _dc_rel.endswith(".d.ts") or "/__tests__/" in f"/{_dc_rel}" or "/node_modules/" in f"/{_dc_rel}":
        continue
    _dc_raw = _pd_raw_cache.get(_dc_rel)
    if _dc_raw is None:
        _dc_raw = _dc_ts.read_text(encoding="utf-8", errors="ignore")
    if "@media" in _dc_raw and "display" in _dc_raw.lower():
        for _tm in _DC_INLINE_CSS_TPL_RE.finditer(_dc_raw):
            _dc_audit_css_text(_dc_rel, _tm.group(1), _dc_raw.count("\n", 0, _tm.start()))

    _dc_nc, _dc_ns, _dc_sr = _pd_strip_cache.get(_dc_rel) or _pd_strip_ts(_dc_raw)

    if _dc_rel in _DC_ADOPTED_VIEWS:
        if "@imp/components/decision_card" not in _dc_raw:
            add_finding(
                "ui-decision-card-contract",
                _dc_rel,
                "adopted decision-card view must import `@imp/components/decision_card.js`",
            )
        for _banned in _DC_ADOPTED_VIEWS[_dc_rel]:
            _bre = re.compile(rf"(?<![A-Za-z0-9_-]){re.escape(_banned)}(?![A-Za-z0-9_-])")
            _bm = _bre.search(_dc_nc)
            if _bm:
                add_finding(
                    "ui-decision-card-contract",
                    f"{_dc_rel}:{_dc_nc.count(chr(10), 0, _bm.start()) + 1}",
                    f"bespoke decision-card helper/selector `{_banned}` is retired in `{_dc_rel}`; use `@imp/components/decision_card.js`",
                )
    elif _dc_rel.startswith(("packages/", "agent/ui/")) and _dc_rel not in _DC_LEGACY_SET_LABELED_LINE:
        _sm = _DC_SET_LABELED_LINE_DEF_RE.search(_dc_ns)
        if _sm:
            add_finding(
                "ui-decision-card-contract",
                f"{_dc_rel}:{_dc_ns.count(chr(10), 0, _sm.start()) + 1}",
                "bespoke `setLabeledLine` helper forbidden; import `setDecisionLine` from `@imp/components/decision_card.js`",
            )

    if (
        "imp-decision-card" in _dc_raw
        or "card-actions" in _dc_raw
        or "fw-row-actions" in _dc_raw
        or "imp-tasks-triage-actions" in _dc_raw
        or _dc_rel in _DC_ADOPTED_VIEWS
    ) and ("iconOnly" in _dc_raw or "icon-only" in _dc_raw):
        for _hm in _DC_HTML_ICON_ONLY_RE.finditer(_dc_nc):
            add_finding(
                "ui-decision-card-contract",
                f"{_dc_rel}:{_dc_nc.count(chr(10), 0, _hm.start()) + 1}",
                "unlabeled `icon-only` button forbidden inside `imp-decision-card` / `.imp-decision-card-actions`; use labeled actions",
            )
        _acts_scopes: dict[str, list[tuple[int, int]]] = {}
        for _rx in (_DC_ACTS_VAR_RE, _DC_ACTS_CLS_RE):
            for _am in _rx.finditer(_dc_nc):
                if _pd_in_str(_dc_sr, _am.start()):
                    continue
                _av = _am.group(1)
                _scope = (
                    (0, len(_dc_nc))
                    if _av.startswith("this.")
                    else _dc_enclosing_block(_dc_nc, _dc_sr, _am.start())
                )
                _acts_scopes.setdefault(_av, []).append(_scope)
        if _acts_scopes:
            _icon_only_scopes: list[tuple[str, int, int]] = []
            for _rx in (_DC_BTN_ICON_ONLY_DEF_RE, _DC_BTN_ICON_ONLY_SET_RE):
                for _bm in _rx.finditer(_dc_nc):
                    if _pd_in_str(_dc_sr, _bm.start()):
                        continue
                    _iv = _bm.group(1)
                    _is, _ie = (
                        (0, len(_dc_nc))
                        if _iv.startswith("this.")
                        else _dc_enclosing_block(_dc_nc, _dc_sr, _bm.start())
                    )
                    _icon_only_scopes.append((_iv, _is, _ie))
            for _av, _scopes in sorted(_acts_scopes.items()):
                _app_re = re.compile(
                    rf"(?<![A-Za-z0-9_$.]){re.escape(_av)}\s*(?:\?\.|\.)\s*(?:append|appendChild|replaceChildren)\s*\(",
                    re.A,
                )
                for _ap in _app_re.finditer(_dc_nc):
                    if _pd_in_str(_dc_sr, _ap.start()):
                        continue
                    if not any(_bs <= _ap.start() < _be for _bs, _be in _scopes):
                        continue
                    _arg_s, _arg_e = _ic_extract_callback(_dc_nc, _dc_sr, _ap.end())
                    _args_txt = _dc_nc[_arg_s:_arg_e]
                    if re.search(r"\biconOnly\s*:\s*true\b", _args_txt):
                        add_finding(
                            "ui-decision-card-contract",
                            f"{_dc_rel}:{_dc_nc.count(chr(10), 0, _ap.start()) + 1}",
                            f"unlabeled `iconOnly` button appended to decision-card action bar `{_av}`; use labeled actions",
                        )
                        continue
                    _reported_iv: set[str] = set()
                    for _iv, _is, _ie in _icon_only_scopes:
                        if _iv in _reported_iv or not (_is <= _ap.start() < _ie):
                            continue
                        _iv_base = _iv.split(".")[0]
                        if re.search(
                            rf"(?<![A-Za-z0-9_$.])(?:{re.escape(_iv)}|{re.escape(_iv_base)}\.btn)(?![A-Za-z0-9_$])",
                            _args_txt,
                        ):
                            _reported_iv.add(_iv)
                            add_finding(
                                "ui-decision-card-contract",
                                f"{_dc_rel}:{_dc_nc.count(chr(10), 0, _ap.start()) + 1}",
                                f"unlabeled `iconOnly` button `{_iv}` appended to decision-card action bar `{_av}`; use labeled actions",
                            )

# 10e: api-and-door-parity (DoorClass/sealConfirmHandler contract + zero raw fetch('/api/') in components/theme + client<->server route parity)
doors_ts = ui_dir / "core" / "doors.ts"
if doors_ts.is_file():
    dtxt = doors_ts.read_text(encoding="utf-8", errors="ignore")
    for req_sym in ("DoorClass", "sealConfirmHandler", "clampTaintedManifest", "canRead", "canWrite"):
        if req_sym not in dtxt:
            add_finding("api-and-door-parity", "clients/web/core/doors.ts", f"missing required v2 door contract `{req_sym}`")

for esm_sub in ("clients/web/components", "clients/web/theme"):
    p_sub = root / esm_sub
    if not p_sub.is_dir():
        continue
    for ts_file in sorted(p_sub.rglob("*.ts")):
        txt = ts_file.read_text(encoding="utf-8", errors="ignore")
        if "/api/" not in txt:
            continue
        rel = ts_file.relative_to(root).as_posix()
        for lineno, line in enumerate(txt.splitlines(), 1):
            if "/api/" not in line:
                continue
            code = strip_line_comment(line)
            if re.search(r"""\bfetch\s*\(\s*['"`]/api/""", code):
                add_finding("api-and-door-parity", f"{rel}:{lineno}", "direct `fetch('/api/...')` forbidden in components/theme; route via `@imp/core/state`")

server_api_routes = set()
_store_http_src = state_dir / "http" / "src"
_has_store_http = _store_http_src.is_dir()
_route_rs_files = list(_ui_src_rs_files)
if _has_store_http:
    _route_rs_files.extend(sorted(_store_http_src.rglob("*.rs")))
for rs_file in _route_rs_files:
    _rs_txt = rs_file.read_text(encoding="utf-8", errors="ignore")
    if ".route(" in _rs_txt and "/api/" in _rs_txt:
        server_api_routes.update(re.findall(r'\.route\(\s*"(/api/[^"]+)"', _rs_txt))
if server_api_routes:
    _client_api_re = re.compile(r"""['"`](/api/[a-zA-Z0-9_/-]+)""")
    _server_param_bases = {sr.split("{")[0].rstrip("/") for sr in server_api_routes if "{" in sr}
    _server_param_prefixes = tuple(b + "/" for b in _server_param_bases)
    # Zero-tolerance live StaticUiHost + store_http namespaces (all store_http routes live under
    # /api/v1/*, /api/auth/*, /api/push/*, /api/hello; /stores/{id} proxies strip the prefix).
    _live_api_prefixes = (
        "/api/v1/",
        "/api/frame",
        "/api/mvp/",
        "/api/version",
        "/api/hello",
        "/api/auth/",
        "/api/push/",
    )
    # Strict monotonic frozen cap on retired-v1 dual-mode TS fallback literals (W5.3) until the
    # dedicated post-W5.3 TS cleanup strips legacy v1 client branches. Only applies when
    # state/http/src is present so synthetic clients/web/src-only test workspaces hard-fail all
    # unknown client routes.
    _MAX_RETIRED_V1_API_LITERALS = 318
    _retired_v1_hits: list[tuple[str, str]] = []
    for ts_file in sorted(
        [p for ts_sub in ("clients/web/core", "clients/web/components", "clients/web/theme") for p in _fe_ts_by_rel.get(ts_sub, ())]
        + _plugin_ui_ts_posix_prod
    ):
        txt = ts_file.read_text(encoding="utf-8", errors="ignore")
        if "/api/" not in txt:
            continue
        rel = ts_file.relative_to(root).as_posix()
        for lineno, line in enumerate(txt.splitlines(), 1):
            if "/api/" not in line:
                continue
            code = strip_line_comment(line)
            for m_api in _client_api_re.finditer(code):
                c_route = m_api.group(1)
                matched = (
                    c_route in server_api_routes
                    or c_route in _server_param_bases
                    or c_route.startswith(_server_param_prefixes)
                    or (c_route.endswith("/") and any(sr.startswith(c_route) for sr in server_api_routes))
                )
                if not matched:
                    if not _has_store_http or c_route.startswith(_live_api_prefixes):
                        add_finding("api-and-door-parity", f"{rel}:{lineno}", f"client references unknown server route `{c_route}`")
                    else:
                        _retired_v1_hits.append((f"{rel}:{lineno}", c_route))
    if _has_store_http and len(_retired_v1_hits) > _MAX_RETIRED_V1_API_LITERALS:
        add_finding(
            "api-and-door-parity",
            "tools/verify/doctor.sh",
            f"retired-v1 `/api/*` TS literal count {len(_retired_v1_hits)} exceeds frozen monotonic cap {_MAX_RETIRED_V1_API_LITERALS} (route new calls via Direct-Store `/api/v1/*`)",
        )

# 10f: feature-map-sync (unified flywheel skill UI architecture + feature-map forward coverage & reverse path freshness)
ui_skill_md = root / "packages" / "flywheel" / "skills" / "flywheel" / "references" / "ui-architecture.md"
ui_fmap_md = root / "packages" / "flywheel" / "skills" / "flywheel" / "references" / "ui-feature-map.md"
if not ui_skill_md.is_file() or not ui_fmap_md.is_file():
    add_finding("feature-map-sync", "packages/flywheel/skills/flywheel/references/", "missing ui-architecture.md or ui-feature-map.md")
else:
    fmap_txt = ui_fmap_md.read_text(encoding="utf-8")
    for sub in ("theme", "core", "components", "static", "skills"):
        sdir = ui_dir / sub
        if sdir.is_dir() and f"clients/web/{sub}/" not in fmap_txt:
            add_finding("feature-map-sync", "packages/flywheel/skills/flywheel/references/ui-feature-map.md", f"missing inventory coverage for `clients/web/{sub}/`")
    for plug_ui in ([agent_dir / "ui"] if (agent_dir / "ui").is_dir() else []) + sorted(plugins_dir.glob("*/ui")):
        if plug_ui.is_dir() and not _is_codegen_only_pkg_ui(plug_ui):
            plug_ui_rel = plug_ui.relative_to(root).as_posix() + "/"
            if plug_ui_rel not in fmap_txt:
                add_finding("feature-map-sync", "packages/flywheel/skills/flywheel/references/ui-feature-map.md", f"missing plugin UI coverage for `{plug_ui_rel}`")
    ui_core_dir = ui_dir / "core"
    if ui_core_dir.is_dir():
        for core_sub in sorted(d.name for d in ui_core_dir.iterdir() if d.is_dir() and d.name != "dist"):
            if f"clients/web/core/{core_sub}/" not in fmap_txt:
                add_finding("feature-map-sync", "packages/flywheel/skills/flywheel/references/ui-feature-map.md", f"missing core runtime module `clients/web/core/{core_sub}/`")
    for m_path in re.finditer(r"`((?:agent|clients|ui|state|packages|plugins|skills)/[a-zA-Z0-9_./-]+)`", fmap_txt):
        cited = m_path.group(1).rstrip("/")
        if "*" in cited or ".." in cited:
            continue
        if not (root / cited).exists():
            add_finding("feature-map-sync", "packages/flywheel/skills/flywheel/references/ui-feature-map.md", f"stale cited path `{cited}` does not exist on disk")

# 10f-toml: canonical machine-readable specs/feature-map.toml schema, forward coverage & path freshness
_fmap_toml = root / "specs" / "feature-map.toml"
if _fmap_toml.is_file() and tomllib is not None:
    _fmap_rel = "specs/feature-map.toml"
    try:
        _fmap_data = tomllib.loads(_fmap_toml.read_text(encoding="utf-8"))
    except Exception as _fmap_exc:
        add_finding("feature-map-sync", _fmap_rel, f"invalid TOML: {_fmap_exc}")
    else:
        if _fmap_data.get("schema_version") != 1:
            add_finding("feature-map-sync", _fmap_rel, "expected schema_version = 1")
        _fm_seen: set[str] = set()
        _fm_paths: set[str] = set()
        _fm_surfaces = {"web", "mobile", "cli", "sdk", "plugin"}
        _fm_statuses = {"implemented", "partial", "degraded", "planned", "deprecated"}
        _fm_tiers = {"core_keep", "opt_in_keep", "candidate_cruft", "deprecated"}
        for _fe in _fmap_data.get("feature", []) or []:
            if not isinstance(_fe, dict):
                add_finding("feature-map-sync", _fmap_rel, "[[feature]] entry must be a table")
                continue
            _fid = _fe.get("id")
            if not isinstance(_fid, str) or not re.fullmatch(r"[a-z0-9][a-z0-9._-]{0,127}", _fid):
                add_finding("feature-map-sync", _fmap_rel, f"invalid feature id {_fid!r}")
                continue
            if _fid in _fm_seen:
                add_finding("feature-map-sync", _fmap_rel, f"duplicate feature id `{_fid}`")
            _fm_seen.add(_fid)
            if _fe.get("surface") not in _fm_surfaces:
                add_finding("feature-map-sync", _fmap_rel, f"`{_fid}` invalid surface {_fe.get('surface')!r}")
            if _fe.get("status") not in _fm_statuses:
                add_finding("feature-map-sync", _fmap_rel, f"`{_fid}` invalid status {_fe.get('status')!r}")
            if _fe.get("tier") not in _fm_tiers:
                add_finding("feature-map-sync", _fmap_rel, f"`{_fid}` invalid tier {_fe.get('tier')!r}")
            _fps = _fe.get("paths")
            if not isinstance(_fps, list) or not _fps:
                add_finding("feature-map-sync", _fmap_rel, f"`{_fid}` paths must be a non-empty list")
            else:
                for _p in _fps:
                    if not isinstance(_p, str) or not _p or _p.startswith("/") or _p.endswith("/") or "\\" in _p or ".." in _p.split("/") or not (root / _p).exists():
                        add_finding("feature-map-sync", _fmap_rel, f"`{_fid}` stale or invalid path {_p!r}")
                    else:
                        _fm_paths.add(_p)
            _tl = _fe.get("test_layers")
            if not isinstance(_tl, dict):
                add_finding("feature-map-sync", _fmap_rel, f"`{_fid}` missing [feature.test_layers]")
            else:
                for _lk in ("l1_unit", "l2_ui", "l3_e2e"):
                    _lv = _tl.get(_lk)
                    if _lv in ("missing", "na"):
                        continue
                    if not isinstance(_lv, list) or not _lv:
                        add_finding("feature-map-sync", _fmap_rel, f"`{_fid}.{_lk}` must be 'missing', 'na', or non-empty path list")
                    else:
                        for _p in _lv:
                            if not isinstance(_p, str) or not _p or _p.startswith("/") or _p.endswith("/") or "\\" in _p or ".." in _p.split("/") or not (root / _p).exists():
                                add_finding("feature-map-sync", _fmap_rel, f"`{_fid}.{_lk}` stale or invalid test path {_p!r}")
        if (agent_dir / "plugin.toml").is_file() and "agent" not in _fm_paths:
            add_finding("feature-map-sync", _fmap_rel, "unmapped package `agent`")
        for _fm_base, _fm_pfx in ((plugins_dir, "packages"), (state_dir, "state")):
            if _fm_base.is_dir():
                for _pkg in sorted(_fm_base.iterdir()):
                    if _pkg.is_dir() and f"{_fm_pfx}/{_pkg.name}" not in _fm_paths:
                        add_finding("feature-map-sync", _fmap_rel, f"unmapped package `{_fm_pfx}/{_pkg.name}`")
        _wf_dir = root / ".github" / "workflows"
        if _wf_dir.is_dir():
            for _wf in sorted(_wf_dir.glob("*.yml")):
                if f".github/workflows/{_wf.name}" not in _fm_paths:
                    add_finding("feature-map-sync", _fmap_rel, f"unmapped workflow `.github/workflows/{_wf.name}`")

# 10g: bundle-and-supply-chain (zero external CDN script/style imports; sealed <imp-frame> CSP; retired /widget_frame guard; bundle size budget; zero npm deps)
for _npm_root_name in sorted(FORBIDDEN_NPM_FILES):
    if (root / _npm_root_name).exists():
        _npm_reported.add(_npm_root_name)
        add_finding("dep-budget", _npm_root_name, "forbidden npm/JS package manifest or lockfile (zero-npm-dep repo)")
if (root / "node_modules").exists():
    _npm_reported.add("node_modules")
    add_finding("dep-budget", "node_modules", "forbidden node_modules directory (zero-npm-dep repo)")
for _npm_dir in [ui_dir, mobile_dir] + plugin_ui_dirs:
    if not _npm_dir.is_dir():
        continue
    for _dp, _dns, _fns in os.walk(_npm_dir):
        if "node_modules" in _dns:
            _nm_rel = (Path(_dp) / "node_modules").relative_to(root).as_posix()
            _npm_reported.add(_nm_rel)
            add_finding("dep-budget", _nm_rel, "forbidden node_modules directory (zero-npm-dep UI)")
        _dns[:] = sorted(d for d in _dns if d not in (".git", ".jj", "target", "node_modules", "__pycache__"))
        for _fn in sorted(_fns):
            if _fn in FORBIDDEN_NPM_FILES:
                _f_rel = (Path(_dp) / _fn).relative_to(root).as_posix()
                _npm_reported.add(_f_rel)
                add_finding("dep-budget", _f_rel, f"forbidden `{_fn}` in UI tree (zero-npm-dep UI)")

for sub_dir in [ui_dir / "theme", ui_dir / "components", ui_dir / "core", ui_dir / "skills", mobile_dir] + plugin_ui_dirs:
    if not sub_dir.is_dir():
        continue
    for fpath in sorted(sub_dir.rglob("*")):
        if fpath.suffix not in (".ts", ".css", ".html") or "/dist/" in fpath.as_posix() or "/tests/" in fpath.as_posix() or not fpath.is_file():
            continue
        rel = fpath.relative_to(root).as_posix()
        txt = fpath.read_text(encoding="utf-8", errors="ignore")
        if ("http://" in txt or "https://" in txt) and re.search(r"""(?:<script[^>]+src=|<link[^>]+href=|@import\s+(?:url\(\s*)?|from\s+|import\s*\(\s*)['"]https?://""", txt):
            add_finding("bundle-and-supply-chain", rel, "forbidden external http(s) script/stylesheet/module import")

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(sys.argv[4]).resolve()))
from _js_minify import (  # noqa: E402
    EXCLUDED_CORE_BUDGET_REL as excluded_v2_core_rel,
    compute_asset_manifest_hash,
    minify_css,
    minify_js_bytes as _raw_minify_js_bytes,
    tokenize_js,
)

_MINIFY_JS_CACHE: dict[str, bytes] = {}


def minify_js_bytes(src: str) -> bytes:
    cached = _MINIFY_JS_CACHE.get(src)
    if cached is None:
        cached = _raw_minify_js_bytes(src)
        _MINIFY_JS_CACHE[src] = cached
    return cached

# Collect v2 @imp/core ESM outputs across clients/web/core/dist/**/*.js and clients/web/core/*/dist/*.js.
v2_core_map: dict[str, Path] = {}
core_dist_dir = ui_dir / "core" / "dist"
if core_dist_dir.is_dir():
    for p in sorted(core_dist_dir.rglob("*.js")):
        rel_c = p.relative_to(core_dist_dir).as_posix()
        if rel_c in excluded_v2_core_rel:
            continue
        v2_core_map[rel_c] = p
core_src_dir = ui_dir / "core"
if core_src_dir.is_dir():
    for sub in sorted(d for d in core_src_dir.iterdir() if d.is_dir() and d.name not in ("dist", "tests")):
        sub_dist = sub / "dist"
        if not sub_dist.is_dir():
            continue
        for p in sorted(sub_dist.glob("*.js")):
            rel_c = f"{sub.name}/{p.name}"
            if rel_c in excluded_v2_core_rel:
                continue
            v2_core_map.setdefault(rel_c, p)

# Unmangled comment/whitespace-stripped budgets (clients/web/SPEC.md §1.2 & §8.4; zero-bundler tsc build does
# not mangle identifiers; excludes legacy pre-M6 files, plot_math.js, sw.js, and transports/memory.js):
#   - per-module clients/web/core/dist/**/*.js      <= 12 KiB (12 * 1024 B) stripped-gz (incl. state.js)
#   - main-thread 28-module @imp/core      <= 116 KiB (116 * 1024 B) joint stripped-gz (excl. off-main-thread host/sse_worker.js)
#   - cumulative 29-module @imp/core       <= 124 KiB (124 * 1024 B) joint stripped-gz (incl. lazy & host/sse_worker.js)
OFF_MAIN_THREAD_CORE_REL = frozenset({"host/sse_worker.js"})
v2_core_stripped: list[bytes] = []
v2_core_main_stripped: list[bytes] = []
for rel_c in sorted(v2_core_map):
    p = v2_core_map[rel_c]
    stripped = minify_js_bytes(p.read_text(encoding="utf-8", errors="ignore"))
    v2_core_stripped.append(stripped)
    if rel_c not in OFF_MAIN_THREAD_CORE_REL:
        v2_core_main_stripped.append(stripped)
    mod_gz = len(gzip.compress(stripped, compresslevel=9, mtime=0))
    if mod_gz > CORE_MODULE_BUDGET_GZ:
        add_finding(
            "bundle-and-supply-chain",
            p.relative_to(root).as_posix(),
            f"@imp/core module '{rel_c}' {mod_gz}B stripped-gz exceeds 12KiB ({CORE_MODULE_BUDGET_GZ}B) per-module budget (clients/web/SPEC.md §1.2)",
        )

v2_core_main_gz_bytes = (
    len(gzip.compress(b"\n".join(v2_core_main_stripped), compresslevel=9, mtime=0))
    if v2_core_main_stripped
    else 0
)
if v2_core_main_gz_bytes > CORE_MAIN_THREAD_BUDGET_GZ:
    add_finding(
        "bundle-and-supply-chain",
        "clients/web/core/dist/",
        f"@imp/core main-thread unmangled-stripped bundle {v2_core_main_gz_bytes}B gz exceeds 116KiB ({CORE_MAIN_THREAD_BUDGET_GZ}B) budget (excl. host/sse_worker.js; specs/offline.md §1)",
    )

v2_core_gz_bytes = (
    len(gzip.compress(b"\n".join(v2_core_stripped), compresslevel=9, mtime=0))
    if v2_core_stripped
    else 0
)
if v2_core_gz_bytes > CORE_TOTAL_BUDGET_GZ:
    add_finding(
        "bundle-and-supply-chain",
        "clients/web/core/dist/",
        f"@imp/core cumulative unmangled-stripped bundle {v2_core_gz_bytes}B gz exceeds 124KiB ({CORE_TOTAL_BUDGET_GZ}B) budget (clients/web/SPEC.md §1.2)",
    )

# Flagship Exemplar #12 hard budget: <imp-plot> (plot.js + plot.css) + plot_math.js <= 18 KiB stripped-gz (clients/web/SPEC.md §1.2, §7.2.2, §8.4).
PLOT_TOTAL_BUDGET_GZ = 18 * 1024
plot_math_js = ui_dir / "core" / "dist" / "plot_math.js"
plot_comp_js = ui_dir / "components" / "dist" / "plot.js"
plot_comp_css = ui_dir / "components" / "plot.css"
if plot_math_js.is_file() and plot_comp_js.is_file() and plot_comp_css.is_file():
    plot_total_gz = (
        len(gzip.compress(minify_js_bytes(plot_math_js.read_text(encoding="utf-8", errors="ignore")), compresslevel=9, mtime=0))
        + len(gzip.compress(minify_js_bytes(plot_comp_js.read_text(encoding="utf-8", errors="ignore")), compresslevel=9, mtime=0))
        + len(gzip.compress(minify_css(plot_comp_css.read_text(encoding="utf-8", errors="ignore")).encode("utf-8"), compresslevel=9, mtime=0))
    )
    if plot_total_gz > PLOT_TOTAL_BUDGET_GZ:
        add_finding(
            "bundle-and-supply-chain",
            "clients/web/components/dist/plot.js",
            f"<imp-plot> (plot.js + plot.css) + plot_math.js {plot_total_gz}B stripped-gz exceeds 18KiB ({PLOT_TOTAL_BUDGET_GZ}B) budget (clients/web/SPEC.md §1.2, §7.2.2)",
        )

# Per-module <= 12 KiB unmangled-stripped gz gate across v2 @imp/components (.js & paired .css; clients/web/SPEC.md §1.2).
comp_src_dir = ui_dir / "components"
comp_dist_dir = comp_src_dir / "dist"
if comp_dist_dir.is_dir():
    v2_comp_stems = sorted({p.stem for p in comp_src_dir.glob("*.css")} | ({"element"} if (comp_dist_dir / "element.js").is_file() else set()))
    for stem in v2_comp_stems:
        cp = comp_dist_dir / f"{stem}.js"
        if cp.is_file():
            c_js_gz = len(gzip.compress(minify_js_bytes(cp.read_text(encoding="utf-8", errors="ignore")), compresslevel=9, mtime=0))
            if c_js_gz > CORE_MODULE_BUDGET_GZ:
                add_finding(
                    "bundle-and-supply-chain",
                    cp.relative_to(root).as_posix(),
                    f"@imp/components module '{stem}.js' {c_js_gz}B stripped-gz exceeds 12KiB ({CORE_MODULE_BUDGET_GZ}B) per-module budget",
                )
        css_p = comp_src_dir / f"{stem}.css"
        if css_p.is_file():
            c_css_gz = len(gzip.compress(minify_css(css_p.read_text(encoding="utf-8", errors="ignore")).encode("utf-8"), compresslevel=9, mtime=0))
            if c_css_gz > CORE_MODULE_BUDGET_GZ:
                add_finding(
                    "bundle-and-supply-chain",
                    css_p.relative_to(root).as_posix(),
                    f"@imp/components stylesheet '{stem}.css' {c_css_gz}B stripped-gz exceeds 12KiB ({CORE_MODULE_BUDGET_GZ}B) per-module budget",
                )


# Hard gzipped budgets for theme.css (<= 4 KiB), boot.css (<= 8 KiB), & critical boot pack (<= 30 KiB)
# plus deterministic asset_manifest.json + embedded_assets.in integrity gate (clients/web/SPEC.md §1.2 & §8.4).
has_v2_theme = (ui_dir / "theme" / "tokens.css").is_file()
packed_theme_css = ui_dir / "dist" / "theme.css"
packed_boot_css = ui_dir / "dist" / "boot.css"
packed_boot_js = ui_dir / "dist" / "boot.js"
packed_index_html = ui_dir / "dist" / "index.html"
packed_manifest = ui_dir / "dist" / "asset_manifest.json"
packed_embedded = ui_dir / "dist" / "embedded_assets.in"
theme_css_gz = 0
boot_css_gz = 0
if packed_theme_css.is_file():
    theme_css_gz = len(gzip.compress(packed_theme_css.read_bytes(), compresslevel=9, mtime=0))
    if theme_css_gz > 4 * 1024:
        add_finding(
            "bundle-and-supply-chain",
            "clients/web/dist/theme.css",
            f"packed theme.css {theme_css_gz}B gz exceeds 4KiB ({4 * 1024}B) budget (clients/web/SPEC.md §1.2)",
        )
elif has_v2_theme:
    add_finding("bundle-and-supply-chain", "clients/web/dist/theme.css", "missing packed clients/web/dist/theme.css (run clients/web/scripts/build_frontend.sh)")

if packed_boot_css.is_file():
    boot_css_gz = len(gzip.compress(packed_boot_css.read_bytes(), compresslevel=9, mtime=0))
    if boot_css_gz > 8 * 1024:
        add_finding(
            "bundle-and-supply-chain",
            "clients/web/dist/boot.css",
            f"packed boot.css {boot_css_gz}B gz exceeds 8KiB ({8 * 1024}B) budget (clients/web/SPEC.md §1.2)",
        )

if packed_boot_js.is_file():
    boot_js_gz = len(
        gzip.compress(
            minify_js_bytes(packed_boot_js.read_text(encoding="utf-8", errors="ignore")),
            compresslevel=9,
            mtime=0,
        )
    )
    index_html_gz = (
        len(gzip.compress(packed_index_html.read_bytes(), compresslevel=9, mtime=0))
        if packed_index_html.is_file()
        else 0
    )
    critical_boot_gz = index_html_gz + theme_css_gz + boot_css_gz + boot_js_gz
    if critical_boot_gz > 30 * 1024:
        add_finding(
            "bundle-and-supply-chain",
            "clients/web/dist/boot.js",
            f"critical boot pack {critical_boot_gz}B gz exceeds 30KiB ({30 * 1024}B) budget (clients/web/SPEC.md §1.2)",
        )
elif has_v2_theme:
    add_finding("bundle-and-supply-chain", "clients/web/dist/boot.js", "missing packed clients/web/dist/boot.js (run clients/web/scripts/build_frontend.sh)")

if packed_manifest.is_file():
    try:
        mdata = json.loads(packed_manifest.read_text(encoding="utf-8"))
        mhash = mdata.get("asset_manifest_hash", "")
        massets = mdata.get("assets", {})
        if not (isinstance(mhash, str) and re.fullmatch(r"[0-9a-f]{16}", mhash)) or mdata.get("ui_version") != mhash:
            add_finding("bundle-and-supply-chain", "clients/web/dist/asset_manifest.json", "asset_manifest_hash/ui_version must be matching 16-hex SHA-256 prefix")
        elif isinstance(massets, dict) and massets and compute_asset_manifest_hash(massets) != mhash:
            add_finding("bundle-and-supply-chain", "clients/web/dist/asset_manifest.json", f"asset_manifest_hash '{mhash}' does not match canonical hash of assets table")
        if not isinstance(massets, dict) or "ui/boot.js" not in massets or "ui/theme.css" not in massets:
            add_finding("bundle-and-supply-chain", "clients/web/dist/asset_manifest.json", "asset_manifest.json must declare ui/boot.js and ui/theme.css")
        elif any(not k.startswith("ui/") or k.startswith("ui/gallery/") or ".." in k.split("/") for k in massets):
            add_finding("bundle-and-supply-chain", "clients/web/dist/asset_manifest.json", "asset_manifest.json must contain strictly non-gallery ui/* assets")
        elif packed_embedded.is_file():
            emb_keys = set(re.findall(r'path:\s*"([^"]+)"', packed_embedded.read_text(encoding="utf-8")))
            if emb_keys != set(massets):
                add_finding("bundle-and-supply-chain", "clients/web/dist/embedded_assets.in", "embedded_assets.in keys drifted from asset_manifest.json (run clients/web/scripts/build_frontend.sh)")
        elif has_v2_theme:
            add_finding("bundle-and-supply-chain", "clients/web/dist/embedded_assets.in", "missing clients/web/dist/embedded_assets.in (run clients/web/scripts/build_frontend.sh)")
    except Exception as exc:
        add_finding("bundle-and-supply-chain", "clients/web/dist/asset_manifest.json", f"invalid asset_manifest.json: {exc}")
elif has_v2_theme:
    add_finding("bundle-and-supply-chain", "clients/web/dist/asset_manifest.json", "missing clients/web/dist/asset_manifest.json (run clients/web/scripts/build_frontend.sh)")

# Shift-left plugin UI <= 12 KiB (12,288 B) raw-gz per-module cap (matching
# plugins/{swarm,diff,views}/ui/tests/*.test.ts) and strict 1:1 [ui].assets parity.
if plugins_dir.is_dir():
    _plugin_gz_targets: list[Path] = []
    _swarm_dist = plugins_dir / "swarm" / "ui" / "dist"
    if _swarm_dist.is_dir():
        _plugin_gz_targets.extend(
            p for p in sorted(_swarm_dist.iterdir()) if p.is_file() and not p.is_symlink()
        )
    _diff_dist = plugins_dir / "diff" / "ui" / "dist"
    if _diff_dist.is_dir():
        _plugin_gz_targets.extend(
            p for p in sorted(_diff_dist.glob("*.js")) if p.is_file() and not p.is_symlink()
        )
    _diff_css = plugins_dir / "diff" / "ui" / "diff.css"
    if _diff_css.is_file() and not _diff_css.is_symlink():
        _plugin_gz_targets.append(_diff_css)
    _views_dist = plugins_dir / "views" / "ui" / "dist"
    if _views_dist.is_dir():
        _plugin_gz_targets.extend(
            p for p in sorted(_views_dist.glob("*.js")) if p.is_file() and not p.is_symlink()
        )
    if _plugin_gz_targets:
        _prefetch_bytes(_plugin_gz_targets)
        _plugin_gz_blobs = [p.read_bytes() for p in _plugin_gz_targets]
        if len(_plugin_gz_blobs) >= 16:
            from concurrent.futures import ThreadPoolExecutor as _PlugGzPool

            with _PlugGzPool(max_workers=min(4, os.cpu_count() or 1)) as _pg_ex:
                _plugin_gz_sizes = list(
                    _pg_ex.map(
                        lambda b: len(gzip.compress(b, compresslevel=9, mtime=0)),
                        _plugin_gz_blobs,
                    )
                )
        else:
            _plugin_gz_sizes = [
                len(gzip.compress(b, compresslevel=9, mtime=0))
                for b in _plugin_gz_blobs
            ]
        for _pg_p, _pg_gz in zip(_plugin_gz_targets, _plugin_gz_sizes):
            if _pg_gz > CORE_MODULE_BUDGET_GZ:
                _pg_rel = _pg_p.relative_to(root).as_posix()
                _pg_over = _pg_gz - CORE_MODULE_BUDGET_GZ
                add_finding(
                    "bundle-and-supply-chain",
                    _pg_rel,
                    f"plugin UI asset '{_pg_rel}' {_pg_gz}B raw-gz exceeds 12KiB ({CORE_MODULE_BUDGET_GZ}B) per-module cap (+{_pg_over}B)",
                )

    for _am_toml in ([agent_dir / "plugin.toml"] if (agent_dir / "plugin.toml").exists() else []) + sorted(plugins_dir.glob("*/plugin.toml")):
        if _am_toml.parent.is_symlink() or _am_toml.is_symlink() or not _am_toml.is_file():
            continue
        _am_raw = _am_toml.read_text(encoding="utf-8", errors="ignore")
        if "assets" not in _am_raw:
            continue
        _am_rel = _am_toml.relative_to(root).as_posix()
        if tomllib is None:
            add_finding(
                "bundle-and-supply-chain",
                _am_rel,
                "Python >= 3.11 (tomllib) required to validate [ui].assets parity",
            )
            continue
        try:
            _am_data = tomllib.loads(_am_raw)
        except Exception as _am_exc:
            add_finding(
                "bundle-and-supply-chain",
                _am_rel,
                f"invalid plugin.toml TOML while checking [ui].assets: {_am_exc}",
            )
            continue
        _am_ui = _am_data.get("ui")
        if not isinstance(_am_ui, dict) or "assets" not in _am_ui:
            continue
        _am_assets = _am_ui["assets"]
        if not isinstance(_am_assets, list) or any(not isinstance(_a, str) for _a in _am_assets):
            add_finding(
                "bundle-and-supply-chain",
                _am_rel,
                "[ui].assets must be an array of string paths (`ui/dist/<file>`)",
            )
            continue
        _am_dist = _am_toml.parent / "ui" / "dist"
        _am_expected = (
            sorted(
                f"ui/dist/{_f.name}"
                for _f in _am_dist.iterdir()
                if _f.is_file() and not _f.is_symlink()
            )
            if _am_dist.is_dir()
            else []
        )
        _am_counts: dict[str, int] = {}
        for _a in _am_assets:
            _am_counts[_a] = _am_counts.get(_a, 0) + 1
        _am_dups = sorted(k for k, v in _am_counts.items() if v > 1)
        if _am_dups:
            add_finding(
                "bundle-and-supply-chain",
                _am_rel,
                f"[ui].assets contains duplicate entry/entries: {', '.join(_am_dups)}",
            )
        _am_declared_set = set(_am_assets)
        _am_expected_set = set(_am_expected)
        _am_missing = sorted(_am_expected_set - _am_declared_set)
        if _am_missing:
            add_finding(
                "bundle-and-supply-chain",
                _am_rel,
                f"[ui].assets missing {len(_am_missing)} ui/dist file(s): {', '.join(_am_missing)}",
            )
        _am_extra = sorted(_am_declared_set - _am_expected_set)
        if _am_extra:
            add_finding(
                "bundle-and-supply-chain",
                _am_rel,
                f"[ui].assets lists {len(_am_extra)} extra/stale or non-`ui/dist/<file>` entry/entries: {', '.join(_am_extra)}",
            )

# @doctor-section:ui-end

# Shift-left plugin EMBEDDED_UI_ASSETS completeness: every plugin declaring
# `EMBEDDED_UI_ASSETS` in `plugins/<p>/src/lib.rs` (e.g. models, speech2text, swarm,
# workbench) must embed every `plugins/<p>/ui/dist/*.{js,css}` file AND every relative
# `./` (or `../`) ESM import/re-export target inside its embedded `.js` assets so
# standalone binaries without an on-disk `plugins/<p>/` tree never 404 on `/plugin-assets/*`.
if plugins_dir.is_dir() or agent_dir.is_dir():
    import posixpath as _emb_posixpath

    _emb_block_re = re.compile(
        r"pub\s+const\s+EMBEDDED_UI_ASSETS\s*:\s*&\[\(&str,\s*&\[u8\]\)\]\s*=\s*&\[(.*?)\];",
        re.DOTALL,
    )
    _emb_entry_re = re.compile(
        r'\(\s*"([^"]+)"\s*,\s*include_bytes!\(\s*"([^"]+)"\s*\)\s*,?\s*\)',
        re.DOTALL,
    )
    _js_lex_re = re.compile(
        r"""//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|[A-Za-z_$][A-Za-z0-9_$]*|[(){}\[\];,.]|\S""",
        re.DOTALL,
    )

    def _extract_rel_esm_specs(src: str) -> list[str]:
        last_rel = max(src.rfind("'./"), src.rfind('"./'), src.rfind("'../"), src.rfind('"../'))
        if last_rel < 0 or ("import" not in src and "export" not in src):
            return []
        toks: list[str] = []
        for m in _js_lex_re.finditer(src):
            if m.start() > last_rel:
                break
            t = m.group(0)
            if not (t.startswith("//") or t.startswith("/*")):
                toks.append(t)
        specs: list[str] = []
        n = len(toks)
        i = 0
        while i < n:
            tok = toks[i]
            prev = toks[i - 1] if i > 0 else ""
            if tok == "import" and prev != ".":
                if i + 1 < n and toks[i + 1][:1] in ("'", '"'):
                    specs.append(toks[i + 1][1:-1])
                    i += 2
                    continue
                if i + 2 < n and toks[i + 1] == "(" and toks[i + 2][:1] in ("'", '"'):
                    specs.append(toks[i + 2][1:-1])
                    i += 3
                    continue
                j = i + 1
                while j < n and toks[j] != ";":
                    if toks[j] == "from" and j + 1 < n and toks[j + 1][:1] in ("'", '"'):
                        specs.append(toks[j + 1][1:-1])
                        j += 2
                        break
                    j += 1
                i = j
                continue
            if tok == "export" and prev != ".":
                j = i + 1
                if j < n and toks[j] == "type":
                    j += 1
                if j < n and toks[j] in ("{", "*"):
                    depth = 0
                    while j < n and toks[j] != ";":
                        if toks[j] == "{":
                            depth += 1
                        elif toks[j] == "}":
                            depth = max(0, depth - 1)
                        elif depth == 0 and toks[j] == "from" and j + 1 < n and toks[j + 1][:1] in ("'", '"'):
                            specs.append(toks[j + 1][1:-1])
                            break
                        elif depth == 0 and toks[j] not in ("*", "as") and not toks[j].isidentifier():
                            break
                        j += 1
            i += 1
        return [s for s in specs if s.startswith("./") or s.startswith("../")]

    _pack_block_re = re.compile(
        r"pub\s+const\s+ASSETS\s*:\s*EmbeddedPluginAssetSlice\s*=\s*&\[(.*?)\];",
        re.S,
    )
    _emb_packs_dir = ui_dir / "embedded_assets" / "src" / "plugins"
    _seen_emb_packs: set[str] = set()
    for pack_rs in (sorted(_emb_packs_dir.glob("*.rs")) if _emb_packs_dir.is_dir() else ()):
        if pack_rs.name == "mod.rs":
            continue
        pname = pack_rs.stem
        _seen_emb_packs.add(pname)
        pdir = agent_dir if pname == "agents" else (plugins_dir / pname)
        prel = "agent" if pname == "agents" else f"packages/{pname}"
        rel_pack = pack_rs.relative_to(root).as_posix()
        if diff_scoped and not run_ui and rel_pack not in _diff_files and not _diff_touches_prefix(f"{prel}/"):
            continue
        pack_txt = pack_rs.read_text(encoding="utf-8", errors="ignore")
        m_blk = _pack_block_re.search(pack_txt)
        if not m_blk:
            add_finding(
                "plugin-embedded-ui-assets",
                rel_pack,
                "could not parse `pub const ASSETS: EmbeddedPluginAssetSlice = &[...];` table",
            )
            continue
        # v2 packages (`package.toml` + `[slots.ui]`) keep the UI manifest at `ui/plugin.toml`.
        manifest_rel = (
            "ui/plugin.toml"
            if not (pdir / "plugin.toml").is_file() and (pdir / "package.toml").is_file()
            else "plugin.toml"
        )
        if not (pdir / manifest_rel).is_file():
            add_finding(
                "plugin-embedded-ui-assets",
                rel_pack,
                f"embedded UI asset pack `{pname}` missing backing `{prel}/plugin.toml`",
            )
            continue
        entries = _emb_entry_re.findall(m_blk.group(1))
        emb_paths: set[str] = set()
        for key, inc in entries:
            if key in emb_paths:
                add_finding("plugin-embedded-ui-assets", rel_pack, f"duplicate ASSETS key `{key}`")
            emb_paths.add(key)
            src_rel = manifest_rel if key == "plugin.toml" else key
            expected_inc = f"../../../../../{prel}/{src_rel}"
            if inc != expected_inc:
                add_finding(
                    "plugin-embedded-ui-assets",
                    rel_pack,
                    f"ASSETS key `{key}` embeds `{inc}` (expected `{expected_inc}`)",
                )
            elif not (pdir / src_rel).is_file():
                add_finding(
                    "plugin-embedded-ui-assets",
                    rel_pack,
                    f"ASSETS key `{key}` points to missing file `{prel}/{key}`",
                )
        if "plugin.toml" not in emb_paths:
            add_finding(
                "plugin-embedded-ui-assets",
                rel_pack,
                f"ASSETS missing required `plugin.toml` entry for `{prel}/plugin.toml`",
            )
        pdist = pdir / "ui" / "dist"
        if pdist.is_dir():
            disk_dist = sorted(
                f.relative_to(pdir).as_posix()
                for f in pdist.rglob("*")
                if f.is_file() and f.suffix in (".js", ".css")
            )
            missing_dist = [k for k in disk_dist if k not in emb_paths]
            if missing_dist:
                add_finding(
                    "plugin-embedded-ui-assets",
                    rel_pack,
                    f"ASSETS missing ui/dist asset(s): {', '.join(missing_dist)}",
                )
        for key in sorted(emb_paths):
            if not key.endswith(".js"):
                continue
            js_path = pdir / key
            if not js_path.is_file():
                continue
            js_src = js_path.read_text(encoding="utf-8", errors="ignore")
            base_dir = _emb_posixpath.dirname(key)
            for spec in _extract_rel_esm_specs(js_src):
                clean_spec = spec.split("?", 1)[0].split("#", 1)[0]
                if not clean_spec:
                    continue
                resolved = _emb_posixpath.normpath(_emb_posixpath.join(base_dir, clean_spec))
                if resolved.startswith("../") or resolved == "..":
                    add_finding(
                        "plugin-embedded-ui-assets",
                        rel_pack,
                        f"embedded JS `{key}` has escaping relative import `{spec}`",
                    )
                elif resolved not in emb_paths:
                    add_finding(
                        "plugin-embedded-ui-assets",
                        rel_pack,
                        f"embedded JS `{key}` imports `{spec}` (`{resolved}`), which is missing from ASSETS",
                    )
    if _emb_packs_dir.is_dir() and (plugins_dir.is_dir() or agent_dir.is_dir()) and (not diff_scoped or run_ui):
        _pdist_cands = ([agent_dir / "ui" / "dist"] if (agent_dir / "ui" / "dist").is_dir() else []) + (
            sorted(plugins_dir.glob("*/ui/dist")) if plugins_dir.is_dir() else []
        )
        for pdist in _pdist_cands:
            if not pdist.is_dir():
                continue
            pdir = pdist.parent.parent
            pname = "agents" if pdir == agent_dir else pdir.name
            if (pdir / "plugin.toml").is_file() and pname not in _seen_emb_packs:
                if any(f.is_file() and f.suffix in (".js", ".css") for f in pdist.rglob("*")):
                    add_finding(
                        "plugin-embedded-ui-assets",
                        pdist.relative_to(root).as_posix(),
                        f"missing embedded fallback pack `clients/web/embedded_assets/src/plugins/{pname}.rs`",
                    )
    for plib in ([agent_dir / "src" / "lib.rs"] if (agent_dir / "src" / "lib.rs").is_file() else []) + (
        sorted(plugins_dir.glob("*/src/lib.rs")) if plugins_dir.is_dir() else []
    ):
        rel_lib = plib.relative_to(root).as_posix()
        if diff_scoped and not run_ui and rel_lib not in _diff_files:
            continue
        lib_txt = plib.read_text(encoding="utf-8", errors="ignore")
        if "EMBEDDED_UI_ASSETS" in lib_txt:
            add_finding(
                "plugin-embedded-ui-assets",
                rel_lib,
                "legacy `EMBEDDED_UI_ASSETS` is forbidden in `packages/*/src/lib.rs`; register pack under `clients/web/embedded_assets/src/plugins/`",
            )

# @doctor-section:ui-begin
frame_rs = ui_dir / "src" / "frame.rs"
if frame_rs.is_file():
    ftxt = frame_rs.read_text(encoding="utf-8", errors="ignore")
    m_csp = re.search(
        r'fn\s+build_frame_csp_with_base_path\b.*?Ok\(format!\(\s*"([^"]+)"',
        ftxt,
        flags=re.DOTALL,
    )
    csp_tpl = m_csp.group(1) if m_csp else ""
    if (
        "default-src 'none'" not in csp_tpl
        or "connect-src 'none'" not in csp_tpl
        or "sandbox allow-scripts" not in csp_tpl
        or "blob:" in csp_tpl
    ):
        add_finding(
            "bundle-and-supply-chain",
            "clients/web/src/frame.rs",
            "build_frame_csp_with_base_path must enforce `default-src 'none'`, `connect-src 'none'`, `sandbox allow-scripts`, and omit `blob:`",
        )

# Retired `/widget_frame` route & legacy `window.IMP_WIDGET` guard (specs/blocks.md §9.1(2)-(3)).
# @doctor-section:ui-end
# Scans `clients/web/src/` and `plugins/` only: fail-closed deny-lists in `clients/web/core/sw.ts` and `clients/mobile/`
# stay intact for older servers, and protected `imp/` awaits its separate owner-approved §9.1(5) change.
_RETIRED_WIDGET_FRAME_RE = re.compile(
    r"/widget_frame(?![A-Za-z0-9_])"
    r"|\b(?:handle_widget_frame|build_widget_frame_csp|WIDGET_FRAME_HTML|WIDGET_FRAME_CSP(?:_TEMPLATE)?)\b"
    r"|\bwindow\.IMP_WIDGET\b"
)
_RETIRED_WIDGET_FRAME_EXTS = frozenset({
    ".rs", ".ts", ".tsx", ".mts", ".js", ".mjs", ".html", ".css", ".toml", ".json", ".md", ".sh", ".py",
})
_RETIRED_WIDGET_FRAME_SKIP_DIRS = frozenset({".git", ".jj", "target", "node_modules", "__pycache__"})
_RETIRED_WIDGET_FRAME_ALLOW: dict[str, frozenset[str]] = {
    # Fail-closed iOS offline shell-warmer rejection test (specs/blocks.md §9.1(3)).
    "packages/workbench/ui/tests/ios_shell_warm.test.ts": frozenset({"/widget_frame"}),
    # Negative rejection fixture proving surface_verify blocks legacy bridge calls.
    "clients/web/src/surface_verify_test.rs": frozenset({"window.IMP_WIDGET"}),
}
_wf_candidates: list[tuple[str, str]] = []
if diff_scoped:
    for _wf_rel in sorted(_diff_files):
        if not _wf_rel.startswith(("clients/web/src/", "agent/", "packages/", "state/")):
            continue
        if any(seg in _RETIRED_WIDGET_FRAME_SKIP_DIRS for seg in _wf_rel.split("/")[:-1]):
            continue
        if os.path.splitext(_wf_rel)[1] not in _RETIRED_WIDGET_FRAME_EXTS:
            continue
        _wf_p = root / _wf_rel
        if _wf_p.is_file() and not _wf_p.is_symlink():
            _wf_candidates.append((_wf_rel, str(_wf_p)))
else:
    for _wf_root, _wf_prefix in ((ui_dir / "src", "clients/web/src"), (agent_dir, "agent"), (plugins_dir, "packages"), (state_dir, "state")):
        if not _wf_root.is_dir():
            continue
        _wf_stack = [(str(_wf_root), _wf_prefix)]
        while _wf_stack:
            _wf_dp, _wf_drel = _wf_stack.pop()
            with os.scandir(_wf_dp) as _wf_it:
                for _wf_ent in _wf_it:
                    _wf_nm = _wf_ent.name
                    if _wf_ent.is_dir(follow_symlinks=False):
                        if _wf_nm not in _RETIRED_WIDGET_FRAME_SKIP_DIRS:
                            _wf_stack.append((_wf_ent.path, f"{_wf_drel}/{_wf_nm}"))
                    elif _wf_ent.is_file(follow_symlinks=False):
                        _wf_ext = os.path.splitext(_wf_nm)[1]
                        if _wf_ext in _RETIRED_WIDGET_FRAME_EXTS:
                            _wf_candidates.append((f"{_wf_drel}/{_wf_nm}", _wf_ent.path))
_wf_candidates.sort()
def _scan_retired_widget_frame(item: tuple[str, str]) -> list[tuple[str, str]]:
    _rel, _path = item
    _raw = Path(_path).read_bytes()
    if b"widget_frame" not in _raw and b"WIDGET_FRAME" not in _raw and b"IMP_WIDGET" not in _raw:
        return []
    _txt = _raw.decode("utf-8", errors="ignore")
    _allowed = _RETIRED_WIDGET_FRAME_ALLOW.get(_rel, frozenset())
    _hits: list[tuple[str, str]] = []
    for _ln, _line in enumerate(_txt.splitlines(), 1):
        for _m in _RETIRED_WIDGET_FRAME_RE.finditer(_line):
            _tok = _m.group(0)
            # Fail-closed SPA-fallback 404 denylist in StaticUiHost (never allows .route()).
            if (
                _rel == "clients/web/src/static_host.rs"
                and _tok == "/widget_frame"
                and _line.lstrip().startswith("let masked = [")
                and ".route(" not in _line
            ):
                continue
            if _tok not in _allowed:
                _hits.append((f"{_rel}:{_ln}", _tok))
    return _hits

if len(_wf_candidates) >= 32:
    from concurrent.futures import ThreadPoolExecutor as _WfPool
    _wf_workers = min(12, (len(_wf_candidates) + 15) // 16)
    _wf_step = (len(_wf_candidates) + _wf_workers - 1) // _wf_workers
    with _WfPool(max_workers=_wf_workers) as _wf_ex:
        _wf_results = [
            _hits
            for _batch in _wf_ex.map(
                lambda _ch: [_scan_retired_widget_frame(_it) for _it in _ch],
                (_wf_candidates[_i : _i + _wf_step] for _i in range(0, len(_wf_candidates), _wf_step)),
            )
            for _hits in _batch
        ]
else:
    _wf_results = [_scan_retired_widget_frame(_it) for _it in _wf_candidates]
for _wf_file_hits in _wf_results:
    for _wf_loc, _wf_tok in _wf_file_hits:
        add_finding(
            "retired-widget-frame",
            _wf_loc,
            f"retired `{_wf_tok}` is forbidden; use `<imp-frame>` (`POST /api/frame` -> `/api/frame/{{cap}}`) and `window.impFrame` (specs/blocks.md §9.1)",
        )

# @doctor-section:ui-begin
# 10g-bis: workbench-page-isolation (plugin-owned [[ui.pages]] manifests & zero sibling coupling in packages/workbench).
_WB_PAGE_ID_RE = re.compile(r"[a-z][a-z0-9_-]{0,31}")
_WB_ICON_RE = re.compile(r"[a-z][a-z0-9-]{0,31}")
_WB_PARAM_RE = re.compile(r"[a-z][a-z0-9_]{0,31}")
_WB_WIDGET_RE = re.compile(r"([a-z][a-z0-9_-]{0,62})\.([a-z][a-z0-9_-]{0,62})")
_WB_FRAME_SEG_RE = re.compile(r"[A-Za-z0-9._-]+")
_WB_RESERVED_PAGE_IDS = frozenset({
    "settings", "default", "omnibox", "feedback", "back", "thread", "empty",
})
_WB_RESERVED_SLASH = frozenset({
    "back", "settings", "feedback", "theme", "focus", "contrast", "density",
    "motion", "layout", "swap", "float", "refresh", "reload",
})
_WB_RESERVED_PARAMS = frozenset({"view", "layout", "token"})
_WB_VALID_PAGE_KEYS = frozenset({
    "id", "title", "description", "icon", "aria_label", "nav", "nav_order",
    "nav_widget", "default_priority", "mode", "layout", "widget",
    "detail_widget", "frame_entry", "detail_frame_entry", "detail_title",
    "detail_param", "split", "params", "param_defaults", "scope_param",
    "filter_params", "keep_inactive_filters", "unwind_params", "aliases",
    "aux_views", "slash", "slash_arg_param", "omnibox", "focus", "search",
    "offline",
})
_WB_VALID_ALIAS_KEYS = frozenset({
    "id", "params", "title", "description", "icon", "slash", "slash_arg_param",
    "omnibox",
})
_WB_VALID_AUX_KEYS = frozenset({
    "id", "title", "description", "contexts", "paradigm", "block", "spec_ref",
    "size_slot", "max_rows",
})
_WB_AUX_CONTEXTS = frozenset({"hover", "glance", "inline"})
_WB_AUX_PARADIGMS = frozenset({"imp.view@1", "imp.doc@1", "imp.module@1"})
_WB_AUX_PROTO_SEGS = frozenset({
    "__proto__", "prototype", "constructor", "toString", "valueOf",
    "hasOwnProperty",
})
_WB_SIBLING_PREFIXES = frozenset({"swarm", "tasks", "flywheel", "models"})
_WB_SIBLING_VIEWS_BASE = frozenset({
    "chat", "tasks", "flywheel", "agents", "quota", "guardrails", "slots",
    "models", "diff",
})
_WB_ALLOWED_SIBLING_LITS: dict[str, frozenset[str]] = {
    "packages/workbench/ui/offline_cache.ts": frozenset({
        "swarm.read.v1",
        "swarm.feed.activeChannel",
        "swarm.activeChannel",
        "swarm.feed.lastReadSeq",
    }),
    "packages/workbench/ui/shell.ts": frozenset({"models.refresh"}),
}
_WB_VIEW_IDS_RE = re.compile(r"\bWORKBENCH_VIEW_IDS\b")
_WB_ENUM_VIEW_RE = re.compile(r"\benum\s+WorkbenchView\b")
_WB_VIEW_BRANCH_RE = re.compile(
    r"""(?:\b(?:view|viewId|nextView|targetView|activeView|prevView)\s*[!=]==?\s*['"`]([a-z][a-z0-9_-]{0,31})['"`]"""
    r"""|['"`]([a-z][a-z0-9_-]{0,31})['"`]\s*[!=]==?\s*\b(?:view|viewId|nextView|targetView|activeView|prevView)\b)"""
)
_WB_DOTTED_TOK_RE = re.compile(r"(?<![A-Za-z0-9_.-])[A-Za-z][A-Za-z0-9_.-]*")


def _wb_has_ctrl(val: str) -> bool:
    return any(ord(ch) < 0x20 or 0x7F <= ord(ch) <= 0x9F for ch in val)


def _wb_valid_frame_entry(raw: object) -> bool:
    if not isinstance(raw, str) or any(c in raw for c in ("\\", ":", "?", "#")):
        return False
    if not raw.startswith("ui/dist/") or raw.endswith("/"):
        return False
    tail = raw[len("ui/dist/"):]
    if not (tail.endswith(".js") or tail.endswith(".mjs")):
        return False
    for seg in tail.split("/"):
        if not seg or seg.startswith(".") or not _WB_FRAME_SEG_RE.fullmatch(seg):
            return False
    fname = tail.rsplit("/", 1)[-1]
    stem = fname[:-4] if fname.endswith(".mjs") else fname[:-3]
    return bool(stem)


def _wb_owned_widget_ok(plugin: str, raw: object) -> bool:
    if not isinstance(raw, str):
        return False
    m = _WB_WIDGET_RE.fullmatch(raw)
    if not m:
        return False
    return m.group(1) in (plugin, plugin.replace("-", "_"))


def _wb_scan_layout_node(rel: str, node: object) -> None:
    if not isinstance(node, dict):
        return
    props = node.get("props")
    if isinstance(props, dict):
        w = props.get("widget")
        if isinstance(w, str) and not w.startswith("workbench."):
            add_finding(
                "workbench-page-isolation",
                rel,
                f"shell layout mounts non-workbench widget `{w}`; declare plugin pages via [[ui.pages]]",
            )
    children = node.get("children")
    if isinstance(children, list):
        if node.get("id") == "views":
            for child in children:
                cid = child.get("id") if isinstance(child, dict) else None
                if cid != "settings":
                    add_finding(
                        "workbench-page-isolation",
                        rel,
                        f"hardcodes sibling page node `{cid or '<unnamed>'}` inside `views` deck; keep only `settings`",
                    )
        for child in children:
            _wb_scan_layout_node(rel, child)


def _wb_check_pages_and_isolation() -> None:
    plugin_roots: list[Path] = []
    if plugins_dir.is_dir():
        plugin_roots.append(plugins_dir)
    for sdir in _discover_stack_dirs(root):
        sp = sdir / "plugins"
        if sp.is_dir() and not sp.is_symlink():
            plugin_roots.append(sp)

    sibling_widgets: set[str] = set()
    sibling_views: set[str] = set(_WB_SIBLING_VIEWS_BASE)
    primary_pages: list[tuple[str, str, str | None]] = []
    alias_pages: list[tuple[str, str, str, str | None]] = []
    chrome_entries: list[tuple[str, str, str | None, bool]] = []

    def fail(loc: str, msg: str) -> None:
        add_finding("workbench-page-isolation", loc, msg)

    _wb_pdir_groups = ([[agent_dir]] if agent_dir.is_dir() else []) + [
        sorted(proot.iterdir(), key=lambda p: p.name) for proot in plugin_roots
    ]
    for _wb_group in _wb_pdir_groups:
        for pdir in _wb_group:
            if pdir.is_symlink() or not pdir.is_dir():
                continue
            mfile = pdir / "plugin.toml"
            if not mfile.is_file():
                continue
            mrel = mfile.relative_to(root).as_posix()
            raw = mfile.read_text(encoding="utf-8", errors="ignore")
            if "[ui" not in raw and "ui." not in raw and "ui =" not in raw and "ui=" not in raw:
                continue
            if tomllib is None:
                fail(mrel, "Python >= 3.11 (tomllib) required to validate [ui] / [[ui.pages]]")
                continue
            try:
                data = tomllib.loads(raw)
            except Exception as exc:
                fail(mrel, f"invalid plugin.toml TOML: {exc}")
                continue
            if "ui" not in data:
                continue
            ui_tbl = data["ui"]
            if not isinstance(ui_tbl, dict):
                fail(mrel, "[ui] must be a TOML table")
                continue
            pname = data.get("name") if isinstance(data.get("name"), str) and data.get("name") else pdir.name
            for legacy in ("stylesheets", "omnibox_providers", "route", "widgets"):
                if legacy in ui_tbl:
                    fail(mrel, f"[ui] uses legacy key `{legacy}`; migrate to canonical `[ui].styles`, `[[ui.blocks]]`, and `[[ui.pages]]`")
            own_blocks: set[str] = set()
            raw_blocks = ui_tbl.get("blocks")
            if isinstance(raw_blocks, list):
                for blk in raw_blocks:
                    if isinstance(blk, dict) and isinstance(blk.get("kind"), str):
                        own_blocks.add(blk["kind"])
                        if pname != "workbench":
                            sibling_widgets.add(blk["kind"])
            raw_layouts = ui_tbl.get("layouts")
            if isinstance(raw_layouts, list):
                for lay in raw_layouts:
                    if not isinstance(lay, dict):
                        continue
                    req = lay.get("requires_plugin")
                    if isinstance(req, str) and req not in (pdir.name, pname):
                        lid = lay.get("id") if isinstance(lay.get("id"), str) else "layout"
                        fail(mrel, f'[[ui.layouts]] `{lid}` hardcodes sibling `requires_plugin = "{req}"`; move into the owning plugin')
            raw_chrome = ui_tbl.get("chrome")
            if isinstance(raw_chrome, list):
                for ch in raw_chrome:
                    if isinstance(ch, dict):
                        cid = ch.get("id") if isinstance(ch.get("id"), str) else "chrome"
                        cmd = ch.get("command") if isinstance(ch.get("command"), str) else None
                        chrome_entries.append((mrel, cid, cmd, "view" in ch))
            if "pages" not in ui_tbl:
                continue
            raw_pages = ui_tbl["pages"]
            if not isinstance(raw_pages, list):
                fail(mrel, "[[ui.pages]] must be an array of tables")
                continue
            if len(raw_pages) > 8:
                fail(mrel, f"plugin `{pname}` declares {len(raw_pages)} [[ui.pages]] entries (max 8)")
            ui_entry = ui_tbl.get("entry")
            for idx, pg in enumerate(raw_pages):
                if not isinstance(pg, dict):
                    fail(mrel, f"[[ui.pages]][{idx}] must be a TOML table")
                    continue
                pid = pg.get("id")
                pid_label = pid if isinstance(pid, str) and pid else f"#{idx}"
                if "requires_plugin" in pg:
                    fail(mrel, f'[[ui.pages]] `{pid_label}` declares forbidden `requires_plugin = "{pg["requires_plugin"]}"`; each plugin owns its own page')
                unknown = sorted(set(pg) - _WB_VALID_PAGE_KEYS - {"requires_plugin"})
                if unknown:
                    fail(mrel, f"[[ui.pages]] `{pid_label}` contains unknown field(s): {', '.join(unknown)}")
                pid_ok = isinstance(pid, str) and bool(_WB_PAGE_ID_RE.fullmatch(pid))
                if not pid_ok:
                    fail(mrel, f"[[ui.pages]][{idx}] invalid or missing `id` ({pid!r}); must match ^[a-z][a-z0-9_-]{{0,31}}$")
                elif pid in _WB_RESERVED_PAGE_IDS and not (pname == "workbench" and pid == "settings"):
                    fail(mrel, f"[[ui.pages]] id `{pid}` is reserved by the Workbench shell")
                elif pname == "workbench" and pid not in ("settings", "drafts"):
                    fail(mrel, f"[[ui.pages]] `{pid}`: workbench may only own `settings` and `drafts`")
                title = pg.get("title")
                if not isinstance(title, str) or _wb_has_ctrl(title) or not (1 <= len(title.strip()) <= 48):
                    fail(mrel, f"[[ui.pages]] `{pid_label}` requires single-line `title` (1..=48 chars)")
                icon = pg.get("icon")
                if not isinstance(icon, str) or not _WB_ICON_RE.fullmatch(icon):
                    fail(mrel, f"[[ui.pages]] `{pid_label}` requires valid `icon` slug (^[a-z][a-z0-9-]{{0,31}}$)")
                nav = pg.get("nav", "primary")
                if nav not in ("primary", "actions", "none"):
                    fail(mrel, f"[[ui.pages]] `{pid_label}` invalid `nav` {nav!r}")
                nav_order = pg.get("nav_order", 50)
                if isinstance(nav_order, bool) or not isinstance(nav_order, int) or not (0 <= nav_order <= 999):
                    fail(mrel, f"[[ui.pages]] `{pid_label}` `nav_order` must be an integer in 0..=999")
                prio = pg.get("default_priority", 500 if nav == "primary" else 900)
                if isinstance(prio, bool) or not isinstance(prio, int) or not (0 <= prio <= 1000):
                    fail(mrel, f"[[ui.pages]] `{pid_label}` `default_priority` must be an integer in 0..=1000")
                elif prio == 1000 and not (pname == "workbench" and pid == "settings"):
                    fail(mrel, f"[[ui.pages]] `{pid_label}` `default_priority = 1000` is reserved for workbench settings")
                mode = pg.get("mode", "module")
                layout = pg.get("layout", "pane")
                if mode not in ("module", "frame"):
                    fail(mrel, f"[[ui.pages]] `{pid_label}` invalid `mode` {mode!r}")
                if layout not in ("pane", "split"):
                    fail(mrel, f"[[ui.pages]] `{pid_label}` invalid `layout` {layout!r}")
                if "nav_widget" in pg:
                    if mode != "module":
                        fail(mrel, f"[[ui.pages]] `{pid_label}` `nav_widget` requires mode = \"module\"")
                    elif not _wb_owned_widget_ok(pname, pg["nav_widget"]):
                        fail(mrel, f"[[ui.pages]] `{pid_label}` `nav_widget` {pg['nav_widget']!r} must use owning plugin prefix `{pname}.` or `{pname.replace('-', '_')}.`")
                    elif pg["nav_widget"] not in own_blocks:
                        fail(mrel, f"[[ui.pages]] `{pid_label}` `nav_widget` `{pg['nav_widget']}` is not declared in [[ui.blocks]]")
                if mode == "module":
                    if "frame_entry" in pg or "detail_frame_entry" in pg:
                        fail(mrel, f"[[ui.pages]] `{pid_label}` frame_entry/detail_frame_entry require mode = \"frame\"")
                    if ui_entry != "ui/dist/index.js":
                        fail(mrel, f"[[ui.pages]] `{pid_label}` mode = \"module\" requires `[ui].entry = \"ui/dist/index.js\"`")
                    elif not (pdir / "ui/dist/index.js").is_file():
                        fail(mrel, f"[[ui.pages]] `{pid_label}` requires missing `ui/dist/index.js`")
                    w = pg.get("widget")
                    if not _wb_owned_widget_ok(pname, w):
                        fail(mrel, f"[[ui.pages]] `{pid_label}` `widget` {w!r} must use owning plugin prefix `{pname}.` or `{pname.replace('-', '_')}.`")
                    elif w not in own_blocks:
                        fail(mrel, f"[[ui.pages]] `{pid_label}` `widget` `{w}` is not declared in [[ui.blocks]]")
                    if layout == "split":
                        dw = pg.get("detail_widget")
                        if not _wb_owned_widget_ok(pname, dw):
                            fail(mrel, f"[[ui.pages]] `{pid_label}` `detail_widget` {dw!r} must use owning plugin prefix `{pname}.` or `{pname.replace('-', '_')}.`")
                        elif dw not in own_blocks:
                            fail(mrel, f"[[ui.pages]] `{pid_label}` `detail_widget` `{dw}` is not declared in [[ui.blocks]]")
                    elif "detail_widget" in pg:
                        fail(mrel, f"[[ui.pages]] `{pid_label}` `detail_widget` requires layout = \"split\"")
                elif mode == "frame":
                    if "widget" in pg or "detail_widget" in pg:
                        fail(mrel, f"[[ui.pages]] `{pid_label}` widget/detail_widget require mode = \"module\"")
                    fe = pg.get("frame_entry")
                    if not _wb_valid_frame_entry(fe):
                        fail(mrel, f"[[ui.pages]] `{pid_label}` `frame_entry` {fe!r} must be a confined relative `ui/dist/<rel>.{{js,mjs}}` path")
                    elif not (pdir / fe).is_file():
                        fail(mrel, f"[[ui.pages]] `{pid_label}` `frame_entry` `{fe}` is missing on disk")
                    if layout == "split":
                        dfe = pg.get("detail_frame_entry")
                        if not _wb_valid_frame_entry(dfe):
                            fail(mrel, f"[[ui.pages]] `{pid_label}` `detail_frame_entry` {dfe!r} must be a confined relative `ui/dist/<rel>.{{js,mjs}}` path")
                        elif not (pdir / dfe).is_file():
                            fail(mrel, f"[[ui.pages]] `{pid_label}` `detail_frame_entry` `{dfe}` is missing on disk")
                    elif "detail_frame_entry" in pg:
                        fail(mrel, f"[[ui.pages]] `{pid_label}` `detail_frame_entry` requires layout = \"split\"")
                params = pg.get("params", [])
                param_set: set[str] = set()
                if not isinstance(params, list) or len(params) > 16:
                    fail(mrel, f"[[ui.pages]] `{pid_label}` `params` must be a list of <= 16 keys")
                else:
                    for pk in params:
                        if not isinstance(pk, str) or not _WB_PARAM_RE.fullmatch(pk) or pk in _WB_RESERVED_PARAMS:
                            fail(mrel, f"[[ui.pages]] `{pid_label}` param {pk!r} is invalid or reserved")
                        elif pk in param_set:
                            fail(mrel, f"[[ui.pages]] `{pid_label}` duplicates param `{pk}`")
                        else:
                            param_set.add(pk)
                if layout == "split":
                    dp = pg.get("detail_param")
                    if not isinstance(dp, str) or dp not in param_set:
                        fail(mrel, f"[[ui.pages]] `{pid_label}` layout = \"split\" requires `detail_param` listed in `params`")
                elif "detail_param" in pg or "split" in pg or "detail_title" in pg:
                    fail(mrel, f"[[ui.pages]] `{pid_label}` detail_param/detail_title/split require layout = \"split\"")
                for sf in ("scope_param", "slash_arg_param"):
                    if sf in pg and (not isinstance(pg[sf], str) or pg[sf] not in param_set):
                        fail(mrel, f"[[ui.pages]] `{pid_label}` `{sf}` must be listed in `params`")
                for lf in ("filter_params", "unwind_params"):
                    if lf in pg:
                        lv = pg[lf]
                        if not isinstance(lv, list) or any(not isinstance(k, str) or k not in param_set for k in lv):
                            fail(mrel, f"[[ui.pages]] `{pid_label}` `{lf}` entries must be listed in `params`")
                if "param_defaults" in pg:
                    pd = pg["param_defaults"]
                    if not isinstance(pd, dict) or any(k not in param_set for k in pd):
                        fail(mrel, f"[[ui.pages]] `{pid_label}` `param_defaults` keys must be listed in `params`")
                raw_slash = pg.get("slash", pid if pid_ok else "")
                eff_slash: str | None = None
                if raw_slash == "":
                    if "slash_arg_param" in pg:
                        fail(mrel, f"[[ui.pages]] `{pid_label}` `slash_arg_param` requires a non-empty `slash`")
                elif not isinstance(raw_slash, str) or not _WB_PAGE_ID_RE.fullmatch(raw_slash):
                    fail(mrel, f"[[ui.pages]] `{pid_label}` invalid `slash` {raw_slash!r}")
                elif raw_slash in _WB_RESERVED_SLASH and not (pname == "workbench" and raw_slash == "settings"):
                    fail(mrel, f"[[ui.pages]] `{pid_label}` slash `/{raw_slash}` is reserved by the Workbench shell")
                else:
                    eff_slash = raw_slash
                if pid_ok:
                    primary_pages.append((mrel, pid, eff_slash))
                    if pname != "workbench":
                        sibling_views.add(pid)
                aliases = pg.get("aliases", [])
                if not isinstance(aliases, list) or len(aliases) > 8:
                    fail(mrel, f"[[ui.pages]] `{pid_label}` `aliases` must be a list of <= 8 tables")
                else:
                    for al in aliases:
                        if not isinstance(al, dict):
                            fail(mrel, f"[[ui.pages]] `{pid_label}` alias must be a TOML table")
                            continue
                        aunk = sorted(set(al) - _WB_VALID_ALIAS_KEYS)
                        if aunk:
                            fail(mrel, f"[[ui.pages]] `{pid_label}` alias has unknown field(s): {', '.join(aunk)}")
                        aid = al.get("id")
                        aid_ok = isinstance(aid, str) and bool(_WB_PAGE_ID_RE.fullmatch(aid))
                        if not aid_ok:
                            fail(mrel, f"[[ui.pages]] `{pid_label}` invalid alias `id` {aid!r}")
                        elif aid in _WB_RESERVED_PAGE_IDS and not (pname == "workbench" and aid == "settings"):
                            fail(mrel, f"[[ui.pages]] `{pid_label}` alias id `{aid}` is reserved by the Workbench shell")
                        ap = al.get("params", {})
                        if not isinstance(ap, dict) or any(k not in param_set for k in ap):
                            fail(mrel, f"[[ui.pages]] `{pid_label}` alias `{aid}` `params` keys must be listed in page `params`")
                        asl_raw = al.get("slash", "")
                        asl: str | None = None
                        if asl_raw != "":
                            if not isinstance(asl_raw, str) or not _WB_PAGE_ID_RE.fullmatch(asl_raw):
                                fail(mrel, f"[[ui.pages]] `{pid_label}` alias `{aid}` invalid `slash` {asl_raw!r}")
                            elif asl_raw in _WB_RESERVED_SLASH and not (pname == "workbench" and asl_raw == "settings"):
                                fail(mrel, f"[[ui.pages]] `{pid_label}` alias `{aid}` slash `/{asl_raw}` is reserved by the Workbench shell")
                            else:
                                asl = asl_raw
                        if "slash_arg_param" in al and (asl is None or al["slash_arg_param"] not in param_set):
                            fail(mrel, f"[[ui.pages]] `{pid_label}` alias `{aid}` `slash_arg_param` requires non-empty `slash` and membership in `params`")
                        if aid_ok:
                            alias_pages.append((mrel, pid_label, aid, asl))
                            if pname != "workbench":
                                sibling_views.add(aid)
                aux_views = pg.get("aux_views", [])
                if not isinstance(aux_views, list) or len(aux_views) > 4:
                    fail(mrel, f"[[ui.pages]] `{pid_label}` `aux_views` must be a list of <= 4 tables")
                else:
                    seen_aux_ids: set[str] = set()
                    seen_aux_ctxs: set[str] = set()
                    for ax in aux_views:
                        if not isinstance(ax, dict):
                            fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views entry must be a TOML table")
                            continue
                        xunk = sorted(set(ax) - _WB_VALID_AUX_KEYS)
                        if xunk:
                            fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views has unknown field(s): {', '.join(xunk)}")
                        xid = ax.get("id")
                        if not isinstance(xid, str) or not _WB_PAGE_ID_RE.fullmatch(xid) or xid in _WB_AUX_PROTO_SEGS:
                            fail(mrel, f"[[ui.pages]] `{pid_label}` invalid aux_views `id` {xid!r}")
                        elif xid in seen_aux_ids:
                            fail(mrel, f"[[ui.pages]] `{pid_label}` duplicates aux_views `id` `{xid}`")
                        else:
                            seen_aux_ids.add(xid)
                        ctxs = ax.get("contexts")
                        if not isinstance(ctxs, list) or not (1 <= len(ctxs) <= 3):
                            fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views `{xid}` `contexts` must list 1..=3 of hover, glance, inline")
                        else:
                            for cx in ctxs:
                                if not isinstance(cx, str) or cx not in _WB_AUX_CONTEXTS:
                                    fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views `{xid}` invalid context {cx!r}")
                                elif cx in seen_aux_ctxs:
                                    fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views `{xid}` duplicates context `{cx}`")
                                else:
                                    seen_aux_ctxs.add(cx)
                        for tf, tmax in (("title", 48), ("description", 160)):
                            if tf in ax:
                                tv = ax[tf]
                                if not isinstance(tv, str) or _wb_has_ctrl(tv) or not (1 <= len(tv.strip()) <= tmax):
                                    fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views `{xid}` invalid `{tf}`")
                        xbk = ax.get("block")
                        if xbk is not None:
                            if not _wb_owned_widget_ok(pname, xbk):
                                fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views `{xid}` `block` {xbk!r} must be owned by `{pname}`")
                            elif xbk not in own_blocks:
                                fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views `{xid}` `block` `{xbk}` is not declared in [[ui.blocks]]")
                        xsr = ax.get("spec_ref")
                        if xsr is not None:
                            sr_ok = (
                                isinstance(xsr, str)
                                and (xsr.startswith("ui/") or xsr.startswith("assets/"))
                                and not xsr.startswith(("ui/dist/", "assets/dist/", "assets/ui/dist/"))
                                and xsr.endswith(".json")
                                and not any(c in xsr for c in ("\\", ":", "?", "#"))
                                and all(s and not s.startswith(".") and s not in _WB_AUX_PROTO_SEGS and _WB_FRAME_SEG_RE.fullmatch(s) for s in xsr.split("/"))
                                and bool(xsr.rsplit("/", 1)[-1][:-5])
                            )
                            if not sr_ok:
                                fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views `{xid}` invalid `spec_ref` {xsr!r}")
                            elif not (pdir / xsr).is_file():
                                fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views `{xid}` `spec_ref` `{xsr}` is missing on disk")
                        xpdm = ax.get("paradigm")
                        if xpdm is None:
                            xpdm = "imp.view@1" if xsr is not None else ("imp.module@1" if xbk is not None else None)
                        if xpdm not in _WB_AUX_PARADIGMS:
                            fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views `{xid}` requires valid `paradigm` and `spec_ref` or `block`")
                        elif xpdm == "imp.module@1":
                            if mode != "module" or xbk is None or xsr is not None:
                                fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views `{xid}` `imp.module@1` requires page mode='module', owned `block`, and no `spec_ref`")
                        elif xsr is None:
                            fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views `{xid}` `{xpdm}` requires confined `spec_ref`")
                        if ax.get("size_slot", "sm") not in ("sm", "md"):
                            fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views `{xid}` `size_slot` must be 'sm' or 'md'")
                        xmr = ax.get("max_rows", 5)
                        if isinstance(xmr, bool) or not isinstance(xmr, int) or not (1 <= xmr <= 5):
                            fail(mrel, f"[[ui.pages]] `{pid_label}` aux_views `{xid}` `max_rows` must be an int in 1..=5")

    id_owners: dict[str, str] = {}
    for mrel, pid, _ in primary_pages:
        if pid in id_owners:
            fail(mrel, f"duplicate [[ui.pages]] id `{pid}` (also declared in {id_owners[pid]})")
        else:
            id_owners[pid] = mrel
    for mrel, pid_label, aid, _ in alias_pages:
        if aid in id_owners:
            fail(mrel, f"duplicate [[ui.pages]] alias id `{aid}` on page `{pid_label}` (collides with {id_owners[aid]})")
        else:
            id_owners[aid] = mrel
    slash_owners: dict[str, str] = {}
    for mrel, pid, sl in primary_pages:
        if sl is not None:
            if sl in slash_owners:
                fail(mrel, f"duplicate [[ui.pages]] slash `/{sl}` on page `{pid}` (also declared in {slash_owners[sl]})")
            else:
                slash_owners[sl] = mrel
    for mrel, _, aid, sl in alias_pages:
        if sl is not None:
            if sl in slash_owners:
                fail(mrel, f"duplicate [[ui.pages]] slash `/{sl}` on alias `{aid}` (also declared in {slash_owners[sl]})")
            else:
                slash_owners[sl] = mrel
    for mrel, cid, cmd, has_view in chrome_entries:
        if has_view or (cmd is not None and cmd.startswith("workbench.view.")) or cid in id_owners:
            fail(mrel, f"[[ui.chrome]] `{cid}` duplicates a page view entry; [[ui.pages]] owns nav slots and routes")

    wb_dir = plugins_dir / "workbench"
    if not wb_dir.is_dir():
        return
    wb_targets: list[tuple[Path, str]] = []
    if (wb_dir / "plugin.toml").is_file():
        wb_targets.append((wb_dir / "plugin.toml", "toml"))
    if (wb_dir / "src" / "lib.rs").is_file():
        wb_targets.append((wb_dir / "src" / "lib.rs", "rs"))
    wb_layouts = wb_dir / "ui" / "layouts"
    if wb_layouts.is_dir():
        for jp in sorted(wb_layouts.glob("*.json")):
            if jp.is_file():
                wb_targets.append((jp, "json"))
    wb_ui = wb_dir / "ui"
    if wb_ui.is_dir():
        wb_ts: list[Path] = []
        for dp, dnames, fnames in os.walk(wb_ui):
            dnames[:] = sorted(d for d in dnames if d not in ("tests", "dist", "node_modules"))
            dp_p = Path(dp)
            for fn in fnames:
                if fn.endswith((".ts", ".tsx", ".mts")):
                    tp = dp_p / fn
                    if tp.is_file():
                        wb_ts.append(tp)
        for tp in sorted(wb_ts):
            wb_targets.append((tp, "ts"))
    if not wb_targets:
        return

    _mask_ts_fn = None
    _wb_sdir = Path(sys.argv[4]).resolve() if len(sys.argv) > 4 else (root / "tools" / "verify")
    _wb_pg_dir = _wb_sdir if (_wb_sdir / "_path_guards.py").is_file() else (root / "tools" / "verify")
    if (_wb_pg_dir / "_path_guards.py").is_file():
        if str(_wb_pg_dir) not in sys.path:
            sys.path.insert(0, str(_wb_pg_dir))
        import _path_guards as _wb_pg_mod  # noqa: E402
        if not getattr(_wb_pg_mod.mask_ts, "_doctor_cached", False):
            _raw_mask_ts = _wb_pg_mod.mask_ts
            _mask_ts_lru = functools.lru_cache(maxsize=512)(_raw_mask_ts)

            def _cached_mask_ts(text: str, *args, **kwargs):
                if args or kwargs:
                    return _raw_mask_ts(text, *args, **kwargs)
                return _mask_ts_lru(text)

            _cached_mask_ts._doctor_cached = True
            _wb_pg_mod.mask_ts = _cached_mask_ts
        _mask_ts_fn = _wb_pg_mod.mask_ts

    _toml_str_re = re.compile(r'"""[\s\S]*?"""|\'\'\'[\s\S]*?\'\'\'|"(?:\\.|[^"\\\n])*"|\'[^\'\n]*\'')
    _dq_str_re = re.compile(r'"(?:\\.|[^"\\])*"')
    _lit_needles = (
        ("workbench.view.",)
        + tuple(f"{p}." for p in sorted(_WB_SIBLING_PREFIXES))
        + tuple(sorted(w for w in sibling_widgets if "." in w))
    )
    _view_needles = tuple(sorted(sibling_views))

    for fpath, lang in wb_targets:
        rel = fpath.relative_to(root).as_posix()
        raw = fpath.read_text(encoding="utf-8", errors="ignore")
        if lang == "json":
            try:
                doc = json.loads(raw)
            except Exception as exc:
                fail(rel, f"invalid layout JSON: {exc}")
            else:
                if isinstance(doc, dict) and isinstance(doc.get("document"), dict):
                    ddoc = doc["document"]
                    dparams = ddoc.get("params")
                    if isinstance(dparams, dict) and isinstance(dparams.get("view"), dict):
                        dv = dparams["view"].get("default")
                        if isinstance(dv, str) and dv not in ("", "settings"):
                            fail(rel, f'hardcodes default view `{dv}` (expected "" or "settings")')
                    _wb_scan_layout_node(rel, ddoc.get("root"))
            clean = raw
            str_spans = [(raw.count("\n", 0, m.start()) + 1, m.group(0)[1:-1]) for m in _dq_str_re.finditer(raw)]
        elif lang == "ts":
            has_lit = any(n in raw for n in _lit_needles)
            has_id = "WORKBENCH_VIEW_IDS" in raw or "WorkbenchView" in raw
            has_branch = (
                ("view" in raw or "View" in raw)
                and ("==" in raw or "!=" in raw)
                and any(v in raw for v in _view_needles)
            )
            if not (has_lit or has_id or has_branch):
                continue
            if _mask_ts_fn is not None:
                clean, no_str = _mask_ts_fn(raw)
                # Extract exact string-literal runs where mask_ts blanked string interiors.
                str_spans = []
                if has_lit:
                    for ln_no, (cl, nsl) in enumerate(zip(clean.splitlines(), no_str.splitlines()), 1):
                        if cl == nsl or "." not in cl or not any(n in cl for n in _lit_needles):
                            continue
                        buf: list[str] = []
                        in_run = False
                        for cc, sc in zip(cl, nsl):
                            if cc != sc:
                                buf.append(cc)
                                in_run = True
                            elif in_run:
                                if cc == " ":
                                    buf.append(" ")
                                else:
                                    str_spans.append((ln_no, "".join(buf)))
                                    buf.clear()
                                    in_run = False
                        if buf:
                            str_spans.append((ln_no, "".join(buf)))
            else:
                clean = raw
                str_spans = [(ln_no, ln) for ln_no, ln in enumerate(raw.splitlines(), 1)] if has_lit else []
        elif lang == "rs":
            clean, _ = _strip_rust_views(raw, need_no_comments=True)
            str_spans = [(clean.count("\n", 0, m.start()) + 1, m.group(0)[1:-1]) for m in _dq_str_re.finditer(clean)]
        else:
            clean_lines = []
            for ln in raw.splitlines():
                in_q: str | None = None
                cut = len(ln)
                ci = 0
                while ci < len(ln):
                    ch = ln[ci]
                    if in_q is not None:
                        if in_q == '"' and ch == "\\":
                            ci += 2
                            continue
                        if ch == in_q:
                            in_q = None
                    elif ch in ('"', "'"):
                        in_q = ch
                    elif ch == "#":
                        cut = ci
                        break
                    ci += 1
                clean_lines.append(ln[:cut])
            clean = "\n".join(clean_lines)
            str_spans = [(clean.count("\n", 0, m.start()) + 1, m.group(0)) for m in _toml_str_re.finditer(clean)]

        for ln_no, ln in enumerate(clean.splitlines(), 1):
            if "WORKBENCH_VIEW_IDS" in ln and _WB_VIEW_IDS_RE.search(ln):
                fail(f"{rel}:{ln_no}", "reintroduces hardcoded `WORKBENCH_VIEW_IDS`; resolve pages dynamically from [[ui.pages]]")
            if "WorkbenchView" in ln and _WB_ENUM_VIEW_RE.search(ln):
                fail(f"{rel}:{ln_no}", "reintroduces closed `enum WorkbenchView`; use open validated page ID string")
            if lang == "ts" and ("view" in ln or "View" in ln) and ("==" in ln or "!=" in ln):
                for bm in _WB_VIEW_BRANCH_RE.finditer(ln):
                    vid = bm.group(1) or bm.group(2)
                    if vid in sibling_views:
                        fail(f"{rel}:{ln_no}", f"hardcodes sibling view branch on `{vid}`; delegate via [[ui.pages]] and pageHooks")

        allowed = _WB_ALLOWED_SIBLING_LITS.get(rel, frozenset())
        seen_lits: set[tuple[int, str]] = set()
        for ln_no, lit in str_spans:
            for tm in _WB_DOTTED_TOK_RE.finditer(lit):
                tok = tm.group(0).rstrip(".")
                if "." not in tok:
                    continue
                if tok.startswith("workbench.view."):
                    vid = tok[len("workbench.view."):]
                    if vid and vid != "settings" and vid[0].islower() and (ln_no, tok) not in seen_lits:
                        seen_lits.add((ln_no, tok))
                        fail(f"{rel}:{ln_no}", f"hardcodes sibling view command `{tok}`; derive peer view commands from [[ui.pages]]")
                    continue
                prefix, rest = tok.split(".", 1)
                if not rest or not (rest[0].isalnum() or rest[0] == "_"):
                    continue
                if (prefix in _WB_SIBLING_PREFIXES or tok in sibling_widgets) and tok not in allowed:
                    if (ln_no, tok) not in seen_lits:
                        seen_lits.add((ln_no, tok))
                        fail(f"{rel}:{ln_no}", f"hardcodes sibling plugin widget/command literal `{tok}`; move ownership into the declaring plugin")


_wb_check_pages_and_isolation()

# Keep embedded `clients/web/dist/**` isolated in the zero-dep `impromptu_ui_assets` leaf crate so
# frontend rebuilds get a 100% cache hit on `impromptu_ui` compilation.
ui_build_file = ui_dir / "BUILD"
if ui_build_file.is_file():
    ub_txt = ui_build_file.read_text(encoding="utf-8", errors="ignore")
    m_ui_lib = re.search(r'rust_library\(\s*name\s*=\s*"impromptu_ui",.*?\n\)', ub_txt, flags=re.DOTALL)
    if m_ui_lib and (":ui_dist" in m_ui_lib.group(0) or "impromptu_ui_assets" in m_ui_lib.group(0)):
        add_finding(
            "ui-assets-leaf-isolation",
            "clients/web/BUILD",
            "`impromptu_ui` rust_library must not depend on `:ui_dist` or `:impromptu_ui_assets`; keep embedded assets in leaf target `impromptu_ui_assets`",
        )
ui_cargo_toml = ui_dir / "Cargo.toml"
if ui_cargo_toml.is_file():
    ui_deps = parse_cargo_deps(ui_cargo_toml)
    if "impromptu_ui_assets" in ui_deps:
        ui_cargo_txt = ui_cargo_toml.read_text(encoding="utf-8", errors="ignore")
        if not re.search(r"impromptu_ui_assets\s*=\s*\{[^}]*optional\s*=\s*true", ui_cargo_txt):
            add_finding(
                "ui-assets-leaf-isolation",
                "clients/web/Cargo.toml",
                "`impromptu_ui` [dependencies] may only declare `impromptu_ui_assets` with `optional = true` (required-features on bin); keep library builds asset-free",
            )

_script_sh_files = [
    sh
    for script_dir in (root / "clients" / "web" / "scripts", root / "tools" / "verify")
    if script_dir.is_dir()
    for sh in sorted(script_dir.glob("*.sh"))
]
_prefetch_bytes(_script_sh_files)
for sh in _script_sh_files:
    _sh_txt = sh.read_text(encoding="utf-8", errors="ignore")
    if "install" not in _sh_txt and "curl" not in _sh_txt:
        continue
    rel = sh.relative_to(root).as_posix()
    for lineno, line in enumerate(_sh_txt.splitlines(), 1):
        if "install" not in line and "curl" not in line:
            continue
        s = line.split("#", 1)[0]
        if re.search(r"\b(?:npm\s+install|pip3?\s+install|cargo\s+install)\b|curl\s+[^|\n]*\|\s*(?:ba)?sh\b", s):
            # Ignore string patterns inside quoted echo/regex definitions
            if not re.search(r'^\s*(?:echo|printf)\b', s) and "re.search(" not in s:
                add_finding("bundle-and-supply-chain", f"{rel}:{lineno}", "networked package install forbidden in build/verifier scripts")

# Shift-left v2 component CSS hygiene & per-module <= 12 KiB stripped-gz budget (clients/web/SPEC.md §§1.2, 2.2, 5.1, 7.1, 8.4):
# every v2 `clients/web/components/*.css` must (a) reference only `--imp-*` tokens defined in `clients/web/theme/`
# (allowing component-private `--_*` variables and sealed M3-D public geometry hooks),
# (b) contain zero physical directional properties (`margin/padding/inset/border-{left,right}`,
# `border-{top,bottom}-{left,right}-radius`, `left`/`right`, `text-align|float|clear: left|right`),
# and (c) stay inside `@layer components` + `@scope (imp-...)`.
v2_theme_dir = ui_dir / "theme"
v2_comp_dir = ui_dir / "components"
if v2_theme_dir.is_dir() and v2_comp_dir.is_dir():
    theme_imp_tokens: set[str] = set()
    for tcss in sorted(v2_theme_dir.glob("*.css")):
        tclean = re.sub(r"/\*.*?\*/", "", tcss.read_text(encoding="utf-8", errors="ignore"), flags=re.S)
        theme_imp_tokens.update(re.findall(r"(--imp-[a-z0-9-]+)\s*:", tclean))
        theme_imp_tokens.update(re.findall(r"@property\s+(--imp-[a-z0-9-]+)\b", tclean))
    theme_ts = v2_theme_dir / "theme.ts"
    if theme_ts.is_file():
        theme_ts_clean = re.sub(r"/\*.*?\*/", "", theme_ts.read_text(encoding="utf-8", errors="ignore"), flags=re.S)
        for tline in theme_ts_clean.splitlines():
            theme_imp_tokens.update(re.findall(r"""['"](--imp-[a-z0-9-]+(?<!-))['"]""", strip_line_comment(tline)))
    sealed_comp_geom_vars: dict[str, set[str]] = {
        "clients/web/components/plot.css": {"--imp-plot-height"},
        "clients/web/components/skeleton.css": {"--imp-skeleton-height", "--imp-skeleton-size", "--imp-skeleton-width"},
        "clients/web/components/sparkline.css": {"--imp-sparkline-height", "--imp-sparkline-width"},
    }
    phys_css_re = re.compile(
        r"(?<![-\w])(?:"
        r"(?:margin|padding|inset)-(?:left|right)"
        r"|border-(?:left|right)(?:-(?:width|style|color))?"
        r"|border-(?:top|bottom)-(?:left|right)-radius"
        r"|(?:left|right)"
        r")\s*:"
        r"|(?<![-\w])(?:text-align|float|clear)\s*:\s*(?:left|right)\b",
        re.I,
    )
    for comp_css in sorted(v2_comp_dir.glob("*.css")):
        rel_css = comp_css.relative_to(root).as_posix()
        allowed_geom = sealed_comp_geom_vars.get(rel_css, set())
        raw_css = comp_css.read_text(encoding="utf-8", errors="ignore")
        nc_css = re.sub(r"/\*.*?\*/", lambda m: "\n" * m.group(0).count("\n"), raw_css, flags=re.S)
        ns_css = re.sub(r'"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'', lambda m: '""' + "\n" * m.group(0).count("\n"), nc_css)
        def _css_blocks(src: str) -> list[tuple[str, str]]:
            out: list[tuple[str, str]] = []
            idx, end = 0, len(src)
            while idx < end:
                while idx < end and src[idx].isspace():
                    idx += 1
                if idx >= end:
                    break
                ob = src.find("{", idx)
                if ob < 0:
                    out.append((" ".join(src[idx:].split()), ""))
                    break
                hdr = " ".join(src[idx:ob].split())
                depth, cur = 1, ob + 1
                while cur < end and depth > 0:
                    depth += (src[cur] == "{") - (src[cur] == "}")
                    cur += 1
                out.append((hdr, src[ob + 1 : cur - 1] if depth == 0 else ""))
                idx = cur
            return out
        top_blocks = _css_blocks(ns_css)
        kebab = comp_css.stem.replace("_", "-")
        has_scope = False
        if not top_blocks or any(h != "@layer components" for h, _ in top_blocks):
            add_finding("v2-component-css", rel_css, "every top-level block in a v2 component stylesheet must be `@layer components { ... }`")
        else:
            for _, lbody in top_blocks:
                for ihdr, _ in _css_blocks(lbody):
                    if re.match(r"^@scope\s*\(\s*imp-[a-z0-9-]+", ihdr):
                        has_scope = True
                    elif re.match(r"^@keyframes\s+imp-[a-z0-9-]+$", ihdr) or re.match(rf"^\.imp-{re.escape(kebab)}-[a-z0-9-]+(?::[a-z0-9:()-]+)?$", ihdr):
                        continue
                    else:
                        add_finding("v2-component-css", rel_css, f"unscoped rule `{ihdr}` inside `@layer components`; nest inside `@scope (imp-{kebab})`")
            if not has_scope:
                add_finding("v2-component-css", rel_css, f"v2 component stylesheet must wrap rules in `@scope (imp-{kebab})`")
        for vm in re.finditer(r"var\(\s*(--[A-Za-z0-9_-]+)", ns_css):
            vname = vm.group(1)
            if vname.startswith("--_") or vname in allowed_geom:
                continue
            if not vname.startswith("--imp-") or vname not in theme_imp_tokens:
                ln = ns_css.count("\n", 0, vm.start()) + 1
                add_finding("v2-component-css", f"{rel_css}:{ln}", f"undefined custom property `{vname}` (use a canonical `clients/web/theme/` `--imp-*` token or component-private `--_*`)")
        for dm in re.finditer(r"(--imp-[A-Za-z0-9_-]+)\s*:", ns_css):
            dname = dm.group(1)
            if dname not in theme_imp_tokens and dname not in allowed_geom:
                ln = ns_css.count("\n", 0, dm.start()) + 1
                add_finding("v2-component-css", f"{rel_css}:{ln}", f"undeclared `--imp-*` property `{dname}` (use component-private `--_*` or define in `clients/web/theme/`)")
        for pm in phys_css_re.finditer(ns_css):
            ln = ns_css.count("\n", 0, pm.start()) + 1
            add_finding("v2-component-css", f"{rel_css}:{ln}", f"physical directional CSS `{pm.group(0).strip()}` forbidden in v2 components; use CSS Logical Properties")
        comp_js = v2_comp_dir / "dist" / f"{comp_css.stem}.js"
        if comp_js.is_file():
            comp_gz = len(gzip.compress(minify_js_bytes(comp_js.read_text(encoding="utf-8", errors="ignore")), compresslevel=9, mtime=0))
            if comp_gz > CORE_MODULE_BUDGET_GZ:
                add_finding(
                    "bundle-and-supply-chain",
                    comp_js.relative_to(root).as_posix(),
                    f"v2 component module '{comp_js.name}' {comp_gz}B stripped-gz exceeds 12KiB ({CORE_MODULE_BUDGET_GZ}B) per-module budget (clients/web/SPEC.md §1.2)",
                )

# 10h: ui-cdp-coverage-and-guard (v2 core submodules & plugin UIs declare headless Chrome CDP suites + fail-closed IMP_REQUIRE_CDP=1 guard; runtime execution verified in tools/verify/test.sh)
CORE_SUB_CDP_TESTS = {
    "host": [
        "m2a_sync_cdp.test.ts",
        "m2b_core_cdp.test.ts",
        "m4d_frame_annotator_cdp.test.ts",
        "multitab_budget_cdp.test.ts",
        "offline_m3_cdp.test.ts",
    ],
    "transports": ["m2a_sync_cdp.test.ts"],
    "webmcp": ["m2b_core_cdp.test.ts"],
}
ui_tests_dir = ui_dir / "tests"
core_sub_dir = ui_dir / "core"
if core_sub_dir.is_dir():
    for mod in sorted(d.name for d in core_sub_dir.iterdir() if d.is_dir() and d.name != "dist"):
        mapped = CORE_SUB_CDP_TESTS.get(mod)
        if not mapped:
            add_finding("ui-cdp-coverage-and-guard", f"clients/web/core/{mod}/", f"UI module `clients/web/core/{mod}` has no mapped headless Chrome CDP test suite in tools/verify/doctor.sh")
            continue
        for tname in mapped:
            tp = ui_tests_dir / tname
            if not tp.is_file():
                add_finding("ui-cdp-coverage-and-guard", f"clients/web/tests/{tname}", f"mapped CDP test for `clients/web/core/{mod}` does not exist")
for pui in plugin_ui_dirs:
    if _is_codegen_only_pkg_ui(pui):
        continue
    cdp_suites = sorted((pui / "tests").glob("*_cdp.test.ts")) if (pui / "tests").is_dir() else []
    if not cdp_suites:
        add_finding("ui-cdp-coverage-and-guard", pui.relative_to(root).as_posix(), f"plugin UI `{pui.relative_to(root).as_posix()}` has no `tests/*_cdp.test.ts` headless Chrome suite")

for helper_rel, req_toks in (
    ("clients/web/tests/common.rs", ("IMP_REQUIRE_CDP", "require_chrome_or_skip", "Some(77)")),
):
    hp = root / helper_rel
    if not hp.is_file():
        add_finding("ui-cdp-coverage-and-guard", helper_rel, "missing CDP test helper")
    else:
        htxt = hp.read_text(encoding="utf-8", errors="ignore")
        for tok in req_toks:
            if tok not in htxt:
                add_finding("ui-cdp-coverage-and-guard", helper_rel, f"fail-closed CDP helper missing `{tok}`")

if ui_tests_dir.is_dir():
    _ui_test_rs = sorted(ui_tests_dir.glob("*_test.rs"))
    _prefetch_bytes(_ui_test_rs)
    for rs in _ui_test_rs:
        rel_t = rs.relative_to(root).as_posix()
        ttxt = rs.read_text(encoding="utf-8", errors="ignore")
        if 'Path::new("/usr/bin/google-chrome").exists()' in ttxt:
            add_finding("ui-cdp-coverage-and-guard", rel_t, "raw `/usr/bin/google-chrome` exists() bypasses IMP_REQUIRE_CDP; use require_chrome_or_skip() / cdp_chrome_bin()")
        if "sys.exit(0)" in ttxt:
            if re.search(r"if\s+not\s+chrome\s*:\s*(?:\n\s*print\([^\n]*\)\s*)?\n\s*sys\.exit\(0\)", ttxt):
                add_finding("ui-cdp-coverage-and-guard", rel_t, "silent `sys.exit(0)` on missing chrome bypasses IMP_REQUIRE_CDP; use `sys.exit(77)`")
            if re.search(r"except\s+(?:ImportError|Exception)[^\n]*:\s*\n\s*sys\.exit\(0\)", ttxt):
                add_finding("ui-cdp-coverage-and-guard", rel_t, "silent `sys.exit(0)` on missing websockets bypasses IMP_REQUIRE_CDP; use `sys.exit(77)`")

# 10h-conn: ui-connection-hygiene (hard fail-closed ban on raw sync.lastSeq outside
# packages/workbench/ui/ & clients/web/core/, direct new EventSource('/api/events') outside
# clients/web/core/host/, and steady-state setInterval /api/* network polling in plugins/*/ui/).
def _ch_load_mask_ts():
    _sdir = Path(sys.argv[4]).resolve() if len(sys.argv) > 4 else (root / "tools" / "verify")
    _pg_dir = _sdir if (_sdir / "_path_guards.py").is_file() else (root / "tools" / "verify")
    if not (_pg_dir / "_path_guards.py").is_file():
        return None
    if str(_pg_dir) not in sys.path:
        sys.path.insert(0, str(_pg_dir))
    import _path_guards as _ch_pg  # noqa: E402
    return _ch_pg.mask_ts


def _ch_find_matching(s: str, open_idx: int, open_ch: str, close_ch: str) -> int:
    depth = 0
    for idx in range(open_idx, len(s)):
        ch = s[idx]
        if ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return idx
    return -1


def _ch_block_end(ncs: str, start: int) -> int:
    depth = 0
    for idx in range(start, len(ncs)):
        ch = ncs[idx]
        if ch == "{":
            depth += 1
        elif ch == "}":
            if depth == 0:
                return idx
            depth -= 1
    return len(ncs)


def _ch_line_of(text: str, pos: int) -> int:
    return text.count("\n", 0, pos) + 1


_CH_SYNC_ALLOW_PREFIXES = ("packages/workbench/ui/", "clients/web/core/")
_CH_EVENTSOURCE_ALLOW_PREFIXES = ("clients/web/core/host/",)
_CH_SYNC_ACCESS = r"(?:\s*!)?(?:\s*\??\.\s*(?:value|peek\s*(?:\?\.)?\s*\(\s*\))|\s*\(\s*\))?(?:\s*!)?"
_CH_SYNC_DIRECT_RE = re.compile(rf"\bsync{_CH_SYNC_ACCESS}\s*\??\.\s*lastSeq\b")
_CH_SYNC_BRACKET_RE = re.compile(
    rf"""\bsync{_CH_SYNC_ACCESS}\s*(?:\?\.)?\s*\[\s*['"`]lastSeq['"`]\s*\]"""
)
_CH_SYNC_SUB_RE = re.compile(r"\bsync(?:\s*!)?\s*\??\.\s*subscribe\s*(?:\?\.)?\s*\(")
_CH_SYNC_DESTRUCT_RE = re.compile(
    rf"\b(?:const|let|var)\s*\{{[^}}]*\blastSeq\b[^}}]*\}}\s*=\s*[^;\n]*\bsync{_CH_SYNC_ACCESS}(?![A-Za-z0-9_$]|\s*\??\.\s*[A-Za-z_$])"
)
_CH_SYNC_BIND_RE = re.compile(
    r"\b(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)(?:\s*:\s*[^=;\n]+)?\s*=\s*[^;\n]*"
    r"(?:\bsync(?:\s*!)?(?:\s*\??\.\s*(?:value|peek\s*(?:\?\.)?\s*\(\s*\))|\s*\(\s*\))"
    r"|\bstate(?:\s*!)?\s*\??\.\s*sync)"
    r"(?![A-Za-z0-9_$]|\s*\??\.\s*[A-Za-z_$])"
)
_CH_NEW_ES_RE = re.compile(r"\bnew\s+(?:(?:window|globalThis|self)\s*\.\s*)?EventSource\s*\(")
_CH_API_EVENTS_RE = re.compile(
    r"""(?:/api/events(?:[/?#'"`&\s]|$)|['"`]api['"`]\s*,\s*['"`]events['"`])"""
)
_CH_VAR_DECL_RE = re.compile(
    r"\b(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)(?:\s*:\s*[^=;\n]+)?\s*="
)
_CH_SET_INTERVAL_RE = re.compile(r"\bsetInterval\s*\(")
_CH_NET_CALL_RE = re.compile(
    r"(?:\b(?:fetch|fetchImpl|fetchJson)\s*\("
    r"|\bclient(?:\s*!)?\s*\??\.\s*(?:get|getJson|fetch|json|request)\s*\("
    r"|\bnew\s+(?:(?:window|globalThis|self)\s*\.\s*)?XMLHttpRequest\s*\()"
)
_CH_FN_DECL_RE = re.compile(
    r"\bfunction\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?:<[^>{;]*>)?\s*\("
)
_CH_FN_VAR_RE = re.compile(
    r"\b(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)(?:\s*:\s*[^=;\n]+)?\s*=\s*"
    r"(?:async\s+)?(?:function\s*(?:[A-Za-z_$][A-Za-z0-9_$]*)?\s*)?(?:<[^>{;]*>)?\s*\("
)
_CH_IDENT_CALL_RE = re.compile(r"\b([A-Za-z_$][A-Za-z0-9_$]*)\s*\(")
_CH_BARE_IDENT_RE = re.compile(r"^\s*([A-Za-z_$][A-Za-z0-9_$]*)\s*(?:,|$)")


def _ch_collect_local_fns(ncs: str) -> dict[str, list[str]]:
    fns: dict[str, list[str]] = {}
    for pat, is_var in ((_CH_FN_DECL_RE, False), (_CH_FN_VAR_RE, True)):
        for mf in pat.finditer(ncs):
            name = mf.group(1)
            cp = _ch_find_matching(ncs, mf.end() - 1, "(", ")")
            if cp == -1:
                continue
            tail = ncs[cp + 1:cp + 240]
            if is_var and "function" not in mf.group(0):
                ma = re.search(r"=>", tail)
                if not ma:
                    continue
                pos = cp + 1 + ma.end()
                while pos < len(ncs) and ncs[pos].isspace():
                    pos += 1
                if pos < len(ncs) and ncs[pos] == "{":
                    be = _ch_find_matching(ncs, pos, "{", "}")
                    if be != -1:
                        fns.setdefault(name, []).append(ncs[pos + 1:be])
                else:
                    semi = ncs.find(";", pos)
                    nl = ncs.find("\n", pos)
                    end = min(x for x in (semi, nl, len(ncs)) if x != -1)
                    fns.setdefault(name, []).append(ncs[pos:end])
            else:
                mb = tail.find("{")
                if mb == -1:
                    continue
                pos = cp + 1 + mb
                be = _ch_find_matching(ncs, pos, "{", "}")
                if be != -1:
                    fns.setdefault(name, []).append(ncs[pos + 1:be])
    return fns


def _ch_net_fn_closure(ncs: str) -> set[str]:
    fns = _ch_collect_local_fns(ncs)
    net: set[str] = {
        name for name, bodies in fns.items() if any(_CH_NET_CALL_RE.search(b) for b in bodies)
    }
    if not net:
        return net
    changed = True
    while changed:
        changed = False
        for name, bodies in fns.items():
            if name in net:
                continue
            if any(mc.group(1) in net for b in bodies for mc in _CH_IDENT_CALL_RE.finditer(b)):
                net.add(name)
                changed = True
    return net


_ch_ts_candidates: list[tuple[Path, str]] = []
for _ch_sub in ("clients/web/core", "clients/web/components", "clients/web/theme", "clients/mobile/src"):
    for _ch_p in _fe_ts_by_rel.get(_ch_sub, ()):
        _ch_ts_candidates.append((_ch_p, _ch_p.relative_to(root).as_posix()))
for _ch_sub in ("clients/web/shell", "clients/web/gallery", "clients/web/static"):
    _ch_dir = root / _ch_sub
    if _ch_dir.is_dir():
        for _ch_p in sorted(_ch_dir.rglob("*.ts")):
            _ch_ts_candidates.append((_ch_p, _ch_p.relative_to(root).as_posix()))
_ch_ts_candidates.extend(_plugin_ui_ts_prod)

_ch_mask_ts = None
_ch_mask_ts_checked = False
for _ch_p, _ch_rel in _ch_ts_candidates:
    if (
        "/dist/" in f"/{_ch_rel}"
        or "/tests/" in f"/{_ch_rel}"
        or _ch_rel.endswith((".test.ts", ".spec.ts", ".d.ts"))
    ):
        continue
    _ch_is_plugin_ui = _ch_rel.startswith("agent/ui/") or (_ch_rel.startswith("packages/") and "/ui/" in _ch_rel)
    _ch_check_sync = not _ch_rel.startswith(_CH_SYNC_ALLOW_PREFIXES)
    _ch_check_es = not _ch_rel.startswith(_CH_EVENTSOURCE_ALLOW_PREFIXES)
    _ch_raw = _ch_p.read_text(encoding="utf-8", errors="ignore")
    _ch_has_sync = _ch_check_sync and "lastSeq" in _ch_raw
    _ch_has_es = _ch_check_es and "EventSource" in _ch_raw
    _ch_has_iv = _ch_is_plugin_ui and "setInterval" in _ch_raw
    if not (_ch_has_sync or _ch_has_es or _ch_has_iv):
        continue
    if not _ch_mask_ts_checked:
        _ch_mask_ts = _ch_load_mask_ts()
        _ch_mask_ts_checked = True
    if _ch_mask_ts is None:
        add_finding(
            "ui-connection-hygiene",
            "tools/verify/_path_guards.py",
            "missing `_path_guards.mask_ts` required to run UI connection hygiene gate fail-closed",
        )
        break
    _ch_nc, _ch_ncs = _ch_mask_ts(_ch_raw)

    # (a) Raw sync.lastSeq reads/subscriptions outside packages/workbench/ui/ and clients/web/core/.
    if _ch_has_sync and "lastSeq" in _ch_nc:
        _ch_seen_sync: set[int] = set()

        def _ch_flag_sync(pos: int, why: str) -> None:
            ln = _ch_line_of(_ch_raw, pos)
            if ln in _ch_seen_sync:
                return
            _ch_seen_sync.add(ln)
            add_finding(
                "ui-connection-hygiene",
                f"{_ch_rel}:{ln}",
                f"{why} forbidden outside `packages/workbench/ui/` and `clients/web/core/`; "
                "use `ctx.subscribeScopedDelta`, `ctx.chromeSummary`, or `sync.storeEpoch`",
            )

        for _ms in _CH_SYNC_DIRECT_RE.finditer(_ch_ncs):
            _ch_flag_sync(_ms.start(), "raw `sync.lastSeq` read/subscription")
        for _ms in _CH_SYNC_BRACKET_RE.finditer(_ch_nc):
            if _ch_ncs[_ms.start():_ms.start() + 4] == "sync":
                _ch_flag_sync(_ms.start(), "raw `sync['lastSeq']` read/subscription")
        for _ms in _CH_SYNC_DESTRUCT_RE.finditer(_ch_ncs):
            _ch_flag_sync(_ms.start(), "destructuring raw `lastSeq` from `sync`")
        for _ms in _CH_SYNC_SUB_RE.finditer(_ch_ncs):
            _cp = _ch_find_matching(_ch_ncs, _ms.end() - 1, "(", ")")
            if _cp != -1 and (
                re.search(r"\blastSeq\b", _ch_ncs[_ms.end():_cp])
                or re.search(r"""\[\s*['"`]lastSeq['"`]\s*\]""", _ch_nc[_ms.end():_cp])
            ):
                _ch_flag_sync(_ms.start(), "`sync.subscribe(...)` reading raw `lastSeq`")
        for _mb in _CH_SYNC_BIND_RE.finditer(_ch_ncs):
            _var = _mb.group(1)
            _b_ln = _ch_line_of(_ch_raw, _mb.start())
            _bend = _ch_block_end(_ch_ncs, _mb.end())
            _v_dot = re.compile(rf"\b{re.escape(_var)}{_CH_SYNC_ACCESS}\s*\??\.\s*lastSeq\b")
            _v_brk = re.compile(
                rf"""\b{re.escape(_var)}{_CH_SYNC_ACCESS}\s*(?:\?\.)?\s*\[\s*['"`]lastSeq['"`]\s*\]"""
            )
            for _mu in _v_dot.finditer(_ch_ncs, _mb.end(), _bend):
                _ch_flag_sync(_mu.start(), f"raw `sync.lastSeq` read via `{_var}` (bound at line {_b_ln})")
            for _mu in _v_brk.finditer(_ch_nc, _mb.end(), _bend):
                if _ch_ncs[_mu.start():_mu.start() + len(_var)] == _var:
                    _ch_flag_sync(_mu.start(), f"raw `sync['lastSeq']` read via `{_var}` (bound at line {_b_ln})")

    # (b) Direct new EventSource('/api/events') outside clients/web/core/host/.
    if _ch_has_es and "EventSource" in _ch_ncs:
        _es_matches = list(_CH_NEW_ES_RE.finditer(_ch_ncs))
        if _es_matches:
            _ev_vars: set[str] = set()
            for _mv in _CH_VAR_DECL_RE.finditer(_ch_ncs):
                _semi = _ch_ncs.find(";", _mv.end())
                _nl = _ch_ncs.find("\n", _mv.end())
                _iend = min(x for x in (_semi, _nl, len(_ch_ncs)) if x != -1)
                if _CH_API_EVENTS_RE.search(_ch_nc[_mv.end():_iend]):
                    _ev_vars.add(_mv.group(1))
            for _me in _es_matches:
                _cp = _ch_find_matching(_ch_ncs, _me.end() - 1, "(", ")")
                _arg_end = _cp if _cp != -1 else min(len(_ch_nc), _me.end() + 200)
                _arg_nc = _ch_nc[_me.end():_arg_end]
                _arg_ncs = _ch_ncs[_me.end():_arg_end]
                _hits_events = bool(_CH_API_EVENTS_RE.search(_arg_nc)) or any(
                    re.search(rf"\b{re.escape(v)}\b", _arg_ncs) for v in _ev_vars
                )
                if _hits_events:
                    add_finding(
                        "ui-connection-hygiene",
                        f"{_ch_rel}:{_ch_line_of(_ch_raw, _me.start())}",
                        "direct `new EventSource('/api/events')` forbidden outside `clients/web/core/host/`; "
                        "share the multiplexed SSE stream via `@imp/core/host/store` or `@imp/core/host/client`",
                    )

    # (c) Unguarded steady-state setInterval /api/* network polling in plugins/*/ui/.
    if _ch_has_iv and "setInterval" in _ch_ncs:
        _ch_net_fns: set[str] | None = None
        for _mi in _CH_SET_INTERVAL_RE.finditer(_ch_ncs):
            _cp = _ch_find_matching(_ch_ncs, _mi.end() - 1, "(", ")")
            if _cp == -1:
                continue
            _body_ncs = _ch_ncs[_mi.end():_cp]
            _mn = _CH_NET_CALL_RE.search(_body_ncs)
            if _mn:
                add_finding(
                    "ui-connection-hygiene",
                    f"{_ch_rel}:{_ch_line_of(_ch_raw, _mi.start())}",
                    f"steady-state `setInterval` network/API polling (`{_mn.group(0).strip()}`) "
                    "forbidden in `packages/*/ui/`; use `ctx.subscribeScopedDelta` or `ctx.chromeSummary`",
                )
                continue
            if _ch_net_fns is None:
                _ch_net_fns = _ch_net_fn_closure(_ch_ncs)
            _mbare = _CH_BARE_IDENT_RE.match(_body_ncs)
            _called = [_mbare.group(1)] if (_mbare and _mbare.group(1) in _ch_net_fns) else []
            if not _called:
                _called = [
                    _mc.group(1)
                    for _mc in _CH_IDENT_CALL_RE.finditer(_body_ncs)
                    if _mc.group(1) in _ch_net_fns
                ]
            if _called:
                add_finding(
                    "ui-connection-hygiene",
                    f"{_ch_rel}:{_ch_line_of(_ch_raw, _mi.start())}",
                    f"steady-state `setInterval` network/API polling via `{_called[0]}()` "
                    "forbidden in `packages/*/ui/`; use `ctx.subscribeScopedDelta` or `ctx.chromeSummary`",
                )

# 10h-shortcuts: ui-shortcut-ownership (single Workbench KeyEngine, Tier-2-only
# document/window keydown listeners in plugins/*/ui/, and fast [[ui.shortcuts]]
# namespace/sacred/bare-one-way/collision checks complementing Rust G8).
_SO_TIER2_KEYS = frozenset({
    "Escape", "Tab", "Enter", " ", "Space", "Spacebar",
    "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight",
    "Home", "End", "PageUp", "PageDown", "ContextMenu",
})
_SO_SAFE_EV_CALLS = frozenset({"isEsc", "isPlainEscape", "isImeComposing"})
_SO_TIER2_EV_CALLS = frozenset({"isEsc", "isPlainEscape"})
_SO_SAFE_EV_METHODS = frozenset({"has", "add", "delete"})
_SO_DOC_WIN_NAMES = frozenset({
    "doc", "document", "win", "window", "globalThis", "self",
    "ownerDocument", "defaultView", "rootDoc", "targetDoc",
})
_SO_CREATE_KE_RE = re.compile(r"\bcreateKeyEngine\b")
_SO_ADD_LISTENER_RE = re.compile(r"\??\.\s*addEventListener\s*(?:\?\.\s*)?\(")
_SO_ONKEY_RE = re.compile(r"\??\.\s*onkey(?:down|press)\s*=(?!=)")
_SO_KEY_EV_LIT_RE = re.compile(r"""^\s*(['"`])key(?:down|press)\1\s*$""")
_SO_STR_LIT_RE = re.compile(r"""^\s*(['"])([^'"\\]*)\1""")
_SO_IDENT_RE = re.compile(r"^[A-Za-z_$][A-Za-z0-9_$]*$")
_SO_RECORDER_FILE = "packages/workbench/ui/settings.ts"


def _so_owner_hint(rel: str) -> str:
    parts = rel.split("/")
    if len(parts) >= 2 and parts[0] == "agent":
        return "agent/plugin.toml"
    if len(parts) >= 3 and parts[0] == "packages":
        return f"packages/{parts[1]}/plugin.toml"
    return "the owning plugin.toml"


def _so_is_doc_win_recv(ncs: str, dot_idx: int) -> bool:
    i = dot_idx - 1
    while i >= 0 and ncs[i].isspace():
        i -= 1
    if i < 0:
        return False
    if ncs[i] == ")":
        depth = 0
        j = i
        while j >= 0:
            if ncs[j] == ")":
                depth += 1
            elif ncs[j] == "(":
                depth -= 1
                if depth == 0:
                    break
            j -= 1
        if j < 0:
            return False
        k = j - 1
        while k >= 0 and ncs[k].isspace():
            k -= 1
        if k >= 0 and (ncs[k].isalnum() or ncs[k] in "_$"):
            return False
        inner = ncs[j + 1:i]
        return any(
            _so_is_doc_win_recv(part, len(part))
            for part in re.split(r"\?\?|\|\|", inner)
        )
    while i >= 0 and ncs[i] == "!":
        i -= 1
    j = i
    while j >= 0 and (ncs[j].isalnum() or ncs[j] in "_$"):
        j -= 1
    return ncs[j + 1:i + 1] in _SO_DOC_WIN_NAMES


def _so_split_args(ncs: str, start: int, end: int) -> list[tuple[int, int]]:
    out: list[tuple[int, int]] = []
    depth = 0
    cur = start
    for idx in range(start, end):
        ch = ncs[idx]
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
        elif ch == "," and depth == 0:
            out.append((cur, idx))
            cur = idx + 1
    if cur < end:
        out.append((cur, end))
    return out


def _so_parse_first_param(params_ncs: str) -> tuple[bool, str | None]:
    s = params_ncs.strip()
    if not s:
        return True, None
    parts = _so_split_args(s, 0, len(s))
    first = s[parts[0][0]:parts[0][1]].strip()
    if first.startswith("this:") and len(parts) > 1:
        first = s[parts[1][0]:parts[1][1]].strip()
    m = re.match(r"^([A-Za-z_$][A-Za-z0-9_$]*)\s*(?:\?|:|=|$)", first)
    if not m:
        return False, None
    return True, m.group(1)


def _so_extract_fn_at(ncs: str, pos: int, limit: int) -> tuple[str | None, int, int] | None:
    i = pos
    while i < limit and ncs[i].isspace():
        i += 1
    if i >= limit:
        return None
    if ncs.startswith("async", i) and i + 5 < limit and not (ncs[i + 5].isalnum() or ncs[i + 5] in "_$"):
        i += 5
        while i < limit and ncs[i].isspace():
            i += 1
    if ncs.startswith("function", i) and i + 8 < limit and not (ncs[i + 8].isalnum() or ncs[i + 8] in "_$"):
        op = ncs.find("(", i + 8, limit)
        if op == -1:
            return None
        cp = _ch_find_matching(ncs, op, "(", ")")
        if cp == -1:
            return None
        ok, param = _so_parse_first_param(ncs[op + 1:cp])
        if not ok:
            return None
        ob = ncs.find("{", cp + 1, limit)
        if ob == -1 or ";" in ncs[cp + 1:ob]:
            return None
        cb = _ch_find_matching(ncs, ob, "{", "}")
        return None if cb == -1 else (param, ob + 1, cb)
    if ncs[i] == "(":
        cp = _ch_find_matching(ncs, i, "(", ")")
        if cp == -1:
            return None
        ok, param = _so_parse_first_param(ncs[i + 1:cp])
        if not ok:
            return None
        arrow = ncs.find("=>", cp + 1, limit)
        if arrow == -1 or ";" in ncs[cp + 1:arrow]:
            return None
        bstart = arrow + 2
    else:
        m = re.match(r"([A-Za-z_$][A-Za-z0-9_$]*)\s*=>", ncs[i:limit])
        if not m:
            return None
        param = m.group(1)
        bstart = i + m.end()
    while bstart < limit and ncs[bstart].isspace():
        bstart += 1
    if bstart < limit and ncs[bstart] == "{":
        cb = _ch_find_matching(ncs, bstart, "{", "}")
        return None if cb == -1 else (param, bstart + 1, cb)
    depth = 0
    bend = bstart
    while bend < limit:
        ch = ncs[bend]
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            if depth == 0:
                break
            depth -= 1
        elif ch in ";," and depth == 0:
            break
        bend += 1
    return (param, bstart, bend)


def _so_find_named_fn(ncs: str, name: str, ref_pos: int) -> tuple[str | None, int, int] | None:
    pat = re.compile(
        rf"(?:\b(?:const|let|var)\s+{re.escape(name)}\s*(?::[^=;]+)?=\s*"
        rf"|\b(?:async\s+)?function\s+{re.escape(name)}\b)"
    )
    best = None
    for m in pat.finditer(ncs):
        if re.search(r"\bdeclare\s+$", ncs[max(0, m.start() - 16):m.start()]):
            continue
        if m.start() <= ref_pos:
            best = m
        elif best is None:
            best = m
            break
    if best is None:
        return None
    if best.group(0).lstrip().startswith(("const", "let", "var")):
        return _so_extract_fn_at(ncs, best.end(), len(ncs))
    return _so_extract_fn_at(ncs, best.start(), len(ncs))


def _so_check_switch_cases(nc: str, ncs: str, ob: int, cb: int) -> str | None:
    depth = 0
    i = ob + 1
    while i < cb:
        ch = ncs[i]
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
        elif depth == 0 and ncs.startswith("case", i):
            prev_ok = i == 0 or not (ncs[i - 1].isalnum() or ncs[i - 1] in "_$")
            next_ok = i + 4 < cb and not (ncs[i + 4].isalnum() or ncs[i + 4] in "_$")
            if prev_ok and next_ok:
                lm = _SO_STR_LIT_RE.match(nc[i + 4:cb])
                if not lm or not re.match(r"^\s*:", ncs[i + 4 + lm.end():cb]):
                    return "non-literal `switch (ev.key)` case"
                if lm.group(2) not in _SO_TIER2_KEYS:
                    return f"non-Tier-2 key `{lm.group(2)}` in `switch (ev.key)`"
        i += 1
    return None


def _so_check_handler(
    rel: str,
    nc: str,
    ncs: str,
    fn: tuple[str | None, int, int],
    seen: frozenset[str],
    depth: int = 0,
) -> tuple[str | None, bool]:
    param, bs, be = fn
    if param is None:
        return None, True
    if depth > 4:
        return "nested keydown helper exceeds inspection depth", False
    bnc = nc[bs:be]
    bncs = ncs[bs:be]
    if rel == _SO_RECORDER_FILE and re.search(r"\bscEventToPortable\s*\(", bncs):
        return None, True
    aliases = {param}
    alias_skip: set[int] = set()
    for am in re.finditer(
        rf"\b(?:const|let)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*({re.escape(param)})\s+as\b",
        bncs,
    ):
        aliases.add(am.group(1))
        alias_skip.add(am.start(1))
        alias_skip.add(am.start(2))
    saw_tier2 = False
    are = re.compile(r"\b(" + "|".join(re.escape(a) for a in sorted(aliases)) + r")\b")
    for m in are.finditer(bncs):
        s, e = m.start(), m.end()
        if s in alias_skip:
            continue
        p = s - 1
        while p >= 0 and bncs[p].isspace():
            p -= 1
        if p >= 0 and bncs[p] == ".":
            continue
        after = bncs[e:]
        if re.match(r"^\s*(?:\?\.)?\s*\[", after):
            return "dynamic bracket access on KeyboardEvent", False
        pm = re.match(r"^\s*\??\.\s*([A-Za-z_$][A-Za-z0-9_$]*)", after)
        if pm:
            prop = pm.group(1)
            pe = e + pm.end()
            if prop in ("code", "which"):
                return f"reads `ev.{prop}`", False
            if prop == "keyCode":
                if not re.match(r"^\s*(?:===|!==|==|!=)\s*(?:229|27)\b", bncs[pe:]):
                    return "reads `ev.keyCode` outside IME (229) / Escape (27)", False
                continue
            if prop == "key":
                cm = re.match(r"^\s*(?:===|!==|==|!=)", bncs[pe:])
                if cm:
                    lm = _SO_STR_LIT_RE.match(bnc[pe + cm.end():])
                    if lm and lm.group(2) in _SO_TIER2_KEYS:
                        saw_tier2 = True
                        continue
                    bad_k = lm.group(2) if lm else "non-literal"
                    return f"checks non-Tier-2 key `{bad_k}`", False
                lbm = re.search(r"""(['"])([^'"\\]*)\1\s*(?:===|!==|==|!=)\s*$""", bnc[:s])
                if lbm:
                    if lbm.group(2) in _SO_TIER2_KEYS:
                        saw_tier2 = True
                        continue
                    return f"checks non-Tier-2 key `{lbm.group(2)}`", False
                if re.search(r"\bswitch\s*\(\s*$", bncs[:s]) and re.match(r"^\s*\)\s*\{", bncs[pe:]):
                    ob = bncs.find("{", pe)
                    cb = _ch_find_matching(bncs, ob, "{", "}")
                    if cb == -1:
                        return "unterminated `switch (ev.key)`", False
                    serr = _so_check_switch_cases(bnc, bncs, ob, cb)
                    if serr:
                        return serr, False
                    saw_tier2 = True
                    continue
                return "unrestricted `ev.key` lookup/dispatch", False
            continue
        # Standalone event reference: allow only safe call arguments or local Tier-2 helpers.
        cm = re.search(r"(\.\s*)?([A-Za-z_$][A-Za-z0-9_$]*)\s*\(\s*$", bncs[:s])
        if cm and re.match(r"^\s*[,)]", after):
            is_method = cm.group(1) is not None
            callee = cm.group(2)
            if is_method and callee in _SO_SAFE_EV_METHODS:
                continue
            if not is_method and callee not in seen:
                hfn = _so_find_named_fn(ncs, callee, bs + s)
                if hfn is not None:
                    herr, ht2 = _so_check_handler(rel, nc, ncs, hfn, seen | {callee}, depth + 1)
                    if herr:
                        return f"delegates to `{callee}()` ({herr})", False
                    saw_tier2 = saw_tier2 or ht2
                    continue
            if not is_method and callee in _SO_SAFE_EV_CALLS:
                if callee in _SO_TIER2_EV_CALLS:
                    saw_tier2 = True
                continue
            return f"passes KeyboardEvent to opaque `{callee}()`", False
        return "forwards or destructures KeyboardEvent outside Tier-2 checks", False
    if depth == 0 and not saw_tier2 and re.search(r"\b(?:preventDefault|stopPropagation|stopImmediatePropagation)\s*\(", bncs):
        return "intercepts keydown without a Tier-2 key guard", False
    return None, saw_tier2


def _so_check_ui_shortcut_ownership() -> None:
    mask_fn = None
    mask_checked = False
    for p, rel in _ch_ts_candidates:
        if (
            "/dist/" in f"/{rel}"
            or "/tests/" in f"/{rel}"
            or rel.startswith("clients/web/gallery/fixtures/")
            or rel.endswith((".test.ts", ".spec.ts", ".d.ts"))
        ):
            continue
        is_plugin_ui = rel.startswith("agent/ui/") or (rel.startswith("packages/") and "/ui/" in rel)
        check_ke = rel != "clients/web/core/key.ts" and not rel.startswith("packages/workbench/ui/")
        raw = p.read_text(encoding="utf-8", errors="ignore")
        has_ke = check_ke and "createKeyEngine" in raw
        has_kd = is_plugin_ui and (
            ("onkeydown" in raw or "onkeypress" in raw)
            or (
                ("keydown" in raw or "keypress" in raw)
                and "addEventListener" in raw
                and any(
                    _so_is_doc_win_recv(raw, m.start())
                    or raw[max(0, m.start() - 64):m.start()].rstrip().endswith("*/")
                    for m in _SO_ADD_LISTENER_RE.finditer(raw)
                )
            )
        )
        if not (has_ke or has_kd):
            continue
        if not mask_checked:
            mask_fn = _ch_load_mask_ts()
            mask_checked = True
        if mask_fn is None:
            add_finding(
                "ui-shortcut-ownership",
                "tools/verify/_path_guards.py",
                "missing `_path_guards.mask_ts` required to run ui-shortcut-ownership fail-closed",
            )
            return
        nc, ncs = mask_fn(raw)
        hint = _so_owner_hint(rel)
        if has_ke:
            seen_ln: set[int] = set()
            for m in _SO_CREATE_KE_RE.finditer(ncs):
                ln = _ch_line_of(raw, m.start())
                if ln in seen_ln:
                    continue
                seen_ln.add(ln)
                add_finding(
                    "ui-shortcut-ownership",
                    f"{rel}:{ln}",
                    f"private `createKeyEngine` is forbidden outside `packages/workbench/ui/`; "
                    f"declare shortcuts in `[[ui.shortcuts]]` in `{hint}` and register a `CommandSpec`",
                )
        if not has_kd:
            continue
        for m in _SO_ONKEY_RE.finditer(ncs):
            if _so_is_doc_win_recv(ncs, m.start()):
                ln = _ch_line_of(raw, m.start())
                add_finding(
                    "ui-shortcut-ownership",
                    f"{rel}:{ln}",
                    f"document/window `onkeydown`/`onkeypress` assignment is forbidden; "
                    f"declare shortcuts in `[[ui.shortcuts]]` in `{hint}`",
                )
        for m in _SO_ADD_LISTENER_RE.finditer(ncs):
            if not _so_is_doc_win_recv(ncs, m.start()):
                continue
            op = m.end() - 1
            cp = _ch_find_matching(ncs, op, "(", ")")
            if cp == -1:
                continue
            args = _so_split_args(ncs, op + 1, cp)
            if len(args) < 2 or not _SO_KEY_EV_LIT_RE.match(nc[args[0][0]:args[0][1]]):
                continue
            hs, he = args[1]
            htxt = ncs[hs:he].strip()
            hbare = re.sub(r"\s+as\s+[A-Za-z0-9_$.<>\[\]\s|&]+$", "", htxt).strip()
            if _SO_IDENT_RE.match(hbare):
                fn = _so_find_named_fn(ncs, hbare, m.start())
                seen0 = frozenset({hbare})
            else:
                fn = _so_extract_fn_at(ncs, hs, he)
                seen0 = frozenset()
            if fn is None:
                reason: str | None = "unresolvable document/window keydown handler"
            else:
                reason, _ = _so_check_handler(rel, nc, ncs, fn, seen0)
            if reason:
                ln = _ch_line_of(raw, m.start())
                add_finding(
                    "ui-shortcut-ownership",
                    f"{rel}:{ln}",
                    f"unregistered document/window keydown handler ({reason}); "
                    f"declare remappable shortcuts in `[[ui.shortcuts]]` in `{hint}` "
                    "(only Tier-2 WAI-ARIA/Escape handlers may attach to document/window)",
                )

    # Fast [[ui.shortcuts]] manifest parity check (namespace, sacred, bare one-way, collisions).
    if tomllib is None or (not (root / "packages").is_dir() and not (agent_dir / "plugin.toml").is_file()):
        return
    allowed_keys = {"command", "chord", "when", "args", "title", "description", "platform", "presets", "door"}
    all_presets = ("minimal", "standard", "vim", "emacs")
    mod_alias = {
        "mod": "Mod", "ctrl": "Ctrl", "control": "Ctrl", "alt": "Alt", "option": "Alt", "opt": "Alt",
        "shift": "Shift", "meta": "Meta", "cmd": "Meta", "command": "Meta", "super": "Meta", "win": "Meta",
    }
    punct = {
        "Period": ".", "Comma": ",", "Slash": "/", "Backslash": "\\", "Semicolon": ";", "Quote": "'",
        "Backquote": "`", "Minus": "-", "Equal": "=", "BracketLeft": "[", "BracketRight": "]",
    }
    keys_map = {
        "escape": "Escape", "esc": "Escape", "enter": "Enter", "return": "Enter", "tab": "Tab",
        "space": "Space", " ": "Space", "backspace": "Backspace", "delete": "Delete", "del": "Delete",
        "insert": "Insert", "home": "Home", "end": "End", "pageup": "PageUp", "pagedown": "PageDown",
        "arrowup": "ArrowUp", "up": "ArrowUp", "arrowdown": "ArrowDown", "down": "ArrowDown",
        "arrowleft": "ArrowLeft", "left": "ArrowLeft", "arrowright": "ArrowRight", "right": "ArrowRight",
        "plus": "+",
    }
    for pk, pv in punct.items():
        keys_map[pk.lower()] = pk
        keys_map[pv] = pk
    spunct = set('?!@#$%^&*()_+{}|:"<>~')
    cmd_re = re.compile(r"^[a-z][a-z0-9_-]{0,62}(?:\.[a-z][a-z0-9_-]{0,62})+$")
    door_rank = {"read": 0, "two-way": 1, "two_way": 1, "one-way": 2, "one_way": 2}

    def _parse_stroke(raw_s: str) -> tuple[frozenset[str], str] | None:
        s = raw_s.strip()
        if not s:
            return None
        ps = ["+"] if s == "+" else ([*s[:-2].split("+"), "+"] if s.endswith("++") else s.split("+"))
        if any(not x for x in ps):
            return None
        mods: set[str] = set()
        for mp in ps[:-1]:
            ma = mod_alias.get(mp.lower())
            if not ma or ma in mods:
                return None
            mods.add(ma)
        leaf = ps[-1]
        if len(ps) == 1 and len(leaf) == 1 and "A" <= leaf <= "Z":
            mods.add("Shift")
        if len(leaf) == 1 and (("a" <= leaf.lower() <= "z") or ("0" <= leaf <= "9") or leaf in spunct):
            k: str | None = leaf.lower()
        elif leaf.lower() in keys_map:
            k = keys_map[leaf.lower()]
        elif re.fullmatch(r"f([1-9]|1\d|2[0-4])", leaf, re.I):
            k = f"F{leaf[1:]}"
        else:
            k = None
        if not k:
            return None
        if k in spunct:
            mods.discard("Shift")
        return frozenset(mods), k

    def _expand(st: tuple[frozenset[str], str], plat: str) -> str:
        ms = {("Meta" if plat == "mac" else "Ctrl") if x == "Mod" else x for x in st[0]}
        return "+".join([*(m for m in ("Ctrl", "Alt", "Shift", "Meta") if m in ms), st[1]])

    sacred_raw = (
        [f"Mod+{k}" for k in "c x v a w t n r l q h m + = - 0 Tab".split()]
        + [f"Mod+Shift+{k}" for k in "t n r i j c Escape".split()]
        + [f"Ctrl+{k}" for k in "w t n Tab Shift+Tab PageUp PageDown".split()]
        + [f"Alt+{k}" for k in "Tab F4 ArrowLeft ArrowRight Space Escape".split()]
        + ["F5", "F11", "F12", "Tab", "Shift+Tab"]
    )
    def _exp_set(chords: list[str] | tuple[str, ...], pl: str) -> set[str]:
        return {_expand(st, pl) for c in chords if (st := _parse_stroke(c)) is not None}

    sacred = {pl: _exp_set(sacred_raw, pl) for pl in ("mac", "other")}
    undo_keys = {
        "mac": _exp_set(("Mod+z", "Mod+Shift+z"), "mac"),
        "other": _exp_set(("Mod+z", "Mod+Shift+z", "Ctrl+y"), "other"),
    }

    def _split_top_op(expr: str, op: str) -> list[str]:
        out, depth, q, cur, i = [], 0, "", 0, 0
        while i < len(expr):
            ch = expr[i]
            if q:
                if ch == "\\":
                    i += 2
                    continue
                if ch == q:
                    q = ""
            elif ch in "'\"":
                q = ch
            elif ch in "([":
                depth += 1
            elif ch in ")]":
                depth -= 1
            elif depth == 0 and expr.startswith(op, i):
                out.append(expr[cur:i].strip())
                cur = i + len(op)
                i = cur
                continue
            i += 1
        out.append(expr[cur:].strip())
        return out

    def _when_clauses(expr: str) -> list[tuple[dict[str, set[str]], dict[str, set[str]], dict[str, bool]]]:
        s = expr.strip()
        if not s:
            return [({}, {}, {})]
        clauses = []
        for branch in _split_top_op(s, "||"):
            eq: dict[str, set[str]] = {}
            ne: dict[str, set[str]] = {}
            bl: dict[str, bool] = {}
            for atom in _split_top_op(branch, "&&"):
                a = atom.strip()
                while a.startswith("(") and a.endswith(")") and _ch_find_matching(a, 0, "(", ")") == len(a) - 1:
                    a = a[1:-1].strip()
                em = re.fullmatch(r"""([A-Za-z_][\w.-]*)\s*(==|!=)\s*(['"])([^'"]*)\3""", a)
                if em:
                    if em.group(2) == "==":
                        eq[em.group(1)] = (eq[em.group(1)] & {em.group(4)}) if em.group(1) in eq else {em.group(4)}
                    else:
                        ne.setdefault(em.group(1), set()).add(em.group(4))
                    continue
                im = re.fullmatch(r"([A-Za-z_][\w.-]*)\s+in\s+\[(.*)\]", a)
                if im:
                    vals = {vm.group(2) for vm in re.finditer(r"""(['"])([^'"]*)\1""", im.group(2))}
                    if vals:
                        eq[im.group(1)] = (eq[im.group(1)] & vals) if im.group(1) in eq else vals
                    continue
                bm = re.fullmatch(r"(!)?\s*([A-Za-z_][\w.-]*)", a)
                if bm:
                    bl[bm.group(2)] = bm.group(1) is None
            clauses.append((eq, ne, bl))
        return clauses

    def _when_overlaps(wa: str, wb: str) -> bool:
        for eq1, ne1, b1 in _when_clauses(wa):
            for eq2, ne2, b2 in _when_clauses(wb):
                ok = True
                for k in set(b1) & set(b2):
                    if b1[k] != b2[k]:
                        ok = False
                        break
                if ok:
                    for k in set(eq1) | set(eq2):
                        vals = (eq1[k] & eq2[k]) if (k in eq1 and k in eq2) else (eq1.get(k) or eq2.get(k) or set())
                        vals = vals - ne1.get(k, set()) - ne2.get(k, set())
                        if not vals:
                            ok = False
                            break
                if ok:
                    return True
        return False

    claimed: list[tuple[str, str, str, list[tuple[frozenset[str], str]], str, tuple[str, ...], tuple[str, ...]]] = []
    manifests = sorted(
        ([agent_dir / "plugin.toml"] if (agent_dir / "plugin.toml").is_file() else [])
        + (list((root / "packages").glob("*/plugin.toml")) if (root / "packages").is_dir() else []),
        key=lambda mp: (0 if mp.parent.name == "workbench" else 1, "agents" if mp.parent == agent_dir else mp.parent.name),
    )
    for mp in manifests:
        mraw = mp.read_text(encoding="utf-8", errors="ignore")
        if "shortcuts" not in mraw:
            continue
        mrel = mp.relative_to(root).as_posix()
        try:
            data = tomllib.loads(mraw)
        except Exception as exc:
            add_finding("ui-shortcut-ownership", mrel, f"invalid TOML while checking `[[ui.shortcuts]]`: {exc}")
            continue
        ui_tbl = data.get("ui")
        if not isinstance(ui_tbl, dict) or "shortcuts" not in ui_tbl:
            continue
        plugin = data.get("name") if isinstance(data.get("name"), str) else mp.parent.name
        snake = plugin.replace("-", "_")
        items = ui_tbl["shortcuts"]
        if not isinstance(items, list):
            add_finding("ui-shortcut-ownership", mrel, "`[[ui.shortcuts]]` must be an array of tables")
            continue
        if len(items) > 32:
            add_finding("ui-shortcut-ownership", mrel, f"plugin `{plugin}` declares {len(items)} `[[ui.shortcuts]]` entries (max 32)")
        cmd_doors: dict[str, int] = {}
        for ci in ui_tbl.get("commands") if isinstance(ui_tbl.get("commands"), list) else ():
            if isinstance(ci, dict) and isinstance(ci.get("id"), str) and ci.get("door") in door_rank:
                cmd_doors[ci["id"].strip()] = max(cmd_doors.get(ci["id"].strip(), 0), door_rank[ci["door"]])
        for idx, it in enumerate(items):
            if not isinstance(it, dict):
                add_finding("ui-shortcut-ownership", mrel, f"`[[ui.shortcuts]][{idx}]` must be a TOML table")
                continue
            extra = sorted(set(it) - allowed_keys)
            if extra:
                add_finding("ui-shortcut-ownership", mrel, f"`[[ui.shortcuts]][{idx}]` unknown key(s): {extra}")
                continue
            cmd = it.get("command")
            chord = it.get("chord")
            if not isinstance(cmd, str) or len(cmd.encode("utf-8")) > 128 or not cmd_re.fullmatch(cmd) or cmd.split(".", 1)[0] not in (plugin, snake):
                add_finding("ui-shortcut-ownership", mrel, f"`[[ui.shortcuts]][{idx}]` command `{cmd}` violates plugin `{plugin}` namespace (expected `{plugin}.*`)")
                continue
            if not isinstance(chord, str):
                add_finding("ui-shortcut-ownership", mrel, f"`[[ui.shortcuts]][{idx}]` `chord` must be a string")
                continue
            when = it.get("when", "")
            if not isinstance(when, str):
                add_finding("ui-shortcut-ownership", mrel, f"`[[ui.shortcuts]][{idx}]` `when` must be a string")
                continue
            when_nostr = re.sub(r"'[^']*'|\"[^\"]*\"", " ", when)
            bad_ctx = [
                km.group(0)
                for km in re.finditer(r"\bplugin\.([\w-]+)(?:\.[\w-]+)+", when_nostr, re.I)
                if km.group(1) not in (plugin, snake)
            ]
            if bad_ctx:
                add_finding("ui-shortcut-ownership", mrel, f"`[[ui.shortcuts]][{idx}]` context key `{bad_ctx[0]}` violates plugin `{plugin}` namespace")
                continue
            plat_raw = it.get("platform", "all")
            if plat_raw not in ("all", "mac", "other"):
                add_finding("ui-shortcut-ownership", mrel, f"`[[ui.shortcuts]][{idx}]` invalid platform `{plat_raw}`")
                continue
            plats = ("mac", "other") if plat_raw == "all" else (plat_raw,)
            pr_raw = it.get("presets")
            if pr_raw is None:
                presets: tuple[str, ...] = all_presets
            elif isinstance(pr_raw, list) and pr_raw and all(x in all_presets for x in pr_raw) and len(set(pr_raw)) == len(pr_raw):
                presets = tuple(pr_raw)
            else:
                add_finding("ui-shortcut-ownership", mrel, f"`[[ui.shortcuts]][{idx}]` invalid `presets` `{pr_raw}`")
                continue
            dr = cmd_doors.get(cmd, 0)
            if "door" in it:
                if it["door"] not in door_rank:
                    add_finding("ui-shortcut-ownership", mrel, f"`[[ui.shortcuts]][{idx}]` invalid `door` `{it['door']}`")
                    continue
                dr = max(dr, door_rank[it["door"]])
            if chord == "":
                continue
            parts = chord.strip().split()
            parsed = [_parse_stroke(x) for x in parts] if 1 <= len(parts) <= 4 else []
            if not parsed or any(x is None for x in parsed):
                add_finding("ui-shortcut-ownership", mrel, f"`[[ui.shortcuts]][{idx}]` invalid chord `{chord}`")
                continue
            strokes = [x for x in parsed if x is not None]
            sacred_hit = next(
                (pl for pl in plats if _expand(strokes[0], pl) in sacred[pl] or (_expand(strokes[0], pl) in undo_keys[pl] and _when_overlaps(when, "focus.editable"))),
                None,
            )
            if sacred_hit:
                add_finding("ui-shortcut-ownership", mrel, f"`[[ui.shortcuts]][{idx}]` chord `{chord}` is a sacred shortcut on `{sacred_hit}`")
                continue
            fmods, fkey = strokes[0]
            is_bare = (not fmods) or (fmods == {"Shift"} and (len(fkey) == 1 or fkey in punct))
            if len(strokes) == 1 and is_bare and dr == 2:
                add_finding("ui-shortcut-ownership", mrel, f"`[[ui.shortcuts]][{idx}]` bare chord `{chord}` cannot bind one-way command `{cmd}`")
                continue
            collided = False
            for pl in plats:
                seq = [_expand(st, pl) for st in strokes]
                for cp_plug, cp_cmd, cp_chord, cp_st, cp_when, cp_plats, cp_presets in claimed:
                    if pl not in cp_plats or not (set(presets) & set(cp_presets)):
                        continue
                    pseq = [_expand(st, pl) for st in cp_st]
                    n = min(len(seq), len(pseq))
                    if seq[:n] == pseq[:n] and _when_overlaps(when, cp_when):
                        add_finding(
                            "ui-shortcut-ownership",
                            mrel,
                            f"`[[ui.shortcuts]][{idx}]` chord `{chord}` for `{cmd}` conflicts with `{cp_chord}` for `{cp_cmd}` (owned by `{cp_plug}`) on `{pl}`",
                        )
                        collided = True
                        break
                if collided:
                    break
            if not collided:
                claimed.append((plugin, cmd, chord, strokes, when, plats, presets))


_so_check_ui_shortcut_ownership()

# 10h (v2 CEM 2.1.0, /llms.txt, dev fixture parity, 0 prod gallery leaks & <= 30 KiB gz critical boot; clients/web/SPEC.md §§1.2, 8.4):
v2_css_stems = sorted(p.stem for p in (ui_dir / "components").glob("*.css")) if (ui_dir / "components").is_dir() else []
if has_v2_theme and v2_css_stems:
    import hashlib as _hashlib

    for inv_rel in ("clients/web/tests/invariants.test.ts", "clients/web/tests/invariants_cdp.test.ts"):
        if not (root / inv_rel).is_file():
            add_finding("ui-invariant-protected", inv_rel, f"required write-protected UI invariant suite `{inv_rel}` is missing")

    scroll_contract_script = ui_dir / "tests" / "scroll_contract.test.ts"
    if not scroll_contract_script.is_file():
        add_finding(
            "ui-scroll-contract",
            "clients/web/tests/scroll_contract.test.ts",
            "required UI scrollability contract suite `clients/web/tests/scroll_contract.test.ts` is missing",
        )

    gen_cem_script = ui_dir / "scripts" / "gen_cem.ts"
    cem_path = ui_dir / "dist" / "custom-elements.json"
    llms_path = ui_dir / "dist" / "llms.txt"
    fixtures_dir = ui_dir / "gallery" / "fixtures"
    iso_ts_re = re.compile(r"\b20\d{2}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z\b")

    if not gen_cem_script.is_file():
        add_finding("cem-llms-and-fixture-parity", "clients/web/scripts/gen_cem.ts", "missing deterministic CEM 2.1.0 + /llms.txt generator")
    if not cem_path.is_file():
        add_finding("cem-llms-and-fixture-parity", "clients/web/dist/custom-elements.json", "missing clients/web/dist/custom-elements.json (run clients/web/scripts/build_frontend.sh)")
    if not llms_path.is_file():
        add_finding("cem-llms-and-fixture-parity", "clients/web/dist/llms.txt", "missing clients/web/dist/llms.txt (run clients/web/scripts/build_frontend.sh)")

    # Run gen_cem.ts --check via Node.js >= 22.18 (fail closed if explicit NODE_BIN is invalid).
    explicit_node = os.environ.get("NODE_BIN")
    if explicit_node is not None and explicit_node != "":
        explicit_node_p = Path(explicit_node)
        if not (explicit_node_p.is_file() and os.access(explicit_node_p, os.X_OK)):
            add_finding(
                "cem-llms-and-fixture-parity",
                "clients/web/scripts/gen_cem.ts",
                f"explicit NODE_BIN={explicit_node!r} is missing or not executable",
            )
            if scroll_contract_script.is_file():
                add_finding(
                    "ui-scroll-contract",
                    "clients/web/tests/scroll_contract.test.ts",
                    f"explicit NODE_BIN={explicit_node!r} is missing or not executable",
                )
            node_bin = None
        else:
            node_bin = explicit_node
    else:
        node_bin = shutil.which("node")
        if not node_bin and gen_cem_script.is_file():
            print(
                "  ⚠ WARN [doctor #10h]: node not in PATH (set NODE_BIN); skipping live gen_cem.ts --check (enforcing manifest SHA-256 + 1:1 bijection)",
                file=sys.stderr,
            )
        if not node_bin and scroll_contract_script.is_file():
            print(
                "  ⚠ WARN [doctor #10h]: node not in PATH (set NODE_BIN); skipping live clients/web/tests/scroll_contract.test.ts (enforcing static #10d-scroll CSS checks)",
                file=sys.stderr,
            )
    if node_bin and gen_cem_script.is_file():
        _cem_finding_idx = len(arch_findings)
        _cem_future = (
            _early_cem_future
            if _early_cem_future is not None and _early_cem_node == node_bin
            else _bg_pool.submit(
                subprocess.run,
                [
                    node_bin,
                    "--experimental-strip-types",
                    "--no-warnings",
                    str(gen_cem_script),
                    "--check",
                    "--root",
                    str(root),
                ],
                capture_output=True,
                text=True,
            )
        )
    if node_bin and scroll_contract_script.is_file():
        _scroll_finding_idx = len(arch_findings)
        _scroll_future = (
            _early_scroll_future
            if _early_scroll_future is not None and _early_cem_node == node_bin
            else _bg_pool.submit(
                subprocess.run,
                [
                    node_bin,
                    "--experimental-strip-types",
                    "--no-warnings",
                    str(scroll_contract_script),
                ],
                cwd=str(root),
                env={**os.environ, "IMP_SCROLL_CONTRACT_ROOT": str(root)},
                capture_output=True,
                text=True,
            )
        )

    # Cryptographic SHA-256 drift check against asset_manifest.json (catches 1-byte mutations even without node in PATH)
    # and strict zero gallery/fixture leak verification across asset_manifest.json + embedded_assets.in.
    if packed_manifest.is_file():
        try:
            m10h = json.loads(packed_manifest.read_text(encoding="utf-8"))
            m10h_assets = m10h.get("assets", {})
            if isinstance(m10h_assets, dict):
                bad_prod = sorted(k for k in m10h_assets if "gallery" in k or "fixture" in k)
                if bad_prod:
                    add_finding(
                        "cem-llms-and-fixture-parity",
                        "clients/web/dist/asset_manifest.json",
                        f"dev-only gallery/fixture asset(s) leaked into prod manifest: {bad_prod[:5]}",
                    )
            gdocs = m10h.get("generated_docs")
            if not isinstance(gdocs, dict):
                add_finding(
                    "cem-llms-and-fixture-parity",
                    "clients/web/dist/asset_manifest.json",
                    "asset_manifest.json missing generated_docs digests for custom-elements.json & llms.txt",
                )
            else:
                for doc_name, doc_fp in (("custom-elements.json", cem_path), ("llms.txt", llms_path)):
                    meta = gdocs.get(doc_name)
                    if not isinstance(meta, dict) or not isinstance(meta.get("sha256"), str):
                        add_finding(
                            "cem-llms-and-fixture-parity",
                            f"clients/web/dist/{doc_name}",
                            f"asset_manifest.json missing generated_docs['{doc_name}'] sha256",
                        )
                    elif doc_fp.is_file():
                        raw_doc = doc_fp.read_bytes()
                        actual_sha = _hashlib.sha256(raw_doc).hexdigest()
                        if actual_sha != meta["sha256"] or len(raw_doc) != meta.get("bytes"):
                            add_finding(
                                "cem-llms-and-fixture-parity",
                                f"clients/web/dist/{doc_name}",
                                f"clients/web/dist/{doc_name} drifted from generated_docs sha256 (run clients/web/scripts/build_frontend.sh)",
                            )
        except Exception as exc:
            add_finding("cem-llms-and-fixture-parity", "clients/web/dist/asset_manifest.json", f"invalid asset_manifest.json: {exc}")

    if packed_embedded.is_file():
        emb_txt = packed_embedded.read_text(encoding="utf-8", errors="ignore")
        if "gallery/" in emb_txt or ".fixture." in emb_txt:
            add_finding("cem-llms-and-fixture-parity", "clients/web/dist/embedded_assets.in", "dev-only gallery/fixture entry leaked into embedded_assets.in")

    # 1:1:1:1 bijection: paired v2 clients/web/components/<stem>.{ts,css} <-> CEM 2.1.0 <-> llms.txt <-> clients/web/gallery/fixtures/<stem>.fixture.ts.
    expected_mod_paths = {f"ui/components/{s}.js": s for s in v2_css_stems}
    expected_tags = {s: f"imp-{s.replace('_', '-')}" for s in v2_css_stems}
    for s in v2_css_stems:
        if not (ui_dir / "components" / f"{s}.ts").is_file():
            add_finding("cem-llms-and-fixture-parity", f"clients/web/components/{s}.css", f"missing paired clients/web/components/{s}.ts")
        if not (fixtures_dir / f"{s}.fixture.ts").is_file():
            add_finding("cem-llms-and-fixture-parity", f"clients/web/components/{s}.ts", f"missing dev gallery fixture clients/web/gallery/fixtures/{s}.fixture.ts")
    if fixtures_dir.is_dir():
        fix_stems = sorted(p.name[: -len(".fixture.ts")] for p in fixtures_dir.glob("*.fixture.ts"))
        extra_fix = sorted(set(fix_stems) - set(v2_css_stems))
        if extra_fix:
            add_finding(
                "cem-llms-and-fixture-parity",
                "clients/web/gallery/fixtures/",
                f"orphan fixture(s) without paired v2 component: {extra_fix[:5]}",
            )

    if cem_path.is_file():
        cem_raw = cem_path.read_text(encoding="utf-8", errors="replace")
        if iso_ts_re.search(cem_raw):
            add_finding("cem-llms-and-fixture-parity", "clients/web/dist/custom-elements.json", "non-deterministic ISO timestamp found in custom-elements.json")
        try:
            cem_obj = json.loads(cem_raw)
            if cem_obj.get("schemaVersion") != "2.1.0":
                add_finding("cem-llms-and-fixture-parity", "clients/web/dist/custom-elements.json", f"expected CEM schemaVersion '2.1.0', got {cem_obj.get('schemaVersion')!r}")
            cem_mods = cem_obj.get("modules")
            if not isinstance(cem_mods, list):
                add_finding("cem-llms-and-fixture-parity", "clients/web/dist/custom-elements.json", "CEM 'modules' must be a list")
            else:
                seen_paths: dict[str, dict] = {}
                for mod in cem_mods:
                    mpath = mod.get("path") if isinstance(mod, dict) else None
                    if not isinstance(mpath, str) or mpath in seen_paths:
                        add_finding("cem-llms-and-fixture-parity", "clients/web/dist/custom-elements.json", f"invalid or duplicate CEM module path {mpath!r}")
                        continue
                    seen_paths[mpath] = mod
                missing_cem = sorted(set(expected_mod_paths) - set(seen_paths))
                extra_cem = sorted(set(seen_paths) - set(expected_mod_paths))
                if missing_cem:
                    add_finding("cem-llms-and-fixture-parity", "clients/web/dist/custom-elements.json", f"v2 component(s) missing from CEM: {missing_cem[:5]}")
                if extra_cem:
                    add_finding("cem-llms-and-fixture-parity", "clients/web/dist/custom-elements.json", f"non-v2 or legacy module(s) leaked into CEM: {extra_cem[:5]}")
                for mpath, s in sorted(expected_mod_paths.items()):
                    mod = seen_paths.get(mpath)
                    if not mod:
                        continue
                    decls = [d for d in mod.get("declarations", []) if isinstance(d, dict) and d.get("customElement") is True]
                    want_tag = expected_tags[s]
                    if len(decls) != 1 or decls[0].get("tagName") != want_tag:
                        add_finding("cem-llms-and-fixture-parity", mpath, f"expected 1 customElement declaration for <{want_tag}>")
                        continue
                    ce_exports = [e for e in mod.get("exports", []) if isinstance(e, dict) and e.get("kind") == "custom-element-definition" and e.get("name") == want_tag]
                    if len(ce_exports) != 1:
                        add_finding("cem-llms-and-fixture-parity", mpath, f"missing custom-element-definition export for <{want_tag}>")
                    custom = decls[0].get("custom") if isinstance(decls[0].get("custom"), dict) else {}
                    if custom.get("cssLayer") != "components" or not custom.get("cssScope"):
                        add_finding("cem-llms-and-fixture-parity", mpath, "CEM declaration missing custom.cssLayer='components' or custom.cssScope")
                    ts_p = ui_dir / "components" / f"{s}.ts"
                    if ts_p.is_file():
                        ts_txt = ts_p.read_text(encoding="utf-8", errors="ignore")
                        src_drv = bool(re.search(r"\battachDrivable\s*\(|\bdrivable\s*\(\s*\)\s*:\s*DrivableSpec\b", ts_txt))
                        drv_meta = custom.get("drivable") if isinstance(custom.get("drivable"), dict) else {}
                        if src_drv and not drv_meta.get("registered"):
                            add_finding("cem-llms-and-fixture-parity", mpath, f"<{want_tag}> uses attachDrivable/drivable() but CEM drivable.registered is false")
        except Exception as exc:
            add_finding("cem-llms-and-fixture-parity", "clients/web/dist/custom-elements.json", f"invalid custom-elements.json: {exc}")

    if llms_path.is_file():
        llms_bytes = llms_path.read_bytes()
        if len(llms_bytes) > 16 * 1024:
            add_finding("cem-llms-and-fixture-parity", "clients/web/dist/llms.txt", f"llms.txt {len(llms_bytes)}B exceeds 16KiB ({16 * 1024}B) budget (clients/web/SPEC.md §1.2)")
        llms_txt = llms_bytes.decode("utf-8", errors="replace")
        if iso_ts_re.search(llms_txt):
            add_finding("cem-llms-and-fixture-parity", "clients/web/dist/llms.txt", "non-deterministic ISO timestamp found in llms.txt")
        llms_entries = dict(re.findall(r"^- `<(imp-[a-z0-9-]+)>` \(`(ui/components/[a-z0-9_]+\.js)`\)", llms_txt, flags=re.M))
        want_llms = {expected_tags[s]: f"ui/components/{s}.js" for s in v2_css_stems}
        if llms_entries != want_llms:
            miss_l = sorted(set(want_llms) - set(llms_entries))
            extra_l = sorted(set(llms_entries) - set(want_llms))
            add_finding(
                "cem-llms-and-fixture-parity",
                "clients/web/dist/llms.txt",
                f"llms.txt component table drifted from v2 components (missing={miss_l[:5]}, extra={extra_l[:5]})",
            )
        llms_tokens = set(re.findall(r"--imp-[a-z0-9-]+", llms_txt))
        want_tokens: set[str] = set()
        theme_ts_file = ui_dir / "theme" / "theme.ts"
        if theme_ts_file.is_file():
            m_tok = re.search(r"THEME_TOKEN_NAMES\s*=\s*Object\.freeze\(\[([\s\S]*?)\]", theme_ts_file.read_text(encoding="utf-8", errors="ignore"))
            if m_tok:
                want_tokens = set(re.findall(r"'(--imp-[a-z0-9-]+)'", m_tok.group(1)))
                miss_tok = sorted(want_tokens - llms_tokens)
                if miss_tok:
                    add_finding("cem-llms-and-fixture-parity", "clients/web/dist/llms.txt", f"llms.txt missing semantic theme token(s): {miss_tok[:5]}")
        # D6: single-source generated-doc parity across llms.txt, clients/web/README.md, and clients/web/skills/**/*.md.
        for core_js in sorted(set(re.findall(r"^- `(ui/core/[a-z0-9_/]+\.js)`:", llms_txt, flags=re.M))):
            core_ts = "clients/web/" + core_js[len("ui/"):-3] + ".ts"
            if not (root / core_ts).is_file():
                add_finding("docs-generated-parity", "clients/web/dist/llms.txt", f"listed core module `{core_js}` has no matching `{core_ts}`")
        m_llms_comp = re.search(r"\b(\d+)\s+<imp-\*>\s+components\b", llms_txt)
        if m_llms_comp and int(m_llms_comp.group(1)) != len(v2_css_stems):
            add_finding("docs-generated-parity", "clients/web/dist/llms.txt", f"header claims {m_llms_comp.group(1)} components, expected {len(v2_css_stems)}")
        m_llms_tok = re.search(r"\b(\d+)\s+OKLCH\s+tokens\b", llms_txt)
        if want_tokens and m_llms_tok and int(m_llms_tok.group(1)) != len(want_tokens):
            add_finding("docs-generated-parity", "clients/web/dist/llms.txt", f"header claims {m_llms_tok.group(1)} OKLCH tokens, expected {len(want_tokens)}")
        ui_readme = ui_dir / "README.md"
        if ui_readme.is_file():
            ui_rm_txt = ui_readme.read_text(encoding="utf-8", errors="ignore")
            m_rm_comp = re.search(r"\b(\d+)\s+Light-DOM\s+`<imp-\*>`", ui_rm_txt)
            if m_rm_comp and int(m_rm_comp.group(1)) != len(v2_css_stems):
                add_finding("docs-generated-parity", "clients/web/README.md", f"claims {m_rm_comp.group(1)} `<imp-*>` components, expected {len(v2_css_stems)} (from gen_cem.ts/llms.txt)")
            m_rm_tok = re.search(r"\b(\d+)\s+semantic\s+OKLCH\s+tokens\b", ui_rm_txt)
            if want_tokens and m_rm_tok and int(m_rm_tok.group(1)) != len(want_tokens):
                add_finding("docs-generated-parity", "clients/web/README.md", f"claims {m_rm_tok.group(1)} semantic OKLCH tokens, expected {len(want_tokens)}")
            for gen_ref in ("clients/web/scripts/gen_cem.ts", "clients/web/dist/custom-elements.json", "clients/web/dist/llms.txt"):
                if gen_ref not in ui_rm_txt:
                    add_finding("docs-generated-parity", "clients/web/README.md", f"missing single-source generated-doc reference `{gen_ref}`")
        if (ui_dir / "skills").is_dir() and expected_tags:
            valid_cem_tags = set(expected_tags.values())
            for sk_md in sorted((ui_dir / "skills").rglob("*.md")):
                sk_rel = sk_md.relative_to(root).as_posix()
                sk_txt = sk_md.read_text(encoding="utf-8", errors="ignore")
                for bad_tag in sorted(set(re.findall(r"<(imp-[a-z0-9-]+)", sk_txt)) - valid_cem_tags):
                    add_finding("docs-generated-parity", sk_rel, f"references unknown `<{bad_tag}>` absent from CEM/llms.txt (clients/web/scripts/gen_cem.ts)")

    # Initial boot payload budgets (tools/verify/_js_minify.{minify_js_bytes,minify_css}, gzip -9 mtime=0; clients/web/SPEC.md §§1.2, 9):
    #   (i)  Packed initial boot (clients/web/dist/theme.css + clients/web/dist/boot.css + clients/web/dist/boot.js) <= 30,720 B (30 KiB).
    #   (ii) True BFS transitive static-import <imp-shell> boot closure (clients/web/dist/theme.css + clients/web/dist/boot.css
    #        + clients/web/components/shell.css + all static ESM imports/re-exports reachable from clients/web/components/dist/shell.js)
    #        <= 30,720 B (30 KiB) per-file and concatenated, with deferred interaction-time `import('./...')`
    #        validated to resolve on disk and rejected if non-literal, top-level/IIFE, or inside eager mount hooks.
    import posixpath as _posixpath

    PACKED_BOOT_MAX_GZ = 30 * 1024  # 30,720 B
    SHELL_BOOT_MAX_GZ = 30 * 1024  # 30,720 B
    if packed_theme_css.is_file() and packed_boot_css.is_file() and packed_boot_js.is_file():
        packed_boot_total_gz = theme_css_gz + boot_css_gz + boot_js_gz
        if packed_boot_total_gz > PACKED_BOOT_MAX_GZ:
            add_finding(
                "cem-llms-and-fixture-parity",
                "clients/web/dist/boot.js",
                f"packed initial boot (theme.css+boot.css+boot.js) {packed_boot_total_gz}B gz exceeds 30KiB ({PACKED_BOOT_MAX_GZ}B) budget",
            )

    _EAGER_SHELL_HOOKS = frozenset({
        "connectedCallback",
        "constructor",
        "attributeChangedCallback",
        "measure",
        "defineShell",
        "attachDrivable",
        "createDrivableRegistry",
        "createFocusManager",
        "registerResponderCommand",
    })

    def _unquote_esm_lit(lit: str) -> str:
        return re.sub(r"\\(.)", r"\1", lit[1:-1])

    def _resolve_ui_dist_rel(cur_logical: str, spec: str) -> str | None:
        if not spec.startswith(("./", "../")):
            return None
        nxt_logical = _posixpath.normpath(_posixpath.join(_posixpath.dirname(cur_logical), spec))
        if not nxt_logical.startswith("clients/web/") or not nxt_logical.endswith(".js"):
            return None
        nxt_parts = nxt_logical.split("/")
        return "/".join(nxt_parts[:-1] + ["dist", nxt_parts[-1]])

    def _scan_shell_esm(src: str) -> tuple[list[str], list[tuple[str | None, str]]]:
        """Returns `(static_specs, [(dynamic_spec_or_None, eager_reason)])` from ES2022 tokens."""
        toks = tokenize_js(src)
        n_t = len(toks)
        static_specs: list[str] = []
        dyn_specs: list[tuple[str | None, str]] = []
        # Each brace frame records `(scope_name, dyn_indices_at_this_frame)` so top-level IIFEs are flagged.
        frames: list[tuple[str, list[int]]] = []
        tpl_depth = 0
        pending_fn = ""
        i = 0
        while i < n_t:
            tk, tv = toks[i][0], toks[i][1]
            prev_dot = i > 0 and toks[i - 1][0] == "punct" and toks[i - 1][1] in (".", "?.")
            if tk == "tpl_head":
                tpl_depth += 1
            elif tk == "tpl_end":
                tpl_depth = max(0, tpl_depth - 1)
            elif tk == "id" and tv in ("function", "async") and not prev_dot:
                j = i + 1
                if tv == "async" and j < n_t and toks[j][0] == "id" and toks[j][1] == "function":
                    j += 1
                if j < n_t and toks[j][0] == "punct" and toks[j][1] == "*":
                    j += 1
                if j < n_t and toks[j][0] == "id" and j + 1 < n_t and toks[j + 1][0] == "punct" and toks[j + 1][1] == "(":
                    pending_fn = toks[j][1]
            elif (
                tk == "id"
                and not prev_dot
                and tv not in ("if", "for", "while", "switch", "catch", "with", "return", "throw", "typeof", "delete", "void", "new", "await", "yield", "import", "export", "class")
                and i + 1 < n_t
                and toks[i + 1][0] == "punct"
                and toks[i + 1][1] == "("
            ):
                # Recognize method definitions `<name>(...) { ... }` (and `get/set <name>() { ... }`).
                p = i + 2
                pd = 1
                while p < n_t and pd > 0:
                    if toks[p][0] == "punct" and toks[p][1] == "(":
                        pd += 1
                    elif toks[p][0] == "punct" and toks[p][1] == ")":
                        pd -= 1
                    p += 1
                if p < n_t and toks[p][0] == "punct" and toks[p][1] == "{":
                    pending_fn = tv
            elif tk == "punct" and tv == "{":
                frames.append((pending_fn, []))
                pending_fn = ""
            elif tk == "punct" and tv == "}":
                pending_fn = ""
                if frames:
                    _fname, f_dyns = frames.pop()
                    if not frames and f_dyns:
                        # Detect top-level IIFE `(() => { import(...); })()` / `(function(){ import(...); }())`.
                        k_after = i + 1
                        is_iife = k_after < n_t and toks[k_after][0] == "punct" and (
                            toks[k_after][1] == "("
                            or (
                                toks[k_after][1] == ")"
                                and k_after + 1 < n_t
                                and toks[k_after + 1][0] == "punct"
                                and toks[k_after + 1][1] == "("
                            )
                        )
                        if is_iife:
                            for di in f_dyns:
                                sp, reason = dyn_specs[di]
                                if not reason:
                                    dyn_specs[di] = (sp, "top-level IIFE")
            elif tk == "punct" and tv == ";":
                pending_fn = ""
            elif tk == "id" and tv == "import" and not prev_dot and i + 1 < n_t:
                nk, nv = toks[i + 1][0], toks[i + 1][1]
                if nk == "punct" and nv == "(":
                    spec_val: str | None = None
                    if (
                        i + 3 < n_t
                        and toks[i + 2][0] == "str"
                        and toks[i + 3][0] == "punct"
                        and toks[i + 3][1] in (")", ",")
                    ):
                        spec_val = _unquote_esm_lit(toks[i + 2][1])
                    inner_fn = next((fn for fn, _ in reversed(frames) if fn), "")
                    if not frames:
                        eager = "top-level"
                    elif not inner_fn:
                        eager = "top-level block/IIFE/callback"
                    elif inner_fn in _EAGER_SHELL_HOOKS:
                        eager = f"eager hook `{inner_fn}`"
                    else:
                        eager = ""
                    idx_d = len(dyn_specs)
                    dyn_specs.append((spec_val, eager))
                    if frames:
                        frames[0][1].append(idx_d)
                    i += 2
                    continue
                if not frames and tpl_depth == 0 and not (nk == "punct" and nv == "."):
                    if nk == "str":
                        static_specs.append(_unquote_esm_lit(nv))
                        i += 2
                        continue
                    j = i + 1
                    bd = 0
                    while j < n_t:
                        if toks[j][0] == "punct" and toks[j][1] == "{":
                            bd += 1
                        elif toks[j][0] == "punct" and toks[j][1] == "}":
                            bd = max(0, bd - 1)
                        elif bd == 0 and (
                            (
                                toks[j][0] == "id"
                                and toks[j][1] == "from"
                                and j + 1 < n_t
                                and toks[j + 1][0] == "str"
                            )
                            or (toks[j][0] == "punct" and toks[j][1] == ";")
                        ):
                            break
                        j += 1
                    if (
                        j + 1 < n_t
                        and toks[j][0] == "id"
                        and toks[j][1] == "from"
                        and toks[j + 1][0] == "str"
                    ):
                        static_specs.append(_unquote_esm_lit(toks[j + 1][1]))
                        i = j + 2
                        continue
            elif not frames and tpl_depth == 0 and tk == "id" and tv == "export" and i + 1 < n_t:
                nk, nv = toks[i + 1][0], toks[i + 1][1]
                if nk == "punct" and nv == "*":
                    j = i + 2
                    if j + 1 < n_t and toks[j][0] == "id" and toks[j][1] == "as":
                        j += 2
                    if j + 1 < n_t and toks[j][0] == "id" and toks[j][1] == "from" and toks[j + 1][0] == "str":
                        static_specs.append(_unquote_esm_lit(toks[j + 1][1]))
                        i = j + 2
                        continue
                elif nk == "punct" and nv == "{":
                    j = i + 2
                    while j < n_t and not (toks[j][0] == "punct" and toks[j][1] == "}"):
                        j += 1
                    if j + 2 < n_t and toks[j + 1][0] == "id" and toks[j + 1][1] == "from" and toks[j + 2][0] == "str":
                        static_specs.append(_unquote_esm_lit(toks[j + 2][1]))
                        i = j + 3
                        continue
                    i = j + 1
                    continue
            i += 1
        return static_specs, dyn_specs

    shell_js = ui_dir / "components" / "dist" / "shell.js"
    shell_css = ui_dir / "components" / "shell.css"
    if packed_theme_css.is_file() and packed_boot_css.is_file() and shell_js.is_file() and shell_css.is_file():
        visited_js: set[str] = set()
        bfs_js: list[str] = ["clients/web/components/dist/shell.js"]
        unresolved_js: list[str] = []
        eager_dyn_js: list[str] = []
        while bfs_js:
            cur_rel = bfs_js.pop(0)
            if cur_rel in visited_js:
                continue
            visited_js.add(cur_rel)
            cur_txt = (root / cur_rel).read_text(encoding="utf-8", errors="ignore")
            cur_logical = cur_rel.replace("/dist/", "/")
            st_specs, dy_specs = _scan_shell_esm(cur_txt)
            for spec in st_specs:
                nxt_rel = _resolve_ui_dist_rel(cur_logical, spec)
                if not nxt_rel or not (root / nxt_rel).is_file():
                    unresolved_js.append(f"{cur_rel} -> {spec} ({nxt_rel or 'non-relative'})")
                elif nxt_rel not in visited_js:
                    bfs_js.append(nxt_rel)
            for dspec, eager_reason in dy_specs:
                if dspec is None:
                    eager_dyn_js.append(f"{cur_rel} -> non-literal import(...)")
                    continue
                dnxt_rel = _resolve_ui_dist_rel(cur_logical, dspec)
                if not dnxt_rel or not (root / dnxt_rel).is_file():
                    unresolved_js.append(f"{cur_rel} -> import({dspec!r}) ({dnxt_rel or 'non-relative'})")
                if eager_reason:
                    eager_dyn_js.append(f"{cur_rel} -> import({dspec!r}) ({eager_reason})")
        if unresolved_js:
            add_finding(
                "cem-llms-and-fixture-parity",
                "clients/web/components/dist/shell.js",
                f"unresolved transitive <imp-shell> ESM import(s): {unresolved_js[:5]}",
            )
        if eager_dyn_js:
            add_finding(
                "cem-llms-and-fixture-parity",
                "clients/web/components/dist/shell.js",
                f"eager or non-literal dynamic import(...) in <imp-shell> static boot closure: {eager_dyn_js[:5]}",
            )
        shell_css_bytes = minify_css(shell_css.read_text(encoding="utf-8", errors="ignore")).encode("utf-8")
        shell_css_gz = len(gzip.compress(shell_css_bytes, compresslevel=9, mtime=0))
        shell_js_blobs = [
            minify_js_bytes((root / jrel).read_text(encoding="utf-8", errors="ignore"))
            for jrel in sorted(visited_js)
        ]
        shell_js_closure_gz = sum(
            len(gzip.compress(blob, compresslevel=9, mtime=0))
            for blob in shell_js_blobs
        )
        shell_static_gz = theme_css_gz + boot_css_gz + shell_css_gz + shell_js_closure_gz
        shell_concat_gz = (
            len(
                gzip.compress(
                    packed_theme_css.read_bytes() + packed_boot_css.read_bytes() + shell_css_bytes,
                    compresslevel=9,
                    mtime=0,
                )
            )
            + len(gzip.compress(b"\n".join(shell_js_blobs), compresslevel=9, mtime=0))
        )
        if shell_static_gz > SHELL_BOOT_MAX_GZ or shell_concat_gz > SHELL_BOOT_MAX_GZ:
            add_finding(
                "cem-llms-and-fixture-parity",
                "clients/web/components/dist/shell.js",
                f"<imp-shell> static-import boot closure ({3 + len(visited_js)} files) {shell_static_gz}B per-file / {shell_concat_gz}B concat stripped-gz exceeds 30KiB ({SHELL_BOOT_MAX_GZ}B) budget (clients/web/SPEC.md §§1.2, 9)",
            )

    # Confirm server routes /llms.txt and /custom-elements.json are mounted in clients/web/src/server.rs.
    server_rs_p = ui_dir / "src" / "server.rs"
    if server_rs_p.is_file():
        srv_txt = server_rs_p.read_text(encoding="utf-8", errors="ignore")
        for pub_route in ("/llms.txt", "/custom-elements.json"):
            if f'"{pub_route}"' not in srv_txt:
                add_finding("cem-llms-and-fixture-parity", "clients/web/src/server.rs", f"missing GET {pub_route} route in clients/web/src/server.rs")

test_sh = root / "tools" / "verify" / "test.sh"
if test_sh.is_file():
    tstxt = test_sh.read_text(encoding="utf-8", errors="ignore")
    for tok in ("--ui", "--full-ui", "--include-quarantined", "IMP_REQUIRE_CDP=1", "ui_cdp_core_test"):
        if tok not in tstxt:
            add_finding("ui-cdp-coverage-and-guard", "tools/verify/test.sh", f"verifier runner missing `{tok}` CDP enforcement")

# 10i (G3): ui-imp-class-coverage (.imp-* DOM classes & .imp-state-pill/.imp-dot/.imp-toast variants vs clients/web/**/*.css + inline styles)
if ui_dir.is_dir():
    css_chunks: list[str] = []
    for css_f in sorted(ui_dir.rglob("*.css")):
        if "/dist/" in css_f.as_posix():
            continue
        css_chunks.append(css_f.read_text(encoding="utf-8", errors="ignore"))
    ui_ts_sources: list[tuple[str, str]] = []
    for ts_f in sorted(ui_dir.rglob("*.ts")):
        rel_ts = ts_f.relative_to(root).as_posix()
        if "/dist/" in rel_ts or rel_ts.endswith(".d.ts") or rel_ts.startswith("clients/web/tests/"):
            continue
        txt_ts = ts_f.read_text(encoding="utf-8", errors="ignore")
        ui_ts_sources.append((rel_ts, txt_ts))
        css_chunks.append(txt_ts)

    combined_ui_css = "\n".join(css_chunks)
    defined_imp_single = set(re.findall(r"\.(imp-[a-zA-Z0-9_-]+)(?=[\s{:,.\>+~\[)])", combined_ui_css))
    defined_imp_compound = set(re.findall(r"\.(imp-[a-zA-Z0-9_-]+)\.([a-zA-Z0-9_-]+)(?=[\s{:,.\>+~\[)])", combined_ui_css))

    VARIANT_BASES = frozenset({"imp-state-pill", "imp-dot", "imp-toast"})

    dom_class_re = re.compile(
        r"""(?:className\s*\+?=\s*|\bclass\s*=\s*|classList\.(?:add|toggle|remove|contains)\s*\(\s*)(['"`])([^'"`]+)\1"""
    )
    classlist_multi_re = re.compile(
        r"""classList\.add\s*\(\s*(['"])(imp-(?:state-pill|dot|toast))\1\s*,\s*(['"])([a-zA-Z][a-zA-Z0-9_-]*)\3"""
    )
    create_badge_re = re.compile(r"createBadge\s*!?\s*\([^{;]*\{([^}]*)\}", re.DOTALL)
    create_dot_re = re.compile(r"createStatusDot\s*!?\s*\(([^);]+)\)")

    def _extract_returned_string_literals(expr: str) -> list[str]:
        expr = expr.strip()
        m_plain = re.fullmatch(r"""['"]([a-zA-Z][a-zA-Z0-9_-]*)['"]""", expr)
        if m_plain:
            return [m_plain.group(1)]
        out: list[str] = []
        if "?" in expr:
            # Extract only ternary consequence/alternate branch string literals (never condition comparisons before `?`).
            after_q = expr.split("?", 1)[1]
            for seg in re.split(r"[?:]", after_q):
                seg = seg.strip()
                m_s = re.fullmatch(r"""['"]([a-zA-Z][a-zA-Z0-9_-]*)['"]""", seg)
                if m_s:
                    out.append(m_s.group(1))
                else:
                    m_or = re.search(r"""\|\|\s*['"]([a-zA-Z][a-zA-Z0-9_-]*)['"]\s*$""", seg)
                    if m_or:
                        out.append(m_or.group(1))
        else:
            m_or = re.search(r"""\|\|\s*['"]([a-zA-Z][a-zA-Z0-9_-]*)['"]\s*$""", expr)
            if m_or:
                out.append(m_or.group(1))
        return out

    for rel_ts, txt_ts in ui_ts_sources:
        if "imp-" in txt_ts and "class" in txt_ts:
            for lineno, line in enumerate(txt_ts.splitlines(), 1):
                if "imp-" not in line or "class" not in line:
                    continue
                code = strip_line_comment(line)
                for m_dom in dom_class_re.finditer(code):
                    raw_val = m_dom.group(2)
                    toks = [t.strip() for t in raw_val.split() if t.strip()]
                    for t in toks:
                        if not t.startswith("imp-") or "$" in t or "{" in t or t.endswith("-"):
                            continue
                        if t not in defined_imp_single:
                            add_finding(
                                "ui-imp-class-coverage",
                                f"{rel_ts}:{lineno}",
                                f"DOM class `.{t}` has no CSS rule in clients/web/**/*.css or inline widget styles",
                            )
                    for ti, t in enumerate(toks):
                        if t in VARIANT_BASES and ti + 1 < len(toks):
                            nxt = toks[ti + 1]
                            if (
                                re.fullmatch(r"[a-zA-Z][a-zA-Z0-9_-]*", nxt)
                                and not nxt.startswith("imp-")
                                and (t, nxt) not in defined_imp_compound
                            ):
                                add_finding(
                                    "ui-imp-class-coverage",
                                    f"{rel_ts}:{lineno}",
                                    f"state/variant class `.{t}.{nxt}` has no CSS rule in clients/web/**/*.css or inline widget styles",
                                )
                for m_cl in classlist_multi_re.finditer(code):
                    base_c, var_c = m_cl.group(2), m_cl.group(4)
                    if (base_c, var_c) not in defined_imp_compound:
                        add_finding(
                            "ui-imp-class-coverage",
                            f"{rel_ts}:{lineno}",
                            f"state/variant class `.{base_c}.{var_c}` has no CSS rule in clients/web/**/*.css or inline widget styles",
                        )

        if "createBadge" in txt_ts:
            for m_b in create_badge_re.finditer(txt_ts):
                body = m_b.group(1)
                if not re.search(r"""variant\s*:\s*['"]state['"]""", body):
                    continue
                m_st = re.search(r"state\s*:\s*([^,}]+)", body)
                if not m_st:
                    continue
                ln = txt_ts.count("\n", 0, m_b.start()) + 1
                for st in _extract_returned_string_literals(m_st.group(1)):
                    if ("imp-state-pill", st) not in defined_imp_compound:
                        add_finding(
                            "ui-imp-class-coverage",
                            f"{rel_ts}:{ln}",
                            f"state badge `.imp-state-pill.{st}` has no CSS rule in clients/web/**/*.css or inline widget styles",
                        )

        if "createStatusDot" in txt_ts:
            for m_d in create_dot_re.finditer(txt_ts):
                ln = txt_ts.count("\n", 0, m_d.start()) + 1
                for st in _extract_returned_string_literals(m_d.group(1)):
                    if ("imp-dot", st) not in defined_imp_compound:
                        add_finding(
                            "ui-imp-class-coverage",
                            f"{rel_ts}:{ln}",
                            f"status dot `.imp-dot.{st}` has no CSS rule in clients/web/**/*.css or inline widget styles",
                        )

# @doctor-section:ui-end

if not ui_only:
    # 11. Harness structural invariants (#11a-#11k)
    # 11a: boundary-imp-no-ui (core/, plugins/*, and the `impromptu` lib must not depend on impromptu_ui;
    # `imp/Cargo.toml` may declare `impromptu_ui` only as `optional = true` for the `imp` binary's embedded `imp ui` subcommand;
    # core/src/config/ui.rs must stay deleted)
    for cargo_rel in ["core/Cargo.toml", "imp/Cargo.toml"] + (["agent/Cargo.toml"] if (agent_dir / "Cargo.toml").is_file() else []) + sorted(
        p.relative_to(root).as_posix()
        for _b in (plugins_dir, state_dir)
        if _b.is_dir()
        for p in _b.glob("*/Cargo.toml")
        if p.is_file()
    ):
        cdeps = parse_cargo_deps(root / cargo_rel)
        for ui_dep in ("impromptu_ui", "impromptu_tmux"):
            if ui_dep in cdeps:
                if cargo_rel == "imp/Cargo.toml" and ui_dep == "impromptu_ui":
                    imp_cargo_txt = (root / cargo_rel).read_text(encoding="utf-8", errors="ignore")
                    if re.search(r'(?m)^\s*impromptu_ui\s*=\s*\{[^}]*\boptional\s*=\s*true\b[^}]*\}', imp_cargo_txt):
                        continue
                add_finding("boundary-imp-no-ui", cargo_rel, f"headless harness crate must not depend on `{ui_dep}`")
    imp_build = imp_dir / "BUILD"
    if imp_build.is_file():
        imp_lib_stanza = imp_build.read_text(encoding="utf-8", errors="ignore").split("rust_binary(", 1)[0]
        if "impromptu_ui" in imp_lib_stanza:
            add_finding("boundary-imp-no-ui", "imp/BUILD", "headless `impromptu` rust_library must not depend on `impromptu_ui`")
    if (core_dir / "src" / "config" / "ui.rs").exists():
        add_finding("boundary-imp-no-ui", "core/src/config/ui.rs", "UI server config must not live in core/src/config/ui.rs")

    # 11b: boundary-provider-neutral (OSS kernel/imp/models/store/ui must stay free of hardcoded vendor endpoint URLs)
    vendor_url_re = re.compile(r'https://(?:generativelanguage\.googleapis\.com|api\.openai\.com|api\.anthropic\.com)')
    VENDOR_URL_ALLOWLIST = frozenset({"packages/models/src/gemini/contract.rs"})
    for src_top_rel in ("core/src", "imp/src", "packages/models/src", "state/store/src", "packages/swarm/src", "clients/web/src"):
        if diff_scoped and not _diff_touches_prefix(f"{src_top_rel}/"):
            continue
        sdir = root / src_top_rel
        if not sdir.is_dir():
            continue
        for rs in sorted(sdir.rglob("*.rs")):
            rel = rs.relative_to(root).as_posix()
            if rel in VENDOR_URL_ALLOWLIST:
                continue
            clean_raw = rs.read_text(encoding="utf-8", errors="ignore")
            if "https://" not in clean_raw:
                continue
            lines = clean_raw.splitlines()
            tmask = cfg_test_line_mask(strip_rust_literals_and_comments(clean_raw).splitlines())
            for idx, raw_line in enumerate(lines):
                if tmask[idx]:
                    continue
                code_part = strip_line_comment(raw_line)
                m_url = vendor_url_re.search(code_part)
                if m_url:
                    add_finding("boundary-provider-neutral", f"{rel}:{idx + 1}", f"hardcoded model-vendor URL `{m_url.group(0)}` forbidden in OSS core/host/models/store/ui")
    for ui_sub in (("widgets", "core", "components", "sdk", "features") if run_ui else ()):
        ui_sub_dir = ui_dir / ui_sub
        if not ui_sub_dir.is_dir():
            continue
        for f in sorted(ui_sub_dir.rglob("*")):
            if not (f.is_file() and f.suffix in (".ts", ".js")):
                continue
            rel = f.relative_to(root).as_posix()
            for idx, raw_line in enumerate(f.read_text(encoding="utf-8", errors="ignore").splitlines()):
                m_url = vendor_url_re.search(strip_line_comment(raw_line))
                if m_url:
                    add_finding("boundary-provider-neutral", f"{rel}:{idx + 1}", f"hardcoded model-vendor URL `{m_url.group(0)}` forbidden in clients/web/{ui_sub}/")

    # 11c: boundary-env-channel (ratcheted post-H2a: block any NEW cross-crate IMP_* env var sprawl)
    BASELINE_CROSS_CRATE_IMP_ENV = frozenset({
        "IMP_AGENT_ID", "IMP_CONFIG_PATH", "IMP_DIE_WITH_PARENT",
        "IMP_FS_HOT_RELOAD", "IMP_FS_WATCH_PATHS", "IMP_HEADLESS", "IMP_PARENT_AGENT_ID",
        "IMP_PRINCIPAL", "IMP_REPO_ROOT", "IMP_SESSION_ID", "IMP_SPAWN_DEPTH", "IMP_STATE_DIR",
        "IMP_STORE_ADMIN_TOKEN", "IMP_STORE_AUTH_TOKEN", "IMP_STORE_PATH", "IMP_STORE_SCOPE_TOKEN",
        "IMP_STORE_SOCKET", "IMP_STORE_TARGET", "IMP_TAPE_MODEL", "IMP_UI_ASSETS_ROOT",
        "IMP_UI_AUTH_TOKEN",
    })
    env_var_crates: dict[str, set[str]] = {}
    crate_scan_dirs = [
        ("core", core_dir / "src"),
        ("imp", imp_dir / "src"),
        ("ui", ui_dir / "src"),
    ] + [
        (p.relative_to(root).as_posix(), p / "src") for p in self_plugins if (p / "src").is_dir()
    ]
    _imp_env_re = re.compile(r'"(IMP_[A-Z0-9_]+)"')
    _need_full_env_scan = not diff_scoped
    if diff_scoped and run_rust:
        for _ep, _erel in _scoped_walk_files((core_dir, imp_dir, ui_dir, state_dir, agent_dir, plugins_dir), (".rs",)):
            if "/src/" not in _erel:
                continue
            _etxt = _ep.read_text(encoding="utf-8", errors="ignore")
            if "IMP_" in _etxt and any(ev not in BASELINE_CROSS_CRATE_IMP_ENV for ev in _imp_env_re.findall(_etxt)):
                _need_full_env_scan = True
                break
    if _need_full_env_scan:
        _env_rs_entries = [
            (cname, rs)
            for cname, cdir in crate_scan_dirs
            if cdir.is_dir()
            for rs in cdir.rglob("*.rs")
        ]
        if diff_scoped:
            _prefetch_bytes([rs for _, rs in _env_rs_entries])
        for cname, rs in _env_rs_entries:
            txt = rs.read_text(encoding="utf-8", errors="ignore")
            if "IMP_" not in txt:
                continue
            for ev in _imp_env_re.findall(txt):
                env_var_crates.setdefault(ev, set()).add(cname)
    for ev, cset in sorted(env_var_crates.items()):
        if len(cset) >= 2 and ev not in BASELINE_CROSS_CRATE_IMP_ENV:
            add_finding("boundary-env-channel", ev, f"new cross-crate IMP_* env var across {sorted(cset)}; pass via typed HelloParams instead")

    # 11d: plugin-manifest-sync (single-source [capabilities] + rpc_version=1 + explicit tool doors + zero boilerplate rpc.rs)
    def _parse_manifest_toml(pt: Path) -> dict | None:
        ptxt = pt.read_text(encoding="utf-8", errors="ignore")
        if tomllib is None:
            return None
        try:
            return tomllib.loads(ptxt)
        except Exception as exc:
            add_finding("plugin-manifest-sync", pt.relative_to(root).as_posix(), f"invalid TOML in plugin.toml: {exc}")
            return None


    def _is_hot_callback_pattern(pat: str) -> bool:
        return pat in ("*", "model.chunk", "model.thought", "trace.*") or pat.startswith(("step.", "tool."))

    _pms_sdir = Path(sys.argv[4]).resolve() if len(sys.argv) > 4 else (root / "tools" / "verify")
    _pms_pg_dir = _pms_sdir if (_pms_sdir / "_path_guards.py").is_file() else (root / "tools" / "verify")
    _pms_find_forbidden_tool_schema_keywords = None
    if not (_pms_pg_dir / "_path_guards.py").is_file():
        add_finding(
            "plugin-manifest-sync",
            "tools/verify/_path_guards.py",
            f"missing shared tools/verify/_path_guards.py required for tool-schema check (checked {_pms_sdir} and {root / 'tools' / 'verify'})",
        )
    else:
        if str(_pms_pg_dir) not in sys.path:
            sys.path.insert(0, str(_pms_pg_dir))
        from _path_guards import find_forbidden_tool_schema_keywords as _pms_find_forbidden_tool_schema_keywords  # noqa: E402

    for pdir in self_plugins:
        _prel = pdir.relative_to(root).as_posix()
        if _prel != "state/store" and (pdir / "src/rpc.rs").is_file():
            add_finding("plugin-manifest-sync", f"{_prel}/src/rpc.rs", "boilerplate per-plugin src/rpc.rs must remain deleted; use core::plugin::PluginBuilder")
        pt = pdir / "plugin.toml"
        if pt.is_file():
            mdata = _parse_manifest_toml(pt)
            if isinstance(mdata, dict):
                caps = mdata.get("capabilities")
                if isinstance(caps, dict):
                    emit_allow = caps.get("emit_allow")
                    if isinstance(emit_allow, list) and "*" in emit_allow:
                        add_finding("plugin-manifest-sync", f"{_prel}/plugin.toml", "wildcard `emit_allow = [\"*\"]` violates least privilege")
                if mdata.get("cmd"):
                    if not isinstance(caps, dict):
                        add_finding("plugin-manifest-sync", f"{_prel}/plugin.toml", "runnable plugin.toml must declare single-source `[capabilities]`")
                    if mdata.get("rpc_version") != 1:
                        add_finding("plugin-manifest-sync", f"{_prel}/plugin.toml", "runnable plugin.toml must declare `rpc_version = 1`")
                    if mdata.get("handshake") is not True:
                        add_finding("plugin-manifest-sync", f"{_prel}/plugin.toml", "runnable plugin.toml must declare `handshake = true`")
                for tool in mdata.get("tools", []) if isinstance(mdata.get("tools"), list) else []:
                    if not isinstance(tool, dict):
                        continue
                    tname = str(tool.get("name", "<unknown>"))
                    if tool.get("door") not in ("read", "two_way", "one_way"):
                        add_finding("plugin-manifest-sync", f"{_prel}/plugin.toml", f"[[tools]] '{tname}' must declare explicit `door`")
                    if _pms_find_forbidden_tool_schema_keywords is not None:
                        for _, _, _ts_msg in _pms_find_forbidden_tool_schema_keywords(tool.get("parameters"), tname):
                            add_finding("plugin-manifest-sync", f"{_prel}/plugin.toml", f"[[tools]] {_ts_msg}")
    imp_default_cfg = imp_dir / "src/default_config.rs"
    if imp_default_cfg.is_file():
        dtxt = imp_default_cfg.read_text(encoding="utf-8", errors="ignore")
        if re.search(r'oop_toml:\s*"[^"]*(?:allow|emit_allow)\s*=', dtxt):
            add_finding("plugin-manifest-sync", "imp/src/default_config.rs", "duplicated capability lists forbidden in default_config.rs; declare in plugin.toml [capabilities]")
    imp_wiring_paths = [imp_dir / "src/wiring.rs"]
    if (imp_dir / "src/wiring").is_dir():
        imp_wiring_paths.extend(
            p for p in sorted((imp_dir / "src/wiring").rglob("*.rs")) if p.name != "tests.rs"
        )
    for imp_wiring in imp_wiring_paths:
        if imp_wiring.is_file():
            wtxt = imp_wiring.read_text(encoding="utf-8", errors="ignore")
            if "has_background_children_except" in wtxt or "has_plugin(" in wtxt:
                rel_w = imp_wiring.relative_to(root).as_posix()
                add_finding("plugin-manifest-sync", rel_w, "hardcoded plugin-name background allowlist forbidden; use HelloReply.has_background_source")
    root_cargo = root / "Cargo.toml"
    if root_cargo.is_file():
        rtxt = root_cargo.read_text(encoding="utf-8", errors="ignore")
        if '"packages/*"' not in rtxt:
            add_finding("plugin-manifest-sync", "Cargo.toml", "workspace members must use `\"packages/*\"` glob so new plugins do not collide on Cargo.toml")

    # 11d1: provider-onboarding (every harness provider plugin declaring [contracts]
    #       agent_runtime or model_provider must be default_enabled = false, carry complete
    #       declarative [setup] onboarding with strict https:// URLs and fresh last_verified
    #       <= 90d, and have zero hardcoded duplicate console URLs/copy in prod code).
    import datetime as _ob_dt
    _PROVIDER_CONTRACTS = ("agent_runtime", "model_provider")
    _OB_MAX_AGE_DAYS = 90
    _OB_FUTURE_SKEW_DAYS = 1
    _OB_STEP_KINDS = frozenset({"detect", "install", "auth", "secret", "verify"})
    _OB_TODAY = _ob_dt.datetime.now(_ob_dt.timezone.utc).date()
    _ob_console_urls: set[str] = {"https://console.anthropic.com/settings/keys"}
    _ob_copy_snippets: list[tuple[str, str]] = []
    def _ob_is_https(val: object) -> bool:
        return isinstance(val, str) and val.startswith("https://") and len(val) > len("https://") and not any(ch.isspace() for ch in val)
    for pt in (sorted(plugins_dir.glob("*/plugin.toml")) if plugins_dir.is_dir() else []):
        pdir = pt.parent
        if pdir.name.startswith(".") or not pt.is_file():
            continue
        mdata = _parse_manifest_toml(pt)
        if not isinstance(mdata, dict):
            continue
        contracts = mdata.get("contracts")
        if not (isinstance(contracts, dict) and any(k in contracts for k in _PROVIDER_CONTRACTS)):
            continue
        rel_pt = f"packages/{pdir.name}/plugin.toml"
        if mdata.get("default_enabled") is not False:
            add_finding("provider-onboarding", rel_pt, "harness provider must explicitly declare top-level `default_enabled = false`")
        for g in (mdata.get("groups") or []):
            if isinstance(g, dict) and g.get("default_enabled") is not False:
                add_finding("provider-onboarding", rel_pt, f"group '{g.get('name', '?')}' must explicitly declare `default_enabled = false`")
        setup = mdata.get("setup")
        if not isinstance(setup, dict) or not setup:
            add_finding("provider-onboarding", rel_pt, "harness provider is missing `[setup]` onboarding section")
            continue
        if not _ob_is_https(setup.get("docs_url")):
            add_finding("provider-onboarding", rel_pt, "`[setup].docs_url` must be a valid https:// URL")
        upd = setup.get("update_instructions")
        if not (isinstance(upd, str) and upd.strip()):
            add_finding("provider-onboarding", rel_pt, "`[setup].update_instructions` must be non-empty")
        else:
            _ob_copy_snippets.append((rel_pt, upd.strip()))
        lv = setup.get("last_verified")
        if not (isinstance(lv, str) and re.fullmatch(r"\d{4}-\d{2}-\d{2}", lv)):
            add_finding("provider-onboarding", rel_pt, f"`[setup].last_verified` must be YYYY-MM-DD (got {lv!r})")
        else:
            try:
                lv_date = _ob_dt.date.fromisoformat(lv)
            except ValueError:
                add_finding("provider-onboarding", rel_pt, f"`[setup].last_verified` is not a valid calendar date: {lv!r}")
            else:
                age_days = (_OB_TODAY - lv_date).days
                if age_days > _OB_MAX_AGE_DAYS:
                    add_finding("provider-onboarding", rel_pt, f"`[setup].last_verified` '{lv}' is stale ({age_days}d old > {_OB_MAX_AGE_DAYS}d max)")
                elif age_days < -_OB_FUTURE_SKEW_DAYS:
                    add_finding("provider-onboarding", rel_pt, f"`[setup].last_verified` '{lv}' is in the future ({age_days}d)")
        secrets = [s for s in (setup.get("secrets") or []) if isinstance(s, dict)]
        sec_keys = {str(s.get("key", "")) for s in secrets}
        for s in secrets:
            sk = str(s.get("key", "?"))
            hu = s.get("help_url")
            if not _ob_is_https(hu):
                add_finding("provider-onboarding", rel_pt, f"secret '{sk}' missing valid https:// `help_url`")
            else:
                _ob_console_urls.add(hu)
            for fld in ("key_prefix", "format_hint", "find_instructions", "update_instructions"):
                fv = s.get(fld)
                if not (isinstance(fv, str) and fv.strip()):
                    add_finding("provider-onboarding", rel_pt, f"secret '{sk}' missing non-empty `{fld}`")
                elif fld in ("find_instructions", "update_instructions"):
                    _ob_copy_snippets.append((rel_pt, fv.strip()))
            vspec = s.get("validate")
            if not isinstance(vspec, dict) or vspec.get("kind") not in ("http_get", "rpc", "auth_probe"):
                add_finding("provider-onboarding", rel_pt, f"secret '{sk}' missing valid `validate` probe spec")
            elif vspec.get("kind") == "http_get" and not _ob_is_https(vspec.get("url")):
                add_finding("provider-onboarding", rel_pt, f"secret '{sk}' validate.url must be https://")
        steps = [st for st in (setup.get("steps") or []) if isinstance(st, dict)]
        if not steps:
            add_finding("provider-onboarding", rel_pt, "missing `[[setup.steps]]` onboarding flow")
        else:
            if steps[0].get("kind") != "detect":
                add_finding("provider-onboarding", rel_pt, "first `[[setup.steps]]` entry must be `kind = \"detect\"`")
            kinds = {st.get("kind") for st in steps}
            if setup.get("requires_binaries") and "install" not in kinds:
                add_finding("provider-onboarding", rel_pt, "`[[setup.steps]]` missing `kind = \"install\"`")
            if setup.get("auth") and "auth" not in kinds:
                add_finding("provider-onboarding", rel_pt, "`[[setup.steps]]` missing `kind = \"auth\"`")
            if secrets and "secret" not in kinds:
                add_finding("provider-onboarding", rel_pt, "`[[setup.steps]]` missing `kind = \"secret\"`")
            if "verify" not in kinds:
                add_finding("provider-onboarding", rel_pt, "`[[setup.steps]]` missing `kind = \"verify\"`")
            for st in steps:
                sid = str(st.get("id", "?"))
                if st.get("kind") not in _OB_STEP_KINDS:
                    add_finding("provider-onboarding", rel_pt, f"step '{sid}' has invalid kind {st.get('kind')!r}")
                if st.get("url") is not None and not _ob_is_https(st.get("url")):
                    add_finding("provider-onboarding", rel_pt, f"step '{sid}' url must be https://")
                if st.get("secret_key") is not None and st.get("secret_key") not in sec_keys:
                    add_finding("provider-onboarding", rel_pt, f"step '{sid}' references undeclared secret_key {st.get('secret_key')!r}")
                body = st.get("body")
                if isinstance(body, str) and len(body.strip()) >= 40:
                    _ob_copy_snippets.append((rel_pt, body.strip()))
    if _ob_copy_snippets or _ob_console_urls:
        _ob_walk = (
            walk_files
            if (not diff_scoped or any(f.endswith("/plugin.toml") for f in _diff_files))
            else _scoped_walk_files
        )
        for p, rel in _ob_walk(oss_tops, (".rs", ".ts", ".tsx", ".js", ".mjs", ".html")):
            parts = rel.split("/")
            if any(seg in ("tests", "test", "dist", "node_modules", "target") for seg in parts):
                continue
            if rel.endswith(("_test.rs", ".test.ts", ".test.tsx", ".test.js", ".spec.ts", ".spec.js")):
                continue
            txt = p.read_text(encoding="utf-8", errors="ignore")
            for url in sorted(_ob_console_urls):
                if url in txt:
                    add_finding("provider-onboarding", rel, f"hardcoded provider API-key console URL `{url}` outside plugin.toml (read from GET /api/plugins/setup)")
            for src_pt, snippet in _ob_copy_snippets:
                if snippet in txt:
                    add_finding("provider-onboarding", rel, f"duplicated verbatim onboarding copy from {src_pt} outside plugin.toml")
                    break

    # 11d2: plugin-contract-graph (strict cross-plugin contract check across Agent + Store scopes:
    #       duplicate owners, missing requires/<scheme>://, dangling on, orphan domain emits, and
    #       dangling/orphan state keys; zero consumer-callback-as-producer fallback)
    def _evt_match(pat: str, top: str) -> bool:
        if pat == "*":
            return not top.startswith("trace.")
        if pat == top:
            return True
        if pat.endswith(".*"):
            return top.startswith(pat[:-1])
        if pat.startswith("*."):
            return top.endswith(pat[1:])
        return False

    def _evt_overlap(a: str, b: str) -> bool:
        return _evt_match(a, b) or _evt_match(b, a) or (
            (a.endswith(".*") and b.startswith("*.")) or (b.endswith(".*") and a.startswith("*."))
        )

    def _sk_overlap(a: str, b: str) -> bool:
        if a == b:
            return True
        if a.endswith("*") and b.endswith("*"):
            return a[:-1].startswith(b[:-1]) or b[:-1].startswith(a[:-1])
        if a.endswith("*"):
            return b.startswith(a[:-1])
        if b.endswith("*"):
            return a.startswith(b[:-1])
        return False

    def _is_graph_sk(k: str) -> bool:
        return k in ("nodes", "edges", "events", "head_seq") or k.startswith(
            ("node:", "node?", "nodes?", "edge:", "edge?", "edges?", "event:", "event?", "events?", "tag_entries:", "table:")
        )

    _contract_groups = []
    for pdir in self_plugins:
        pt = pdir / "plugin.toml"
        if not pt.is_file():
            continue
        mdata = _parse_manifest_toml(pt)
        if not isinstance(mdata, dict):
            continue
        rel_pt = pt.relative_to(root).as_posix()
        pscope = str(mdata.get("scope", "agent")).strip().lower() or "agent"
        pname = str(mdata.get("name", pdir.name)).strip()
        gs = mdata.get("groups")
        owned_tbls = [str(t.get("name", "")).strip() for t in (mdata.get("tables") or []) if isinstance(t, dict) and t.get("columns")]
        widgets = [w for w in (mdata.get("widgets") or []) if isinstance(w, dict)]
        if not (isinstance(gs, list) and gs):
            on_list = [str(x).strip() for x in (mdata.get("consumes") or [])]
            on_list += [str(cb.get("pattern", "")).strip() for cb in (mdata.get("callbacks") or []) + (mdata.get("events") or []) if isinstance(cb, dict) and cb.get("pattern")]
            sk = mdata.get("state_keys") if isinstance(mdata.get("state_keys"), dict) else {}
            _contract_groups.append({
                "rel": rel_pt, "name": pname, "scope": pscope,
                "enabled": bool(mdata.get("default_enabled", True)),
                "requires": [str(x).strip() for x in (mdata.get("requires") or [])],
                "schemes": [str(x).strip().removesuffix("://").lower() for x in (mdata.get("emit_schemes") or []) if str(x).strip()],
                "tools": [str(t.get("name", "")).strip() for t in (mdata.get("tools") or []) if isinstance(t, dict) and t.get("name")],
                "tables": owned_tbls, "widgets": widgets,
                "on": on_list,
                "emits": [str(x).strip() for x in (mdata.get("emits") or [])],
                "lifecycle": [str(x).strip() for x in (mdata.get("lifecycle_emits") or [])],
                "sr": [str(x).strip() for x in (sk.get("read") or []) + (sk.get("reads") or []) if str(x).strip()],
                "sw": [str(x).strip() for x in (sk.get("write") or []) + (sk.get("writes") or []) if str(x).strip()],
            })
        else:
            primary = pname if any(isinstance(g, dict) and g.get("name") == pname for g in gs) else (gs[0].get("name") if isinstance(gs[0], dict) else "")
            for g in gs:
                if not isinstance(g, dict):
                    continue
                gname = str(g.get("name", "")).strip()
                gscope = str(g.get("scope") or pscope).strip().lower() or "agent"
                is_prim = gname == primary
                on_list = [str(x).strip() for x in (g.get("on") or [])]
                on_list += [str(cb.get("pattern", "")).strip() for cb in (g.get("callbacks") or []) if isinstance(cb, dict) and cb.get("pattern")]
                _contract_groups.append({
                    "rel": rel_pt, "name": gname, "scope": gscope,
                    "enabled": bool(g.get("default_enabled", True)),
                    "requires": [str(x).strip() for x in (g.get("requires") or [])],
                    "schemes": [str(x).strip().removesuffix("://").lower() for x in (g.get("emit_schemes") or []) if str(x).strip()],
                    "tools": [str(x).strip() for x in (g.get("tools") or []) if str(x).strip()],
                    "tables": owned_tbls if is_prim else [], "widgets": widgets if is_prim else [],
                    "on": on_list,
                    "emits": [str(x).strip() for x in (g.get("emits") or [])],
                    "lifecycle": [str(x).strip() for x in (g.get("lifecycle_emits") or [])],
                    "sr": [str(x).strip() for x in (g.get("state_reads") or []) if str(x).strip()],
                    "sw": [str(x).strip() for x in (g.get("state_writes") or []) if str(x).strip()],
                })

    _KERNEL_EVTS = ("app.start", "app.shutdown", "shutdown", "interrupt", "steer", "external", "trace.*")
    _HOST_EVTS = ("tool.call", "tool.done", "ui.open", "input.responded")
    _store_emits_wake = any(
        g["scope"] == "store" and g["enabled"] and any(_evt_overlap(t, "wake.deliver") for t in g["emits"] + g["lifecycle"])
        for g in _contract_groups
    )
    _agent_consumes_store_ev = any(
        g["scope"] == "agent" and g["enabled"] and any(p != "*" and _evt_overlap(p, "store.event") for p in g["on"])
        for g in _contract_groups
    )
    for _sc in ("agent", "store"):
        _en = [g for g in _contract_groups if g["scope"] == _sc and g["enabled"]]
        _names = {g["name"] for g in _en}
        _tool_own, _tbl_own, _sch_own = {}, {}, {}
        for g in _en:
            for t in g["tools"]:
                if t in _tool_own:
                    add_finding("plugin-contract-graph", g["rel"], f"duplicate tool '{t}' in scope '{_sc}' ('{_tool_own[t]}' and '{g['name']}')")
                _tool_own[t] = g["name"]
            for tb in g["tables"]:
                if tb in _tbl_own:
                    add_finding("plugin-contract-graph", g["rel"], f"duplicate table owner '{tb}' in scope '{_sc}' ('{_tbl_own[tb]}' and '{g['name']}')")
                _tbl_own[tb] = g["name"]
            for sch in g["schemes"]:
                if sch in _sch_own:
                    add_finding("plugin-contract-graph", g["rel"], f"duplicate emit scheme '{sch}://' in scope '{_sc}' ('{_sch_own[sch]}' and '{g['name']}')")
                _sch_own[sch] = g["name"]
        _prods = [t for g in _en for t in g["emits"] + g["lifecycle"] if t] + list(_KERNEL_EVTS)
        if _sc == "agent":
            _prods += list(_HOST_EVTS) + (["store.event"] if _store_emits_wake else [])
        for g in _en:
            for req in g["requires"]:
                if not req:
                    add_finding("plugin-contract-graph", g["rel"], f"group '{g['name']}' has empty requires entry")
                elif req.endswith("://"):
                    if req[:-3].lower() not in _sch_own:
                        add_finding("plugin-contract-graph", g["rel"], f"group '{g['name']}' ({_sc}) requires missing emit scheme '{req}'")
                elif req not in _names:
                    add_finding("plugin-contract-graph", g["rel"], f"group '{g['name']}' ({_sc}) requires missing plugin '{req}'")
            for pat in dict.fromkeys(g["on"]):
                if not pat:
                    add_finding("plugin-contract-graph", g["rel"], f"group '{g['name']}' ({_sc}) declares empty on/consumes pattern")
                elif pat != "*" and not any(_evt_overlap(pat, pr) for pr in _prods):
                    add_finding("plugin-contract-graph", g["rel"], f"dangling on: group '{g['name']}' ({_sc}) subscribes to '{pat}' with no enabled producer")
            for top in dict.fromkeys(g["emits"]):
                if not top:
                    add_finding("plugin-contract-graph", g["rel"], f"group '{g['name']}' ({_sc}) declares empty emits topic")
                    continue
                if top.startswith("trace.") or top in g["lifecycle"] or any(_evt_overlap(k, top) for k in _KERNEL_EVTS):
                    continue
                if _sc == "store" and _evt_overlap("wake.deliver", top) and _agent_consumes_store_ev:
                    continue
                peer_ok = any(_evt_overlap(p, top) for o in _en if o["name"] != g["name"] for p in o["on"] if p and p != "*")
                wid_ok = any(_evt_overlap(s, top) for o in _en for w in o["widgets"] for s in (w.get("subscribes") or []) if s and s != "*")
                if not peer_ok and not wid_ok:
                    add_finding("plugin-contract-graph", g["rel"], f"orphan emit: group '{g['name']}' ({_sc}) emits '{top}' with no enabled subscriber")
            for rk in dict.fromkeys(g["sr"]):
                if not _is_graph_sk(rk) and not any(_sk_overlap(rk, wk) for w in _en for wk in w["sw"] if not _is_graph_sk(wk)):
                    add_finding("plugin-contract-graph", g["rel"], f"dangling state key: group '{g['name']}' ({_sc}) reads '{rk}' with no enabled writer")
            for wk in dict.fromkeys(g["sw"]):
                if not _is_graph_sk(wk) and not any(_sk_overlap(wk, rk) for r in _en for rk in r["sr"] if not _is_graph_sk(rk)):
                    add_finding("plugin-contract-graph", g["rel"], f"orphan state key: group '{g['name']}' ({_sc}) writes '{wk}' with no enabled reader")

    # 11e: perf-callback-state-view (block NEW include_state = true plugins & hot-path state = "full" callbacks)
    has_state_view = any(
        (d / "src").is_dir() and any(
            "enum StateView" in p.read_text(encoding="utf-8", errors="ignore")
            for p in (d / "src").rglob("*.rs")
        )
        for d in (core_dir, plugins_dir / "turn")
    )
    LEGACY_INCLUDE_STATE_PLUGINS = frozenset() if has_state_view else frozenset({"automations", "compaction", "shell", "skills", "tape"})
    for pdir in self_plugins:
        pt = pdir / "plugin.toml"
        if not pt.is_file():
            continue
        mdata = _parse_manifest_toml(pt)
        if not isinstance(mdata, dict):
            continue
        for cb in mdata.get("callbacks", []) if isinstance(mdata.get("callbacks"), list) else []:
            if not isinstance(cb, dict):
                continue
            pat = str(cb.get("pattern", ""))
            inc = cb.get("include_state") is True
            st = cb.get("state")
            if inc and pdir.name not in LEGACY_INCLUDE_STATE_PLUGINS:
                add_finding("perf-callback-state-view", pt.relative_to(root).as_posix(), f"callback '{pat}' must not set `include_state = true`; use StateView/event payload")
            is_legacy_tape_trace = (not has_state_view) and pdir.name == "tape" and pat == "trace.*"
            if not is_legacy_tape_trace and _is_hot_callback_pattern(pat) and (inc or st == "full"):
                add_finding("perf-callback-state-view", pt.relative_to(root).as_posix(), f"hot-path callback '{pat}' must not set `state = \"full\"` or `include_state = true`")

    # 11f: boundary-store-domain (freeze domain-free state/store/src/*.rs substrate; forbid domain modules or *_to_ui_json)
    FROZEN_STORE_SRC_FILES = frozenset({
        "bin/cli.rs", "bin/impromptu_store.rs", "bin/store.rs",
        "adapter.rs", "backend.rs", "command_approval.rs", "command_loop.rs",
        "conformance.rs", "conformance/checks.rs",
        "daemon.rs", "hooks.rs", "hooks/after_loop.rs", "hooks/state_query.rs", "lib.rs", "memory.rs", "orm.rs",
        "pipeline.rs", "plugin_bridge.rs", "policy.rs", "policy/engine.rs",
        "policy/engine_rules.rs", "policy/lease.rs", "policy/model.rs",
        "policy/pattern.rs", "policy/scope_rbac.rs", "policy/tokens.rs", "pubsub.rs",
        "rpc.rs", "rpc_backend.rs", "rpc_server.rs", "rpc_server/auth.rs",
        "rpc_server/read_policy.rs", "rpc_server/runners.rs",
        "scratch.rs", "sqlite.rs", "sqlite_orm.rs", "sqlite_util.rs",
        "store.rs", "tags.rs", "tools.rs", "watcher.rs",
    })
    if (store_dir / "src").is_dir():
        for rs in sorted((store_dir / "src").rglob("*.rs")):
            rel_store = rs.relative_to(store_dir / "src").as_posix()
            if rel_store not in FROZEN_STORE_SRC_FILES:
                add_finding("boundary-store-domain", f"state/store/src/{rel_store}", "new domain table/module forbidden in state/store/src/; put in owning plugin")
            if "_to_ui_json" in rs.read_text(encoding="utf-8", errors="ignore"):
                add_finding("boundary-store-domain", f"state/store/src/{rel_store}", "`*_to_ui_json` UI formatting helper forbidden in state/store/src/")
    if (store_dir / "assets").exists():
        add_finding("boundary-store-domain", "state/store/assets", "UI widget assets forbidden in state/store/; put in clients/web/")

    # 11f-2: store-contract-parity (hard-fail under STRICT_ARCH=0).
    # Keeps StoreBackend trait methods, every production OSS impl StoreBackend
    # (and its inherent pub fns), BackendCapabilities (no Default / no
    # #[non_exhaustive]), METHOD_STORE_* RPC/server/auth/client wiring,
    # StoreRouter::tool_decls() vs plugin.toml [[tools]], [contracts] store = 1
    # shared conformance coverage, and state/store/skills/store/ in 1:1 sync
    # with state/store/verifiers/contract_matrix.toml.
    _sc_core_backend_rs = core_dir / "src" / "state" / "backend.rs"
    _sc_triggers = (
        _sc_core_backend_rs,
        store_dir / "src" / "backend.rs",
        store_dir / "src" / "rpc.rs",
        store_dir / "src" / "conformance.rs",
        store_dir / "verifiers" / "contract_matrix.toml",
    )
    def _sc_is_test_rs(rel: str) -> bool:
        return is_test_rs_file(rel) or rel.endswith("/tests.rs") or rel == "tests.rs"

    def _sc_is_scan_src_rs(rel: str) -> bool:
        if not rel.endswith(".rs") or _sc_is_test_rs(rel):
            return False
        if rel.startswith(("clients/web/src/", "imp/src/", "agent/src/", "tools/eval/src/")):
            return True
        parts = rel.split("/")
        return (
            len(parts) >= 4
            and parts[0] in ("packages", "state")
            and not parts[1].startswith(".")
            and parts[2] == "src"
        )

    _run_store_parity = (
        not diff_scoped
        or _diff_touches_prefix(
            "core/src/state/backend.rs",
            "state/store/",
            "state/postgres/",
            "state/http/",
        )
        or any(f.endswith(("/plugin.toml", "/contract_matrix.toml")) for f in _diff_files)
        or _diff_any_touched_contains("StoreBackend", path_filter=_sc_is_scan_src_rs)
    )
    if _run_store_parity and any(p.is_file() for p in _sc_triggers):
        _SC_CAT = "store-contract-parity"
        _SC_MATRIX_REL = "state/store/verifiers/contract_matrix.toml"
        _SC_REQUIRED_BACKENDS = frozenset({
            "MemoryBackend",
            "SqliteBackend",
            "RpcStoreBackend",
            "SessionScopedBackend",
            "NoopBackend",
            "PostgresBackend",
        })
        _SC_ROLES = frozenset({"reference", "primary", "proxy", "wrapper", "facade", "sink"})
        _SC_DEFAULT_KINDS = frozenset({"delegate", "na"})
        _SC_PUB_CATS = frozenset({"constructor", "config", "ops", "diagnostics", "backend_extension"})
        _SC_AUTH_VARIANTS = {
            "OpenAnchored": "open_anchored",
            "ScopedReadHeadSeq": "scoped_read_head_seq",
            "ScopedRead": "scoped_read",
            "ScopedWrite": "scoped_write",
            "AdminOnly": "admin_only",
            "HostBridge": "host_bridge",
        }
        _SC_DOOR_VARIANTS = {"Read": "read", "TwoWay": "two_way", "OneWay": "one_way"}
        _sc_cache: dict[Path, tuple[str, str]] = {}

        def _sc_prod_views(path: Path) -> tuple[str, str]:
            cached = _sc_cache.get(path)
            if cached is not None:
                return cached
            raw = path.read_text(encoding="utf-8", errors="ignore")
            nc, cl = _strip_rust_views(raw, need_no_comments=True)
            cl_lines = cl.splitlines()
            nc_lines = nc.splitlines()
            tmask = cfg_test_line_mask(cl_lines)
            out_nc = "\n".join(" " * len(ln) if (i < len(tmask) and tmask[i]) else ln for i, ln in enumerate(nc_lines))
            out_cl = "\n".join(" " * len(ln) if tmask[i] else ln for i, ln in enumerate(cl_lines))
            _sc_cache[path] = (out_nc, out_cl)
            return out_nc, out_cl

        def _sc_block_span(clean: str, open_idx: int, open_ch: str = "{", close_ch: str = "}") -> tuple[int, int] | None:
            depth = 1
            idx = open_idx + 1
            n = len(clean)
            while idx < n and depth > 0:
                ch = clean[idx]
                if ch == open_ch:
                    depth += 1
                elif ch == close_ch:
                    depth -= 1
                idx += 1
            return (open_idx + 1, idx - 1) if depth == 0 else None

        def _sc_top_flat(body: str) -> str:
            buf: list[str] = []
            depth = 0
            for ch in body:
                if ch == "{":
                    if depth == 0:
                        buf.append(";")
                    depth += 1
                elif ch == "}":
                    depth -= 1
                elif depth == 0:
                    buf.append(ch)
            return "".join(buf)

        def _sc_top_fns(body: str, *, pub_only: bool = False) -> set[str]:
            flat = _sc_top_flat(body)
            pat = (
                r"\bpub\s+(?:const\s+|async\s+|unsafe\s+)*fn\s+([A-Za-z_][A-Za-z0-9_]*)\b"
                if pub_only
                else r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)\b"
            )
            return set(re.findall(pat, flat))

        def _sc_valid_reason(val: object) -> bool:
            return isinstance(val, str) and len(val.strip()) >= 12

        _sc_matrix: dict | None = None
        _sc_matrix_path = root / _SC_MATRIX_REL
        if not _sc_matrix_path.is_file():
            add_finding(_SC_CAT, _SC_MATRIX_REL, "missing canonical Store contract propagation matrix")
        elif tomllib is None:
            add_finding(_SC_CAT, _SC_MATRIX_REL, "Python tomllib unavailable; cannot verify contract_matrix.toml")
        else:
            try:
                parsed_m = tomllib.loads(_sc_matrix_path.read_text(encoding="utf-8"))
                if not isinstance(parsed_m, dict) or parsed_m.get("schema_version") != 1:
                    add_finding(_SC_CAT, _SC_MATRIX_REL, "contract_matrix.toml must declare `schema_version = 1`")
                else:
                    _sc_matrix = parsed_m
            except Exception as exc:
                add_finding(_SC_CAT, _SC_MATRIX_REL, f"invalid TOML: {exc}")

        _sc_trait_fns: set[str] = set()
        _sc_backend_rs = _sc_core_backend_rs
        _sc_backend_rel = "core/src/state/backend.rs"
        if not _sc_backend_rs.is_file():
            add_finding(_SC_CAT, _sc_backend_rel, "missing StoreBackend trait source file")
        else:
            _, _b_cl = _sc_prod_views(_sc_backend_rs)
            _tm = re.search(r"\bpub\s+trait\s+StoreBackend\b[^{]*\{", _b_cl)
            _tspan = _sc_block_span(_b_cl, _tm.end() - 1) if _tm else None
            if _tspan is None:
                add_finding(_SC_CAT, _sc_backend_rel, "could not parse `pub trait StoreBackend`")
            else:
                _sc_trait_fns = _sc_top_fns(_b_cl[_tspan[0]:_tspan[1]])
                if not _sc_trait_fns:
                    add_finding(_SC_CAT, _sc_backend_rel, "`pub trait StoreBackend` has zero methods")

        # BackendCapabilities (no Default / #[non_exhaustive]) + conformance method calls.
        _sc_cap_fields: set[str] = set()
        _sc_conf_rs = store_dir / "src" / "conformance.rs"
        if not _sc_conf_rs.is_file():
            add_finding(_SC_CAT, "state/store/src/conformance.rs", "missing shared multi-backend conformance harness")
        else:
            _, _c_cl = _sc_prod_views(_sc_conf_rs)
            _cm = re.search(r"\bpub\s+struct\s+BackendCapabilities\s*\{", _c_cl)
            _cspan = _sc_block_span(_c_cl, _cm.end() - 1) if _cm else None
            if _cm is None or _cspan is None:
                add_finding(_SC_CAT, "state/store/src/conformance.rs", "missing `pub struct BackendCapabilities`")
            else:
                _prefix = _c_cl[:_cm.start()].rstrip()
                _attr_parts: list[str] = []
                while _prefix.endswith("]"):
                    _depth = 0
                    _pos = len(_prefix) - 1
                    while _pos >= 0:
                        if _prefix[_pos] == "]":
                            _depth += 1
                        elif _prefix[_pos] == "[":
                            _depth -= 1
                            if _depth == 0:
                                break
                        _pos -= 1
                    if _pos > 0 and _prefix[_pos - 1] == "#":
                        _attr_parts.append(_prefix[_pos - 1:])
                        _prefix = _prefix[:_pos - 1].rstrip()
                    else:
                        break
                _attr_blob = " ".join(_attr_parts)
                if re.search(r"#\[\s*derive\s*\([^)]*\bDefault\b", _attr_blob):
                    add_finding(_SC_CAT, "state/store/src/conformance.rs", "`BackendCapabilities` must not derive `Default`")
                if re.search(r"#\[\s*non_exhaustive\s*\]", _attr_blob):
                    add_finding(_SC_CAT, "state/store/src/conformance.rs", "`BackendCapabilities` must not be `#[non_exhaustive]`")
                _sc_cap_fields = set(re.findall(r"\bpub\s+([A-Za-z_][A-Za-z0-9_]*)\s*:", _c_cl[_cspan[0]:_cspan[1]]))
            _conf_parts = [_c_cl]
            _conf_sub = store_dir / "src" / "conformance"
            if _conf_sub.is_dir():
                for _cf in sorted(_conf_sub.rglob("*.rs")):
                    _conf_parts.append(_sc_prod_views(_cf)[1])
            _conf_all = "\n".join(_conf_parts)
            for _mname in sorted(_sc_trait_fns):
                if not re.search(rf"\.\s*{re.escape(_mname)}\s*\(", _conf_all):
                    add_finding(_SC_CAT, "state/store/src/conformance.rs", f"conformance harness never calls `StoreBackend::{_mname}`")
            for _srs in sorted((store_dir / "src").rglob("*.rs")):
                _, _scl = _sc_prod_views(_srs)
                if re.search(r"\bimpl\b[^{;]*\bDefault\s+for\s+BackendCapabilities\b", _scl):
                    add_finding(_SC_CAT, _srs.relative_to(root).as_posix(), "`BackendCapabilities` must not implement `Default`")

        # (a) Production OSS `impl StoreBackend` override/default matrix + inherent pub fn guard.
        _sc_backends = _sc_matrix.get("backends") if isinstance(_sc_matrix, dict) else None
        if _sc_matrix is not None and not isinstance(_sc_backends, dict):
            add_finding(_SC_CAT, _SC_MATRIX_REL, "missing `[backends]` table")
            _sc_backends = None
        if isinstance(_sc_backends, dict):
            for _req_b in sorted(_SC_REQUIRED_BACKENDS - set(_sc_backends)):
                add_finding(_SC_CAT, _SC_MATRIX_REL, f"missing required backend entry `[backends.{_req_b}]`")
            _scan_src_dirs: list[Path] = []
            for _sc_base in (plugins_dir, state_dir):
                if _sc_base.is_dir():
                    for _pd in sorted(_sc_base.iterdir()):
                        if _pd.is_dir() and not _pd.name.startswith(".") and (_pd / "src").is_dir():
                            _scan_src_dirs.append(_pd / "src")
            for _extra_src in (ui_dir / "src", imp_dir / "src", agent_dir / "src", root / "tools" / "eval" / "src"):
                if _extra_src.is_dir():
                    _scan_src_dirs.append(_extra_src)
            _impl_re = re.compile(r"\bimpl(?:\s*<[^>]*>)?\s+(?:[A-Za-z_][A-Za-z0-9_]*::)*StoreBackend\s+for\s+([A-Za-z_][A-Za-z0-9_]*)\b[^{]*\{")
            for _sd in _scan_src_dirs:
                for _rs in sorted(_sd.rglob("*.rs")):
                    _rel = _rs.relative_to(root).as_posix()
                    if _sc_is_test_rs(_rel):
                        continue
                    _raw_txt = _rs.read_text(encoding="utf-8", errors="ignore")
                    if "StoreBackend" not in _raw_txt:
                        continue
                    _, _rcl = _sc_prod_views(_rs)
                    for _im in _impl_re.finditer(_rcl):
                        _bname = _im.group(1)
                        _entry = _sc_backends.get(_bname)
                        if not isinstance(_entry, dict):
                            add_finding(_SC_CAT, _rel, f"unregistered production `impl StoreBackend for {_bname}`; add to {_SC_MATRIX_REL}")
                        elif _entry.get("file") != _rel:
                            add_finding(_SC_CAT, _rel, f"`impl StoreBackend for {_bname}` file mismatch (matrix says `{_entry.get('file')}`)")

            for _bname, _bcfg in sorted(_sc_backends.items()):
                if not isinstance(_bcfg, dict):
                    add_finding(_SC_CAT, _SC_MATRIX_REL, f"`[backends.{_bname}]` must be a table")
                    continue
                _bfile = _bcfg.get("file")
                _brole = _bcfg.get("role")
                if _brole not in _SC_ROLES:
                    add_finding(_SC_CAT, _SC_MATRIX_REL, f"`[backends.{_bname}].role` must be one of {sorted(_SC_ROLES)}")
                elif _brole == "facade" and (_bname != "Store" or _bfile != "state/store/src/store.rs"):
                    add_finding(_SC_CAT, _SC_MATRIX_REL, f"`role = \"facade\"` is reserved for `[backends.Store]` in `state/store/src/store.rs`")
                if not isinstance(_bfile, str) or not (root / _bfile).is_file():
                    add_finding(_SC_CAT, _SC_MATRIX_REL, f"`[backends.{_bname}].file` does not exist: `{_bfile}`")
                    continue
                _, _bcl = _sc_prod_views(root / _bfile)
                _bim = re.search(
                    rf"\bimpl(?:\s*<[^>]*>)?\s+(?:[A-Za-z_][A-Za-z0-9_]*::)*StoreBackend\s+for\s+{re.escape(_bname)}\b[^{{]*\{{",
                    _bcl,
                )
                _bspan = _sc_block_span(_bcl, _bim.end() - 1) if _bim else None
                if _bspan is None:
                    add_finding(_SC_CAT, _bfile, f"missing `impl StoreBackend for {_bname}`")
                    continue
                _over = _sc_top_fns(_bcl[_bspan[0]:_bspan[1]])
                _defs = _bcfg.get("defaults")
                if not isinstance(_defs, dict):
                    add_finding(_SC_CAT, _SC_MATRIX_REL, f"`[backends.{_bname}.defaults]` must be a table")
                    _defs = {}
                for _dm, _dcfg in sorted(_defs.items()):
                    if not isinstance(_dcfg, dict) or _dcfg.get("kind") not in _SC_DEFAULT_KINDS or not _sc_valid_reason(_dcfg.get("reason")):
                        add_finding(_SC_CAT, _SC_MATRIX_REL, f"`[backends.{_bname}.defaults.{_dm}]` requires `kind = \"delegate\" | \"na\"` and `reason` (>= 12 chars)")
                    elif _brole in ("wrapper", "facade") and _dcfg.get("kind") == "na":
                        add_finding(_SC_CAT, _SC_MATRIX_REL, f"wrapper `{_bname}` must explicitly forward/gate `StoreBackend::{_dm}` (no `kind = \"na\"` default)")
                if _sc_trait_fns:
                    for _mm in sorted(_sc_trait_fns - _over - set(_defs)):
                        add_finding(_SC_CAT, _bfile, f"`{_bname}` neither overrides `StoreBackend::{_mm}` nor justifies it in {_SC_MATRIX_REL}")
                    for _sm in sorted(set(_defs) & _over):
                        add_finding(_SC_CAT, _SC_MATRIX_REL, f"stale default `{_bname}.{_sm}` (already overridden in {_bfile})")
                    for _um in sorted(set(_defs) - _sc_trait_fns):
                        add_finding(_SC_CAT, _SC_MATRIX_REL, f"stale default `{_bname}.{_um}` (not a `StoreBackend` method)")

                if _brole == "facade":
                    continue
                _mpubs = _bcfg.get("pub_fns")
                if not isinstance(_mpubs, dict):
                    add_finding(_SC_CAT, _SC_MATRIX_REL, f"`[backends.{_bname}.pub_fns]` must be a table")
                    _mpubs = {}
                for _pf, _pcfg in sorted(_mpubs.items()):
                    if not isinstance(_pcfg, dict) or _pcfg.get("category") not in _SC_PUB_CATS or not _sc_valid_reason(_pcfg.get("reason")):
                        add_finding(_SC_CAT, _SC_MATRIX_REL, f"`[backends.{_bname}.pub_fns.{_pf}]` requires valid `category` and `reason` (>= 12 chars)")
                _bpath = root / _bfile
                _crate_src = _bpath.parent
                while _crate_src.name != "src" and _crate_src != root:
                    _crate_src = _crate_src.parent
                _inh_re = re.compile(rf"\bimpl(?:\s*<[^>]*>)?\s+{re.escape(_bname)}(?:\s*<[^>]*>)?(?:\s+where\b[^{{]*)?\s*\{{")
                _live_pubs: dict[str, str] = {}
                for _crs in (sorted(_crate_src.rglob("*.rs")) if _crate_src.name == "src" else [_bpath]):
                    _crel = _crs.relative_to(root).as_posix()
                    if _sc_is_test_rs(_crel):
                        continue
                    if _bname not in _crs.read_text(encoding="utf-8", errors="ignore"):
                        continue
                    _, _ccl = _sc_prod_views(_crs)
                    for _pm in _inh_re.finditer(_ccl):
                        _pspan = _sc_block_span(_ccl, _pm.end() - 1)
                        if _pspan is None:
                            continue
                        for _fn in _sc_top_fns(_ccl[_pspan[0]:_pspan[1]], pub_only=True):
                            _live_pubs.setdefault(_fn, _crel)
                for _pf in sorted(set(_live_pubs) - set(_mpubs)):
                    add_finding(_SC_CAT, _live_pubs[_pf], f"unclassified inherent `pub fn {_bname}::{_pf}`; promote to `StoreBackend` + `store/*` RPC or classify in {_SC_MATRIX_REL}")
                for _pf in sorted(set(_mpubs) - set(_live_pubs)):
                    add_finding(_SC_CAT, _SC_MATRIX_REL, f"stale `[backends.{_bname}.pub_fns.{_pf}]` (no matching inherent `pub fn`)")

        # (b) METHOD_STORE_* parity across rpc.rs, rpc_server.rs, rpc_backend.rs, auth.rs, matrix.
        _sc_rpc_consts: dict[str, str] = {}
        _sc_cat_backend: set[str] = set()
        _sc_cat_host: set[str] = set()
        _sc_rpc_rs = store_dir / "src" / "rpc.rs"
        if not _sc_rpc_rs.is_file():
            add_finding(_SC_CAT, "state/store/src/rpc.rs", "missing store/* RPC contract file")
        else:
            _r_nc, _r_cl = _sc_prod_views(_sc_rpc_rs)
            for _cn, _wire in re.findall(r'\bpub\s+const\s+(METHOD_STORE_[A-Z0-9_]+)\s*:\s*&str\s*=\s*"([^"]+)"\s*;', _r_nc):
                _sc_rpc_consts[_cn] = _wire
            for _fn_name, _dst in (("store_methods", _sc_cat_backend), ("store_host_methods", _sc_cat_host)):
                _fm = re.search(rf"\bpub\s+fn\s+{_fn_name}\s*\([^)]*\)[^{{]*\{{", _r_cl)
                _fspan = _sc_block_span(_r_cl, _fm.end() - 1) if _fm else None
                if _fspan is None:
                    add_finding(_SC_CAT, "state/store/src/rpc.rs", f"missing `pub fn {_fn_name}()`")
                else:
                    _dst.update(re.findall(r"\bMETHOD_STORE_[A-Z0-9_]+\b", _r_cl[_fspan[0]:_fspan[1]]))
            for _ov in sorted(_sc_cat_backend & _sc_cat_host):
                add_finding(_SC_CAT, "state/store/src/rpc.rs", f"`{_ov}` appears in both `store_methods()` and `store_host_methods()`")
            for _unc in sorted(set(_sc_rpc_consts) - (_sc_cat_backend | _sc_cat_host)):
                add_finding(_SC_CAT, "state/store/src/rpc.rs", f"`{_unc}` is missing from `store_methods()` / `store_host_methods()`")

        _sc_mrpc = _sc_matrix.get("rpc_methods") if isinstance(_sc_matrix, dict) else None
        if _sc_matrix is not None and not isinstance(_sc_mrpc, dict):
            add_finding(_SC_CAT, _SC_MATRIX_REL, "missing `[rpc_methods]` table")
            _sc_mrpc = None
        if isinstance(_sc_mrpc, dict) and _sc_rpc_consts:
            for _cn in sorted(set(_sc_rpc_consts) - set(_sc_mrpc)):
                add_finding(_SC_CAT, _SC_MATRIX_REL, f"`{_cn}` missing from `[rpc_methods]` API surface map")
            for _cn in sorted(set(_sc_mrpc) - set(_sc_rpc_consts)):
                add_finding(_SC_CAT, _SC_MATRIX_REL, f"stale `[rpc_methods.{_cn}]` (not in state/store/src/rpc.rs)")
            for _cn in sorted(set(_sc_rpc_consts) & set(_sc_mrpc)):
                _mc = _sc_mrpc[_cn]
                if not isinstance(_mc, dict):
                    add_finding(_SC_CAT, _SC_MATRIX_REL, f"`[rpc_methods.{_cn}]` must be a table")
                    continue
                if _mc.get("wire") != _sc_rpc_consts[_cn]:
                    add_finding(_SC_CAT, _SC_MATRIX_REL, f"`[rpc_methods.{_cn}].wire` `{_mc.get('wire')}` != `{_sc_rpc_consts[_cn]}`")
                _surf = _mc.get("surface")
                _want_surf = "backend" if _cn in _sc_cat_backend else ("host_bridge" if _cn in _sc_cat_host else None)
                if _surf not in ("backend", "host_bridge") or (_want_surf and _surf != _want_surf):
                    add_finding(_SC_CAT, _SC_MATRIX_REL, f"`[rpc_methods.{_cn}].surface` `{_surf}` does not match rpc.rs catalog `{_want_surf}`")
                _auth = _mc.get("auth")
                if _auth not in _SC_AUTH_VARIANTS.values() or ((_auth == "host_bridge") != (_surf == "host_bridge")):
                    add_finding(_SC_CAT, _SC_MATRIX_REL, f"`[rpc_methods.{_cn}].auth` `{_auth}` invalid for surface `{_surf}`")
                if not isinstance(_mc.get("api"), str) or not _mc["api"].strip():
                    add_finding(_SC_CAT, _SC_MATRIX_REL, f"`[rpc_methods.{_cn}].api` must be non-empty")

        _sc_auth_rs = store_dir / "src" / "rpc_server" / "auth.rs"
        if not _sc_auth_rs.is_file():
            add_finding(_SC_CAT, "state/store/src/rpc_server/auth.rs", "missing RPC auth module")
        else:
            _, _a_cl = _sc_prod_views(_sc_auth_rs)
            _am = re.search(r"\bpub\s+const\s+STORE_METHOD_AUTH_TIERS\b[^=]*=\s*&\s*\[", _a_cl)
            _aspan = _sc_block_span(_a_cl, _am.end() - 1, "[", "]") if _am else None
            if _aspan is None:
                add_finding(_SC_CAT, "state/store/src/rpc_server/auth.rs", "missing `STORE_METHOD_AUTH_TIERS` table")
            else:
                _auth_map: dict[str, str] = {}
                for _cn, _var in re.findall(
                    r"\(\s*(METHOD_STORE_[A-Z0-9_]+)\s*,\s*StoreMethodAuthTier::([A-Za-z0-9_]+)\s*\)",
                    _a_cl[_aspan[0]:_aspan[1]],
                ):
                    if _cn in _auth_map:
                        add_finding(_SC_CAT, "state/store/src/rpc_server/auth.rs", f"duplicate `STORE_METHOD_AUTH_TIERS` entry `{_cn}`")
                    _auth_map[_cn] = _SC_AUTH_VARIANTS.get(_var, _var)
                for _cn in sorted(set(_sc_rpc_consts) - set(_auth_map)):
                    add_finding(_SC_CAT, "state/store/src/rpc_server/auth.rs", f"`{_cn}` missing from `STORE_METHOD_AUTH_TIERS`")
                for _cn in sorted(set(_auth_map) - set(_sc_rpc_consts)):
                    add_finding(_SC_CAT, "state/store/src/rpc_server/auth.rs", f"unknown `{_cn}` in `STORE_METHOD_AUTH_TIERS`")
                if isinstance(_sc_mrpc, dict):
                    for _cn in sorted(set(_auth_map) & set(_sc_mrpc)):
                        _mc = _sc_mrpc[_cn]
                        if isinstance(_mc, dict) and _mc.get("auth") != _auth_map[_cn]:
                            add_finding(_SC_CAT, "state/store/src/rpc_server/auth.rs", f"`{_cn}` auth tier `{_auth_map[_cn]}` != matrix `{_mc.get('auth')}`")

        _sc_srv_rs = store_dir / "src" / "rpc_server.rs"
        if not _sc_srv_rs.is_file():
            add_finding(_SC_CAT, "state/store/src/rpc_server.rs", "missing RPC server module")
        else:
            _s_nc, _s_cl = _sc_prod_views(_sc_srv_rs)
            _reg = set(re.findall(r"\bregister_(?:rpc|stream)\s*\(\s*(METHOD_STORE_[A-Z0-9_]+)\b", _s_cl))
            _gated = set(re.findall(r"\brequire_method_auth\s*\(\s*(METHOD_STORE_[A-Z0-9_]+)\s*\)", _s_cl))
            for _cn in sorted(_sc_cat_backend - _reg):
                add_finding(_SC_CAT, "state/store/src/rpc_server.rs", f"`{_cn}` not registered via `register_rpc`/`register_stream`")
            for _cn in sorted(_reg - _sc_cat_backend):
                add_finding(_SC_CAT, "state/store/src/rpc_server.rs", f"registered `{_cn}` is not in `store_methods()`")
            for _cn in sorted(_sc_cat_backend - _gated):
                add_finding(_SC_CAT, "state/store/src/rpc_server.rs", f"`{_cn}` missing `require_method_auth({_cn})` gate")
            for _raw_m in sorted(set(re.findall(r'\bregister_(?:rpc|stream)\s*\(\s*"(store/[^"]*)"', _s_nc))):
                add_finding(_SC_CAT, "state/store/src/rpc_server.rs", f"raw RPC method literal `\"{_raw_m}\"`; use a `METHOD_STORE_*` constant")

        _sc_cli_rs = store_dir / "src" / "rpc_backend.rs"
        if not _sc_cli_rs.is_file():
            add_finding(_SC_CAT, "state/store/src/rpc_backend.rs", "missing RpcStoreBackend client module")
        else:
            _, _rb_cl = _sc_prod_views(_sc_cli_rs)
            _rb_no_use = re.sub(r"\buse\s+[^;]+;", " ", _rb_cl)
            _rb_used = set(re.findall(r"\bMETHOD_STORE_[A-Z0-9_]+\b", _rb_no_use))
            for _cn in sorted(_sc_cat_backend - _rb_used):
                add_finding(_SC_CAT, "state/store/src/rpc_backend.rs", f"`{_cn}` is never called/forwarded in `rpc_backend.rs`")
            for _cn in sorted(_rb_used & _sc_cat_host):
                add_finding(_SC_CAT, "state/store/src/rpc_backend.rs", f"host-bridge `{_cn}` must not be called from `rpc_backend.rs`")

        # (c) StoreRouter::tool_decls() (tools.rs) vs state/store/plugin.toml [[tools]] & store_client.
        _sc_pt = store_dir / "plugin.toml"
        _sc_tools_rs = store_dir / "src" / "tools.rs"
        _sc_toml_tools: dict[str, tuple[object, object]] | None = None
        if not _sc_pt.is_file():
            add_finding(_SC_CAT, "state/store/plugin.toml", "missing state/store/plugin.toml")
        else:
            _pt_data = _parse_manifest_toml(_sc_pt)
            if isinstance(_pt_data, dict):
                _pt_contracts = _pt_data.get("contracts")
                if not isinstance(_pt_contracts, dict) or _pt_contracts.get("store") != 1:
                    add_finding(_SC_CAT, "state/store/plugin.toml", "must declare `[contracts] store = 1`")
                _pt_caps = _pt_data.get("capabilities")
                _pt_allow = set(_pt_caps.get("allow", [])) if isinstance(_pt_caps, dict) and isinstance(_pt_caps.get("allow"), list) else set()
                for _need_cap in ("tools", "skills"):
                    if _need_cap not in _pt_allow:
                        add_finding(_SC_CAT, "state/store/plugin.toml", f"`[capabilities].allow` must include `{_need_cap}`")
                _sc_toml_tools = {}
                for _td in _pt_data.get("tools", []) if isinstance(_pt_data.get("tools"), list) else []:
                    if not isinstance(_td, dict):
                        continue
                    _tn = str(_td.get("name", ""))
                    if _tn in _sc_toml_tools:
                        add_finding(_SC_CAT, "state/store/plugin.toml", f"duplicate `[[tools]]` entry `{_tn}`")
                    _sc_toml_tools[_tn] = (_td.get("door"), _td.get("description"))
                _cg = next(
                    (g for g in (_pt_data.get("groups") or []) if isinstance(g, dict) and g.get("name") == "store_client"),
                    None,
                )
                if _cg is None or not isinstance(_cg.get("tools"), list):
                    add_finding(_SC_CAT, "state/store/plugin.toml", "missing `store_client` group `tools` list")
                else:
                    _cg_set = set(_cg["tools"])
                    if _cg_set != set(_sc_toml_tools):
                        add_finding(
                            _SC_CAT,
                            "state/store/plugin.toml",
                            f"`store_client.tools` drifts from `[[tools]]` (missing={sorted(set(_sc_toml_tools) - _cg_set)}, extra={sorted(_cg_set - set(_sc_toml_tools))})",
                        )
        if not _sc_tools_rs.is_file():
            add_finding(_SC_CAT, "state/store/src/tools.rs", "missing StoreRouter tools module")
        elif _sc_toml_tools is not None:
            _t_nc, _t_cl = _sc_prod_views(_sc_tools_rs)
            if not re.search(r"\bpub\s+fn\s+tool_decls\s*\(", _t_cl):
                add_finding(_SC_CAT, "state/store/src/tools.rs", "missing `pub fn tool_decls()`")
            _reg_tools = set(re.findall(r'\bstore_tool_routed\s*\(\s*ctx\s*,\s*&self\s*,\s*"([^"]+)"', _t_nc))
            _door_map: dict[str, str] = {}
            _dm = re.search(r"\bpub\s+fn\s+tool_door\s*\([^)]*\)[^{]*\{", _t_cl)
            _dspan = _sc_block_span(_t_cl, _dm.end() - 1) if _dm else None
            if _dspan is not None:
                for _lhs, _dv in re.findall(
                    r'((?:"[^"]+"\s*\|\s*)*"[^"]+")\s*=>\s*Some\s*\(\s*(?:[A-Za-z_][A-Za-z0-9_]*::)*DoorClass::([A-Za-z]+)\s*\)',
                    _t_nc[_dspan[0]:_dspan[1]],
                ):
                    for _tn in re.findall(r'"([^"]+)"', _lhs):
                        _door_map[_tn] = _SC_DOOR_VARIANTS.get(_dv, _dv)
            _desc_map: dict[str, str] = {}
            _dsm = re.search(r"\bfn\s+store_tool_description\s*\([^)]*\)[^{]*\{", _t_cl)
            _dsspan = _sc_block_span(_t_cl, _dsm.end() - 1) if _dsm else None
            if _dsspan is not None:
                for _tn, _desc in re.findall(r'"([^"]+)"\s*=>\s*"((?:\\.|[^"\\])*)"', _t_nc[_dsspan[0]:_dsspan[1]]):
                    _desc_map[_tn] = _desc
            _inv_tools: set[str] = set()
            _ivm = re.search(r"\bpub\s+async\s+fn\s+invoke_tool\s*\([^)]*\)[^{]*\{", _t_cl)
            _ivspan = _sc_block_span(_t_cl, _ivm.end() - 1) if _ivm else None
            if _ivspan is not None:
                _inv_tools = set(re.findall(r'"([a-z][a-z0-9_]*)"\s*=>', _t_nc[_ivspan[0]:_ivspan[1]]))
            _toml_names = set(_sc_toml_tools)
            for _label, _got_set in (
                ("StoreRouter::register", _reg_tools),
                ("StoreRouter::tool_door", set(_door_map)),
                ("store_tool_description", set(_desc_map)),
                ("StoreRouter::invoke_tool", _inv_tools),
            ):
                if _got_set != _toml_names:
                    add_finding(
                        _SC_CAT,
                        "state/store/src/tools.rs",
                        f"`{_label}` drifts from plugin.toml `[[tools]]` (missing_in_toml={sorted(_got_set - _toml_names)}, missing_in_code={sorted(_toml_names - _got_set)})",
                    )
            for _tn in sorted(_toml_names & set(_door_map)):
                if _door_map[_tn] != _sc_toml_tools[_tn][0]:
                    add_finding(_SC_CAT, "state/store/src/tools.rs", f"tool `{_tn}` door `{_door_map[_tn]}` != plugin.toml `{_sc_toml_tools[_tn][0]}`")
            for _tn in sorted(_toml_names & set(_desc_map)):
                if _desc_map[_tn] != _sc_toml_tools[_tn][1]:
                    add_finding(_SC_CAT, "state/store/src/tools.rs", f"tool `{_tn}` description drifts from plugin.toml `[[tools]]`")

        # (d) Every OSS [contracts] store = 1 plugin runs shared conformance, and store skill stays in sync.
        for _pt in ([agent_dir / "plugin.toml"] if (agent_dir / "plugin.toml").is_file() else []) + [p for _b in (plugins_dir, state_dir) if _b.is_dir() for p in sorted(_b.glob("*/plugin.toml"))]:
            _pd = _pt.parent
            _pd_rel = _pd.relative_to(root).as_posix()
            if _pd.name.startswith(".") or not _pt.is_file():
                continue
            _md = _parse_manifest_toml(_pt)
            _ct = _md.get("contracts") if isinstance(_md, dict) else None
            if not (isinstance(_ct, dict) and _ct.get("store") == 1):
                continue
            _tdir = _pd / "tests"
            _has_conf = False
            if _tdir.is_dir():
                for _tf in sorted(_tdir.rglob("*.rs")):
                    _tcl = strip_rust_literals_and_comments(_tf.read_text(encoding="utf-8", errors="ignore"))
                    if (
                        "impromptu_store::conformance" in _tcl
                        and re.search(r"\bBackendCapabilities\b", _tcl)
                        and re.search(r"\brun_conformance(?:_with_clock)?\s*\(", _tcl)
                        and re.search(r"\bassert_snapshot_parity\s*\(", _tcl)
                    ):
                        _has_conf = True
                        break
            if not _has_conf:
                add_finding(
                    _SC_CAT,
                    f"{_pd_rel}/plugin.toml",
                    "`[contracts] store = 1` plugin must have a `tests/*.rs` invoking `impromptu_store::conformance` (`BackendCapabilities`, `run_conformance*`, `assert_snapshot_parity`)",
                )
            if isinstance(_sc_backends, dict):
                _pref = f"{_pd_rel}/src/"
                if not any(isinstance(v, dict) and str(v.get("file", "")).startswith(_pref) for v in _sc_backends.values()):
                    add_finding(_SC_CAT, _SC_MATRIX_REL, f"`[contracts] store = 1` plugin `{_pd_rel}` has no registered backend in `[backends]`")

        _sc_skill_rel = "state/store/skills/store/SKILL.md"
        _sc_skill_md = root / _sc_skill_rel
        if not _sc_skill_md.is_file():
            add_finding(_SC_CAT, _sc_skill_rel, "missing Store contract propagation skill")
        else:
            _sk_txt = _sc_skill_md.read_text(encoding="utf-8", errors="ignore")
            _sk_lines = _sk_txt.splitlines()
            for _lno, _ln in enumerate(_sk_lines, 1):
                if len(_ln) > 80:
                    add_finding(_SC_CAT, f"{_sc_skill_rel}:{_lno}", f"line exceeds 80 columns ({len(_ln)})")
            if not re.search(r"(?m)^tags:\s*\[[^\]]+\]\s*$", _sk_txt):
                add_finding(_SC_CAT, _sc_skill_rel, "missing non-empty `tags: [...]` frontmatter for auto-triggering")
            for _tok in (
                "StoreBackend", "StoreRead", "CommitOp", "Precondition", "CommitError",
                "FilterOp", "OrderBy", "SqlVal", "TableSpec", "WatchFilter",
                "BackendCapabilities", "run_conformance", "assert_snapshot_parity",
                "STORE_METHOD_AUTH_TIERS", "require_method_auth", "StoreRouter::tool_decls",
                _SC_MATRIX_REL,
                "state/store/src/conformance.rs",
                "state/store/src/backend.rs",
                "state/store/src/rpc.rs",
                "state/store/src/rpc_server.rs",
                "state/store/src/rpc_backend.rs",
                "state/store/src/rpc_server/auth.rs",
                "state/store/src/tools.rs",
                "state/store/plugin.toml",
                "specs/store.md",
            ):
                if _tok not in _sk_txt:
                    add_finding(_SC_CAT, _sc_skill_rel, f"missing required contract token `{_tok}`")
            _sk_corpus = _sk_txt
            _sk_refs = store_dir / "skills" / "store" / "references"
            if _sk_refs.is_dir():
                for _rf in sorted(_sk_refs.rglob("*.md")):
                    _rtxt = _rf.read_text(encoding="utf-8", errors="ignore")
                    _rrel = _rf.relative_to(root).as_posix()
                    for _lno, _ln in enumerate(_rtxt.splitlines(), 1):
                        if len(_ln) > 80:
                            add_finding(_SC_CAT, f"{_rrel}:{_lno}", f"line exceeds 80 columns ({len(_ln)})")
                    _sk_corpus += "\n" + _rtxt
            if isinstance(_sc_backends, dict):
                for _bname, _bcfg in sorted(_sc_backends.items()):
                    if f"`{_bname}`" not in _sk_txt:
                        add_finding(_SC_CAT, _sc_skill_rel, f"missing registered backend `{_bname}`")
                    if isinstance(_bcfg, dict) and isinstance(_bcfg.get("file"), str):
                        if f"`{_bcfg['file']}`" not in _sk_corpus:
                            add_finding(_SC_CAT, _sc_skill_rel, f"skill corpus missing backend file `{_bcfg['file']}`")
            for _mname in sorted(_sc_trait_fns):
                if f"`{_mname}`" not in _sk_corpus:
                    add_finding(_SC_CAT, _sc_skill_rel, f"skill corpus missing `StoreBackend::{_mname}`")
            for _cn in sorted(_sc_rpc_consts):
                if f"`{_cn}`" not in _sk_corpus:
                    add_finding(_SC_CAT, _sc_skill_rel, f"skill corpus missing RPC constant `{_cn}`")
            for _stale_cn in sorted(set(re.findall(r"`(METHOD_STORE_[A-Z0-9_]+)`", _sk_corpus)) - set(_sc_rpc_consts)):
                add_finding(_SC_CAT, _sc_skill_rel, f"skill corpus cites stale RPC constant `{_stale_cn}`")
            for _cf in sorted(_sc_cap_fields):
                if f"`{_cf}`" not in _sk_corpus:
                    add_finding(_SC_CAT, _sc_skill_rel, f"skill corpus missing `BackendCapabilities.{_cf}`")

    # 11g: security-door-class (DoorClass policy enforcement + ban networked package installs in scripts/verifiers)
    if any(
        (d / "src").is_dir() and any("enum DoorClass" in p.read_text(encoding="utf-8", errors="ignore") for p in (d / "src").rglob("*.rs"))
        for d in (core_dir, plugins_dir / "turn")
    ):
        policy_dir = root / "packages" / "services" / "src" / "policy"
        policy_label = "packages/services/src/policy/"
        policy_files = (
            [p for p in sorted(policy_dir.rglob("*.rs")) if p.is_file() and p.name != "tests.rs"]
            if policy_dir.is_dir()
            else []
        )
        if not policy_files or not any("DoorClass" in p.read_text(encoding="utf-8", errors="ignore") for p in policy_files):
            add_finding("security-door-class", policy_label, f"ToolPolicy in {policy_label} must enforce DoorClass")
    net_pkg_install_re = re.compile(
        r"(?:^|[;&|(]\s*|\b(?:then|do|else)\s+)(?:"
        r"npm\s+(?:install|i|ci)\b|"
        r"npx\b(?!\s+--no-install\b)|"
        r"pnpm\s+(?:install|add|dlx)\b|"
        r"yarn\s+(?:add|install)\b|"
        r"(?:uv\s+)?pip3?\s+install\b|"
        r"(?:curl|wget)\b[^|\n]*\|\s*(?:ba)?sh\b"
        r")"
    )
    for sdir_name in ("clients/web/scripts", "tools/verify"):
        sdir = root / sdir_name
        if not sdir.is_dir():
            continue
        for shf in sorted(sdir.glob("*.sh")):
            if shf.name == "doctor.sh":
                continue
            rel_sh = shf.relative_to(root).as_posix()
            for idx, raw_line in enumerate(shf.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
                stripped = raw_line.strip()
                if not stripped or stripped.startswith("#"):
                    continue
                if net_pkg_install_re.search(stripped):
                    add_finding("security-door-class", f"{rel_sh}:{idx}", "networked package install forbidden in build/verifier scripts (use internal packages)")

    # 11h: docs-skill-paths (all repo-relative paths cited in packages/flywheel/skills/flywheel and clients/web/skills/**/*.md exist on disk; 0 dead refs)
    SKILL_PATH_ROOTS = ("clients", "core", "host", "imp", "packages", "plugins", "state", "ui", "eval", "mobile", "push-relay", "skills", "specs", "tools", "verifiers")
    dead_skill_refs = ("plugins/agent", "plugins/config", "impromptu_config", "impromptu_host")
    for legacy_dev_skill in ("developing-impromptu", "developing-impromptu-ui"):
        if (root / "skills" / legacy_dev_skill).exists():
            add_finding(
                "docs-skill-paths",
                f"skills/{legacy_dev_skill}",
                "legacy skill consolidated into packages/flywheel/skills/flywheel/ — delete duplicate",
            )
        if (root / "packages" / "flywheel" / "skills" / legacy_dev_skill).exists():
            add_finding(
                "docs-skill-paths",
                f"packages/flywheel/skills/{legacy_dev_skill}",
                "legacy skill consolidated into packages/flywheel/skills/flywheel/ — delete duplicate",
            )
    skill_md_targets = [
        root / "packages" / "flywheel" / "skills" / "flywheel" / "SKILL.md",
        root / "packages" / "flywheel" / "skills" / "flywheel" / "references" / "ui-architecture.md",
        root / "packages" / "flywheel" / "skills" / "flywheel" / "references" / "ui-feature-map.md",
    ]
    if (root / "clients" / "web" / "skills").is_dir():
        skill_md_targets.extend(sorted((root / "clients" / "web" / "skills").rglob("*.md")))
    if (store_dir / "skills").is_dir():
        skill_md_targets.extend(sorted((store_dir / "skills").rglob("*.md")))
    _store_skill_md = store_dir / "skills" / "store" / "SKILL.md"
    if (store_dir / "src" / "backend.rs").is_file() and _store_skill_md not in skill_md_targets:
        skill_md_targets.append(_store_skill_md)
    if (root / "skills" / "create-package" / "SKILL.md").is_file():
        skill_md_targets.append(root / "skills" / "create-package" / "SKILL.md")
    for smd in skill_md_targets:
        if not smd.is_file():
            add_finding("docs-skill-paths", smd.relative_to(root).as_posix(), "missing skill/feature-map file")
            continue
        rel_md = smd.relative_to(root).as_posix()
        for lineno, line in enumerate(smd.read_text(encoding="utf-8").splitlines(), 1):
            for dead in dead_skill_refs:
                if re.search(rf"{re.escape(dead)}(?![A-Za-z0-9_])", line):
                    add_finding("docs-skill-paths", f"{rel_md}:{lineno}", f"dead legacy reference `{dead}`")
            if "[planned" in line.lower():
                continue
            for tok in re.findall(r"`([A-Za-z0-9_./-]+)`", line):
                if "*" in tok or tok.endswith("..."):
                    continue
                head = tok.split("/", 1)[0]
                if head in SKILL_PATH_ROOTS and "/" in tok:
                    cand = root / tok.rstrip("/")
                    if not cand.exists():
                        add_finding("docs-skill-paths", f"{rel_md}:{lineno}", f"cited path `{tok}` does not exist on disk")

# @doctor-section:ui-begin
# 11i: ui-skills-inventory-sync (shipped clients/web/skills/ + ui-feature-map.md stay in lockstep with CEM, components, tokens & api_skills.rs)
feature_map_md = root / "packages" / "flywheel" / "skills" / "flywheel" / "references" / "ui-feature-map.md"
design_ui_md = root / "clients" / "web" / "skills" / "design-ui" / "SKILL.md"
design_ui_comp_dir = root / "clients" / "web" / "skills" / "design-ui" / "references" / "components"
# UI skills under clients/web/skills/ discovered strictly from disk (not compiled into
# BUNDLED_UI_SKILLS via include_str!), so doc/reference edits avoid Rust rebuilds.
DISK_ONLY_UI_SKILLS = frozenset({"design-ui"})
RETIRED_UI_SKILLS = frozenset({
    "create-layout",
    "ui-animations",
    "ui-construct",
    "ui-craft",
    "ui-interactions",
    "ui-widgets",
    "views",
    "web-ui-design",
})
for _ret_sk in sorted(RETIRED_UI_SKILLS):
    if (root / "clients" / "web" / "skills" / _ret_sk / "SKILL.md").exists():
        add_finding(
            "ui-skills-inventory-sync",
            f"clients/web/skills/{_ret_sk}/SKILL.md",
            "retired UI skill consolidated into clients/web/skills/{design-ui,construct-view}/ — delete it",
        )

_cem_tags_11i: set[str] = set()
_cem_stems_11i: set[str] = set()
_cem_json_11i = root / "clients" / "web" / "dist" / "custom-elements.json"
if _cem_json_11i.is_file():
    try:
        _cem_doc_11i = json.loads(_cem_json_11i.read_text(encoding="utf-8"))
        for _mod in _cem_doc_11i.get("modules", []):
            _mstem = Path(_mod.get("path", "")).stem
            for _decl in _mod.get("declarations", []):
                _tname = _decl.get("tagName")
                if isinstance(_tname, str) and _tname:
                    _cem_tags_11i.add(_tname)
                    if _mstem:
                        _cem_stems_11i.add(_mstem)
    except (OSError, ValueError):
        pass

if design_ui_md.is_file():
    _du_txt = design_ui_md.read_text(encoding="utf-8", errors="ignore")
    for req_sym in ("clients/web/core/reactive.ts", "clients/web/core/state.ts"):
        if (root / req_sym).is_file() and req_sym not in _du_txt:
            add_finding(
                "ui-skills-inventory-sync",
                design_ui_md.relative_to(root).as_posix(),
                f"shipped skill must document `{req_sym}` library reuse",
            )
    if _cem_tags_11i:
        _comp_ref_mds = sorted(design_ui_comp_dir.glob("*.md")) if design_ui_comp_dir.is_dir() else []
        if not _comp_ref_mds:
            add_finding(
                "ui-skills-inventory-sync",
                "clients/web/skills/design-ui/references/components",
                "missing component guide markdown files for CEM parity",
            )
        else:
            _comp_row_counts: dict[str, int] = {}
            _comp_refs_parts: list[str] = []
            for _ref_md in _comp_ref_mds:
                _rtxt = _ref_md.read_text(encoding="utf-8", errors="ignore")
                _comp_refs_parts.append(_rtxt)
                for _rt in re.findall(r"(?m)^\|\s*`<(imp-[a-z0-9-]+)>`\s*\|", _rtxt):
                    _comp_row_counts[_rt] = _comp_row_counts.get(_rt, 0) + 1
            _comp_refs_corpus = "\n".join(_comp_refs_parts)
            for _ct in sorted(_cem_tags_11i - set(_comp_row_counts)):
                add_finding(
                    "ui-skills-inventory-sync",
                    "clients/web/skills/design-ui/references/components",
                    f"CEM component `<{_ct}>` missing table row in component guides",
                )
            for _rt in sorted(set(_comp_row_counts) - _cem_tags_11i):
                add_finding(
                    "ui-skills-inventory-sync",
                    "clients/web/skills/design-ui/references/components",
                    f"component guide table row `<{_rt}>` absent from custom-elements.json",
                )
            for _rt, _cnt in sorted(_comp_row_counts.items()):
                if _cnt > 1:
                    add_finding(
                        "ui-skills-inventory-sync",
                        "clients/web/skills/design-ui/references/components",
                        f"duplicate component guide table row for `<{_rt}>` ({_cnt} rows)",
                    )
            _fmap_txt = feature_map_md.read_text(encoding="utf-8", errors="ignore") if feature_map_md.is_file() else None
            for comp_ts in sorted((root / "clients" / "web" / "components").glob("*.ts")):
                if comp_ts.name in ("index.ts", "registry.ts"):
                    continue
                if _fmap_txt is not None and comp_ts.name not in _fmap_txt:
                    add_finding(
                        "ui-skills-inventory-sync",
                        feature_map_md.relative_to(root).as_posix(),
                        f"component module `clients/web/components/{comp_ts.name}` missing from feature-map.md",
                    )
                if comp_ts.stem not in _cem_stems_11i and comp_ts.name not in _comp_refs_corpus:
                    add_finding(
                        "ui-skills-inventory-sync",
                        "clients/web/skills/design-ui/references/components",
                        f"non-CEM helper module `clients/web/components/{comp_ts.name}` missing from component guides",
                    )

# Reverse dead-token, dead-tag, dead-v1-symbol & internal linter-directive check
# across clients/web/skills/**/*.md and specs/visual-style.md (honors <!-- legacy-token-examples -->).
_live_imp_tokens_11i: set[str] = set()
_ui_theme_dir_11i = root / "clients" / "web" / "theme"
if _ui_theme_dir_11i.is_dir():
    for _tcss in sorted(_ui_theme_dir_11i.rglob("*.css")):
        if "dist" in _tcss.parts or not _tcss.is_file():
            continue
        _tcss_txt = _tcss.read_text(encoding="utf-8", errors="ignore")
        _live_imp_tokens_11i.update(re.findall(r"(--imp-[a-z0-9-]+)\s*:", _tcss_txt))
        _live_imp_tokens_11i.update(re.findall(r"@property\s+(--imp-[a-z0-9-]+)", _tcss_txt))
_section_ts_11i = root / "clients" / "web" / "components" / "section.ts"
if _live_imp_tokens_11i and _section_ts_11i.is_file():
    if "--imp-sticky-base" in _section_ts_11i.read_text(encoding="utf-8", errors="ignore"):
        _live_imp_tokens_11i.add("--imp-sticky-base")

_DEAD_V1_UI_SYM_RE = re.compile(
    r"\bcreate(?:Feed|Composer|ItemRow|Card|Table|Badge|Icon|Popup|StateCard)\b"
    r"|data-theme\s*=\s*[\"']dark[\"']"
)
_LINT_DIR_TOK = "disable" + "Finding"
_LEGACY_FENCE_OPEN = "<!-- legacy-token-examples -->"
_LEGACY_FENCE_CLOSE = "<!-- /legacy-token-examples -->"
_BRACE_TOK_RE = re.compile(r"(--imp-[a-z0-9-]*)\{([a-z0-9,-]+)\}([a-z0-9-]*)")
_PLAIN_TOK_RE = re.compile(r"(--imp-[a-z0-9-]+)(?![a-z0-9-]*[*{\.<])")
_CODE_SPAN_RE = re.compile(r"(`+)(.+?)\1", re.S)
_rev_md_targets: list[Path] = []
if (root / "clients" / "web" / "skills").is_dir():
    _rev_md_targets.extend(sorted(p for p in (root / "clients" / "web" / "skills").rglob("*.md") if p.is_file()))
_vis_style_md = root / "specs" / "visual-style.md"
if _vis_style_md.is_file():
    _rev_md_targets.append(_vis_style_md)
for _rmd in _rev_md_targets:
    _rrel = _rmd.relative_to(root).as_posix()
    _rlines = _rmd.read_text(encoding="utf-8", errors="ignore").splitlines()
    _in_legacy = False
    _legacy_open_ln = 0
    _unfenced_lines: list[str] = []
    for _ln_no, _ln in enumerate(_rlines, 1):
        if _LINT_DIR_TOK in _ln:
            add_finding("ui-skills-inventory-sync", f"{_rrel}:{_ln_no}", f"forbidden internal linter directive `{_LINT_DIR_TOK}` in OSS UI doc")
        if _LEGACY_FENCE_OPEN in _ln:
            if _in_legacy:
                add_finding("ui-skills-inventory-sync", f"{_rrel}:{_ln_no}", "nested `<!-- legacy-token-examples -->` fence")
            _in_legacy = True
            _legacy_open_ln = _ln_no
            _unfenced_lines.append("")
            continue
        if _LEGACY_FENCE_CLOSE in _ln:
            if not _in_legacy:
                add_finding("ui-skills-inventory-sync", f"{_rrel}:{_ln_no}", "unmatched `<!-- /legacy-token-examples -->` fence")
            _in_legacy = False
            _unfenced_lines.append("")
            continue
        if _in_legacy:
            _unfenced_lines.append("")
            continue
        for _dm in _DEAD_V1_UI_SYM_RE.finditer(_ln):
            add_finding("ui-skills-inventory-sync", f"{_rrel}:{_ln_no}", f"dead v1 UI symbol `{_dm.group(0)}` (fence intentional anti-examples with `{_LEGACY_FENCE_OPEN}`)")
        _unfenced_lines.append(_ln)
    if _in_legacy:
        add_finding("ui-skills-inventory-sync", f"{_rrel}:{_legacy_open_ln}", "unclosed `<!-- legacy-token-examples -->` fence")
    if _cem_tags_11i or _live_imp_tokens_11i:
        _unfenced_txt = "\n".join(_unfenced_lines)
        for _cm in _CODE_SPAN_RE.finditer(_unfenced_txt):
            _span = _cm.group(2)
            _base_ln = _unfenced_txt.count("\n", 0, _cm.start(2)) + 1
            if _cem_tags_11i:
                for _tm in re.finditer(r"<(imp-[a-z0-9-]+)(?=[>\s/]|$)", _span):
                    _tg = _tm.group(1)
                    if not _tg.endswith("-") and _tg not in _cem_tags_11i:
                        _tln = _base_ln + _span.count("\n", 0, _tm.start())
                        add_finding("ui-skills-inventory-sync", f"{_rrel}:{_tln}", f"unknown `<{_tg}>` tag absent from custom-elements.json")
            if _live_imp_tokens_11i:
                for _bm in _BRACE_TOK_RE.finditer(_span):
                    _tln = _base_ln + _span.count("\n", 0, _bm.start())
                    for _alt in _bm.group(2).split(","):
                        _cand_tok = f"{_bm.group(1)}{_alt}{_bm.group(3)}"
                        if _alt and _cand_tok not in _live_imp_tokens_11i:
                            add_finding("ui-skills-inventory-sync", f"{_rrel}:{_tln}", f"unknown `--imp-*` token `{_cand_tok}` absent from clients/web/theme/")
                for _km in _PLAIN_TOK_RE.finditer(_span):
                    _tk = _km.group(1)
                    if not _tk.endswith("-") and _tk not in _live_imp_tokens_11i:
                        _tln = _base_ln + _span.count("\n", 0, _km.start())
                        add_finding("ui-skills-inventory-sync", f"{_rrel}:{_tln}", f"unknown `--imp-*` token `{_tk}` absent from clients/web/theme/")

api_skills_rs = root / "clients" / "web" / "src" / "api_skills.rs"
if api_skills_rs.is_file():
    _api_sk_raw = api_skills_rs.read_text(encoding="utf-8", errors="ignore")
    _api_sk_lines = _api_sk_raw.splitlines()
    _api_sk_tmask = cfg_test_line_mask(strip_rust_literals_and_comments(_api_sk_raw).splitlines())
    api_sk_txt = "\n".join(
        "" if (_i < len(_api_sk_tmask) and _api_sk_tmask[_i]) else strip_line_comment(_ln)
        for _i, _ln in enumerate(_api_sk_lines)
    )
    for skill_md in sorted((root / "clients" / "web" / "skills").glob("*/SKILL.md")):
        if skill_md.parent.name in DISK_ONLY_UI_SKILLS:
            continue
        rel_sk = skill_md.relative_to(root).as_posix()
        if rel_sk not in api_sk_txt:
            add_finding("ui-skills-inventory-sync", "clients/web/src/api_skills.rs", f"shipped UI skill `{rel_sk}` is not registered in BUNDLED_UI_SKILLS")
    for reg_sk in sorted(set(re.findall(r'"(clients/web/skills/[a-z0-9_-]+/SKILL\.md)"', api_sk_txt))):
        if Path(reg_sk).parent.name in DISK_ONLY_UI_SKILLS:
            add_finding("ui-skills-inventory-sync", "clients/web/src/api_skills.rs", f"disk-only UI skill `{reg_sk}` must not be compiled into clients/web/src/api_skills.rs")
        if not (root / reg_sk).is_file():
            add_finding("ui-skills-inventory-sync", "clients/web/src/api_skills.rs", f"registered UI skill `{reg_sk}` does not exist on disk")

# Strict raw UTF-8 byte ceiling (including YAML frontmatter), matching
# register_bundled_ui_skills (`skill.body = Some(entry.markdown.to_string())`),
# clients/web/src/api_skills.rs, and clients/web/tests/workspace_3win_test.rs (`< 12_000`).
# Runs in both full and --ui-only modes and hard-fails under STRICT_ARCH=0.
BUNDLED_UI_SKILL_BYTE_LIMIT = 12_000
_ui_skills_dir = root / "clients" / "web" / "skills"
_ui_skill_mds = sorted(_ui_skills_dir.glob("*/SKILL.md")) if _ui_skills_dir.is_dir() else []
_ui_skill_names = sorted(p.parent.name for p in _ui_skill_mds)
_bundled_ui_skill_names = [n for n in _ui_skill_names if n not in DISK_ONLY_UI_SKILLS]
_bundled_ui_skill_paths: dict[str, Path] = {
    p.relative_to(root).as_posix(): p
    for p in _ui_skill_mds
    if p.parent.name not in DISK_ONLY_UI_SKILLS
}
if api_skills_rs.is_file():
    _api_sk_code = "\n".join(
        strip_line_comment(ln)
        for ln in api_skills_rs.read_text(encoding="utf-8", errors="ignore").splitlines()
    )
    for _inc_rel in sorted(set(re.findall(r'include_str!\(\s*"(\.\./skills/[^"]+)"\s*\)', _api_sk_code))):
        _inc_path = Path(os.path.normpath(api_skills_rs.parent / _inc_rel))
        try:
            _inc_key = _inc_path.relative_to(root).as_posix()
        except ValueError:
            add_finding(
                "ui-skills-inventory-sync",
                "clients/web/src/api_skills.rs",
                f"bundled UI skill include_str!(`{_inc_rel}`) escapes repo root",
            )
            continue
        _inc_parts = Path(_inc_key).parts
        if len(_inc_parts) >= 4 and _inc_parts[:3] == ("clients", "web", "skills") and _inc_parts[3] in DISK_ONLY_UI_SKILLS:
            add_finding(
                "ui-skills-inventory-sync",
                "clients/web/src/api_skills.rs",
                f"disk-only UI skill `{_inc_key}` must not be compiled into clients/web/src/api_skills.rs",
            )
        if _inc_path.is_file():
            _bundled_ui_skill_paths.setdefault(_inc_key, _inc_path)
        else:
            add_finding(
                "ui-skills-inventory-sync",
                "clients/web/src/api_skills.rs",
                f"bundled UI skill include_str!(`{_inc_rel}`) does not exist on disk",
            )
for _sk_rel, _sk_path in sorted(_bundled_ui_skill_paths.items()):
    if not _sk_path.is_file():
        add_finding("ui-skills-inventory-sync", _sk_rel, "bundled UI skill is not a regular file")
        continue
    _sk_raw = _sk_path.read_bytes()
    if not _sk_raw:
        add_finding("ui-skills-inventory-sync", _sk_rel, "bundled UI skill is empty (0 B)")
        continue
    try:
        _sk_raw.decode("utf-8", "strict")
    except UnicodeDecodeError as _exc:
        add_finding("ui-skills-inventory-sync", _sk_rel, f"bundled UI skill is not valid UTF-8: {_exc}")
        continue
    if len(_sk_raw) >= BUNDLED_UI_SKILL_BYTE_LIMIT:
        add_finding(
            "ui-skills-inventory-sync",
            _sk_rel,
            f"bundled UI skill is {len(_sk_raw)} UTF-8 bytes (incl. YAML frontmatter); "
            f"must be < {BUNDLED_UI_SKILL_BYTE_LIMIT} B to match clients/web/tests/workspace_3win_test.rs",
        )
if _ui_skill_names and (ui_dir / "README.md").is_file():
    _ui_rm_sk = (ui_dir / "README.md").read_text(encoding="utf-8", errors="ignore")
    for _sk in _ui_skill_names:
        if f"`{_sk}`" not in _ui_rm_sk:
            _sk_kind = "disk-only" if _sk in DISK_ONLY_UI_SKILLS else "bundled"
            add_finding("ui-skills-inventory-sync", "clients/web/README.md", f"missing {_sk_kind} UI skill `{_sk}` from clients/web/skills/ list")
_skills_readme = root / "skills" / "README.md"
if _skills_readme.is_file():
    _sk_rm_txt = _skills_readme.read_text(encoding="utf-8", errors="ignore")
    _oss_skill_names = sorted(p.parent.name for p in (root / "skills").glob("*/SKILL.md"))
    _listed_oss_skills = set(re.findall(r"(?m)^-\s+`([a-z0-9_-]+)/`:", _sk_rm_txt))
    for _sk in _oss_skill_names:
        if _sk not in _listed_oss_skills:
            add_finding("ui-skills-inventory-sync", "skills/README.md", f"missing OSS skill entry `{_sk}/`")
    for _sk in sorted(_listed_oss_skills - set(_oss_skill_names)):
        add_finding("ui-skills-inventory-sync", "skills/README.md", f"listed OSS skill `skills/{_sk}/SKILL.md` does not exist on disk")
    if _ui_skill_names:
        _m_ui_cnt = re.search(r"\b(\d+)\s+bundled\s+UI\s+skills?\b", _sk_rm_txt)
        if _m_ui_cnt and int(_m_ui_cnt.group(1)) != len(_bundled_ui_skill_names):
            add_finding(
                "ui-skills-inventory-sync",
                "skills/README.md",
                f"claims {_m_ui_cnt.group(1)} bundled UI skills, expected {len(_bundled_ui_skill_names)} in clients/web/skills/",
            )
        for _sk in _ui_skill_names:
            if f"`{_sk}`" not in _sk_rm_txt:
                _sk_kind = "disk-only" if _sk in DISK_ONLY_UI_SKILLS else "bundled"
                add_finding("ui-skills-inventory-sync", "skills/README.md", f"missing {_sk_kind} UI skill `{_sk}`")

# @doctor-section:ui-end

if not ui_only:
    # 11j: agents-md-sync (concise OSS-pure AGENTS.md synced with unified flywheel skill primitives & protected roots)
    agents_md = root / "AGENTS.md"
    dev_skill_md = root / "packages" / "flywheel" / "skills" / "flywheel" / "SKILL.md"
    if not agents_md.is_file() or agents_md.stat().st_size == 0:
        add_finding("agents-md-sync", "AGENTS.md", "missing or empty repo-root AGENTS.md")
    else:
        agents_txt = agents_md.read_text(encoding="utf-8", errors="ignore")
        agents_lines = agents_txt.splitlines()

        for lineno, line in enumerate(agents_lines, 1):
            for dead in dead_skill_refs:
                if dead in line:
                    add_finding("agents-md-sync", f"AGENTS.md:{lineno}", f"dead legacy reference `{dead}`")
            for tok in re.findall(r"`([A-Za-z0-9_./-]+)`", line):
                if "*" in tok or tok.endswith("..."):
                    continue
                head = tok.split("/", 1)[0]
                if head in SKILL_PATH_ROOTS and "/" in tok:
                    if not (root / tok.rstrip("/")).exists():
                        add_finding("agents-md-sync", f"AGENTS.md:{lineno}", f"cited path `{tok}` does not exist on disk")

        agents_leak_re = re.compile(
            r"//(?:" + "de" + r"pot|" + "experi" + r"mental|" + "proto" + r"types)/"
            r"|(?<![A-Za-z0-9_.-])" + "goo" + r"gle3\b"
            r"|corp\." + "goo" + r"gle"
            r"|" + "goo" + r"gleplex\.com"
            r"|(?<![A-Za-z0-9_.-])" + "goo" + r"gle/",
            re.IGNORECASE,
        )
        for lineno, line in enumerate(agents_lines, 1):
            m_leak = agents_leak_re.search(line)
            if m_leak:
                add_finding("agents-md-sync", f"AGENTS.md:{lineno}", f"forbidden internal reference `{m_leak.group(0)}` in OSS AGENTS.md")

        dev_skill_txt = dev_skill_md.read_text(encoding="utf-8", errors="ignore") if dev_skill_md.is_file() else ""
        for prim in ("Context", "Event", "Func", "Source", "emit", "Plugin", "Node", "Edge", "StoreEvent"):
            if re.search(rf"\b{re.escape(prim)}\b", agents_txt) is None:
                add_finding("agents-md-sync", "AGENTS.md", f"missing primitive `{prim}` required by flywheel/SKILL.md")
            if dev_skill_txt and re.search(rf"\b{re.escape(prim)}\b", dev_skill_txt) is None:
                add_finding("agents-md-sync", "packages/flywheel/skills/flywheel/SKILL.md", f"primitive `{prim}` missing from SKILL.md")

        for pr in PROTECTED_ROOTS:
            pr_tok = f"`{pr}/`"
            if pr_tok not in agents_txt:
                add_finding("agents-md-sync", "AGENTS.md", f"missing protected root `{pr}/` (must match PROTECTED_ROOTS)")
            if dev_skill_txt and pr_tok not in dev_skill_txt:
                add_finding("agents-md-sync", "packages/flywheel/skills/flywheel/SKILL.md", f"protected root `{pr}/` missing from SKILL.md")

        for req_tok in (
            OWNER_APPROVAL_ENV,
            "impromptu_core",
            "impromptu_store",
            "*Plugin",
            "packages/flywheel/skills/flywheel/SKILL.md",
            "tools/verify/doctor.sh",
            "tools/verify/pre_push_audit.sh",
        ):
            if req_tok not in agents_txt:
                add_finding("agents-md-sync", "AGENTS.md", f"missing required contract token `{req_tok}`")

    # 11j-2 (R7): skill-agent-budgets (deterministic SKILL.md / AGENT.md frontmatter & byte caps,
    # single source of truth parsed from tools/eval/src/skill_suite.rs; matches `eval check-skill-budgets`).
    skill_suite_rs = root / "tools" / "eval" / "src" / "skill_suite.rs"
    if run_docs and skill_suite_rs.is_file():
        ss_txt = skill_suite_rs.read_text(encoding="utf-8", errors="ignore")
        budget_consts: dict[str, int] = {}
        for cname in (
            "DEFAULT_SKILL_WARN_BYTES",
            "DEFAULT_SKILL_MAX_BYTES",
            "DEFAULT_AGENT_WARN_BYTES",
            "DEFAULT_AGENT_MAX_BYTES",
            "DEFAULT_DESCRIPTION_WARN_BYTES",
            "DEFAULT_DESCRIPTION_MAX_BYTES",
        ):
            mc = re.search(rf"pub const {cname}:\s*usize\s*=\s*([0-9_]+);", ss_txt)
            if not mc:
                add_finding("skill-agent-budgets", "tools/eval/src/skill_suite.rs", f"missing budget constant `{cname}`")
            else:
                budget_consts[cname] = int(mc.group(1).replace("_", ""))

        def _parse_doc_fm(raw_txt: str) -> tuple[str | None, str | None, str | None]:
            flines = raw_txt.splitlines()
            if not flines or flines[0].rstrip() != "---":
                return None, None, "missing opening `---` YAML frontmatter delimiter"
            close_idx = next((idx for idx in range(1, len(flines)) if flines[idx].rstrip() == "---"), -1)
            if close_idx < 0:
                return None, None, "unclosed YAML frontmatter (missing closing `---`)"
            body = flines[1:close_idx]
            if all(not ln.strip() or ln.lstrip().startswith("#") for ln in body):
                return None, None, "empty YAML frontmatter"
            seen: set[str] = set()
            vals: dict[str, str] = {}
            bi = 0
            while bi < len(body):
                ln = body[bi]
                st = ln.strip()
                if not st or st.startswith("#"):
                    bi += 1
                    continue
                if ln.startswith("\t"):
                    return None, None, f"line {bi + 2}: tab indentation in YAML frontmatter"
                if ln.startswith(" "):
                    return None, None, f"line {bi + 2}: unexpected indented line in YAML frontmatter"
                if ":" not in ln:
                    return None, None, f"line {bi + 2}: expected `key: value` in YAML frontmatter"
                rk, rv = ln.split(":", 1)
                key = rk.strip()
                if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_-]*", key):
                    return None, None, f"line {bi + 2}: invalid YAML frontmatter key `{key}`"
                if key in seen:
                    return None, None, f"line {bi + 2}: duplicate YAML frontmatter key `{key}`"
                seen.add(key)
                vt = rv.strip()
                is_block = vt in (">", ">-", ">+", "|", "|-", "|+")
                if is_block or vt == "":
                    parts: list[str] = []
                    bi += 1
                    while bi < len(body):
                        nxt = body[bi]
                        if nxt.startswith("\t"):
                            return None, None, f"line {bi + 2}: tab indentation in YAML frontmatter"
                        if not nxt.strip():
                            if is_block:
                                parts.append("")
                            bi += 1
                            continue
                        if nxt.startswith(" "):
                            parts.append(nxt.strip())
                            bi += 1
                        else:
                            break
                    if not is_block:
                        if key in ("name", "description") and parts:
                            return None, None, f"line {bi + 1}: `{key}` must be a scalar string"
                        val = ""
                    elif vt.startswith(">"):
                        val = " ".join(p for p in parts if p)
                    else:
                        while parts and not parts[-1]:
                            parts.pop()
                        val = "\n".join(parts)
                else:
                    if vt[0] in ('"', "'"):
                        q = vt[0]
                        if len(vt) < 2 or not vt.endswith(q):
                            return None, None, f"line {bi + 2}: unclosed quoted scalar"
                        val = vt[1:-1]
                    else:
                        val = re.split(r"\s+#", vt, maxsplit=1)[0].rstrip()
                        if key in ("name", "description") and val[:1] in ("[", "{"):
                            return None, None, f"line {bi + 2}: `{key}` must be a scalar string"
                    bi += 1
                if key in ("name", "description"):
                    vals[key] = val.strip()
            nm = vals.get("name", "")
            ds = vals.get("description", "")
            if not nm or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", nm):
                return None, None, f"missing or invalid frontmatter `name` `{nm}`"
            if not ds:
                return None, None, "missing or empty frontmatter `description`"
            return nm, ds, None

        if len(budget_consts) == 6:
            reserved_top = _OSS_RESERVED_TOP_DIRS
            skip_walk = {".git", ".jj", "dist", "node_modules", "target"}
            inst_roots: list[Path] = []
            for base_layer in [root] + sorted(
                d for d in root.iterdir()
                if d.is_dir() and not d.name.startswith((".", "bazel-"))
                and d.name not in reserved_top and d.name not in skip_walk
            ):
                for sub in (("skills", "agent/profiles", "agent/skills") if base_layer == root else ("skills", "agents")):
                    cand = base_layer / sub
                    if cand.is_dir():
                        inst_roots.append(cand)
                for _psub in (("packages", "state") if base_layer == root else ("plugins",)):
                    pdir = base_layer / _psub
                    if pdir.is_dir():
                        for pd in sorted(pdir.iterdir()):
                            if pd.is_dir() and not pd.name.startswith(".") and pd.name not in skip_walk:
                                for sub in ("skills", "agents"):
                                    cand = pd / sub
                                    if cand.is_dir():
                                        inst_roots.append(cand)
            for sub in ("clients/web/skills", "clients/web/agents"):
                cand = root / sub
                if cand.is_dir():
                    inst_roots.append(cand)

            seen_inst: set[str] = set()
            for iroot in sorted(inst_roots, key=lambda p: p.relative_to(root).as_posix()):
                for dirpath, dirnames, filenames in os.walk(iroot):
                    dirnames[:] = sorted(d for d in dirnames if d not in skip_walk and not (Path(dirpath) / d).is_symlink())
                    for fn in sorted(filenames):
                        if fn not in ("SKILL.md", "AGENT.md"):
                            continue
                        fp = Path(dirpath) / fn
                        rel_fp = fp.relative_to(root).as_posix()
                        if rel_fp in seen_inst:
                            continue
                        seen_inst.add(rel_fp)
                        raw_b = fp.read_bytes()
                        try:
                            raw_t = raw_b.decode("utf-8")
                        except UnicodeDecodeError as exc:
                            add_finding("skill-agent-budgets", rel_fp, f"invalid UTF-8: {exc}")
                            continue
                        nbytes = len(raw_b)
                        pref = "DEFAULT_SKILL" if fn == "SKILL.md" else "DEFAULT_AGENT"
                        wb, mb = budget_consts[f"{pref}_WARN_BYTES"], budget_consts[f"{pref}_MAX_BYTES"]
                        if nbytes > mb:
                            add_finding("skill-agent-budgets", rel_fp, f"bytes {nbytes} exceeds hard budget {mb}")
                        elif nbytes > wb:
                            add_warning("skill-agent-budgets", rel_fp, f"bytes {nbytes} exceeds warning threshold {wb} (hard cap {mb})")
                        _, desc, fm_err = _parse_doc_fm(raw_t)
                        if fm_err:
                            add_finding("skill-agent-budgets", rel_fp, fm_err)
                        elif desc is not None:
                            db = len(desc.encode("utf-8"))
                            dw, dm = budget_consts["DEFAULT_DESCRIPTION_WARN_BYTES"], budget_consts["DEFAULT_DESCRIPTION_MAX_BYTES"]
                            if db > dm:
                                add_finding("skill-agent-budgets", rel_fp, f"frontmatter description bytes {db} exceeds hard budget {dm}")
                            elif db > dw:
                                add_warning("skill-agent-budgets", rel_fp, f"frontmatter description bytes {db} exceeds warning threshold {dw} (hard cap {dm})")

    # 11k (G1-OSS): specs/**/*.md internal-symbol leak guard & .github/workflows/release.yml local path existence
    specs_dir = root / "specs"
    spec_targets = sorted(p for p in specs_dir.rglob("*.md") if p.is_file()) if specs_dir.is_dir() else []
    spec_leak_re = re.compile(
        r"//(?:" + "de" + r"pot|" + "experi" + r"mental|" + "proto" + r"types|" + "third_" + r"party)/"
        r"|(?<![A-Za-z0-9_.-])" + "goo" + r"gle3(?:/|\b)"
        r"|(?<![A-Za-z0-9_.-])" + "goo" + r"gle/"
        r"|corp\." + "goo" + r"gle"
        r"|" + "goo" + r"gleplex\.com"
        r"|(?<![A-Za-z0-9_./-])cl/[0-9]{6,}\b"
        r"|(?<![A-Za-z0-9_./-])b/[0-9]{6,}\b"
        r"|\b(?:" + "span" + r"ner|bee" + r"keeper|bl" + r"imp"
        r"|ci" + r"tc|stu" + r"bby|bo" + r"rgcfg|gc" + r"ert|pi" + r"per)\b",
        re.IGNORECASE,
    )
    if spec_targets:
        for spec_md in spec_targets:
            rel_spec = spec_md.relative_to(root).as_posix()
            if diff_scoped and rel_spec not in _diff_files:
                continue
            for lineno, line in enumerate(spec_md.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
                m_sl = spec_leak_re.search(line)
                if m_sl:
                    add_finding("oss-leak-guard", f"{rel_spec}:{lineno}", f"forbidden internal reference `{m_sl.group(0)}` in OSS {rel_spec}")

    # 11l: specs-index-sync (specs/*.md YAML frontmatter schema & 1:1 bijection with specs/README.md)
    if specs_dir.is_dir():
        SPEC_STATUSES = ("draft", "review", "active", "landed")
        SPEC_REQUIRED_KEYS = ("title", "status", "summary", "updated")
        spec_slug_re = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*\.md$")
        spec_kv_re = re.compile(r"^([a-z][a-z0-9_-]*):(?:\s+(.*)|\s*)$")
        spec_date_re = re.compile(r"^\d{4}-\d{2}-\d{2}$")
        spec_files: set[str] = set()
        spec_meta: dict[str, tuple[str, str, str]] = {}

        for sp in sorted(specs_dir.glob("*.md")):
            if not sp.is_file() or sp.name == "README.md":
                continue
            spec_files.add(sp.name)
            rel_sp = sp.relative_to(root).as_posix()
            if not spec_slug_re.match(sp.name):
                add_finding("specs-index-sync", rel_sp, f"spec filename `{sp.name}` must be lowercase kebab-case `<slug>.md`")
            sp_lines = sp.read_text(encoding="utf-8", errors="ignore").splitlines()
            if not sp_lines or sp_lines[0].strip() != "---":
                add_finding("specs-index-sync", f"{rel_sp}:1", "missing opening YAML frontmatter `---`")
                continue
            end_idx = None
            for idx in range(1, len(sp_lines)):
                if sp_lines[idx].strip() == "---":
                    end_idx = idx
                    break
            if end_idx is None:
                add_finding("specs-index-sync", f"{rel_sp}:1", "unclosed YAML frontmatter (missing closing `---`)")
                continue
            fm: dict[str, str] = {}
            fm_ok = True
            for idx in range(1, end_idx):
                raw_fm = sp_lines[idx]
                if not raw_fm.strip() or raw_fm.lstrip().startswith("#"):
                    continue
                m_kv = spec_kv_re.match(raw_fm)
                if not m_kv:
                    add_finding("specs-index-sync", f"{rel_sp}:{idx + 1}", f"malformed single-line frontmatter entry `{raw_fm.strip()}`")
                    fm_ok = False
                    continue
                k = m_kv.group(1)
                v = (m_kv.group(2) or "").strip()
                if k in fm:
                    add_finding("specs-index-sync", f"{rel_sp}:{idx + 1}", f"duplicate frontmatter key `{k}`")
                    fm_ok = False
                    continue
                if v in ("|", "|-", "|+", ">", ">-", ">+"):
                    add_finding("specs-index-sync", f"{rel_sp}:{idx + 1}", f"frontmatter key `{k}` must be a single-line scalar")
                    fm_ok = False
                    continue
                if len(v) >= 2 and v[0] == v[-1] and v[0] in ("'", '"'):
                    v = v[1:-1].strip()
                fm[k] = v
            for req_k in SPEC_REQUIRED_KEYS:
                if not fm.get(req_k):
                    add_finding("specs-index-sync", rel_sp, f"missing or empty required frontmatter key `{req_k}`")
                    fm_ok = False
            st = fm.get("status", "")
            if st and st not in SPEC_STATUSES:
                add_finding("specs-index-sync", rel_sp, f"invalid status `{st}` (expected one of {', '.join(SPEC_STATUSES)})")
                fm_ok = False
            upd = fm.get("updated", "")
            if upd:
                valid_date = bool(spec_date_re.match(upd))
                if valid_date:
                    try:
                        datetime.date.fromisoformat(upd)
                    except ValueError:
                        valid_date = False
                if not valid_date:
                    add_finding("specs-index-sync", rel_sp, f"invalid updated date `{upd}` (expected valid YYYY-MM-DD)")
                    fm_ok = False
            if fm_ok:
                spec_meta[sp.name] = (st, fm["summary"], upd)

        specs_readme = specs_dir / "README.md"
        if not specs_readme.is_file():
            add_finding("specs-index-sync", "specs/README.md", "missing specs/README.md index")
        else:
            rm_lines = specs_readme.read_text(encoding="utf-8", errors="ignore").splitlines()
            in_index = False
            saw_index = False
            in_fence = False
            cur_section: str | None = None
            seen_sections: set[str] = set()
            indexed: dict[str, tuple[str, str, str, int]] = {}
            sec_re = re.compile(r"^###\s+`([a-z]+)`\s*$")
            row_re = re.compile(r"^\|\s*\[`([^`]+)`\]\((?:\./)?([^)]+)\)\s*\|\s*(.*?)\s*\|\s*(\S+)\s*\|$")
            sep_re = re.compile(r"^\|\s*:?-{3,}:?\s*\|\s*:?-{3,}:?\s*\|\s*:?-{3,}:?\s*\|$")
            hdr_re = re.compile(r"^\|\s*Spec\s*\|\s*Summary\s*\|\s*Updated\s*\|$")
            for lineno, raw_rm in enumerate(rm_lines, 1):
                s_rm = raw_rm.strip()
                if s_rm.startswith(("```", "~~~")):
                    in_fence = not in_fence
                    continue
                if in_fence:
                    continue
                if s_rm == "## Index":
                    in_index = True
                    saw_index = True
                    cur_section = None
                    continue
                if in_index and s_rm.startswith("## "):
                    in_index = False
                    cur_section = None
                    continue
                if not in_index:
                    continue
                if s_rm.startswith("### "):
                    m_sec = sec_re.match(s_rm)
                    if not m_sec or m_sec.group(1) not in SPEC_STATUSES:
                        add_finding("specs-index-sync", f"specs/README.md:{lineno}", f"unexpected index section `{s_rm}` (expected ### `draft|review|active|landed`)")
                        cur_section = None
                    else:
                        cur_section = m_sec.group(1)
                        if cur_section in seen_sections:
                            add_finding("specs-index-sync", f"specs/README.md:{lineno}", f"duplicate index section `{cur_section}`")
                        seen_sections.add(cur_section)
                    continue
                if s_rm.startswith("|"):
                    if hdr_re.match(s_rm) or sep_re.match(s_rm):
                        continue
                    m_row = row_re.match(s_rm)
                    if not m_row or cur_section is None:
                        add_finding("specs-index-sync", f"specs/README.md:{lineno}", f"malformed spec index row `{s_rm}`")
                        continue
                    label, target, row_summary, row_updated = m_row.groups()
                    if label != target:
                        add_finding("specs-index-sync", f"specs/README.md:{lineno}", f"index link label `{label}` does not match target `{target}`")
                    if target in indexed:
                        add_finding("specs-index-sync", f"specs/README.md:{lineno}", f"duplicate index entry for `{target}` (first at line {indexed[target][3]})")
                        continue
                    indexed[target] = (cur_section, row_summary, row_updated, lineno)
            if not saw_index:
                add_finding("specs-index-sync", "specs/README.md", "missing `## Index` heading")
            else:
                for req_sec in SPEC_STATUSES:
                    if req_sec not in seen_sections:
                        add_finding("specs-index-sync", "specs/README.md", f"missing `### `{req_sec}`` section under `## Index`")
            for name in sorted(spec_files):
                if name not in indexed:
                    add_finding("specs-index-sync", f"specs/{name}", "missing from specs/README.md index")
                elif name in spec_meta:
                    st, summ, upd = spec_meta[name]
                    row_sec, row_summ, row_upd, row_ln = indexed[name]
                    if row_sec != st:
                        add_finding("specs-index-sync", f"specs/README.md:{row_ln}", f"`{name}` indexed under `{row_sec}` but frontmatter status is `{st}`")
                    if row_summ != summ:
                        add_finding("specs-index-sync", f"specs/README.md:{row_ln}", f"`{name}` summary mismatch vs frontmatter")
                    if row_upd != upd:
                        add_finding("specs-index-sync", f"specs/README.md:{row_ln}", f"`{name}` updated mismatch (`{row_upd}` vs frontmatter `{upd}`)")
            for name in sorted(indexed):
                if name not in spec_files:
                    add_finding("specs-index-sync", f"specs/README.md:{indexed[name][3]}", f"indexed spec `specs/{name}` does not exist on disk")

    # 11m (R2): deterministic repo-wide OSS `.md` path allowlist (blocks unsolicited markdown sprawl)
    #           + D6 zero duplicate generated `llms.txt` / `custom-elements.json` outside `clients/web/dist/`
    #           + D5 zero npm manifests/lockfiles/node_modules anywhere in OSS.
    OSS_ROOT_CANONICAL_MD = frozenset({
        "README.md",
        "AGENTS.md",
        "ARCHITECTURE.md",
        "CHANGELOG.md",
        "CONTRIBUTING.md",
        "GLOSSARY.md",
        "SPEC.md",
        "LICENSE.md",
    })
    _OSS_SKILL_ROOT = r"(?:skills|clients/web/skills|agent/skills?|(?:packages|state)/[a-z0-9_-]+/skills?|agent/profiles/(?:[a-z0-9_-]+/)+skills)"
    OSS_MD_ALLOW_RES = tuple(re.compile(pat) for pat in (
        r"^specs/(?:README|[a-z0-9]+(?:-[a-z0-9]+)*)\.md$",
        r"^specs/adr/[a-z0-9][a-z0-9_-]*\.md$",
        r"^(?:core|imp|state|agent|clients|clients/web|packages|skills|tools)/(?:README|SPEC)\.md$",
        r"^tools/(?:verify|eval|deploy|scripts)/(?:README|SPEC)\.md$",
        r"^clients/mobile/(?:ios/)?README\.md$",
        r"^clients/mobile/push-relay/README\.md$",
        r"^tools/deploy/cloud/README\.md$",
        r"^(?:packages|state)/[a-z0-9_-]+/(?:README|SPEC)\.md$",
        r"^packages/[a-z0-9_-]+/protocol/PROTOCOL\.md$",
        r"^(?:agent|packages/[a-z0-9_-]+)/ui/README\.md$",
        r"^clients/web/(?:components|core|theme|gallery|embedded_assets)/README\.md$",
        r"^imp/tests/common/README\.md$",
        r"^agent/profiles/(?:[a-z0-9_-]+/)+AGENT\.md$",
        rf"^{_OSS_SKILL_ROOT}/[a-z0-9_-]+/SKILL\.md$",
        rf"^{_OSS_SKILL_ROOT}/[a-z0-9_-]+/references/(?:[a-z0-9_-]+/)*[a-z0-9_-]+\.md$",
        r"^skills/references/(?:[a-z0-9_-]+/)*[a-z0-9_-]+\.md$",
        r"^tools/eval/tasks/[A-Za-z0-9._-]+/(?:TASK|defects)\.md$",
        r"^tools/eval/suites/[A-Za-z0-9._-]+/[A-Za-z0-9._-]+/(?:TASK|defects)\.md$",
    ))
    _oss_scan_skip = frozenset({"goo" + "gle", ".git", ".jj", ".ci" + "tc", "target", "node_modules", "__pycache__", "dist"})
    _build_out_prefix = "bla" + "ze-"
    _oss_scan_files: list[tuple[Path, str]] = []
    _oss_cargo_files: list[tuple[Path, str]] = []
    _SCAN_EXTS = frozenset({".md", ".rs", ".ts", ".js", ".mjs", ".sh", ".py", ".toml", ".bzl", ".css"})
    for _dp, _dns, _fns in os.walk(root):
        if "node_modules" in _dns:
            _nm_rel = (Path(_dp) / "node_modules").relative_to(root).as_posix()
            if _nm_rel not in _npm_reported:
                _npm_reported.add(_nm_rel)
                add_finding("dep-budget", _nm_rel, "forbidden node_modules directory (zero-npm-dep repo)")
        _dns[:] = sorted(
            d for d in _dns
            if d not in _oss_scan_skip
            and not d.startswith(_build_out_prefix)
            and not (d == "www" and Path(_dp) == mobile_dir)
        )
        for _fn in sorted(_fns):
            _p = Path(_dp) / _fn
            if _p.is_symlink() or not _p.is_file():
                continue
            _rel = _p.relative_to(root).as_posix()
            if _fn in FORBIDDEN_NPM_FILES and _rel not in _npm_reported:
                _npm_reported.add(_rel)
                add_finding("dep-budget", _rel, f"forbidden `{_fn}` (zero-npm-dep repo)")
            if _fn in ("llms.txt", "custom-elements.json"):
                add_finding(
                    "docs-generated-parity",
                    _rel,
                    f"duplicate `{_fn}` outside `clients/web/dist/` (single source is generated by clients/web/scripts/gen_cem.ts)",
                )
            if _fn == "Cargo.toml":
                _oss_cargo_files.append((_p, _rel))
            _suf_low = _p.suffix.lower()
            if _suf_low in (".md", ".markdown"):
                if _rel not in OSS_ROOT_CANONICAL_MD and not any(rx.fullmatch(_rel) for rx in OSS_MD_ALLOW_RES):
                    add_finding(
                        "md-path-allowlist",
                        _rel,
                        "markdown file outside deterministic allowlist (use root canonical docs, specs/*.md, specs/adr/*.md, package README.md/SPEC.md, agent/profiles/**/AGENT.md, or **/skills/*/SKILL.md + references/)",
                    )
            if _suf_low in _SCAN_EXTS or _fn == "BUILD":
                _oss_scan_files.append((_p, _rel))

    # 11n (R2/D6): 1:1 workspace crate inventory (ARCHITECTURE.md & packages/README.md),
    #              packages/README.md 6-primitive parity, and spec constant parity.
    _root_cargo_data: dict | None = None
    if tomllib is None:
        add_finding("dep-budget", "Cargo.toml", "Python >= 3.11 (tomllib) required to audit Cargo.toml manifests")
    else:
        try:
            _root_cargo_data = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
        except Exception as exc:
            add_finding("dep-budget", "Cargo.toml", f"failed to parse Cargo.toml: {exc}")

    _ws_crates: dict[str, str] = {}
    if _root_cargo_data is not None:
        _ws_tbl = _root_cargo_data.get("workspace", {}) if isinstance(_root_cargo_data.get("workspace"), dict) else {}
        _ws_excl = {str(x).strip("/") for x in _ws_tbl.get("exclude", []) if isinstance(x, str)}
        for _pat in _ws_tbl.get("members", []) if isinstance(_ws_tbl.get("members"), list) else []:
            if not isinstance(_pat, str):
                continue
            for _mdir in sorted(root.glob(_pat)):
                if not _mdir.is_dir():
                    continue
                _mrel = _mdir.relative_to(root).as_posix()
                if _mrel in _ws_excl or _mrel.startswith("goo" + "gle/"):
                    continue
                _mcargo = _mdir / "Cargo.toml"
                if _mcargo.is_file():
                    try:
                        _mdata = tomllib.loads(_mcargo.read_text(encoding="utf-8"))
                    except Exception as exc:
                        add_finding("crate-inventory-sync", f"{_mrel}/Cargo.toml", f"failed to parse Cargo.toml: {exc}")
                        continue
                    _pkg_name = _mdata.get("package", {}).get("name") if isinstance(_mdata.get("package"), dict) else None
                    if isinstance(_pkg_name, str) and _pkg_name:
                        _ws_crates[_mrel] = _pkg_name

    _arch_md = root / "ARCHITECTURE.md"
    if not _arch_md.is_file():
        add_finding("crate-inventory-sync", "ARCHITECTURE.md", "missing ARCHITECTURE.md crate inventory")
    else:
        _arch_txt = _arch_md.read_text(encoding="utf-8", errors="ignore")
        _m_inv = re.search(r"(?ms)^### Crate Inventory & Direct Workspace Dependencies\s*\n(.*?)(?=^#{2,3}\s|\Z)", _arch_txt)
        if not _m_inv:
            add_finding("crate-inventory-sync", "ARCHITECTURE.md", "missing `### Crate Inventory & Direct Workspace Dependencies` section")
        else:
            _arch_crates: dict[str, str] = {}
            for _m_row in re.finditer(r"(?m)^\s*-\s+`([a-z0-9_/-]+)/`\s+\(`([a-z0-9_-]+)`(?=[,)\s])", _m_inv.group(1)):
                _cdir, _cpkg = _m_row.group(1), _m_row.group(2)
                if _cdir in _arch_crates:
                    add_finding("crate-inventory-sync", "ARCHITECTURE.md", f"duplicate crate inventory entry `{_cdir}/`")
                _arch_crates[_cdir] = _cpkg
            for _cdir in sorted(_ws_crates):
                if _cdir not in _arch_crates:
                    add_finding("crate-inventory-sync", "ARCHITECTURE.md", f"missing workspace crate `{_cdir}/` (`{_ws_crates[_cdir]}`)")
                elif _arch_crates[_cdir] != _ws_crates[_cdir]:
                    add_finding(
                        "crate-inventory-sync",
                        "ARCHITECTURE.md",
                        f"crate `{_cdir}/` lists package `{_arch_crates[_cdir]}`, expected `{_ws_crates[_cdir]}`",
                    )
            for _cdir in sorted(set(_arch_crates) - set(_ws_crates)):
                add_finding("crate-inventory-sync", "ARCHITECTURE.md", f"stale crate inventory entry `{_cdir}/` not in workspace Cargo.toml members")

    _plugins_rm = plugins_dir / "README.md"
    if _plugins_rm.is_file():
        _prm_txt = _plugins_rm.read_text(encoding="utf-8", errors="ignore")
        for _stale_tok in ("4 primitives", "core::process", "`ToolPolicy` and `get_input`\n    live in `core/`", "`ToolPolicy` and `get_input` live in `core/`"):
            if _stale_tok in _prm_txt:
                add_finding("crate-inventory-sync", "packages/README.md", f"stale kernel claim `{_stale_tok.replace(chr(10), ' ')}`")
        for _prim in ("Context", "Event", "Func", "Source", "emit", "Plugin"):
            if re.search(rf"\b{re.escape(_prim)}\b", _prm_txt) is None:
                add_finding("crate-inventory-sync", "packages/README.md", f"missing kernel primitive `{_prim}`")
        if "core::child" not in _prm_txt:
            add_finding("crate-inventory-sync", "packages/README.md", "missing `core::child` reference")
        _m_cat = re.search(r"(?ms)^## 4\. Current Plugin Catalog[^\n]*\n(.*?)(?=^##\s|\Z)", _prm_txt)
        if not _m_cat:
            add_finding("crate-inventory-sync", "packages/README.md", "missing `## 4. Current Plugin Catalog` section")
        else:
            _cat_plugins: set[str] = set()
            for _m_pe in re.finditer(r"(?m)^\s*-\s+\*\*`([a-z0-9_-]+)`\*\*\s+\(`packages/([a-z0-9_-]+)/`\):", _m_cat.group(1)):
                _plbl, _pdir = _m_pe.group(1), _m_pe.group(2)
                if _plbl != _pdir:
                    add_finding("crate-inventory-sync", "packages/README.md", f"catalog label `{_plbl}` does not match `packages/{_pdir}/`")
                if _pdir in _cat_plugins:
                    add_finding("crate-inventory-sync", "packages/README.md", f"duplicate catalog entry `packages/{_pdir}/`")
                _cat_plugins.add(_pdir)
            _actual_plugins = {d.name for d in pkg_self_plugins}
            for _pn in sorted(_actual_plugins - _cat_plugins):
                add_finding("crate-inventory-sync", "packages/README.md", f"§4 catalog missing plugin crate `packages/{_pn}/`")
            for _pn in sorted(_cat_plugins - _actual_plugins):
                add_finding("crate-inventory-sync", "packages/README.md", f"§4 catalog lists stale plugin crate `packages/{_pn}/`")

    _ui_spec = ui_dir / "SPEC.md"
    _ui_auth = ui_dir / "src" / "auth.rs"
    if _ui_spec.is_file() and _ui_auth.is_file():
        _auth_raw = _ui_auth.read_text(encoding="utf-8", errors="ignore")
        _auth_lines = _auth_raw.splitlines()
        _auth_tmask = cfg_test_line_mask(strip_rust_literals_and_comments(_auth_raw).splitlines())
        _auth_ss = {
            m.group(1)
            for idx, ln in enumerate(_auth_lines)
            if idx < len(_auth_tmask) and not _auth_tmask[idx]
            for m in re.finditer(r"\bSameSite=(Lax|Strict|None)\b", ln)
        }
        _spec_ss = set(re.findall(r"\bSameSite=(Lax|Strict|None)\b", _ui_spec.read_text(encoding="utf-8", errors="ignore")))
        if _auth_ss and _spec_ss and _spec_ss != _auth_ss:
            add_finding(
                "docs-generated-parity",
                "clients/web/SPEC.md",
                f"cookie SameSite={sorted(_spec_ss)} drifts from clients/web/src/auth.rs SameSite={sorted(_auth_ss)}",
            )

    # 11o (R2): repo-wide dead `host/{src,tests}/`, retired `docs/`/`todo/`/`TODO.md`,
    #           broken markdown links, broken `specs/*.md` refs, & broken in-repo path scan.
    _DEAD_HOST_PATH_RE = re.compile(r"(?<![A-Za-z0-9_./:-])(?:\.\.?/)*host/(?:src|tests)/")
    _RETIRED_DOC_REF_RE = re.compile(
        r"(?<![A-Za-z0-9_./:-])(?:\.\.?/)*(?:"
        r"(?:docs|todo)/[A-Za-z0-9_./*-]*\.(?:md|markdown|rst|txt)\b"
        r"|(?:docs|todo)/(?:adr|specs|wayfinder)/"
        r"|TODO\.md\b"
        r")"
    )
    _BARE_RETIRED_DIR_RE = re.compile(r"`(?:docs|todo)/`")
    _SPEC_REF_RE = re.compile(r"(?<![A-Za-z0-9_./:-])specs/([A-Za-z0-9_/-]+\.md)\b")
    _MD_LINK_RE = re.compile(r'\[[^\]]*\]\(([^)\s]+)(?:\s+"[^"]*")?\)')
    _MD_INLINE_CODE_RE = re.compile(r"(`+)[^`]*?\1")
    _REPO_PATH_ROOTS = ("agent", "clients", "core", "imp", "packages", "plugins", "state", "ui", "eval", "mobile", "push-relay", "skills", "specs", "agents", "tools", "verifiers")
    _BT_REPO_PATH_RE = re.compile(r"`((?:" + "|".join(_REPO_PATH_ROOTS) + r")/[A-Za-z0-9_./-]+)`")
    _EXTLESS_REPO_FILES = frozenset({"BUILD", "LICENSE", "OWNERS", "METADATA"})
    _OPTIONAL_LAZY_DIRS = frozenset({"specs/adr", "clients/mobile/dist", "clients/mobile/www"})
    _VERIFIER_SELF_SKIP = frozenset({
        "tools/verify/_path_guards.py",
        "tools/verify/doctor.sh",
        "tools/verify/doctor_gates_test.py",
        "tools/verify/test_oss_gates.sh",
        "tools/verify/test_pre_push_audit.sh",
    })
    # Generic OSS docs-only classifier intentionally accepts docs/, todo/, and TODO.md
    # for downstream/external repos and historical deletion ranges.
    _RETIRED_DOC_CODE_ALLOW = frozenset({"packages/flywheel/src/ui_assets.rs"})
    # Specs explicitly documenting the retirement of legacy docs/ and todo/ directories.
    _BARE_RETIRED_DIR_PROSE_ALLOW = frozenset({"specs/README.md", "specs/agent-docs.md", "specs/user-docs.md"})
    # Frozen protected-root doc-comment/README drift reserved for owner-approved core/imp cleanup.
    _PROTECTED_LEGACY_HOST_REFS = frozenset({"core/src/child.rs"})
    _PROTECTED_LEGACY_DOC_PATHS = frozenset({
        ("imp/README.md", "imp/src/lifecycle.rs"),
        ("imp/README.md", "imp/src/supervisor.rs"),
    })
    _BUDGET_CONSTS_KIB = {
        "CORE_MODULE_BUDGET_GZ": CORE_MODULE_BUDGET_GZ // 1024,
        "CORE_MAIN_THREAD_BUDGET_GZ": CORE_MAIN_THREAD_BUDGET_GZ // 1024,
        "CORE_TOTAL_BUDGET_GZ": CORE_TOTAL_BUDGET_GZ // 1024,
    }
    _BUDGET_CLAIM_RE = re.compile(r"\b(CORE_MODULE_BUDGET_GZ|CORE_MAIN_THREAD_BUDGET_GZ|CORE_TOTAL_BUDGET_GZ)\s*=\s*(\d+)\s*KiB\b")

    def _is_oss_test_path(rel_p: str) -> bool:
        fn_p = Path(rel_p).name
        return (
            "/tests/" in f"/{rel_p}"
            or fn_p.endswith(("_test.rs", "_test.py", "_test.sh", ".test.ts", ".test.js", "tests.rs"))
        )

    def _is_canonical_live_md(rel_p: str) -> bool:
        if rel_p.startswith("specs/") or rel_p == "clients/web/SPEC.md" or rel_p.endswith("/SPEC.md"):
            return False
        return (
            rel_p in OSS_ROOT_CANONICAL_MD
            or rel_p.endswith(("/README.md", "/AGENT.md", "/SKILL.md"))
            or "/references/" in rel_p
        )

    for _p, _rel in _oss_scan_files:
        if diff_scoped and not diff_has_deleted and _rel not in _diff_files:
            continue
        if _rel in _VERIFIER_SELF_SKIP or _rel.startswith(("tools/eval/tasks/", "tools/eval/suites/")):
            continue
        _is_test = _is_oss_test_path(_rel)
        _is_md = _rel.endswith(".md")
        _txt = _p.read_text(encoding="utf-8", errors="ignore")
        if not _is_md:
            if _is_test:
                if "host/" not in _txt:
                    continue
            elif not any(_k in _txt for _k in ("host/", "docs/", "todo/", "TODO.md", "specs/")):
                continue
        _in_fence = False
        _check_bt = _is_md and _is_canonical_live_md(_rel)
        for _ln, _line in enumerate(_txt.splitlines(), 1):
            _m_host = _DEAD_HOST_PATH_RE.search(_line)
            if _m_host and _rel not in _PROTECTED_LEGACY_HOST_REFS:
                add_finding("docs-dead-paths", f"{_rel}:{_ln}", f"dead reference to deleted `{_m_host.group(0)}`")
            if not _is_test and _rel not in _RETIRED_DOC_CODE_ALLOW:
                _m_ret = _RETIRED_DOC_REF_RE.search(_line)
                if _m_ret:
                    add_finding("docs-dead-paths", f"{_rel}:{_ln}", f"reference to retired path `{_m_ret.group(0)}` (use `specs/`)")
                if _is_md and _rel not in _BARE_RETIRED_DIR_PROSE_ALLOW:
                    _m_bare = _BARE_RETIRED_DIR_RE.search(_line)
                    if _m_bare:
                        add_finding("docs-dead-paths", f"{_rel}:{_ln}", f"reference to retired directory {_m_bare.group(0)} (use `specs/`)")
            if not _is_test:
                for _m_sp in _SPEC_REF_RE.finditer(_line):
                    _sp_rel = f"specs/{_m_sp.group(1)}"
                    if not (root / _sp_rel).is_file():
                        add_finding("docs-dead-paths", f"{_rel}:{_ln}", f"broken spec reference `{_sp_rel}`")
            if not _is_md:
                continue
            for _m_bg in _BUDGET_CLAIM_RE.finditer(_line):
                _bname, _bval = _m_bg.group(1), int(_m_bg.group(2))
                if _bval != _BUDGET_CONSTS_KIB[_bname]:
                    add_finding(
                        "docs-generated-parity",
                        f"{_rel}:{_ln}",
                        f"`{_bname} = {_bval} KiB` drifts from doctor.sh ({_BUDGET_CONSTS_KIB[_bname]} KiB)",
                    )
            _stripped_md = _line.lstrip()
            if _stripped_md.startswith(("```", "~~~")):
                _in_fence = not _in_fence
                continue
            if _in_fence:
                continue
            _no_code = _MD_INLINE_CODE_RE.sub("", _line)
            for _m_lk in _MD_LINK_RE.finditer(_no_code):
                _url = _m_lk.group(1)
                if re.match(r"^(?:https?:|mailto:|#|aux://|//|/|data:)", _url):
                    continue
                _target = _url.split("#", 1)[0].split("?", 1)[0]
                if not _target or any(ch in _target for ch in "<>*{}"):
                    continue
                if not (_p.parent / _target).exists():
                    add_finding("docs-dead-paths", f"{_rel}:{_ln}", f"broken markdown link `{_url}`")
            if _check_bt and "[planned" not in _line.lower():
                for _m_bt in _BT_REPO_PATH_RE.finditer(_line):
                    _tok = _m_bt.group(1)
                    if ".." in _tok:
                        continue
                    _cand = _tok.rstrip("/")
                    if _cand in _OPTIONAL_LAZY_DIRS or (_rel, _cand) in _PROTECTED_LEGACY_DOC_PATHS:
                        continue
                    _leaf = _cand.rsplit("/", 1)[-1]
                    # Skip two-segment RPC method names (e.g. `skills/reload`) that lack a trailing
                    # slash, file extension, or known extensionless filename.
                    if not _tok.endswith("/") and "." not in _leaf and _leaf not in _EXTLESS_REPO_FILES and _cand.count("/") == 1:
                        continue
                    if not (root / _cand).exists() and not (_p.parent / _cand).exists():
                        add_finding("docs-dead-paths", f"{_rel}:{_ln}", f"cited in-repo path `{_tok}` does not exist on disk")

    # 11p (D5): lean Cargo.toml external-crate ceiling & audit check (workspace + member manifests).
    # +4 audited RustCrypto/zeroize crates for M1.2 0600 ChaCha20-Poly1305/HKDF-SHA256 secret vault
    # & HMAC-SHA256 bucket fingerprinting (chacha20poly1305, hkdf, hmac, zeroize).
    # +1 audited pure-Rust image crate (png/jpeg/gif/webp, zero C FFI) for bounded blob thumbnails.
    # +2 audited async WebSocket crates (tokio-tungstenite, futures-util) for packages/computer CDP.
    # +2 audited pure-Rust RustCrypto crates (aes-gcm, p256) for RFC 8291/8292 Web Push & RFC 9180 HPKE.
    # +1 audited pure-Rust chrono-tz crate (IANA timezone DB, zero C FFI) for packages/automations DST-safe schedules.
    MAX_WORKSPACE_EXTERNAL_CRATES = 52
    AUDITED_WORKSPACE_EXTERNAL_CRATES = frozenset({
        "aes-gcm", "arc-swap", "async-trait", "axum", "base64", "boa_engine",
        "chacha20poly1305", "chrono", "chrono-tz", "clap", "dirs", "flate2", "futures-util",
        "globset", "grep-matcher", "grep-regex", "grep-searcher", "hex", "hkdf",
        "hmac", "ignore", "image", "infer", "json5", "nix", "notify", "p256",
        "process-wrap", "pulldown-cmark", "reqwest", "rusqlite", "rustls",
        "rustls-platform-verifier", "schemars", "serde", "serde_json",
        "serde_yaml", "sha2", "shellexpand", "shlex", "subtle", "tempfile",
        "tokio", "tokio-postgres", "tokio-postgres-rustls", "tokio-stream",
        "tokio-tungstenite", "tokio-util", "toml", "toml_edit", "walkdir",
        "zeroize",
    })
    MAX_MEMBER_DIRECT_PROD_CRATES = 2
    AUDITED_MEMBER_DIRECT_PROD_CRATES = frozenset({"strsim", "url"})
    MAX_MEMBER_DIRECT_DEV_CRATES = 2
    AUDITED_MEMBER_DIRECT_DEV_CRATES = frozenset({"proptest", "stateright"})

    def _audit_dep_spec(loc: str, key: str, val: object) -> str | None:
        if isinstance(val, dict):
            if "path" in val or val.get("workspace") is True:
                return None
            if "git" in val:
                add_finding("dep-budget", loc, f"external dependency `{key}` must not use a `git` source")
            if val.get("version") == "*":
                add_finding("dep-budget", loc, f"external dependency `{key}` must not use wildcard version `*`")
            pkg = val.get("package")
            return pkg if isinstance(pkg, str) and pkg else key
        if isinstance(val, str):
            if val.strip() == "*":
                add_finding("dep-budget", loc, f"external dependency `{key}` must not use wildcard version `*`")
            return key
        return key

    if _root_cargo_data is not None:
        _ws_deps = (
            _root_cargo_data.get("workspace", {}).get("dependencies", {})
            if isinstance(_root_cargo_data.get("workspace"), dict)
            else {}
        )
        _ws_ext: set[str] = set()
        if isinstance(_ws_deps, dict):
            for _dk, _dv in sorted(_ws_deps.items()):
                _crate = _audit_dep_spec("Cargo.toml", _dk, _dv)
                if _crate is not None:
                    _ws_ext.add(_crate)
        if len(_ws_ext) > MAX_WORKSPACE_EXTERNAL_CRATES:
            add_finding(
                "dep-budget",
                "Cargo.toml",
                f"{len(_ws_ext)} external crates in [workspace.dependencies] exceeds ceiling {MAX_WORKSPACE_EXTERNAL_CRATES}",
            )
        _unaudited_ws = sorted(_ws_ext - AUDITED_WORKSPACE_EXTERNAL_CRATES)
        if _unaudited_ws:
            add_finding(
                "dep-budget",
                "Cargo.toml",
                f"unaudited external crate(s) in [workspace.dependencies]: {', '.join(_unaudited_ws)} (justify & update AUDITED_WORKSPACE_EXTERNAL_CRATES)",
            )
        _mem_prod: set[str] = set()
        _mem_dev: set[str] = set()
        for _cp, _crel in _oss_cargo_files:
            if _crel == "Cargo.toml":
                continue
            try:
                _cdata = tomllib.loads(_cp.read_text(encoding="utf-8"))
            except Exception as exc:
                add_finding("dep-budget", _crel, f"failed to parse Cargo.toml: {exc}")
                continue
            _dep_containers = [_cdata]
            if isinstance(_cdata.get("target"), dict):
                _dep_containers.extend(v for v in _cdata["target"].values() if isinstance(v, dict))
            for _cont in _dep_containers:
                for _sec in ("dependencies", "build-dependencies", "dev-dependencies"):
                    _tbl = _cont.get(_sec)
                    if not isinstance(_tbl, dict):
                        continue
                    for _dk, _dv in sorted(_tbl.items()):
                        _crate = _audit_dep_spec(_crel, _dk, _dv)
                        if _crate is None:
                            continue
                        if _sec == "dev-dependencies":
                            _mem_dev.add(_crate)
                            if _crate not in AUDITED_MEMBER_DIRECT_DEV_CRATES:
                                add_finding(
                                    "dep-budget",
                                    _crel,
                                    f"unaudited direct non-workspace dev-dependency `{_crate}` (declare in root [workspace.dependencies] with `workspace = true`)",
                                )
                        else:
                            _mem_prod.add(_crate)
                            if _crate not in AUDITED_MEMBER_DIRECT_PROD_CRATES:
                                add_finding(
                                    "dep-budget",
                                    _crel,
                                    f"unaudited direct non-workspace dependency `{_crate}` in [{_sec}] (declare in root [workspace.dependencies] with `workspace = true`)",
                                )
        if len(_mem_prod) > MAX_MEMBER_DIRECT_PROD_CRATES:
            add_finding("dep-budget", "Cargo.toml", f"{len(_mem_prod)} direct member external prod crates exceeds ceiling {MAX_MEMBER_DIRECT_PROD_CRATES}")
        if len(_mem_dev) > MAX_MEMBER_DIRECT_DEV_CRATES:
            add_finding("dep-budget", "Cargo.toml", f"{len(_mem_dev)} direct member external dev crates exceeds ceiling {MAX_MEMBER_DIRECT_DEV_CRATES}")

    release_yml = root / ".github" / "workflows" / "release.yml"
    if release_yml.is_file():
        rel_lines = release_yml.read_text(encoding="utf-8", errors="ignore").splitlines()
        run_blocks: list[list[tuple[int, str]]] = []
        cur_block: list[tuple[int, str]] | None = None
        run_indent = 0
        cmd_buf = ""
        cmd_ln = 0
        for lineno, raw in enumerate(rel_lines, 1):
            stripped = raw.strip()
            indent = len(raw) - len(raw.lstrip(" "))
            if cur_block is not None:
                if stripped and indent <= run_indent:
                    if cmd_buf:
                        cur_block.append((cmd_ln, cmd_buf))
                        cmd_buf = ""
                    run_blocks.append(cur_block)
                    cur_block = None
                else:
                    if not stripped or stripped.startswith("#"):
                        continue
                    if not cmd_buf:
                        cmd_ln = lineno
                    if stripped.endswith("\\"):
                        cmd_buf += stripped[:-1] + " "
                    else:
                        cur_block.append((cmd_ln, cmd_buf + stripped))
                        cmd_buf = ""
                    continue
            m_run = re.match(r"^(\s*(?:-\s+)?)run:\s*(.*)$", raw)
            if m_run:
                rest = m_run.group(2).strip()
                if rest in ("|", "|-", "|+", ">", ">-", ">+"):
                    cur_block = []
                    run_indent = len(raw) - len(raw.lstrip(" "))
                elif rest:
                    run_blocks.append([(lineno, rest)])
        if cur_block is not None:
            if cmd_buf:
                cur_block.append((cmd_ln, cmd_buf))
            run_blocks.append(cur_block)

        def _is_rel_repo_path(tok: str) -> bool:
            if not tok or tok.startswith(("-", "$", "/", "http://", "https://")):
                return False
            if "$" in tok or "{{" in tok or "}}" in tok:
                return False
            if tok in ("true", "false", "then", "do", "done", "fi", "else", "elif", "if", "!", "(", ")"):
                return False
            if tok.startswith("target/"):
                return False
            return True

        def _rel_path_exists(tok: str) -> bool:
            clean = tok[2:] if tok.startswith("./") else tok
            clean = clean.rstrip("/")
            if not clean:
                return True
            if any(ch in clean for ch in ("*", "?", "[")):
                return bool(pyglob.glob(str(root / clean)))
            return (root / clean).exists()

        for logical_cmds in run_blocks:
            in_external_dir = False
            subshell_depth = 0
            subshell_ext_depth: int | None = None
            ci = 0
            while ci < len(logical_cmds):
                ln, cmd = logical_cmds[ci]
                if cmd == "(":
                    subshell_depth += 1
                    ci += 1
                    continue
                if cmd == ")":
                    if subshell_ext_depth is not None and subshell_depth == subshell_ext_depth:
                        in_external_dir = False
                        subshell_ext_depth = None
                    subshell_depth = max(0, subshell_depth - 1)
                    ci += 1
                    continue
                m_if_f = re.match(r"^if\s+\[\[\s+-f\s+([^\s\]]+)\s+\]\]", cmd)
                if m_if_f:
                    cond_paths = [m_if_f.group(1).strip("'\"")]
                    cj = ci + 1
                    has_elif = False
                    while cj < len(logical_cmds) and not logical_cmds[cj][1].startswith("fi"):
                        m_elif_f = re.match(r"^elif\s+\[\[\s+-f\s+([^\s\]]+)\s+\]\]", logical_cmds[cj][1])
                        if m_elif_f:
                            has_elif = True
                            cond_paths.append(m_elif_f.group(1).strip("'\""))
                        cj += 1
                    if has_elif and not in_external_dir:
                        cands = [p for p in cond_paths if _is_rel_repo_path(p)]
                        if cands and not any(_rel_path_exists(p) for p in cands):
                            add_finding(
                                "release-workflow-paths",
                                f".github/workflows/release.yml:{ln}",
                                f"none of fallback paths exist: {', '.join(cands)}",
                            )
                    ci = cj + 1
                    continue
                try:
                    toks = shlex.split(cmd)
                except ValueError:
                    toks = cmd.split()
                if toks and toks[0] == "cd" and len(toks) >= 2:
                    if "$" in toks[1] or toks[1].startswith("/"):
                        in_external_dir = True
                        if subshell_depth > 0 and subshell_ext_depth is None:
                            subshell_ext_depth = subshell_depth
                    ci += 1
                    continue
                if in_external_dir:
                    ci += 1
                    continue
                for tok in toks:
                    if tok.startswith("./") and _is_rel_repo_path(tok[2:]) and not _rel_path_exists(tok):
                        add_finding("release-workflow-paths", f".github/workflows/release.yml:{ln}", f"missing local path `{tok}`")
                if "find" in toks:
                    fidx = toks.index("find")
                    for tok in toks[fidx + 1 :]:
                        if tok.startswith("-") or tok in ("!", "(", ")", "|", ";", "&&", "||"):
                            break
                        if _is_rel_repo_path(tok) and not _rel_path_exists(tok):
                            add_finding("release-workflow-paths", f".github/workflows/release.yml:{ln}", f"missing `find` path `{tok}`")
                if toks and toks[0] == "cp":
                    cp_args = [t for t in toks[1:] if not t.startswith("-")]
                    for tok in cp_args[:-1]:
                        if _is_rel_repo_path(tok) and not _rel_path_exists(tok):
                            add_finding("release-workflow-paths", f".github/workflows/release.yml:{ln}", f"missing `cp` source `{tok}`")
                if len(toks) >= 4 and toks[0] == "git" and toks[1] == "diff" and "--" in toks:
                    gidx = toks.index("--")
                    for tok in toks[gidx + 1 :]:
                        if tok in ("|", ";", "&&", "||"):
                            break
                        if _is_rel_repo_path(tok) and not _rel_path_exists(tok):
                            add_finding("release-workflow-paths", f".github/workflows/release.yml:{ln}", f"missing `git diff` path `{tok}`")
                if len(toks) >= 4 and toks[0] == "for" and toks[2] == "in":
                    for tok in toks[3:]:
                        ctok = tok.rstrip(";")
                        if ctok in ("do", "done", ""):
                            break
                        if _is_rel_repo_path(ctok) and not _rel_path_exists(ctok):
                            add_finding("release-workflow-paths", f".github/workflows/release.yml:{ln}", f"missing/unmatched loop path `{ctok}`")
                        if tok.endswith(";"):
                            break
                ci += 1

    # 11k-mobile: lockstep Cargo/mobile version sync & .github/workflows/ios.yml invariants.
    # Pure stdlib (no PyYAML or extra sidecar files) so isolated doctor.sh fixtures stay hermetic.
    _mob_semver_re = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
    _mob_ios_cfg = root / "clients" / "mobile" / "ios" / "Config" / "Signing.xcconfig"
    _mob_cargo = root / "Cargo.toml"

    def _read_ws_pkg_versions(cargo_path: Path) -> list[str]:
        if not cargo_path.is_file():
            return []
        in_sec = False
        vals: list[str] = []
        for raw in cargo_path.read_text(encoding="utf-8", errors="ignore").splitlines():
            if re.match(r"^[ \t]*\[\[.*\]\][ \t]*(?:#.*)?$", raw):
                in_sec = False
                continue
            mh = re.match(r"^[ \t]*\[([^\[\]]+)\][ \t]*(?:#.*)?$", raw)
            if mh:
                in_sec = re.sub(r"[ \t]*\.[ \t]*", ".", mh.group(1).strip()) == "workspace.package"
                continue
            if in_sec:
                mv = re.match(r"""^[ \t]*version[ \t]*=[ \t]*(["'])([^"']+)\1[ \t]*(?:#.*)?$""", raw)
                if mv:
                    vals.append(mv.group(2))
        return vals

    def _read_kv_versions(path: Path, pat: re.Pattern[str], comments: tuple[str, ...]) -> list[str]:
        vals: list[str] = []
        for raw in path.read_text(encoding="utf-8", errors="ignore").splitlines():
            if raw.lstrip(" \t").startswith(comments):
                continue
            mv = pat.match(raw)
            if mv:
                vals.append(mv.group(1))
        return vals

    _ws_vers = _read_ws_pkg_versions(_mob_cargo)
    _ws_ver: str | None = None
    if len(_ws_vers) > 1:
        add_finding("mobile-version-sync", "Cargo.toml", f"expected 1 [workspace.package].version, found {len(_ws_vers)}")
    elif len(_ws_vers) == 1:
        if not _mob_semver_re.fullmatch(_ws_vers[0]):
            add_finding("mobile-version-sync", "Cargo.toml", f"invalid [workspace.package].version `{_ws_vers[0]}` (expected X.Y.Z)")
        else:
            _ws_ver = _ws_vers[0]

    _mob_ver_targets = [
        (
            _mob_ios_cfg,
            "clients/mobile/ios/Config/Signing.xcconfig",
            "MARKETING_VERSION",
            re.compile(r"^[ \t]*MARKETING_VERSION[ \t]*=[ \t]*([^/\r\n]*?)[ \t]*(?://.*)?$"),
            ("//",),
        ),
    ]
    _present_mob_vers = [t for t in _mob_ver_targets if t[0].is_file()]
    if _present_mob_vers and not _ws_vers:
        add_finding("mobile-version-sync", "Cargo.toml", "missing [workspace.package].version required for mobile version lockstep")
    for _vp, _vrel, _vkey, _vpat, _vcomments in _present_mob_vers:
        _found_v = _read_kv_versions(_vp, _vpat, _vcomments)
        if len(_found_v) != 1:
            add_finding("mobile-version-sync", _vrel, f"expected exactly 1 {_vkey} entry, found {len(_found_v)}")
        elif not _mob_semver_re.fullmatch(_found_v[0]):
            add_finding("mobile-version-sync", _vrel, f"invalid {_vkey} `{_found_v[0]}` (expected X.Y.Z)")
        elif _ws_ver is not None and _found_v[0] != _ws_ver:
            add_finding(
                "mobile-version-sync",
                _vrel,
                f"{_vkey} `{_found_v[0]}` drifts from Cargo.toml [workspace.package].version `{_ws_ver}`",
            )

    _wf_dir = root / ".github" / "workflows"
    _ios_wf = _wf_dir / "ios.yml"
    _check_mob_wfs = _ios_wf.is_file() or (
        _wf_dir.is_dir() and (mobile_dir / "ios").is_dir()
    )
    if _check_mob_wfs:
        _wf_sha_re = re.compile(r"^[^@\s]+@[0-9a-f]{40}$")
        _wf_leak_re = spec_leak_re

        def _strip_yaml_comment(val: str) -> str:
            in_q: str | None = None
            for i, ch in enumerate(val):
                if in_q is not None:
                    if ch == in_q:
                        in_q = None
                elif ch in ("'", '"'):
                    in_q = ch
                elif ch == "#" and (i == 0 or val[i - 1].isspace()):
                    return val[:i].strip()
            return val.strip()

        def _unquote_yaml(val: str) -> str:
            s = _strip_yaml_comment(val)
            if len(s) >= 2 and s[0] == s[-1] and s[0] in ("'", '"'):
                return s[1:-1]
            return s

        def _parse_yaml_list_inline(val: str) -> list[str]:
            s = _strip_yaml_comment(val)
            if s.startswith("[") and s.endswith("]"):
                return [_unquote_yaml(x) for x in s[1:-1].split(",") if x.strip()]
            return []

        def _audit_mobile_workflow(
            wf_path: Path,
            wf_rel: str,
            release_job: str,
            touched_key: str,
            build_num_key: str,
            version_key: str,
            required_script: str,
        ) -> None:
            if not wf_path.is_file():
                add_finding("mobile-workflow-contract", wf_rel, "missing required mobile workflow")
                return
            lines = wf_path.read_text(encoding="utf-8", errors="ignore").splitlines()
            top_section = ""
            on_sub = ""
            on_list = ""
            has_push = False
            has_dispatch = False
            push_branches: set[str] = set()
            push_tags: set[str] = set()
            push_has_paths = False
            top_perms: dict[str, str] | None = None
            top_perms_scalar = ""
            top_conc: dict[str, str] = {}
            jobs: dict[str, dict[str, object]] = {}
            cur_job = ""
            job_sub = ""
            in_run = False
            run_indent = 0
            run_lines: list[tuple[int, str, str]] = []
            checkouts: list[dict[str, object]] = []
            cur_step_indent: int | None = None
            cur_checkout: dict[str, object] | None = None
            in_checkout_with = False
            has_build_num = False
            has_version_key = False
            full_text = "\n".join(lines)

            for ln, raw in enumerate(lines, 1):
                ml = _wf_leak_re.search(raw)
                if ml:
                    add_finding("mobile-workflow-contract", f"{wf_rel}:{ln}", f"forbidden internal reference `{ml.group(0)}`")
                stripped = raw.strip()
                indent = len(raw) - len(raw.lstrip(" "))
                if in_run:
                    if stripped and indent <= run_indent:
                        in_run = False
                    else:
                        run_lines.append((ln, cur_job, raw))
                        if "${{" in raw:
                            add_finding("mobile-workflow-contract", f"{wf_rel}:{ln}", "inline `${{ ... }}` expression forbidden in run block")
                        continue
                if not stripped or stripped.startswith("#"):
                    continue

                if indent == 0:
                    cur_job = ""
                    job_sub = ""
                    on_sub = ""
                    on_list = ""
                    cur_step_indent = None
                    cur_checkout = None
                    in_checkout_with = False
                    mk = re.match(r"^([A-Za-z0-9_-]+):\s*(.*)$", stripped)
                    if not mk:
                        top_section = ""
                        continue
                    top_section, rest = mk.group(1), _strip_yaml_comment(mk.group(2))
                    if top_section == "permissions":
                        if rest:
                            top_perms_scalar = rest
                        else:
                            top_perms = {}
                    continue

                if top_section == "on":
                    if indent == 2:
                        on_list = ""
                        mk = re.match(r"^([A-Za-z0-9_-]+):\s*(.*)$", stripped)
                        on_sub = mk.group(1) if mk else ""
                        if on_sub == "push":
                            has_push = True
                        elif on_sub == "workflow_dispatch":
                            has_dispatch = True
                    elif on_sub == "push" and indent == 4:
                        mk = re.match(r"^([A-Za-z0-9_-]+):\s*(.*)$", stripped)
                        if mk:
                            pk, pv = mk.group(1), mk.group(2)
                            on_list = pk
                            if pk in ("paths", "paths-ignore"):
                                push_has_paths = True
                            elif pk == "branches":
                                push_branches.update(_parse_yaml_list_inline(pv))
                            elif pk == "tags":
                                push_tags.update(_parse_yaml_list_inline(pv))
                    elif on_sub == "push" and indent >= 6 and stripped.startswith("- "):
                        item = _unquote_yaml(stripped[2:])
                        if on_list == "branches":
                            push_branches.add(item)
                        elif on_list == "tags":
                            push_tags.add(item)
                elif top_section == "permissions" and indent == 2 and top_perms is not None:
                    mk = re.match(r"^([A-Za-z0-9_-]+):\s*(.*)$", stripped)
                    if mk:
                        top_perms[mk.group(1)] = _unquote_yaml(mk.group(2))
                elif top_section == "concurrency" and indent == 2:
                    mk = re.match(r"^([A-Za-z0-9_-]+):\s*(.*)$", stripped)
                    if mk:
                        top_conc[mk.group(1)] = _unquote_yaml(mk.group(2))
                elif top_section == "jobs":
                    if indent == 2:
                        job_sub = ""
                        cur_step_indent = None
                        cur_checkout = None
                        in_checkout_with = False
                        mk = re.match(r"^([A-Za-z0-9_-]+):\s*$", _strip_yaml_comment(stripped))
                        cur_job = mk.group(1) if mk else ""
                        if cur_job:
                            jobs[cur_job] = {
                                "if": "",
                                "perms": None,
                                "perms_scalar": "",
                                "conc": {},
                                "env_text": [],
                                "run_text": [],
                            }
                    elif cur_job and indent == 4:
                        cur_step_indent = None
                        cur_checkout = None
                        in_checkout_with = False
                        mk = re.match(r"^([A-Za-z0-9_-]+):\s*(.*)$", stripped)
                        if mk:
                            job_sub, jv = mk.group(1), _strip_yaml_comment(mk.group(2))
                            jd = jobs[cur_job]
                            if job_sub == "if":
                                jd["if"] = _unquote_yaml(jv)
                            elif job_sub == "permissions":
                                if jv:
                                    jd["perms_scalar"] = jv
                                else:
                                    jd["perms"] = {}
                    elif cur_job and indent == 6 and job_sub == "permissions":
                        mk = re.match(r"^([A-Za-z0-9_-]+):\s*(.*)$", stripped)
                        jp = jobs[cur_job]["perms"]
                        if mk and isinstance(jp, dict):
                            jp[mk.group(1)] = _unquote_yaml(mk.group(2))
                    elif cur_job and indent == 6 and job_sub == "concurrency":
                        mk = re.match(r"^([A-Za-z0-9_-]+):\s*(.*)$", stripped)
                        jc = jobs[cur_job]["conc"]
                        if mk and isinstance(jc, dict):
                            jc[mk.group(1)] = _unquote_yaml(mk.group(2))
                    elif cur_job and job_sub == "steps" and indent >= 6:
                        step_body = stripped
                        if stripped.startswith("- ") and (cur_step_indent is None or indent <= cur_step_indent):
                            cur_step_indent = indent
                            cur_checkout = None
                            in_checkout_with = False
                            step_body = stripped[2:].lstrip()
                        elif cur_step_indent is not None and indent <= cur_step_indent + 2:
                            in_checkout_with = False
                        if cur_job:
                            jobs[cur_job]["env_text"].append(stripped)  # type: ignore[union-attr]
                        if re.match(rf"^{re.escape(build_num_key)}:\s*\$\{{\{{\s*github\.run_number\s*\}}\}}$", _strip_yaml_comment(step_body)):
                            has_build_num = True
                        if re.match(rf"^{re.escape(version_key)}:", step_body):
                            has_version_key = True
                        mu = re.match(r"^uses:\s*(.+)$", step_body)
                        if mu:
                            action_ref = _unquote_yaml(mu.group(1))
                            if not _wf_sha_re.fullmatch(action_ref):
                                add_finding("mobile-workflow-contract", f"{wf_rel}:{ln}", f"action `{action_ref}` must be pinned to a 40-hex commit SHA")
                            if action_ref.startswith("actions/checkout@"):
                                cur_checkout = {"ln": ln, "job": cur_job, "persist": None, "fetch_depth": None}
                                checkouts.append(cur_checkout)
                        elif cur_checkout is not None and _strip_yaml_comment(step_body) == "with:":
                            in_checkout_with = True
                        elif cur_checkout is not None and in_checkout_with:
                            mw = re.match(r"^([A-Za-z0-9_-]+):\s*(.*)$", step_body)
                            if mw:
                                wk, wv = mw.group(1), _unquote_yaml(mw.group(2))
                                if wk == "persist-credentials":
                                    cur_checkout["persist"] = wv
                                elif wk == "fetch-depth":
                                    cur_checkout["fetch_depth"] = wv
                        mr = re.match(r"^run:\s*(.*)$", step_body)
                        if mr:
                            rr = _strip_yaml_comment(mr.group(1))
                            if rr in ("|", "|-", "|+", ">", ">-", ">+"):
                                in_run = True
                                run_indent = indent
                            else:
                                run_lines.append((ln, cur_job, rr))
                                if "${{" in rr:
                                    add_finding("mobile-workflow-contract", f"{wf_rel}:{ln}", "inline `${{ ... }}` expression forbidden in run block")

            for ln, jn, rtxt in run_lines:
                if jn in jobs:
                    jobs[jn]["run_text"].append(rtxt)  # type: ignore[union-attr]
                if version_key in rtxt:
                    has_version_key = True
                for tok in re.findall(r"(?<![A-Za-z0-9_./-])(\./[A-Za-z0-9_./-]+)", rtxt):
                    if tok.endswith("/"):
                        continue
                    if not (root / tok[2:]).exists():
                        add_finding("mobile-workflow-contract", f"{wf_rel}:{ln}", f"missing local path `{tok}`")

            if not has_push or "main" not in push_branches or "mobile-v*" not in push_tags:
                add_finding("mobile-workflow-contract", wf_rel, "on.push must include branch `main` and tag `mobile-v*`")
            if push_has_paths:
                add_finding("mobile-workflow-contract", wf_rel, "on.push must omit paths/paths-ignore (use changes job so mobile-v* tags are never filtered)")
            if not has_dispatch:
                add_finding("mobile-workflow-contract", wf_rel, "missing `workflow_dispatch` trigger")
            if top_perms_scalar or top_perms != {"contents": "read"}:
                add_finding("mobile-workflow-contract", wf_rel, "top-level permissions must be strictly `contents: read`")
            top_cip = top_conc.get("cancel-in-progress", "")
            if top_cip not in ("false", "${{ github.event_name == 'pull_request' }}"):
                add_finding("mobile-workflow-contract", wf_rel, f"top-level concurrency.cancel-in-progress `{top_cip}` must only cancel pull_request (or be false)")
            if "github.run_id" not in top_conc.get("group", ""):
                add_finding("mobile-workflow-contract", wf_rel, "top-level concurrency.group must isolate non-PR runs with `github.run_id`")

            for jn, jd in sorted(jobs.items()):
                if jd["perms_scalar"] or jd["perms"] != {"contents": "read"}:
                    add_finding("mobile-workflow-contract", wf_rel, f"job `{jn}` permissions must be strictly `contents: read`")

            for req_job in ("changes", "build-and-test", release_job):
                if req_job not in jobs:
                    add_finding("mobile-workflow-contract", wf_rel, f"missing required job `{req_job}`")

            for co in checkouts:
                if co["persist"] != "false":
                    add_finding("mobile-workflow-contract", f"{wf_rel}:{co['ln']}", "actions/checkout must set `persist-credentials: false`")

            if "changes" in jobs:
                ch_env = "\n".join(jobs["changes"]["env_text"])  # type: ignore[arg-type]
                ch_run = "\n".join(jobs["changes"]["run_text"])  # type: ignore[arg-type]
                if not any(co["job"] == "changes" and co["fetch_depth"] == "0" for co in checkouts):
                    add_finding("mobile-workflow-contract", wf_rel, "job `changes` checkout must set `fetch-depth: 0`")
                for needle in ("github.event.before", "github.sha", "github.event.forced"):
                    if needle not in ch_env:
                        add_finding("mobile-workflow-contract", wf_rel, f"job `changes` must pass `{needle}`")
                for needle in ("./clients/mobile/scripts/release_meta.py", "detect-changes", "check-sync"):
                    if needle not in ch_run:
                        add_finding("mobile-workflow-contract", wf_rel, f"job `changes` must invoke `{needle}`")

            for guarded_job in ("build-and-test", release_job):
                if guarded_job not in jobs:
                    continue
                jc = jobs[guarded_job]["conc"]
                if not isinstance(jc, dict) or not jc.get("group") or jc.get("cancel-in-progress") != "false":
                    add_finding("mobile-workflow-contract", wf_rel, f"job `{guarded_job}` must set concurrency group with `cancel-in-progress: false`")
                jif = str(jobs[guarded_job]["if"])
                for needle in (
                    "refs/heads/main",
                    f"needs.changes.outputs.{touched_key} == 'true'",
                    "startsWith(github.ref, 'refs/tags/mobile-v')",
                    "workflow_dispatch",
                ):
                    if needle not in jif:
                        add_finding("mobile-workflow-contract", wf_rel, f"job `{guarded_job}` if-condition missing `{needle}`")
                if guarded_job == release_job and "pull_request" in jif:
                    add_finding("mobile-workflow-contract", wf_rel, f"release job `{release_job}` must not trigger on pull_request")

            if not has_build_num:
                add_finding("mobile-workflow-contract", wf_rel, f"missing monotonic `{build_num_key}: ${{{{ github.run_number }}}}`")
            if not has_version_key:
                add_finding("mobile-workflow-contract", wf_rel, f"missing `{version_key}` wiring")
            if required_script not in full_text:
                add_finding("mobile-workflow-contract", wf_rel, f"must invoke `{required_script}`")

        _audit_mobile_workflow(
            _ios_wf, ".github/workflows/ios.yml", "testflight", "ios_touched",
            "CURRENT_PROJECT_VERSION", "MARKETING_VERSION",
            "./clients/mobile/ios/scripts/archive_testflight.sh",
        )

    # 11p2: mobile-theme-parity — fail fast if clients/mobile/ theme assets, Concept B5 AppIcon.png,
    # Zone A token hygiene, native LaunchBackground wiring, or shared UI release triggers drift
    # from canonical clients/web/theme/{theme.ts,tokens.css,themes/*.css} and clients/web/src/logo.rs.
    _sync_theme_py = root / "clients" / "mobile" / "scripts" / "sync_theme.py"
    if run_mobile and _sync_theme_py.is_file():
        import importlib.util as _ilu
        _st_spec = _ilu.spec_from_file_location("_imp_sync_theme", _sync_theme_py)
        if _st_spec is not None and _st_spec.loader is not None:
            _st_mod = _ilu.module_from_spec(_st_spec)
            _st_spec.loader.exec_module(_st_mod)
            for _st_finding in _st_mod.audit_parity(root, check_bundle=False):
                add_finding("mobile-theme-parity", "clients/mobile/scripts/sync_theme.py", str(_st_finding))
        else:
            add_finding("mobile-theme-parity", "clients/mobile/scripts/sync_theme.py", "unable to load sync_theme.py")

    # 11p3: cloud-template-parity (specs/cloud.md §7.1, INV-CLOUD-14/15, T-CLOUD-15).
    # Delegates to tools/verify/verify_cloud_templates.sh --fast (render.py --check,
    # manifest.json SHA-256 parity, secret-free launch URLs, zero Rust crates in
    # tools/deploy/cloud/, AWS/GCP/Azure/systemd/cloud-init schema & workflow hygiene).
    _cloud_dir = root / "tools" / "deploy" / "cloud"
    if _cloud_dir.is_dir() and _diff_touches_prefix(
        "tools/deploy/cloud/",
        ".github/workflows/cloud-canary.yml",
        ".github/workflows/provider-auth-canary.yml",
        ".github/workflows/release.yml",
        ".github/workflows/ci.yml",
        "tools/verify/verify_cloud_templates.sh",
        "tools/verify/verify_cloud_1gib_e2e.sh",
        "tools/verify/doctor.sh",
    ):
        _cloud_verifier = root / "tools" / "verify" / "verify_cloud_templates.sh"
        if not _cloud_verifier.is_file():
            add_finding(
                "cloud-template-parity",
                "tools/verify/verify_cloud_templates.sh",
                "missing Tier 1 cloud template verifier while tools/deploy/cloud/ exists",
            )
        else:
            _cv_env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1")
            _cv_proc = subprocess.run(
                ["bash", str(_cloud_verifier), "--root", str(root), "--fast"],
                cwd=str(root),
                env=_cv_env,
                capture_output=True,
                text=True,
                timeout=60,
            )
            if _cv_proc.returncode != 0:
                _cv_lines = [
                    ln.strip()
                    for ln in (_cv_proc.stderr or _cv_proc.stdout).splitlines()
                    if ln.strip()
                ]
                _cv_emitted = False
                for _cv_ln in _cv_lines:
                    if _cv_ln.startswith("FAIL: "):
                        _cv_body = _cv_ln[len("FAIL: "):]
                        _cv_m = re.match(r"^([^:\s]+:\d+):\s*(.+)$", _cv_body)
                        if _cv_m:
                            add_finding("cloud-template-parity", _cv_m.group(1), _cv_m.group(2))
                        else:
                            add_finding("cloud-template-parity", "tools/deploy/cloud", _cv_body)
                        _cv_emitted = True
                if not _cv_emitted:
                    _cv_msg = "; ".join(_cv_lines[-5:]) or f"exit {_cv_proc.returncode}"
                    add_finding("cloud-template-parity", "tools/deploy/cloud", _cv_msg)

    # 11q: flywheel-rollback-attribution (shift-left guard for incident:canary_rollback:binary).
    # Every non-test rollback/canary-failure JSON payload in packages/flywheel/src/ must carry
    # non-tier, non-null `culprit_class` and `failed_targets` so unrelated failures never
    # collapse onto a bare BatchTier fingerprint (e.g. `binary`).
    _fw_src_dir = root / "packages" / "flywheel" / "src"
    if _fw_src_dir.is_dir() and _diff_touches_prefix("packages/flywheel/src/"):
        _fw_trace_re = re.compile(
            r"\bEVENT_TRACE_(?:FLYWHEEL_)?PROMOTE_TRAIN\b|trace\.flywheel_promote_train"
        )
        _fw_json_open_re = re.compile(r"\bjson!\s*\(\s*\{")
        _fw_rb_field_re = re.compile(
            r'"(?:canary_failed|rollback)"\s*:(?!\s*false\b)'
            r'|"(?:outcome|event|status)"\s*:\s*"[^"]*'
            r'(?:rollback|canary_fail|bisect_culprit|promote_failed)[^"]*"'
        )
        _fw_culprit_re = re.compile(r'"culprit_class"\s*:\s*([^,}\n]+)')
        _fw_bare_culprit_re = re.compile(
            r'^(?:"(?i:|binary|ui[_-]only|docs[_-]only)"'
            r"|null|None(?:::<[^>]*>)?|(?:serde_json::)?Value::Null"
            r"|BatchTier::\w+(?:\.as_str\(\))?"
            r"|(?:[A-Za-z0-9_]*_)?tier(?:\.as_str\(\))?)$"
        )
        _fw_targets_re = re.compile(r'"failed_targets"\s*:')
        _fw_block_comment_re = re.compile(r"/\*.*?\*/", re.S)
        for _fw_rs in sorted(_fw_src_dir.rglob("*.rs")):
            if not _fw_rs.is_file():
                continue
            _fw_rel = _fw_rs.relative_to(root).as_posix()
            if is_test_rs_file(_fw_rel):
                continue
            _fw_raw = _fw_rs.read_text(encoding="utf-8", errors="ignore")
            if not _fw_trace_re.search(_fw_raw):
                continue
            _fw_clean = strip_rust_literals_and_comments(_fw_raw)
            _fw_raw_lines = _fw_raw.splitlines()
            _fw_clean_lines = _fw_clean.splitlines()
            _fw_tmask = cfg_test_line_mask(_fw_clean_lines)
            for _m_json in _fw_json_open_re.finditer(_fw_clean):
                _start_ln = _fw_clean.count("\n", 0, _m_json.start())
                if _start_ln < len(_fw_tmask) and _fw_tmask[_start_ln]:
                    continue
                _depth = 1
                _pos = _m_json.end()
                while _pos < len(_fw_clean) and _depth > 0:
                    _ch = _fw_clean[_pos]
                    if _ch == "{":
                        _depth += 1
                    elif _ch == "}":
                        _depth -= 1
                    _pos += 1
                if _depth != 0:
                    continue
                _end_ln = _fw_clean.count("\n", 0, _pos)
                _blk = "\n".join(
                    strip_line_comment(_fw_raw_lines[_li])
                    for _li in range(_start_ln, min(_end_ln + 1, len(_fw_raw_lines)))
                )
                _blk = _fw_block_comment_re.sub(" ", _blk)
                if not _fw_rb_field_re.search(_blk):
                    continue
                _loc = f"{_fw_rel}:{_start_ln + 1}"
                _m_culp = _fw_culprit_re.search(_blk)
                if not _m_culp:
                    add_finding(
                        "flywheel-rollback-attribution",
                        _loc,
                        "promote-train rollback/canary-failure payload must include `culprit_class` (use `classify_promote_failure`)",
                    )
                else:
                    _rhs = _m_culp.group(1).strip()
                    if _fw_bare_culprit_re.match(_rhs):
                        add_finding(
                            "flywheel-rollback-attribution",
                            _loc,
                            f"promote-train rollback `culprit_class` must not be empty, null, or a bare tier (`{_rhs}`)",
                        )
                if not _fw_targets_re.search(_blk):
                    add_finding(
                        "flywheel-rollback-attribution",
                        _loc,
                        "promote-train rollback/canary-failure payload must include `failed_targets`",
                    )

# 11r: probe-route-compat (shift-left guard for incident:canary_rollback:stage_dev_exit_1).
# Runs in both full and --ui-only modes (so pre_push_audit.sh --fast catches clients/web/src/ diffs)
# and exits non-zero even under STRICT_ARCH=0 (so stacked merge-train checks block skew).
# Enforces:
#   (a) every non-test local HTTP probe in imp/src/, packages/flywheel/src/, and optional
#       downstream <stack>/deploy/src/ matches a mounted route/method in clients/web/src/;
#   (b) two-phase expand-contract across pending .git/.jj diffs: a single change or mutable
#       stack may not drop a route/method that was both mounted and probed in the base rev,
#       because the already-installed promoter binary still probes the candidate on it.
_DELIM_PAIR_RES = {
    ("(", ")"): re.compile(r"[()]"),
    ("[", "]"): re.compile(r"[\[\]]"),
    ("{", "}"): re.compile(r"[{}]"),
    ("<", ">"): re.compile(r"[<>]"),
}


def _find_matching_delim(clean: str, start: int, open_ch: str, close_ch: str) -> int:
    rx = _DELIM_PAIR_RES.get((open_ch, close_ch))
    if rx is None:
        rx = re.compile(f"[{re.escape(open_ch)}{re.escape(close_ch)}]")
    depth = 1
    for m in rx.finditer(clean, start):
        if m.group(0) == open_ch:
            depth += 1
        else:
            depth -= 1
            if depth == 0:
                return m.start()
    return -1


def _split_top_level_args(clean: str, start: int, end: int) -> list[tuple[int, int]]:
    spans: list[tuple[int, int]] = []
    depth = 0
    seg_start = start
    for pos in range(start, end):
        ch = clean[pos]
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
        elif ch == "," and depth == 0:
            spans.append((seg_start, pos))
            seg_start = pos + 1
    spans.append((seg_start, end))
    return spans


def _skip_ws(text: str, pos: int, end: int | None = None) -> int:
    lim = len(text) if end is None else end
    while pos < lim and text[pos].isspace():
        pos += 1
    return pos


def _skip_angles(text: str, start: int, end: int) -> int:
    """Given `text[start] == '<'`, return index past matching `>` or -1."""
    if start >= end or text[start] != "<":
        return -1
    depth = 1
    grp = 0
    pos = start + 1
    while pos < end:
        if text[pos : pos + 2] in ("=>", "->"):
            pos += 2
            continue
        ch = text[pos]
        if ch in "([{":
            grp += 1
        elif ch in ")]}":
            if grp == 0:
                return -1
            grp -= 1
        elif grp == 0:
            if ch == "<":
                depth += 1
            elif ch == ">":
                depth -= 1
                if depth == 0:
                    return pos + 1
            elif ch == ";":
                return -1
        pos += 1
    return -1


if _has_ui_router and _probe_vcs_specs and (
    not diff_scoped or _diff_touches_prefix("clients/web/src/", *(f"{_ps}/" for _ps in _probe_vcs_specs))
):
    _PROBE_PATH_RE = re.compile(
        r"^/(?:healthz|readyz|api/[A-Za-z0-9_./{}-]+|\.well-known/[A-Za-z0-9_./{}-]+)$"
    )
    _PROBE_FMT_TPL_RE = re.compile(
        r"^(?P<prefix>\{[A-Za-z0-9_]*\}|https?://(?:127\.0\.0\.1|localhost|\[::1\])(?::(?:\d+|\{[A-Za-z0-9_]*\}))?)"
        r"(?P<tail>/[^\"?#\s]*|\{[A-Za-z0-9_]*\})(?:[?#][^\"\s]*)?$"
    )
    _ROUTE_OPEN_RE = re.compile(r"\.\s*route(_service)?\s*\(")
    _FALLBACK_RE = re.compile(r"\.\s*fallback(?:_service)?\s*\(")
    _ROUTE_METHOD_RE = re.compile(
        r"\b(get|post|put|patch|delete|head|options|trace|any)(?:_service)?\s*\("
    )
    _METHOD_FILTER_RE = re.compile(
        r"\bMethodFilter::(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS|TRACE)\b"
    )
    _CONST_STR_CLEAN_RE = re.compile(
        r"\b(?:const|static)\s+([A-Za-z_][A-Za-z0-9_]*)\s*:[^=;{}]+=\s*;"
    )
    _CONST_STR_VAL_RE = re.compile(r'=\s*"([^"\n]*)"\s*;$')
    _STR_LIT_RE = re.compile(r'"([^"\n]*)"')
    _IDENT_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
    _HTTP_RECV_RE = re.compile(r"client|http|reqwest", re.I)
    _RECV_TAIL_RE = re.compile(r"([A-Za-z_][A-Za-z0-9_]*)\s*$")
    _FN_HDR_RE = re.compile(r"\bfn\s+[A-Za-z_][A-Za-z0-9_]*")
    _PROBE_FMT_HINT_RE = re.compile(
        r'"(?:\{[A-Za-z0-9_]*\}|https?://(?:127\.0\.0\.1|localhost|\[::1\])(?::(?:\d+|\{[A-Za-z0-9_]*\}))?)'
        r'(?:/(?:healthz|readyz|api/[^"?#\s]+|\.well-known/[^"?#\s]+)|/|\{[A-Za-z0-9_]*\})(?:[?#][^"\s]*)?"'
    )
    _CFG_TEST_HINT_RE = re.compile(r"#!?\s*\[\s*cfg\b[^\]]*\btest\b")
    _PROBE_EVENT_RE = re.compile(
        r"\bfor\s+(?P<for_var>[A-Za-z_][A-Za-z0-9_]*)\s+in\b"
        r"|\blet\s+(?:mut\s+)?(?P<let_var>[A-Za-z_][A-Za-z0-9_]*)\s*(?::\s*[^=;{}]+)?="
        r"|\b(?P<probe_ok>probe_http_ok)\s*\("
        r"|(?:\.|::)\s*(?P<meth>get|post|put|patch|delete|head)\s*\("
        r"|(?P<fmt>\bformat!\s*\()"
    )
    _LEAD_FMT_RE = re.compile(r"\s*(format!)\s*\(")
    _LEAD_REF_FMT_RE = re.compile(r"\s*&?\s*(format!)\s*\(")
    _LEAD_VAR_ARG_RE = re.compile(
        r"\s*&?\s*([A-Za-z_][A-Za-z0-9_]*)\s*(?:\.\s*(?:as_str|clone|to_string)\s*\(\s*\))?\s*[,)]"
    )
    _PROBE_DIFF_REM_RE = re.compile(
        r'/(?:api|healthz|readyz|\.well-known)\b|/["?#]|\}\{|\bformat!\b|\bprobe_http_ok\b'
        r"|(?:\.|::)\s*(?:get|post|put|patch|delete|head)\b"
    )
    _UI_DIFF_REM_RE = re.compile(
        r'\.(?:route|fallback)(?:_service)?\b|/(?:api|healthz|readyz|\.well-known)\b|/"'
        r"|\b(?:get|post|put|patch|delete|head|options|trace|any)(?:_service)?\b"
        r"|\bMethodFilter::"
    )
    _MASK_DIFF_ADD_RE = re.compile(r"#\[\s*cfg\b|/\*")
    _LEAD_BRACKET_RE = re.compile(r"\s*&?\s*\[")
    _LEAD_SEMI_RE = re.compile(r"\s*;")

    def _rust_nontest_views(raw: str) -> tuple[str, str]:
        no_comments, clean = _strip_rust_views(raw, need_no_comments=True)
        if not _CFG_TEST_HINT_RE.search(clean):
            return no_comments, clean
        clean_lines = clean.split("\n")
        nc_lines = no_comments.split("\n")
        tmask = cfg_test_line_mask(clean_lines)
        for idx, is_test in enumerate(tmask):
            if is_test:
                blank = " " * len(clean_lines[idx])
                clean_lines[idx] = blank
                nc_lines[idx] = blank
        return "\n".join(nc_lines), "\n".join(clean_lines)

    def _extract_const_strings(nc: str, clean: str) -> dict[str, str]:
        consts: dict[str, str] = {}
        for m_c in _CONST_STR_CLEAN_RE.finditer(clean):
            m_v = _CONST_STR_VAL_RE.search(nc[m_c.start() : m_c.end()])
            if m_v:
                consts[m_c.group(1)] = m_v.group(1)
        return consts

    def _extract_ui_routes(raw: str) -> tuple[dict[str, set[str]], bool]:
        if ("route" not in raw and "fallback" not in raw) or (
            not _ROUTE_OPEN_RE.search(raw) and not _FALLBACK_RE.search(raw)
        ):
            return {}, False
        nc, clean = _rust_nontest_views(raw)
        has_fb = bool(_FALLBACK_RE.search(clean))
        consts: dict[str, str] | None = None
        routes: dict[str, set[str]] = {}
        for m_rt in _ROUTE_OPEN_RE.finditer(clean):
            close_idx = _find_matching_delim(clean, m_rt.end(), "(", ")")
            if close_idx == -1:
                continue
            args = _split_top_level_args(clean, m_rt.end(), close_idx)
            if len(args) < 2:
                continue
            p_expr = nc[args[0][0] : args[0][1]].strip()
            r_path: str | None = None
            if len(p_expr) >= 3 and p_expr[0] == '"' and p_expr[-1] == '"' and p_expr[1] == "/":
                r_path = p_expr[1:-1]
            elif _IDENT_RE.match(p_expr):
                if consts is None:
                    consts = _extract_const_strings(nc, clean)
                if consts.get(p_expr, "").startswith("/"):
                    r_path = consts[p_expr]
            if not r_path:
                continue
            if m_rt.group(1):
                methods = {"ANY"}
            else:
                h_clean = clean[args[1][0] : args[1][1]]
                # Blank nested call/closure bodies so e.g. `map.get(...)` inside
                # `post(|map| ...)` is never misread as a mounted GET handler.
                top_chars: list[str] = []
                depth = 0
                for ch in h_clean:
                    if ch in "([{":
                        top_chars.append(ch if depth == 0 else " ")
                        depth += 1
                    elif ch in ")]}":
                        depth -= 1
                        top_chars.append(ch if depth == 0 else " ")
                    else:
                        top_chars.append(ch if depth == 0 else " ")
                top_h = "".join(top_chars)
                methods = {m.upper() for m in _ROUTE_METHOD_RE.findall(top_h)}
                if not methods and re.search(r"\bon(?:_service)?\s*\(", top_h):
                    methods = set(_METHOD_FILTER_RE.findall(h_clean))
                if not methods:
                    methods = {"ANY"}
            routes.setdefault(r_path, set()).update(methods)
        return routes, has_fb

    def _norm_probe_path(raw_path: str) -> str | None:
        base_p = raw_path.split("?", 1)[0].split("#", 1)[0]
        if base_p == "/" or _PROBE_PATH_RE.match(base_p):
            return base_p
        return None

    def _extract_probe_calls(raw: str) -> list[tuple[str | None, str, int]]:
        if "format!" not in raw:
            return []
        if not any(tok in raw for tok in ("/api/", "/healthz", "/readyz", "/.well-known/", '/"', "/?", "/#")):
            return []
        if not _PROBE_FMT_HINT_RE.search(raw):
            return []
        nc, clean = _rust_nontest_views(raw)
        hint_starts = [m.start() for m in _PROBE_FMT_HINT_RE.finditer(nc)]
        if not hint_starts:
            return []
        const_paths: dict[str, list[str]] | None = None

        def _get_const_paths() -> dict[str, list[str]]:
            nonlocal const_paths
            if const_paths is None:
                const_paths = {}
                for cname, cval in _extract_const_strings(nc, clean).items():
                    np = _norm_probe_path(cval)
                    if np is not None:
                        const_paths[cname] = [np]
            return const_paths

        local_paths: dict[str, list[str]] = {}
        active_urls: dict[str, tuple[list[str], int, bool]] = {}
        consumed_fmt: set[int] = set()
        emitted: list[tuple[str | None, str, int]] = []

        def _flush_url(name: str) -> None:
            entry = active_urls.pop(name, None)
            if entry is None:
                return
            u_paths, u_ln, used = entry
            if used:
                return
            for p in u_paths:
                if p != "/":
                    emitted.append((None, p, u_ln))

        def _flush_all_urls() -> None:
            for name in list(active_urls):
                _flush_url(name)

        def _parse_fmt_paths(paren_end: int) -> list[str]:
            close_idx = _find_matching_delim(clean, paren_end, "(", ")")
            if close_idx == -1:
                return []
            args = _split_top_level_args(clean, paren_end, close_idx)
            if not args:
                return []
            first = nc[args[0][0] : args[0][1]].strip()
            if len(first) < 2 or first[0] != '"' or first[-1] != '"':
                return []
            m_tpl = _PROBE_FMT_TPL_RE.match(first[1:-1])
            if not m_tpl:
                return []
            tail = m_tpl.group("tail")
            if tail.startswith("/"):
                np = _norm_probe_path(tail)
                return [np] if np is not None else []
            vname = tail[1:-1]
            if not vname:
                pos_idx = 2 if "{}" in m_tpl.group("prefix") else 1
                if pos_idx >= len(args):
                    return []
                cand = clean[args[pos_idx][0] : args[pos_idx][1]].strip().lstrip("&").strip()
                if not _IDENT_RE.match(cand):
                    return []
                vname = cand
            if vname in local_paths:
                return list(local_paths[vname])
            return list(_get_const_paths().get(vname, ()))

        fn_bounds = [0, *(m.start() for m in _FN_HDR_RE.finditer(clean)), len(clean)]
        hi = 0
        n_hints = len(hint_starts)
        for bi in range(len(fn_bounds) - 1):
            sp_start = fn_bounds[bi]
            sp_end = fn_bounds[bi + 1]
            while hi < n_hints and hint_starts[hi] < sp_start:
                hi += 1
            if hi >= n_hints:
                break
            if hint_starts[hi] >= sp_end or clean.find("format!", sp_start, sp_end) == -1:
                continue
            local_paths.clear()
            for m_ev in _PROBE_EVENT_RE.finditer(clean, sp_start, sp_end):
                if m_ev.group("for_var") is not None:
                    fvar = m_ev.group("for_var")
                    local_paths.pop(fvar, None)
                    m_br = _LEAD_BRACKET_RE.match(clean, m_ev.end())
                    if m_br:
                        br_open = m_br.end()
                        br_close = _find_matching_delim(clean, br_open, "[", "]")
                        if br_close != -1:
                            vals = [
                                np
                                for lit in _STR_LIT_RE.findall(nc[br_open:br_close])
                                if (np := _norm_probe_path(lit)) is not None
                            ]
                            if vals:
                                local_paths[fvar] = vals
                elif m_ev.group("let_var") is not None:
                    lvar = m_ev.group("let_var")
                    if lvar == "_":
                        continue
                    _flush_url(lvar)
                    local_paths.pop(lvar, None)
                    m_fmt = _LEAD_FMT_RE.match(clean, m_ev.end())
                    if m_fmt:
                        fmt_start = m_fmt.start(1)
                        paths = _parse_fmt_paths(m_fmt.end())
                        if paths:
                            ln = clean.count("\n", 0, m_ev.start()) + 1
                            active_urls[lvar] = (paths, ln, False)
                            consumed_fmt.add(fmt_start)
                    else:
                        m_semi = _LEAD_SEMI_RE.match(clean, m_ev.end())
                        if m_semi:
                            rhs = nc[m_ev.end() : m_semi.end() - 1].strip()
                            if len(rhs) >= 2 and rhs[0] == '"' and rhs[-1] == '"':
                                np = _norm_probe_path(rhs[1:-1])
                                if np is not None:
                                    local_paths[lvar] = [np]
                elif m_ev.group("probe_ok") is not None or m_ev.group("meth") is not None:
                    is_probe_ok = m_ev.group("probe_ok") is not None
                    method = "GET" if is_probe_ok else m_ev.group("meth").upper()
                    if is_probe_ok or method != "GET":
                        is_http_recv = True
                    else:
                        m_recv = _RECV_TAIL_RE.search(clean, max(0, m_ev.start() - 256), m_ev.start())
                        is_http_recv = bool(m_recv and _HTTP_RECV_RE.search(m_recv.group(1)))
                    m_fmt = _LEAD_REF_FMT_RE.match(clean, m_ev.end())
                    if m_fmt:
                        fmt_start = m_fmt.start(1)
                        paths = _parse_fmt_paths(m_fmt.end())
                        if paths:
                            ln = clean.count("\n", 0, m_ev.start()) + 1
                            for p in paths:
                                if p == "/" and not is_http_recv:
                                    continue
                                emitted.append((method, p, ln))
                                consumed_fmt.add(fmt_start)
                    elif is_http_recv:
                        m_var = _LEAD_VAR_ARG_RE.match(clean, m_ev.end())
                        if m_var and m_var.group(1) in active_urls:
                            u_name = m_var.group(1)
                            u_paths, u_ln, _ = active_urls[u_name]
                            active_urls[u_name] = (u_paths, u_ln, True)
                            ln = clean.count("\n", 0, m_ev.start()) + 1
                            for p in u_paths:
                                emitted.append((method, p, ln))
                elif m_ev.group("fmt") is not None:
                    if m_ev.start() in consumed_fmt:
                        continue
                    paths = [p for p in _parse_fmt_paths(m_ev.end()) if p != "/"]
                    if paths:
                        ln = clean.count("\n", 0, m_ev.start()) + 1
                        for p in paths:
                            emitted.append((None, p, ln))
            _flush_all_urls()

        # Deduplicate per file; drop untyped (None, path) when a typed method exists.
        typed_paths = {p for meth, p, _ in emitted if meth is not None}
        dedup: dict[tuple[str | None, str], int] = {}
        for meth, p, ln in emitted:
            if meth is None and p in typed_paths:
                continue
            dedup.setdefault((meth, p), ln)
        return [(meth, p, ln) for (meth, p), ln in sorted(dedup.items(), key=lambda kv: (kv[1], kv[0][1], kv[0][0] or ""))]

    def _method_matches(allowed: set[str], method: str | None) -> bool:
        if method is None:
            return bool(allowed)
        if "ANY" in allowed or method in allowed:
            return True
        return method == "HEAD" and "GET" in allowed

    def _route_matches(
        routes: dict[str, set[str]], has_fb: bool, method: str | None, path: str
    ) -> bool:
        if path == "/":
            if "/" in routes and _method_matches(routes["/"], method):
                return True
            return has_fb and method in (None, "GET", "HEAD")
        if path in routes and _method_matches(routes[path], method):
            return True
        p_segs = path.split("/")
        for r_path, allowed in routes.items():
            if "{" not in r_path or not _method_matches(allowed, method):
                continue
            r_segs = r_path.split("/")
            if r_segs[-1].startswith("{*") and r_segs[-1].endswith("}"):
                if len(p_segs) < len(r_segs) or (len(p_segs) == len(r_segs) and not p_segs[-1]):
                    continue
                cmp_r, cmp_p = r_segs[:-1], p_segs[: len(r_segs) - 1]
            else:
                if len(r_segs) != len(p_segs):
                    continue
                cmp_r, cmp_p = r_segs, p_segs
            if all(
                rs == ps or (rs.startswith("{") and rs.endswith("}") and bool(ps))
                for rs, ps in zip(cmp_r, cmp_p)
            ):
                return True
        return False

    def _vcs_show_base_file(base: _VcsBase, rel: str) -> tuple[str | None, str | None]:
        kind, vbin, vroot, pref, rev, _ = base
        if kind == "jj":
            cmd = [vbin, "--no-pager", "--color=never", "--ignore-working-copy", "file", "show", "-r", rev, "--", rel]
            res = subprocess.run(cmd, cwd=str(vroot), capture_output=True, text=True, errors="ignore")
        else:
            cmd = [vbin, "-C", str(vroot), "show", f"{rev}:{pref}{rel}"]
            res = subprocess.run(cmd, capture_output=True, text=True, errors="ignore")
        if res.returncode != 0:
            detail = (res.stderr or res.stdout).strip().splitlines()
            msg = detail[-1] if detail else f"rc={res.returncode}"
            return None, f"`{kind}` failed to read base revision `{rev}` for `{rel}`: {msg}"
        return res.stdout, None

    def _vcs_filter_diff_candidates(
        base: _VcsBase, rels: list[str], rem_re: re.Pattern[str]
    ) -> tuple[list[str], str | None]:
        if len(rels) <= 1:
            return list(rels), None
        kind, vbin, vroot, pref, rev, _ = base
        if kind == "jj":
            cmd = [
                vbin, "--no-pager", "--color=never", "--ignore-working-copy",
                "diff", "--git", "--context=0", "--from", rev, "--to", "@", "--", *rels,
            ]
            res = subprocess.run(cmd, cwd=str(vroot), capture_output=True, text=True, errors="ignore")
        else:
            cmd = [
                vbin, "-C", str(vroot), "-c", "core.quotepath=false",
                "diff", "--no-renames", "--no-color", "-U0", rev, "--",
                *(f"{pref}{r}" for r in rels),
            ]
            res = subprocess.run(cmd, capture_output=True, text=True, errors="ignore")
        if res.returncode != 0:
            detail = (res.stderr or res.stdout).strip().splitlines()
            msg = detail[-1] if detail else f"rc={res.returncode}"
            return [], f"`{kind}` diff against `{rev}` failed: {msg}"
        rel_set = set(rels)
        hits: set[str] = set()
        cur_rel: str | None = None
        in_hunk = False
        for line in res.stdout.splitlines():
            if line.startswith("diff --git "):
                cur_rel = None
                in_hunk = False
            elif not in_hunk and line.startswith("--- "):
                hdr = line[4:].split("\t", 1)[0].strip()
                if hdr.startswith("a/"):
                    p = hdr[2:]
                    if pref and p.startswith(pref):
                        p = p[len(pref) :]
                    cur_rel = p if p in rel_set else None
                else:
                    cur_rel = None
            elif line.startswith("@@ "):
                in_hunk = True
            elif not in_hunk or cur_rel is None:
                continue
            elif line.startswith("-") and rem_re.search(line[1:]):
                hits.add(cur_rel)
            elif line.startswith("+") and _MASK_DIFF_ADD_RE.search(line[1:]):
                hits.add(cur_rel)
        return sorted(hits), None

    def _iter_nontest_rs(base_dir: Path, base_rel: str, *, allow_file_symlinks: bool) -> list[tuple[str, str]]:
        """List sorted (rel_posix, abs_path) non-test .rs files via scandir d_type."""
        found: list[tuple[str, str]] = []
        stack: list[tuple[str, str]] = [(str(base_dir), base_rel)]
        while stack:
            dpath, drel = stack.pop()
            with os.scandir(dpath) as it:
                for ent in it:
                    name = ent.name
                    if ent.is_dir(follow_symlinks=False):
                        stack.append((ent.path, f"{drel}/{name}"))
                    elif name.endswith(".rs") and ent.is_file(follow_symlinks=allow_file_symlinks):
                        rel = f"{drel}/{name}"
                        if not is_test_rs_file(rel):
                            found.append((rel, ent.path))
        found.sort()
        return found

    _cur_routes: dict[str, set[str]] = {}
    _cur_has_fb = False
    for _ui_rel, _ui_path in _iter_nontest_rs(_ui_src_dir, "clients/web/src", allow_file_symlinks=True):
        _f_routes, _f_fb = _extract_ui_routes(Path(_ui_path).read_text(encoding="utf-8", errors="ignore"))
        for _rp, _ms in _f_routes.items():
            _cur_routes.setdefault(_rp, set()).update(_ms)
        _cur_has_fb = _cur_has_fb or _f_fb

    # (a) Static parity: every current probe call must match a mounted clients/web/src/ route.
    _probe_rs_files = [
        item
        for _pdir_rel in _probe_src_dirs
        for item in _iter_nontest_rs(root / _pdir_rel, _pdir_rel, allow_file_symlinks=False)
    ]
    _prefetch_bytes(_ppath for _, _ppath in _probe_rs_files)
    for _prel, _ppath in _probe_rs_files:
        _p_calls = _extract_probe_calls(Path(_ppath).read_text(encoding="utf-8", errors="ignore"))
        for _meth, _path, _ln in _p_calls:
            if not _route_matches(_cur_routes, _cur_has_fb, _meth, _path):
                _label = f"{_meth} {_path}" if _meth else _path
                add_finding(
                    "probe-route-compat",
                    f"{_prel}:{_ln}",
                    f"probe targets `{_label}`, which is not mounted in clients/web/src/ (add the route/method or update the probe)",
                )

    # (b) Two-phase expand-contract across pending .git/.jj changes (0 extra VCS calls
    #     unless both clients/web/src/ and a probe source dir have modified/deleted/renamed files).
    _resolve_pending_vcs()
    if _pending_vcs_err:
        add_finding(
            "probe-route-compat",
            "clients/web/src",
            f"failed to inspect pending VCS changes for probe-route expand-contract check: {_pending_vcs_err}",
        )
    else:
        _seen_skew: set[tuple[str, str | None, str]] = set()
        for _base in _pending_vcs_bases:
            _bchanged = _base.base_changed
            _ui_bc = sorted(
                r for r in _bchanged
                if r.startswith("clients/web/src/") and r.endswith(".rs") and not is_test_rs_file(r)
            )
            _probe_bc = sorted(
                r for r in _bchanged
                if any(r.startswith(f"{d}/") for d in _probe_vcs_specs)
                and r.endswith(".rs")
                and not is_test_rs_file(r)
            )
            if not _ui_bc or not _probe_bc:
                continue
            _probe_cands, _pdiff_err = _vcs_filter_diff_candidates(_base, _probe_bc, _PROBE_DIFF_REM_RE)
            if _pdiff_err:
                add_finding("probe-route-compat", "clients/web/src", _pdiff_err)
                continue
            _missing_base: list[tuple[str, int, str | None, str]] = []
            for _prel in _probe_cands:
                _btxt, _berr = _vcs_show_base_file(_base, _prel)
                if _berr is not None or _btxt is None:
                    add_finding("probe-route-compat", _prel, _berr or "missing base file")
                    continue
                for _meth, _path, _ln in _extract_probe_calls(_btxt):
                    if not _route_matches(_cur_routes, _cur_has_fb, _meth, _path):
                        _missing_base.append((_prel, _ln, _meth, _path))
            if not _missing_base:
                continue
            _ui_cands, _udiff_err = _vcs_filter_diff_candidates(_base, _ui_bc, _UI_DIFF_REM_RE)
            if _udiff_err:
                add_finding("probe-route-compat", "clients/web/src", _udiff_err)
                continue
            _ui_cands.sort(key=lambda r: (0 if r in ("clients/web/src/api.rs", "clients/web/src/server.rs") else 1, r))
            _base_routes: dict[str, set[str]] = {}
            _base_has_fb = False
            for _urel in _ui_cands:
                if all(_route_matches(_base_routes, _base_has_fb, m, p) for _, _, m, p in _missing_base):
                    break
                _utxt, _uerr = _vcs_show_base_file(_base, _urel)
                if _uerr is not None or _utxt is None:
                    add_finding("probe-route-compat", _urel, _uerr or "missing base file")
                    continue
                _ur, _ufb = _extract_ui_routes(_utxt)
                for _rp, _ms in _ur.items():
                    _base_routes.setdefault(_rp, set()).update(_ms)
                _base_has_fb = _base_has_fb or _ufb
            for _prel, _ln, _meth, _path in _missing_base:
                if (_prel, _meth, _path) in _seen_skew:
                    continue
                if _route_matches(_base_routes, _base_has_fb, _meth, _path):
                    _seen_skew.add((_prel, _meth, _path))
                    _label = f"{_meth} {_path}" if _meth else _path
                    add_finding(
                        "probe-route-compat",
                        f"{_prel}:{_ln}",
                        f"pending change removes `{_label}` from clients/web/src/ while the base revision still probes it "
                        f"(two-phase expand-contract required: switch probes and promote the new binary first, "
                        f"then remove the legacy route in a follow-up change)",
                    )

# 11s: review-gate-quorum-compat (shift-left guard for cross-stack ReviewGate default-quorum
# drift and stale downstream store-plugin test fixtures).
# Runs in full mode when packages/swarm/src/review_gate.rs exists and exits non-zero even under
# STRICT_ARCH=0 (so stacked merge-train checks block unreviewed fixture regressions).
# Enforces:
#   (a) DEFAULT_REQUIRED_APPROVALS parity across packages/swarm/src/review_gate.rs (sole owner),
#       packages/swarm/plugin.toml (`review_gate` group schema default), and
#       packages/tasks/src/review.rs (when present);
#   (b) when default quorum > 0, no ReviewGate-gated OSS or downstream `<stack>` test function
#       (in-proc `install_hook_plugin`, local store-returning helper, or OOP `[plugins.swarm]`
#       `enabled = true` + store open) expects a `status:approved`/`status:done` transition to
#       succeed while omitting `required_approvals` with fewer than quorum visible approvals, or
#       downgrading to `required_approvals: 0` as a non-human caller after an earlier put with
#       omitted or positive quorum.
_rg_src_path = root / "packages" / "swarm" / "src" / "review_gate.rs"
if not ui_only and run_rust and _rg_src_path.is_file():
    _RG_CAT = "review-gate-quorum-compat"
    _RG_CONST_RE = re.compile(
        r"\bpub\s+const\s+DEFAULT_REQUIRED_APPROVALS\s*:\s*(?:u\d+|usize)\s*=\s*([0-9][0-9_]*)\s*;"
    )
    _rg_src_clean = strip_rust_literals_and_comments(
        _rg_src_path.read_text(encoding="utf-8", errors="ignore")
    )
    _rg_m_const = _RG_CONST_RE.search(_rg_src_clean)
    _rg_default_q: int | None = None
    if _rg_m_const is None:
        add_finding(
            _RG_CAT,
            "packages/swarm/src/review_gate.rs",
            "missing integer-literal `pub const DEFAULT_REQUIRED_APPROVALS`",
        )
    else:
        _rg_default_q = int(_rg_m_const.group(1).replace("_", ""))
        _rg_manifest_path = root / "packages" / "swarm" / "plugin.toml"
        if _rg_manifest_path.is_file():
            _rg_mdata = _parse_manifest_toml(_rg_manifest_path)
            if isinstance(_rg_mdata, dict):
                _rg_grp = next(
                    (
                        g
                        for g in (_rg_mdata.get("groups") or [])
                        if isinstance(g, dict) and g.get("name") == "review_gate"
                    ),
                    None,
                )
                _rg_prop = None
                if isinstance(_rg_grp, dict):
                    _rg_schema = _rg_grp.get("config_schema")
                    _rg_props = _rg_schema.get("properties") if isinstance(_rg_schema, dict) else None
                    if isinstance(_rg_props, dict):
                        _rg_prop = _rg_props.get("default_required_approvals")
                _rg_mval = _rg_prop.get("default") if isinstance(_rg_prop, dict) else None
                if not (isinstance(_rg_mval, int) and not isinstance(_rg_mval, bool) and _rg_mval >= 0):
                    add_finding(
                        _RG_CAT,
                        "packages/swarm/plugin.toml",
                        "missing non-negative integer `review_gate` `default_required_approvals.default` "
                        f"(expected {_rg_default_q} to match packages/swarm/src/review_gate.rs)",
                    )
                elif _rg_mval != _rg_default_q:
                    add_finding(
                        _RG_CAT,
                        "packages/swarm/plugin.toml",
                        f"`review_gate` `default_required_approvals.default` ({_rg_mval}) drifts from "
                        f"packages/swarm/src/review_gate.rs `DEFAULT_REQUIRED_APPROVALS` ({_rg_default_q})",
                    )
            elif tomllib is not None:
                add_finding(
                    _RG_CAT,
                    "packages/swarm/plugin.toml",
                    "failed to parse TOML while checking `review_gate` `default_required_approvals.default`",
                )
            else:
                _rg_mtxt = _rg_manifest_path.read_text(encoding="utf-8", errors="ignore")
                _rg_mf = re.search(
                    r"(?m)^\s*default_required_approvals\s*=\s*\{[^}\n]*\bdefault\s*=\s*(\d+)\b",
                    _rg_mtxt,
                )
                if _rg_mf is None or int(_rg_mf.group(1)) != _rg_default_q:
                    add_finding(
                        _RG_CAT,
                        "packages/swarm/plugin.toml",
                        "`review_gate` `default_required_approvals.default` drifts from "
                        f"packages/swarm/src/review_gate.rs `DEFAULT_REQUIRED_APPROVALS` ({_rg_default_q})",
                    )

        _rg_tasks_path = root / "packages" / "tasks" / "src" / "review.rs"
        if _rg_tasks_path.is_file():
            _rg_tasks_clean = strip_rust_literals_and_comments(
                _rg_tasks_path.read_text(encoding="utf-8", errors="ignore")
            )
            _rg_tm = _RG_CONST_RE.search(_rg_tasks_clean)
            if _rg_tm is None:
                add_finding(
                    _RG_CAT,
                    "packages/tasks/src/review.rs",
                    "missing integer-literal `pub const DEFAULT_REQUIRED_APPROVALS` "
                    f"(expected {_rg_default_q} to match packages/swarm/src/review_gate.rs)",
                )
            else:
                _rg_tval = int(_rg_tm.group(1).replace("_", ""))
                if _rg_tval != _rg_default_q:
                    _rg_tln = _rg_tasks_clean.count("\n", 0, _rg_tm.start()) + 1
                    add_finding(
                        _RG_CAT,
                        f"packages/tasks/src/review.rs:{_rg_tln}",
                        f"`DEFAULT_REQUIRED_APPROVALS` ({_rg_tval}) drifts from "
                        f"packages/swarm/src/review_gate.rs `DEFAULT_REQUIRED_APPROVALS` ({_rg_default_q})",
                    )

    if _rg_default_q is not None and _rg_default_q > 0:
        _RG_FILE_DONE_RE = re.compile(
            r'STATUS_DONE|STATUS_APPROVED|status:done|status:approved|"status"\s*:\s*"(?:done|approved)"'
        )
        _RG_OOP_OPEN_RE = re.compile(
            r"\b(?:METHOD_STORE_OPEN|METHOD_STORE_COMMIT|load_oop_store_plugins"
            r"|[A-Za-z0-9_]*StoreOpenParams|open_store_with_config)\b"
        )
        _RG_OOP_RPC_RE = re.compile(
            r"\b(?:METHOD_STORE_OPEN|METHOD_STORE_COMMIT|[A-Za-z0-9_]*StoreOpenParams)\b"
        )
        _RG_PLUGIN_TYPE_RE = re.compile(r"\b(?:Swarm|ReviewGate)\b")
        _RG_FN_RE = re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)\s*([(<])")
        _RG_NON_WS_RE = re.compile(r"\S")
        _RG_STMT_TOK_RE = re.compile(r"[()\[\]{};]")
        _RG_BRACKET_TOK_RE = re.compile(r"[()\[\]{}]")
        _RG_ITEM_KW_RE = re.compile(
            r"(?:pub(?:\s*\([^)]*\))?\s+)?(?:const\s+|async\s+|unsafe\s+|extern\s+)*"
            r"(?:fn|struct|enum|impl|mod|trait)\b"
        )
        _RG_MACRO_BRACE_RE = re.compile(
            r"(?:[A-Za-z_][A-Za-z0-9_]*::)*[A-Za-z_][A-Za-z0-9_]*!\s*(?:[A-Za-z_][A-Za-z0-9_]*\s*)?\{"
        )
        _RG_CTRL_KW_RE = re.compile(r"(for|if|while|loop|else|match|unsafe|async)\b")
        _RG_FOR_ITER_RE = re.compile(r"for\b.*?\bin\b", re.S)
        _RG_RANGE_RE = re.compile(r"^(\d+)\s*\.\.(=?)\s*(\d+)$")
        _RG_IDENT_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
        _RG_BARE_STR_RE = re.compile(r'^"([^"\\\n]*)"$')
        _RG_STR_OPEN_RE = re.compile(r'b?r#*"|b?"')
        _RG_INSTALL_RE = re.compile(r"\b([A-Za-z_][A-Za-z0-9_]*)\s*\.\s*install_hook_plugin\s*\(")
        _RG_TOGGLE_RE = re.compile(r"\b([A-Za-z_][A-Za-z0-9_]*)\s*\.\s*set_plugin_groups_enabled\s*\(")
        _RG_WITH_REQ_RE = re.compile(r"\bwith_required_approvals\s*\(\s*([^)]*)\)")
        _RG_DEF_REQ_RE = re.compile(r'"?default_required_approvals"?\s*[:=]\s*([^,}\n;)]+)')
        _RG_STRUCT_OPEN_RE = re.compile(r"\bReviewGate\s*\{")
        _RG_JSON_RG_RE = re.compile(r'"review_gate"\s*:\s*\{([^{}]*)\}')
        _RG_DISABLED_RE = re.compile(
            r"\breview_gate\s*\.\s*enabled\s*=\s*false\b"
            r'|\bdisabled\b[^;]{0,160}(?:"review_gate"|\bREVIEW_GATE_NAME\b)'
        )
        _RG_FROM_CFG_RE = re.compile(r"\bfrom_config_value\s*\(\s*&?\s*([A-Za-z_][A-Za-z0-9_]*)\s*\)")
        _RG_LET_RE = re.compile(r"^\s*let\s+(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*(?::\s*[^=]+)?=\s*")
        _RG_LET_TUP_RE = re.compile(r"^\s*let\s*\(([^()]+)\)\s*(?::\s*[^=]+)?=\s*")
        _RG_MUT_CFG_RE = re.compile(
            r"^\s*([A-Za-z_][A-Za-z0-9_]*)\s*\.\s*(?:review_gate|default_required_approvals|disabled|enabled)\b"
        )
        _RG_UNHOOKED_NEW_RE = re.compile(
            r"^(?:[A-Za-z0-9_]+::)*(?:in_memory_store|Store::from_backend|Store::open[A-Za-z0-9_]*|Store::new)\s*\("
        )
        _RG_CLONE_RE = re.compile(r"^([A-Za-z_][A-Za-z0-9_]*)\s*\.\s*clone\s*\(\s*\)\s*$")
        _RG_CALL_HEAD_RE = re.compile(r"^([A-Za-z_][A-Za-z0-9_]*)\s*\(")
        _RG_RPC_ARG_RE = re.compile(r"^(?:client|peer|rpc|conn)$")
        _RG_BACKEND_COMMIT_RE = re.compile(
            r"^([A-Za-z_][A-Za-z0-9_]*)\s*\.\s*backend\s*\(\s*\)\s*\.\s*commit\s*\("
        )
        _RG_STORE_METH_RE = re.compile(
            r"^([A-Za-z_][A-Za-z0-9_]*)\s*\.\s*"
            r"(node_put|node_delete|commit_as|commit|edge_put_kind|edge_put|tag_add|add_tags"
            r"|node_patch|patch_node|call_typed|call)\s*(?:::\s*<[^()]*>\s*)?\("
        )
        _RG_ERR_OUTER_RE = re.compile(r"\.\s*(?:is_err|unwrap_err|expect_err)\b")
        _RG_OK_OUTER_RE = re.compile(r"\.\s*(?:unwrap|expect|is_ok)\b|\?\s*$")
        _RG_OP_STRUCT_RE = re.compile(
            r"\b(PutNode|NodePutReq|PatchNode|AddTags|RemoveTags|DeleteNode|PutEdge|DeleteEdge"
            r"|TaskReviewReq|TaskReviewArgs|TaskCreateReq|TaskCreateArgs|TaskUpdateReq|TaskUpdateArgs)\s*\{"
        )
        _RG_EDGE_CALL_RE = re.compile(r"\.\s*(?:edge_put_kind|edge_put)\s*\(")
        _RG_PUT_HELPER_NAME_RE = re.compile(
            r"^(?:put|seed|insert|make|upsert|write)_(?:node|op|task|task_node|task_op)$"
        )
        _RG_PUT_HELPER_RE = re.compile(
            r"(?<![.\w])((?:put|seed|insert|make|upsert|write)_(?:node|op|task|task_node|task_op))\s*\("
        )
        _RG_JSON_OBJ_RE = re.compile(r"^\s*(?:serde_json::)?json!\s*\(\s*\{")
        _RG_ID_LIT_RE = re.compile(
            r"^(?:Some\s*\(\s*|(?:[A-Za-z_][A-Za-z0-9_]*::)*Handle::Node\s*\(\s*|&\s*|String::from\s*\(\s*)*"
            r'"([^"\\\n]+)"'
            r"(?:\s*\.\s*(?:into|to_string|to_owned|as_str|clone)\s*\(\s*\)|\s*\))*$"
        )
        _RG_TAG_STATUS_MAP = (
            ("done", re.compile(r'\bSTATUS_DONE(?:_TAG)?\b|"status:done"')),
            ("approved", re.compile(r'\bSTATUS_APPROVED(?:_TAG)?\b|"status:approved"')),
            ("todo", re.compile(r'\bSTATUS_TODO(?:_TAG)?\b|"status:todo"')),
            ("in_review", re.compile(r'\bSTATUS_IN_REVIEW(?:_TAG)?\b|"status:in_review"')),
            ("in_progress", re.compile(r'\bSTATUS_IN_PROGRESS(?:_TAG)?\b|"status:in_progress"')),
            ("blocked", re.compile(r'\bSTATUS_BLOCKED(?:_TAG)?\b|"status:blocked"')),
            ("archived", re.compile(r'\bSTATUS_ARCHIVED(?:_TAG)?\b|"status:archived"')),
            ("needs_decision", re.compile(r'\bSTATUS_NEEDS_DECISION(?:_TAG)?\b|"status:needs_decision"')),
        )
        _RG_SUBTASK_KIND_RE = re.compile(r'\bEDGE_(?:KIND_)?SUBTASK_OF\b|"subtask_of"')
        _RG_APPROVE_KIND_RE = re.compile(r'\bEDGE_(?:KIND_)?APPROVES\b|"approves"')
        _RG_QUAL = r"(?:[A-Za-z_][A-Za-z0-9_]*::)*"
        _RG_FT_KEY_RE = re.compile(
            rf'^(?:"fast_track_approval"|{_RG_QUAL}BODY_FAST_TRACK_APPROVAL)$'
        )
        _RG_SINGLE_COLON_RE = re.compile(r"(?<!:):(?!:)")
        _RG_STORE_CALLER_RE = re.compile(
            rf'^(?:"store"|{_RG_QUAL}STORE_PRINCIPAL|{_RG_QUAL}Caller::store\s*\(\s*\)'
            rf'|{_RG_QUAL}Caller::new\s*\(\s*(?:"store"|{_RG_QUAL}STORE_PRINCIPAL)\s*\))$'
        )
        _RG_HUMAN_CALLER_RE = re.compile(
            rf'^(?:"human(?::[^"]*)?"|{_RG_QUAL}Caller::human\s*\(.*\)'
            rf'|{_RG_QUAL}Caller::new\s*\(\s*(?:"human(?::[^"]*)?"|format!\s*\(\s*"human:.*)\)'
            r"|human(?:_caller)?\s*\(.*\))$",
            re.S,
        )
        _RG_TOML_HDR_RE = re.compile(r"(?m)^[ \t]*\[{1,2}([A-Za-z0-9_.]+)\]{1,2}[ \t]*(?:#[^\n]*)?$")
        _RG_TOML_ENABLED_RE = re.compile(r"(?m)^[ \t]*enabled[ \t]*=[ \t]*(true|false)\b")
        _RG_TOML_DEF_REQ_RE = re.compile(r"(?m)^[ \t]*default_required_approvals[ \t]*=[ \t]*([^\s#]+)")
        _RG_TOML_DIS_RG_RE = re.compile(r'(?m)^[ \t]*disabled[ \t]*=[ \t]*\[[^\]]*["\']review_gate["\']')
        _RG_TOML_SECS = frozenset(
            {"plugins.swarm", "plugins.review_gate", "plugins.swarm.review_gate", "swarm.review_gate"}
        )
        _RG_OP_ORDER = {"DeleteNode": 0, "RemoveTags": 1, "PutNode": 2, "NodePutReq": 2, "HelperPut": 2, "PatchNode": 3, "AddTags": 4}
        _RG_STACK_SKIP_DIRS = frozenset({"target", ".git", "__pycache__", "node_modules", "dist"})

        _RG_DELIM_PAIR_RES = {
            ("(", ")"): re.compile(r"[()]"),
            ("[", "]"): re.compile(r"[\[\]]"),
            ("{", "}"): re.compile(r"[{}]"),
            ("<", ">"): re.compile(r"[<>]"),
        }
        _RG_SPLIT_ARG_TOK_RE = re.compile(r"[()\[\]{},]")

        def _rg_find_matching_delim(clean: str, start: int, open_ch: str, close_ch: str) -> int:
            rx = _RG_DELIM_PAIR_RES.get((open_ch, close_ch))
            if rx is None:
                rx = re.compile(f"[{re.escape(open_ch)}{re.escape(close_ch)}]")
            depth = 1
            for m in rx.finditer(clean, start):
                if m.group(0) == open_ch:
                    depth += 1
                else:
                    depth -= 1
                    if depth == 0:
                        return m.start()
            return -1

        def _rg_split_top_level_args(clean: str, start: int, end: int) -> list[tuple[int, int]]:
            spans: list[tuple[int, int]] = []
            depth = 0
            seg_start = start
            for m in _RG_SPLIT_ARG_TOK_RE.finditer(clean, start, end):
                ch = m.group(0)
                if ch in "([{":
                    depth += 1
                elif ch in ")]}":
                    depth -= 1
                elif depth == 0:
                    spans.append((seg_start, m.start()))
                    seg_start = m.start() + 1
            spans.append((seg_start, end))
            return spans

        def _rg_trim_pair(nc_s: str, cl_s: str) -> tuple[str, str]:
            """Trim whitespace using `nc_s` bounds so masked literals keep 1:1 offsets."""
            lo = len(nc_s) - len(nc_s.lstrip())
            hi = len(nc_s.rstrip())
            return nc_s[lo:hi], cl_s[lo:hi]

        def _rg_blank_nested(s: str) -> str:
            out: list[str] = []
            depth = 0
            last = 0
            for m in _RG_BRACKET_TOK_RE.finditer(s):
                ch = m.group(0)
                if ch in "([{":
                    if depth == 0:
                        out.append(s[last : m.end()])
                    depth += 1
                else:
                    depth -= 1
                    if depth == 0:
                        out.append(ch)
                        last = m.end()
            if depth == 0:
                out.append(s[last:])
            return "".join(out)

        def _rg_find_hdr_brace(clean: str, pos: int, end: int) -> int:
            depth = 0
            for m in _RG_STMT_TOK_RE.finditer(clean, pos, end):
                ch = m.group(0)
                if ch in "([":
                    depth += 1
                elif ch in ")]":
                    depth -= 1
                elif ch == "{" and depth == 0:
                    return m.start()
                elif ch == ";" and depth == 0:
                    return -1
            return -1

        def _rg_extract_fns(clean: str) -> list[tuple[str, str, str, int, int]]:
            fns: list[tuple[str, str, str, int, int]] = []
            n = len(clean)
            for m in _RG_FN_RE.finditer(clean):
                name = m.group(1)
                if m.group(2) == "<":
                    g_end = _rg_find_matching_delim(clean, m.end(), "<", ">")
                    if g_end == -1:
                        continue
                    mw = _RG_NON_WS_RE.search(clean, g_end + 1, n)
                    if mw is None or clean[mw.start()] != "(":
                        continue
                    p_start = mw.start() + 1
                else:
                    p_start = m.end()
                p_end = _rg_find_matching_delim(clean, p_start, "(", ")")
                if p_end == -1:
                    continue
                b_open = _rg_find_hdr_brace(clean, p_end + 1, n)
                if b_open == -1:
                    continue
                b_close = _rg_find_matching_delim(clean, b_open + 1, "{", "}")
                if b_close == -1:
                    continue
                fns.append((name, clean[p_start:p_end], clean[p_end + 1 : b_open], b_open + 1, b_close))
            return fns

        def _rg_iter_match_arms(
            nc: str, clean: str, start: int, end: int, mult: int, default_q: int, out: list[tuple[int, int, int]]
        ) -> None:
            pos = start
            while pos < end:
                arr = clean.find("=>", pos, end)
                if arr == -1:
                    break
                mw = _RG_NON_WS_RE.search(clean, arr + 2, end)
                if mw is None:
                    break
                ap = mw.start()
                if clean[ap] == "{":
                    bc = _rg_find_matching_delim(clean, ap + 1, "{", "}")
                    if bc == -1 or bc > end:
                        break
                    _rg_iter_stmts(nc, clean, ap + 1, bc, mult, default_q, out)
                    pos = bc + 1
                else:
                    depth = 0
                    a_end = end
                    for mt in _RG_SPLIT_ARG_TOK_RE.finditer(clean, ap, end):
                        ch = mt.group(0)
                        if ch in "([{":
                            depth += 1
                        elif ch in ")]}":
                            depth -= 1
                        elif depth == 0:
                            a_end = mt.start()
                            break
                    _rg_iter_stmts(nc, clean, ap, a_end, mult, default_q, out)
                    pos = a_end + 1

        def _rg_iter_stmts(
            nc: str, clean: str, start: int, end: int, mult: int, default_q: int, out: list[tuple[int, int, int]]
        ) -> None:
            pos = start
            while pos < end:
                mw = _RG_NON_WS_RE.search(clean, pos, end)
                if mw is None:
                    break
                pos = mw.start()
                if clean[pos] == ";":
                    pos += 1
                    continue
                if clean.startswith("#[", pos) or clean.startswith("#![", pos):
                    br = clean.find("[", pos)
                    bc = _rg_find_matching_delim(clean, br + 1, "[", "]")
                    if bc == -1 or bc >= end:
                        break
                    pos = bc + 1
                    continue
                if clean[pos] == "{":
                    bc = _rg_find_matching_delim(clean, pos + 1, "{", "}")
                    if bc == -1 or bc > end:
                        break
                    _rg_iter_stmts(nc, clean, pos + 1, bc, mult, default_q, out)
                    pos = bc + 1
                    continue
                mi = _RG_ITEM_KW_RE.match(clean, pos)
                if mi is not None:
                    bo = _rg_find_hdr_brace(clean, mi.end(), end)
                    if bo != -1:
                        bc = _rg_find_matching_delim(clean, bo + 1, "{", "}")
                        if bc == -1:
                            break
                        pos = bc + 1
                        continue
                mmb = _RG_MACRO_BRACE_RE.match(clean, pos)
                if mmb is not None:
                    bc = _rg_find_matching_delim(clean, mmb.end(), "{", "}")
                    if bc == -1 or bc > end:
                        break
                    pos = bc + 1
                    continue
                mc = _RG_CTRL_KW_RE.match(clean, pos)
                if mc is not None:
                    kw = mc.group(1)
                    bo = _rg_find_hdr_brace(clean, mc.end(), end)
                    if bo != -1 and kw in ("if", "while", "else"):
                        # Skip struct-pattern braces in `if let Foo { .. } = expr { ... }`.
                        while bo != -1 and re.match(r"^\s*(?:if\s+)?let\b", clean[mc.end() : bo]) and "=" not in clean[mc.end() : bo]:
                            pbc = _rg_find_matching_delim(clean, bo + 1, "{", "}")
                            if pbc == -1 or pbc >= end:
                                bo = -1
                                break
                            bo = _rg_find_hdr_brace(clean, pbc + 1, end)
                    if bo != -1 and (kw != "async" or clean[mc.end() : bo].strip() in ("", "move")):
                        bc = _rg_find_matching_delim(clean, bo + 1, "{", "}")
                        if bc == -1 or bc > end:
                            break
                        if kw == "for":
                            hdr_cl = clean[pos:bo]
                            hdr_nc = nc[pos:bo]
                            mf = _RG_FOR_ITER_RE.match(hdr_cl)
                            sub_m = max(2, default_q)
                            if mf is not None:
                                it_nc, it_cl = _rg_trim_pair(hdr_nc[mf.end() :], hdr_cl[mf.end() :])
                                mr = _RG_RANGE_RE.match(it_cl)
                                if mr is not None:
                                    lo, eq, hi = int(mr.group(1)), mr.group(2), int(mr.group(3))
                                    sub_m = max(0, hi - lo + (1 if eq else 0))
                                else:
                                    mp = re.match(r"^(?:&\s*(?:mut\s+)?|vec!\s*)", it_cl)
                                    if mp:
                                        it_nc, it_cl = it_nc[mp.end() :], it_cl[mp.end() :]
                                    if it_cl.startswith("[") and it_cl.endswith("]"):
                                        parts = _rg_split_top_level_args(it_cl, 1, len(it_cl) - 1)
                                        sub_m = sum(1 for a, b in parts if it_nc[a:b].strip())
                            _rg_iter_stmts(nc, clean, bo + 1, bc, mult * sub_m, default_q, out)
                        elif kw == "match":
                            _rg_iter_match_arms(nc, clean, bo + 1, bc, mult, default_q, out)
                        else:
                            _rg_iter_stmts(nc, clean, bo + 1, bc, mult, default_q, out)
                        pos = bc + 1
                        continue
                depth = 0
                s_end = end
                for mt in _RG_STMT_TOK_RE.finditer(clean, pos, end):
                    ch = mt.group(0)
                    if ch in "([{":
                        depth += 1
                    elif ch in ")]}":
                        depth -= 1
                    elif depth == 0:
                        s_end = mt.start()
                        break
                if s_end > pos:
                    out.append((pos, s_end, mult))
                pos = s_end + 1

        def _rg_iter_str_lits(fnc: str):
            pos = 0
            n = len(fnc)
            while pos < n:
                m = _RG_STR_OPEN_RE.search(fnc, pos)
                if m is None:
                    break
                s = m.start()
                tok = m.group(0)
                if tok[0] in ("r", "b") and s > 0 and (fnc[s - 1].isalnum() or fnc[s - 1] == "_"):
                    pos = m.end() - 1
                    continue
                if "r" in tok:
                    end_seq = '"' + ("#" * tok.count("#"))
                    idx = fnc.find(end_seq, m.end())
                    if idx == -1:
                        yield fnc[m.end() :], True
                        break
                    yield fnc[m.end() : idx], True
                    pos = idx + len(end_seq)
                else:
                    p = m.end()
                    while p < n:
                        ms = _RUST_STR_RE.search(fnc, p)
                        if ms is None:
                            p = n
                            break
                        if ms.group(0) == "\\":
                            p = min(n, ms.start() + 2)
                        else:
                            yield fnc[m.end() : ms.start()], False
                            p = ms.start() + 1
                            break
                    pos = p

        def _rg_parse_oop_quorum(fnc: str, fcl: str, default_q: int) -> int:
            if "[plugins.swarm]" not in fnc and "[plugins.review_gate]" not in fnc:
                return 0
            if not _RG_OOP_OPEN_RE.search(fcl):
                return 0
            swarm_on = False
            rg_q: int | None = None
            rg_off = False
            for lit, is_raw in _rg_iter_str_lits(fnc):
                if "[plugins." not in lit and "[swarm.review_gate]" not in lit:
                    continue
                text = lit if is_raw else lit.replace("\\n", "\n").replace('\\"', '"')
                hdrs = list(_RG_TOML_HDR_RE.finditer(text))
                for hi, ms in enumerate(hdrs):
                    sec = ms.group(1)
                    if sec not in _RG_TOML_SECS:
                        continue
                    sec_end = hdrs[hi + 1].start() if hi + 1 < len(hdrs) else len(text)
                    body = text[ms.end() : sec_end]
                    if sec == "plugins.swarm":
                        me = _RG_TOML_ENABLED_RE.search(body)
                        if me and me.group(1) == "true":
                            swarm_on = True
                        if _RG_TOML_DIS_RG_RE.search(body):
                            rg_off = True
                    else:
                        me = _RG_TOML_ENABLED_RE.search(body)
                        if me and me.group(1) == "false":
                            rg_off = True
                        elif me and me.group(1) == "true":
                            swarm_on = True
                        md = _RG_TOML_DEF_REQ_RE.search(body)
                        if md:
                            rg_q = int(md.group(1)) if md.group(1).isdigit() else 0
            if not swarm_on or rg_off:
                return 0
            return default_q if rg_q is None else rg_q

        def _rg_expr_quorum(
            expr_nc: str, expr_cl: str, default_q: int, is_known_type: bool = False
        ) -> tuple[bool, int]:
            """Return (is_review_gate_or_swarm, effective_quorum_or_0_if_disabled_or_dynamic)."""
            if not is_known_type and not _RG_PLUGIN_TYPE_RE.search(expr_cl):
                return False, 0
            if _RG_DISABLED_RE.search(expr_nc):
                return True, 0
            for ms in _RG_STRUCT_OPEN_RE.finditer(expr_cl):
                bc = _rg_find_matching_delim(expr_cl, ms.end(), "{", "}")
                if bc != -1 and re.search(r"\benabled\s*:\s*false\b", _rg_blank_nested(expr_cl[ms.end() : bc])):
                    return True, 0
            for mj in _RG_JSON_RG_RE.finditer(expr_nc):
                if re.search(r'"enabled"\s*:\s*false\b', mj.group(1)):
                    return True, 0
            mw = _RG_WITH_REQ_RE.search(expr_cl)
            if mw:
                val = mw.group(1).strip()
                return True, (int(val) if val.isdigit() else 0)
            mds = list(_RG_DEF_REQ_RE.finditer(expr_nc))
            if mds:
                val = mds[-1].group(1).strip()
                return True, (int(val) if val.isdigit() else 0)
            return True, default_q

        def _rg_strip_ref(s: str) -> str:
            return re.sub(r"^(?:&\s*(?:mut\s+)?)+", "", s.strip()).strip()

        def _rg_extract_id_lit(nc_s: str, cl_s: str) -> str | None:
            if "format!" in cl_s:
                return None
            m = _RG_ID_LIT_RE.match(nc_s.strip())
            return m.group(1) if m else None

        def _rg_parse_fields(nc: str, cl: str, start: int, end: int) -> dict[str, tuple[str, str]]:
            fields: dict[str, tuple[str, str]] = {}
            for a, b in _rg_split_top_level_args(cl, start, end):
                seg_cl = cl[a:b]
                st_cl = seg_cl.strip()
                if not st_cl or st_cl.startswith(".."):
                    continue
                col = seg_cl.find(":")
                if col == -1:
                    if _RG_IDENT_RE.match(st_cl):
                        fields[st_cl] = (st_cl, st_cl)
                    continue
                k = seg_cl[:col].strip()
                if _RG_IDENT_RE.match(k):
                    fields[k] = _rg_trim_pair(nc[a + col + 1 : b], seg_cl[col + 1 :])
            return fields

        def _rg_parse_tags(nc_s: str, cl_s: str) -> tuple[bool, bool, set[str]]:
            if not re.match(r"^(?:&\s*|vec!\s*)*\[", cl_s.strip()):
                return False, False, set()
            has_task = bool(re.search(r'"task"|\bTAG_TASK\b', nc_s))
            sts = {name for name, rx in _RG_TAG_STATUS_MAP if rx.search(nc_s)}
            return True, has_task, sts

        def _rg_parse_json_body(nc_s: str, cl_s: str) -> tuple[bool, object, set[str], bool]:
            """Return (is_json_obj, req ('absent'|'omitted'|'unknown'|int), statuses, has_ft)."""
            mj = _RG_JSON_OBJ_RE.match(cl_s)
            if mj is None:
                return False, "unknown", set(), False
            bc = _rg_find_matching_delim(cl_s, mj.end(), "{", "}")
            if bc == -1:
                return False, "unknown", set(), False
            req: object = "absent"
            sts: set[str] = set()
            has_ft = False
            for a, b in _rg_split_top_level_args(cl_s, mj.end(), bc):
                seg_cl = cl_s[a:b]
                mc = _RG_SINGLE_COLON_RE.search(seg_cl)
                if mc is None:
                    continue
                col = mc.start()
                k_nc = nc_s[a : a + col].strip()
                v_nc = nc_s[a + col + 1 : b].strip()
                if k_nc == '"required_approvals"':
                    if v_nc.isdigit():
                        req = int(v_nc)
                    elif v_nc == "null":
                        req = "omitted"
                    else:
                        req = "unknown"
                elif k_nc == '"status"':
                    ms = _RG_BARE_STR_RE.match(v_nc)
                    if ms:
                        sts.add(ms.group(1))
                elif _RG_FT_KEY_RE.match(k_nc) and v_nc != "null":
                    has_ft = True
            return True, req, sts, has_ft

        def _rg_store_ret_slots(ret_sig: str) -> list[int] | None:
            arr = ret_sig.find("->")
            if arr == -1:
                return None
            rt = ret_sig[arr + 2 :]
            wh = re.search(r"\bwhere\b", rt)
            if wh:
                rt = rt[: wh.start()]
            rt = rt.strip()
            if not re.search(r"\bStore\b", rt):
                return None
            if rt.startswith("(") and rt.endswith(")"):
                slots = []
                for idx, (a, b) in enumerate(_rg_split_top_level_args(rt, 1, len(rt) - 1)):
                    part = rt[a:b].strip()
                    if part in ("Store", "Arc<Store>") or part.endswith("::Store"):
                        slots.append(idx)
                return slots or None
            if (
                rt in ("Store", "Arc<Store>")
                or rt.endswith("::Store")
                or re.match(r"^Result\s*<\s*(?:[A-Za-z0-9_]+::)*Store\s*,", rt)
            ):
                return [-1]
            return None

        def _rg_unwrap_stmt_expr(s_nc: str, s_cl: str) -> tuple[str, str, str | None, bool]:
            ml = _RG_LET_RE.match(s_cl)
            if ml:
                enc, ecl = _rg_trim_pair(s_nc[ml.end() :], s_cl[ml.end() :])
                return enc, ecl, ml.group(1), False
            ma = re.match(r"^\s*assert!\s*\(", s_cl)
            if ma:
                pc = _rg_find_matching_delim(s_cl, ma.end(), "(", ")")
                if pc != -1:
                    a, b = _rg_split_top_level_args(s_cl, ma.end(), pc)[0]
                    enc, ecl = _rg_trim_pair(s_nc[a:b], s_cl[a:b])
                    neg = False
                    if ecl.startswith("!"):
                        neg = True
                        enc, ecl = _rg_trim_pair(enc[1:], ecl[1:])
                    return enc, ecl, None, neg
            enc, ecl = _rg_trim_pair(s_nc, s_cl)
            return enc, ecl, None, False

        def _rg_stmt_outcome(
            stmts: list[tuple[int, int, int]],
            idx: int,
            cl: str,
            expr_cl: str,
            bound: str | None,
            neg: bool,
        ) -> str:
            outer = _rg_blank_nested(expr_cl)
            if re.match(r"^matches!\s*\(", outer):
                if re.search(r"\bErr\b", expr_cl):
                    return "err" if not neg else "ok"
                if re.search(r"\bOk\b", expr_cl):
                    return "ok" if not neg else "err"
            if _RG_ERR_OUTER_RE.search(outer):
                return "ok" if neg else "err"
            if _RG_OK_OUTER_RE.search(outer):
                return "err" if neg else "ok"
            if bound and bound != "_":
                vr = re.escape(bound)
                err_rx = re.compile(
                    rf"\b{vr}\s*\.\s*(?:is_err|unwrap_err|expect_err)\b"
                    rf"|\bmatches!\s*\(\s*&?\s*{vr}\s*,\s*Err\b"
                    rf"|!\s*{vr}\s*\.\s*is_ok\b"
                    rf"|\bErr\s*\([^)]*\)\s*=\s*&?\s*{vr}\b"
                )
                ok_rx = re.compile(rf"\b{vr}\s*\.\s*(?:unwrap|expect|is_ok)\b|\b{vr}\s*\?")
                rebind_rx = re.compile(rf"^\s*let\s+(?:mut\s+)?{vr}\b")
                for j in range(idx + 1, min(len(stmts), idx + 8)):
                    ja, jb, _ = stmts[j]
                    jcl = cl[ja:jb]
                    if err_rx.search(jcl):
                        return "err"
                    if ok_rx.search(jcl):
                        return "ok"
                    if rebind_rx.match(jcl):
                        break
            return "unknown"

        def _rg_classify_caller(
            c_nc: str,
            store_callers: set[str],
            human_callers: set[str],
            store_caller_fns: set[str],
            human_caller_fns: set[str],
        ) -> str:
            s = c_nc.strip()
            while True:
                prev = s
                s = re.sub(r"^(?:&\s*(?:mut\s+)?)+", "", s)
                s = re.sub(r"\s*\.\s*(?:clone|as_str|into|to_string|to_owned)\s*\(\s*\)$", "", s)
                ms = re.match(r"^Some\s*\((.*)\)$", s, re.S)
                if ms:
                    s = ms.group(1).strip()
                if s == prev:
                    break
            if s in store_callers or _RG_STORE_CALLER_RE.match(s):
                return "store"
            if s in human_callers or _RG_HUMAN_CALLER_RE.match(s):
                return "human"
            mc = _RG_CALL_HEAD_RE.match(s)
            if mc:
                fn = mc.group(1)
                if fn in store_caller_fns:
                    return "store"
                if fn in human_caller_fns:
                    return "human"
            return "other"

        def _rg_scan_file(
            rel: str, raw: str, default_q: int, cached_clean: str | None = None
        ) -> list[tuple[str, str]]:
            has_inproc_hint = "install_hook_plugin" in raw and ("Swarm" in raw or "ReviewGate" in raw)
            has_oop_hint = (
                ("[plugins.swarm]" in raw or "[plugins.review_gate]" in raw)
                and bool(_RG_OOP_OPEN_RE.search(raw))
            )
            if not (has_inproc_hint or has_oop_hint):
                return []
            if not (
                "STATUS_DONE" in raw
                or "STATUS_APPROVED" in raw
                or "status:done" in raw
                or "status:approved" in raw
                or '"done"' in raw
                or '"approved"' in raw
            ) or not _RG_FILE_DONE_RE.search(raw):
                return []
            if cached_clean is not None and not (
                (has_inproc_hint and "install_hook_plugin" in cached_clean and _RG_PLUGIN_TYPE_RE.search(cached_clean))
                or (has_oop_hint and _RG_OOP_OPEN_RE.search(cached_clean))
            ):
                return []
            nc, cl = _strip_rust_views(raw, need_no_comments=True)
            if cached_clean is None and not (
                (has_inproc_hint and "install_hook_plugin" in cl and _RG_PLUGIN_TYPE_RE.search(cl))
                or (has_oop_hint and _RG_OOP_OPEN_RE.search(cl))
            ):
                return []
            fns = _rg_extract_fns(cl)
            if not fns:
                return []

            store_caller_fns: set[str] = set()
            human_caller_fns: set[str] = set()
            approve_helpers: dict[str, set[int] | None] = {}
            put_helper_meta: dict[str, tuple[bool, bool, str]] = {}
            store_helpers: dict[str, tuple[int, list[int]]] = {}
            fn_stmts_cache: dict[int, list[tuple[int, int, int]]] = {}

            def get_stmts(fi: int) -> list[tuple[int, int, int]]:
                res = fn_stmts_cache.get(fi)
                if res is None:
                    _, _, _, bs, be = fns[fi]
                    res = []
                    _rg_iter_stmts(nc, cl, bs, be, 1, default_q, res)
                    fn_stmts_cache[fi] = res
                return res

            def resolve_install(
                arg_nc: str, arg_cl: str, var_exprs: dict[str, tuple[str, str]], swarm_params: set[str]
            ) -> tuple[bool, int]:
                ac = _rg_strip_ref(arg_cl)
                an = _rg_strip_ref(arg_nc)
                if _RG_IDENT_RE.match(ac):
                    if ac in var_exprs:
                        vn, vc = var_exprs[ac]
                        return _rg_expr_quorum(vn, vc, default_q, is_known_type=ac in swarm_params)
                    if ac in swarm_params:
                        return True, default_q
                    return False, 0
                mfc = _RG_FROM_CFG_RE.search(ac)
                if mfc and mfc.group(1) in var_exprs:
                    vn, vc = var_exprs[mfc.group(1)]
                    an = an + "\n" + vn
                    ac = ac + "\n" + vc
                return _rg_expr_quorum(an, ac, default_q)

            # Pass 1: classify local caller, approval, put, and store-returning helpers.
            for fi, (name, params, ret_sig, bs, be) in enumerate(fns):
                fnc = nc[bs:be]
                fcl = cl[bs:be]
                if "->" in ret_sig and re.search(r"->\s*(?:[A-Za-z0-9_]+::)*Caller\b", ret_sig):
                    if re.search(r'Caller::store\s*\(|STORE_PRINCIPAL|Caller::new\s*\(\s*"store"', fnc):
                        store_caller_fns.add(name)
                    elif re.search(r'"human(?::[^"]*)?"', fnc):
                        human_caller_fns.add(name)
                if params.strip() and not re.search(r"\bverdict\b", params):
                    has_app = bool(re.search(r"\bReviewVerdict::Approve\b", fcl)) or (
                        bool(_RG_APPROVE_KIND_RE.search(fnc))
                        and bool(re.search(r"\b(?:edge_put_kind|edge_put|PutEdge)\b", fcl))
                        and not re.search(r"\bDeleteEdge\b", fcl)
                    )
                    if has_app and not re.search(r'"task"|\bTAG_TASK\b', fnc):
                        pnames = [
                            params[a:b].split(":", 1)[0].strip().removeprefix("mut ").strip()
                            for a, b in _rg_split_top_level_args(params, 0, len(params))
                        ]
                        idxs = {
                            pi
                            for pi, pn in enumerate(pnames)
                            if pn
                            and re.search(
                                rf"\b(?:Handle::Node\s*\(\s*{re.escape(pn)}\b|task_id\s*:\s*{re.escape(pn)}\b)",
                                fcl,
                            )
                        }
                        approve_helpers[name] = idxs or None
                if _RG_PUT_HELPER_NAME_RE.match(name):
                    ret_unit = "->" not in ret_sig or not re.search(r"\bResult\b|\bCommitOp\b", ret_sig)
                    injects_req = "required_approvals" in fnc
                    fixed_caller = "other"
                    if re.search(r'Caller::store\s*\(|STORE_PRINCIPAL|Caller::new\s*\(\s*"store"', fnc):
                        fixed_caller = "store"
                    elif re.search(r'Caller::new\s*\(\s*"human|human(?:_caller)?\s*\(', fnc):
                        fixed_caller = "human"
                    put_helper_meta[name] = (ret_unit, injects_req, fixed_caller)

            for _pass in range(2):
                for fi, (name, params, ret_sig, bs, be) in enumerate(fns):
                    slots = _rg_store_ret_slots(ret_sig)
                    if slots is None:
                        continue
                    fnc = nc[bs:be]
                    fcl = cl[bs:be]
                    swarm_params = set()
                    for a, b in _rg_split_top_level_args(params, 0, len(params)):
                        seg = params[a:b]
                        if ":" in seg:
                            pn, pt = seg.split(":", 1)
                            if _RG_PLUGIN_TYPE_RE.search(pt):
                                swarm_params.add(pn.strip().removeprefix("mut ").strip())
                    var_exprs: dict[str, tuple[str, str]] = {}
                    q_found = 0
                    oop_q = _rg_parse_oop_quorum(fnc, fcl, default_q)
                    if oop_q > 0 and "load_oop_store_plugins" in fcl:
                        q_found = oop_q
                    if "install_hook_plugin" in fcl:
                        for sa, sb, _ in get_stmts(fi):
                            snc, scl = nc[sa:sb], cl[sa:sb]
                            ml = _RG_LET_RE.match(scl)
                            if ml:
                                var_exprs[ml.group(1)] = (snc[ml.end() :], scl[ml.end() :])
                            else:
                                mm = _RG_MUT_CFG_RE.match(scl)
                                if mm and mm.group(1) in var_exprs:
                                    pn, pc_s = var_exprs[mm.group(1)]
                                    var_exprs[mm.group(1)] = (pn + "\n" + snc, pc_s + "\n" + scl)
                            mi = _RG_INSTALL_RE.search(scl)
                            if mi:
                                pc = _rg_find_matching_delim(scl, mi.end(), "(", ")")
                                if pc != -1:
                                    is_rg, q = resolve_install(
                                        snc[mi.end() : pc], scl[mi.end() : pc], var_exprs, swarm_params
                                    )
                                    if is_rg:
                                        q_found = q
                    if q_found == 0:
                        for hname, (hq, _) in store_helpers.items():
                            if hq > 0 and hname != name and re.search(rf"\b{re.escape(hname)}\s*\(", fcl):
                                if not re.search(
                                    r'"review_gate"|\bREVIEW_GATE_NAME\b|default_required_approvals\s*[:=]\s*0',
                                    fnc,
                                ):
                                    q_found = hq
                    store_helpers[name] = (q_found, slots)

            gated_helper_names = {k for k, (q, _) in store_helpers.items() if q > 0}
            gated_helper_re = (
                re.compile(r"\b(?:" + "|".join(re.escape(k) for k in sorted(gated_helper_names)) + r")\s*\(")
                if gated_helper_names
                else None
            )
            app_helper_re = (
                re.compile(r"(?<![.\w])(" + "|".join(re.escape(k) for k in sorted(approve_helpers)) + r")\s*\(")
                if approve_helpers
                else None
            )

            findings: list[tuple[str, str]] = []

            # Pass 2: scan ReviewGate-gated functions in statement order.
            for fi, (_name, _params, _ret_sig, bs, be) in enumerate(fns):
                fnc = nc[bs:be]
                fcl = cl[bs:be]
                if not _RG_FILE_DONE_RE.search(fnc):
                    continue
                has_install = "install_hook_plugin" in fcl
                has_gh = gated_helper_re is not None and bool(gated_helper_re.search(fcl))
                oop_q = _rg_parse_oop_quorum(fnc, fcl, default_q)
                if not (has_install or has_gh or oop_q > 0):
                    continue
                oop_rpc_q = oop_q if (oop_q > 0 and _RG_OOP_RPC_RE.search(fcl)) else 0

                store_quorum: dict[str, int] = {}
                store_base_quorum: dict[str, int] = {}
                store_mult: dict[str, int] = {}
                store_alias: dict[str, str] = {}
                if oop_rpc_q > 0:
                    store_quorum["__oop__"] = oop_rpc_q
                    store_base_quorum["__oop__"] = oop_rpc_q
                    store_mult["__oop__"] = 1
                var_exprs = {}
                store_callers: set[str] = set()
                human_callers: set[str] = set()
                tasks: dict[tuple[str, str], dict] = {}

                def canon(sk: str) -> str:
                    return store_alias.get(sk, sk)

                def reset_store(v: str, q: int, cur_mult: int) -> None:
                    store_alias.pop(v, None)
                    store_quorum[v] = q
                    store_base_quorum[v] = q
                    store_mult[v] = max(1, cur_mult)
                    for k in [k for k in tasks if k[0] == v]:
                        del tasks[k]

                def get_task(sk: str, tid: str) -> dict:
                    key = (canon(sk), tid)
                    st = tasks.get(key)
                    if st is None:
                        st = {
                            "is_task": False,
                            "req": "unknown",
                            "status": set(),
                            "approvals": 0,
                            "is_container": False,
                            "has_ft": False,
                            "existed": False,
                        }
                        tasks[key] = st
                    return st

                def helper_call_quorum(args_nc: str, args_cl: str, base_q: int) -> int:
                    if base_q <= 0:
                        return 0
                    if re.search(r'"review_gate"|\bREVIEW_GATE_NAME\b', args_nc) and not re.search(
                        r'"default_required_approvals"\s*:\s*[1-9]', args_nc
                    ):
                        return 0
                    is_rg, q = _rg_expr_quorum(args_nc, args_cl, base_q, is_known_type=False)
                    if is_rg:
                        return q
                    for tok in re.findall(r"\b[A-Za-z_][A-Za-z0-9_]*\b", args_cl):
                        if tok in var_exprs:
                            vn, vc = var_exprs[tok]
                            is_rg, q = _rg_expr_quorum(vn, vc, base_q, is_known_type=False)
                            if is_rg:
                                return q
                    return base_q

                stmts = get_stmts(fi)
                for si, (sa, sb, mult) in enumerate(stmts):
                    snc = nc[sa:sb]
                    scl = cl[sa:sb]

                    mt = _RG_LET_TUP_RE.match(scl)
                    if mt:
                        rhs_nc, rhs_cl = _rg_trim_pair(snc[mt.end() :], scl[mt.end() :])
                        mc = _RG_CALL_HEAD_RE.match(rhs_cl)
                        if mc and mc.group(1) in store_helpers:
                            hq, slots = store_helpers[mc.group(1)]
                            pc = _rg_find_matching_delim(rhs_cl, mc.end(), "(", ")")
                            anc = rhs_nc[mc.end() : pc] if pc != -1 else ""
                            acl = rhs_cl[mc.end() : pc] if pc != -1 else ""
                            eq = helper_call_quorum(anc, acl, hq)
                            names = [x.strip().removeprefix("mut ").strip() for x in mt.group(1).split(",")]
                            for sl in slots:
                                if 0 <= sl < len(names) and _RG_IDENT_RE.match(names[sl]):
                                    reset_store(names[sl], eq, mult)

                    ml = _RG_LET_RE.match(scl)
                    if ml:
                        vname = ml.group(1)
                        rhs_nc, rhs_cl = _rg_trim_pair(snc[ml.end() :], scl[ml.end() :])
                        if vname != "_":
                            var_exprs[vname] = (rhs_nc, rhs_cl)
                            store_callers.discard(vname)
                            human_callers.discard(vname)
                            ck = _rg_classify_caller(
                                rhs_nc, store_callers, human_callers, store_caller_fns, human_caller_fns
                            )
                            if ck == "store":
                                store_callers.add(vname)
                            elif ck == "human":
                                human_callers.add(vname)
                            if _RG_UNHOOKED_NEW_RE.match(rhs_cl):
                                reset_store(vname, 0, mult)
                            else:
                                mcl = _RG_CLONE_RE.match(rhs_cl)
                                if mcl and mcl.group(1) in store_quorum:
                                    src = canon(mcl.group(1))
                                    store_alias[vname] = src
                                    store_quorum[vname] = store_quorum[src]
                                else:
                                    mc = _RG_CALL_HEAD_RE.match(rhs_cl)
                                    if mc and mc.group(1) in store_helpers:
                                        hq, slots = store_helpers[mc.group(1)]
                                        if -1 in slots:
                                            pc = _rg_find_matching_delim(rhs_cl, mc.end(), "(", ")")
                                            anc = rhs_nc[mc.end() : pc] if pc != -1 else ""
                                            acl = rhs_cl[mc.end() : pc] if pc != -1 else ""
                                            reset_store(vname, helper_call_quorum(anc, acl, hq), mult)
                    else:
                        mm = _RG_MUT_CFG_RE.match(scl)
                        if mm and mm.group(1) in var_exprs:
                            pn, pc_s = var_exprs[mm.group(1)]
                            var_exprs[mm.group(1)] = (pn + "\n" + snc, pc_s + "\n" + scl)

                    expr_nc, expr_cl, bound, neg = _rg_unwrap_stmt_expr(snc, scl)

                    mi = _RG_INSTALL_RE.search(scl)
                    if mi:
                        if _rg_stmt_outcome(stmts, si, cl, expr_cl, bound, neg) != "err":
                            pc = _rg_find_matching_delim(scl, mi.end(), "(", ")")
                            if pc != -1:
                                is_rg, q = resolve_install(snc[mi.end() : pc], scl[mi.end() : pc], var_exprs, set())
                                if is_rg:
                                    sv = canon(mi.group(1))
                                    store_quorum[sv] = q
                                    store_base_quorum[sv] = q
                                    store_mult.setdefault(sv, max(1, mult))
                        continue
                    if oop_q > 0 and "load_oop_store_plugins" in scl:
                        if _rg_stmt_outcome(stmts, si, cl, expr_cl, bound, neg) != "err":
                            mlo = re.match(r"^([A-Za-z_][A-Za-z0-9_]*)\b", expr_cl)
                            if mlo and mlo.group(1) in store_quorum:
                                sv = canon(mlo.group(1))
                                store_quorum[sv] = oop_q
                                store_base_quorum[sv] = oop_q
                        continue
                    mtg = _RG_TOGGLE_RE.search(scl)
                    if mtg:
                        if _rg_stmt_outcome(stmts, si, cl, expr_cl, bound, neg) != "err":
                            pc = _rg_find_matching_delim(scl, mtg.end(), "(", ")")
                            targs = _rg_split_top_level_args(scl, mtg.end(), pc) if pc != -1 else []
                            if len(targs) >= 2 and mtg.group(1) in store_quorum:
                                g_nc = snc[targs[0][0] : targs[0][1]]
                                g_cl = scl[targs[0][0] : targs[0][1]].strip()
                                flag = scl[targs[1][0] : targs[1][1]].strip()
                                touches_rg = (
                                    not re.match(r"^(?:&\s*|vec!\s*)*\[", g_cl)
                                    or bool(re.search(r'"review_gate"|\bREVIEW_GATE_NAME\b', g_nc))
                                )
                                if touches_rg:
                                    sv = canon(mtg.group(1))
                                    if flag == "false":
                                        store_quorum[sv] = 0
                                    elif flag == "true":
                                        store_quorum[sv] = store_base_quorum.get(sv, 0)
                        continue

                    store_key: str | None = None
                    is_backend = False
                    caller_kind = "other"
                    called_fn: str | None = None
                    delete_tid: str | None = None

                    mb = _RG_BACKEND_COMMIT_RE.match(expr_cl)
                    if mb:
                        rv = mb.group(1)
                        if rv in store_quorum:
                            store_key = canon(rv)
                            is_backend = True
                            caller_kind = "backend"
                    else:
                        msm = _RG_STORE_METH_RE.match(expr_cl)
                        if msm:
                            rv, meth = msm.group(1), msm.group(2)
                            pc = _rg_find_matching_delim(expr_cl, msm.end(), "(", ")")
                            args = _rg_split_top_level_args(expr_cl, msm.end(), pc) if pc != -1 else []
                            if meth in ("call_typed", "call"):
                                if oop_rpc_q > 0 and "METHOD_STORE_COMMIT" in expr_cl:
                                    store_key = "__oop__"
                                    mcp = re.search(r"\bStoreCommitParams\s*\{", expr_cl)
                                    if mcp:
                                        bc = _rg_find_matching_delim(expr_cl, mcp.end(), "{", "}")
                                        if bc != -1:
                                            flds = _rg_parse_fields(expr_nc, expr_cl, mcp.end(), bc)
                                            if "caller" in flds:
                                                caller_kind = _rg_classify_caller(
                                                    flds["caller"][0],
                                                    store_callers,
                                                    human_callers,
                                                    store_caller_fns,
                                                    human_caller_fns,
                                                )
                            elif rv in store_quorum:
                                store_key = canon(rv)
                                if args:
                                    a0, b0 = args[0]
                                    caller_kind = _rg_classify_caller(
                                        expr_nc[a0:b0],
                                        store_callers,
                                        human_callers,
                                        store_caller_fns,
                                        human_caller_fns,
                                    )
                                if meth == "node_delete" and len(args) >= 2:
                                    a1, b1 = args[1]
                                    delete_tid = _rg_extract_id_lit(expr_nc[a1:b1], expr_cl[a1:b1])
                        else:
                            mch = _RG_CALL_HEAD_RE.match(expr_cl)
                            if mch:
                                called_fn = mch.group(1)
                                pc = _rg_find_matching_delim(expr_cl, mch.end(), "(", ")")
                                args = _rg_split_top_level_args(expr_cl, mch.end(), pc) if pc != -1 else []
                                if args:
                                    a0, b0 = args[0]
                                    a0_id = re.sub(
                                        r"\s*\.\s*clone\s*\(\s*\)$", "", _rg_strip_ref(expr_cl[a0:b0])
                                    )
                                    if a0_id in store_quorum:
                                        store_key = canon(a0_id)
                                        if len(args) >= 2:
                                            a1, b1 = args[1]
                                            caller_kind = _rg_classify_caller(
                                                expr_nc[a1:b1],
                                                store_callers,
                                                human_callers,
                                                store_caller_fns,
                                                human_caller_fns,
                                            )
                                    elif oop_rpc_q > 0:
                                        store_key = "__oop__"
                                        ci = 1 if (_RG_RPC_ARG_RE.match(a0_id) and len(args) >= 2) else 0
                                        ca, cb = args[ci]
                                        caller_kind = _rg_classify_caller(
                                            expr_nc[ca:cb],
                                            store_callers,
                                            human_callers,
                                            store_caller_fns,
                                            human_caller_fns,
                                        )

                    if store_key is None:
                        continue

                    outcome = _rg_stmt_outcome(stmts, si, cl, expr_cl, bound, neg)
                    if outcome == "err":
                        continue
                    if delete_tid:
                        tasks.pop((store_key, delete_tid), None)
                        continue

                    eff_mult = 0 if mult <= 0 else max(1, mult // store_mult.get(store_key, 1))

                    # Apply edges & approvals first (same-batch parity with ReviewGate::on_before).
                    node_ops: list[tuple[str, str, int, dict[str, tuple[str, str]]]] = []
                    for mo in _RG_OP_STRUCT_RE.finditer(expr_cl):
                        kind = mo.group(1)
                        bc = _rg_find_matching_delim(expr_cl, mo.end(), "{", "}")
                        if bc == -1:
                            continue
                        flds = _rg_parse_fields(expr_nc, expr_cl, mo.end(), bc)
                        if kind == "PutEdge":
                            kf, df = flds.get("kind"), flds.get("dst")
                            if kf and df:
                                tid = _rg_extract_id_lit(df[0], df[1])
                                if tid:
                                    if _RG_SUBTASK_KIND_RE.search(kf[0]):
                                        get_task(store_key, tid)["is_container"] = True
                                    elif _RG_APPROVE_KIND_RE.search(kf[0]):
                                        get_task(store_key, tid)["approvals"] += eff_mult
                        elif kind in ("TaskReviewReq", "TaskReviewArgs"):
                            tf, vf = flds.get("task_id"), flds.get("verdict")
                            if tf and vf and (
                                re.search(r"\bReviewVerdict::Approve\b", vf[0])
                                or _rg_extract_id_lit(vf[0], vf[1]) == "approve"
                            ):
                                tid = _rg_extract_id_lit(tf[0], tf[1])
                                if tid:
                                    get_task(store_key, tid)["approvals"] += eff_mult
                        elif kind != "DeleteEdge":
                            node_ops.append((kind, "", mo.start(), flds))

                    for me in _RG_EDGE_CALL_RE.finditer(expr_cl):
                        pc = _rg_find_matching_delim(expr_cl, me.end(), "(", ")")
                        if pc == -1:
                            continue
                        eargs = [
                            (a, b) for a, b in _rg_split_top_level_args(expr_cl, me.end(), pc) if expr_nc[a:b].strip()
                        ]
                        if len(eargs) >= 4:
                            da, db = eargs[-2]
                            ka, kb = eargs[-1]
                            tid = _rg_extract_id_lit(expr_nc[da:db], expr_cl[da:db])
                            knc = expr_nc[ka:kb]
                            if tid:
                                if _RG_SUBTASK_KIND_RE.search(knc):
                                    get_task(store_key, tid)["is_container"] = True
                                elif _RG_APPROVE_KIND_RE.search(knc):
                                    get_task(store_key, tid)["approvals"] += eff_mult

                    if app_helper_re is not None:
                        for mah in app_helper_re.finditer(expr_cl):
                            hname = mah.group(1)
                            pc = _rg_find_matching_delim(expr_cl, mah.end(), "(", ")")
                            if pc == -1:
                                continue
                            hargs = [
                                (a, b)
                                for a, b in _rg_split_top_level_args(expr_cl, mah.end(), pc)
                                if expr_nc[a:b].strip()
                            ]
                            idxs = approve_helpers[hname]
                            for ai, (a, b) in enumerate(hargs):
                                if idxs is not None and ai not in idxs:
                                    continue
                                tid = _rg_extract_id_lit(expr_nc[a:b], expr_cl[a:b])
                                if tid:
                                    get_task(store_key, tid)["approvals"] += eff_mult

                    for mph in _RG_PUT_HELPER_RE.finditer(expr_cl):
                        hname = mph.group(1)
                        pc = _rg_find_matching_delim(expr_cl, mph.end(), "(", ")")
                        if pc == -1:
                            continue
                        hargs = [
                            (a, b) for a, b in _rg_split_top_level_args(expr_cl, mph.end(), pc) if expr_nc[a:b].strip()
                        ]
                        for ai in range(len(hargs) - 2):
                            ta, tb = hargs[ai + 1]
                            is_lit, has_task, _ = _rg_parse_tags(expr_nc[ta:tb], expr_cl[ta:tb])
                            if not (is_lit and has_task):
                                continue
                            ia, ib = hargs[ai]
                            if not _rg_extract_id_lit(expr_nc[ia:ib], expr_cl[ia:ib]):
                                continue
                            ba, bb = hargs[ai + 2]
                            node_ops.append((
                                "HelperPut",
                                hname,
                                mph.start(),
                                {
                                    "id": _rg_trim_pair(expr_nc[ia:ib], expr_cl[ia:ib]),
                                    "tags": _rg_trim_pair(expr_nc[ta:tb], expr_cl[ta:tb]),
                                    "body": _rg_trim_pair(expr_nc[ba:bb], expr_cl[ba:bb]),
                                },
                            ))
                            break

                    if not node_ops:
                        continue

                    if len(node_ops) > 1:
                        node_ops.sort(key=lambda op: (_RG_OP_ORDER.get(op[0], 2), op[2]))
                    batch_prev: dict[str, tuple[bool, object, set[str]]] = {}
                    q = store_quorum.get(store_key, 0)
                    for kind, hname, _off, flds in node_ops:
                        if kind == "DeleteNode":
                            idf = flds.get("id")
                            tid = _rg_extract_id_lit(idf[0], idf[1]) if idf else None
                            if tid:
                                tasks.pop((store_key, tid), None)
                                batch_prev.pop(tid, None)
                            continue
                        if kind == "RemoveTags":
                            idf, tf = flds.get("id"), flds.get("tags")
                            tid = _rg_extract_id_lit(idf[0], idf[1]) if idf else None
                            if tid and tf:
                                st = get_task(store_key, tid)
                                batch_prev.setdefault(tid, (st["existed"], st["req"], set(st["status"])))
                                _, _, rsts = _rg_parse_tags(tf[0], tf[1])
                                st["status"] -= rsts
                            continue
                        if kind in ("TaskCreateReq", "TaskCreateArgs"):
                            idf = flds.get("id")
                            tid = _rg_extract_id_lit(idf[0], idf[1]) if idf else None
                            if tid:
                                st = get_task(store_key, tid)
                                st["is_task"] = True
                                st["existed"] = True
                                rf = flds.get("required_approvals")
                                if rf is None or rf[0] == "None":
                                    st["req"] = "omitted"
                                else:
                                    mr = re.match(r"^Some\s*\(\s*(\d+)\s*\)$", rf[0])
                                    st["req"] = int(mr.group(1)) if mr else "unknown"
                            continue
                        if kind in ("TaskUpdateReq", "TaskUpdateArgs"):
                            idf = flds.get("task_id") or flds.get("id")
                            tid = _rg_extract_id_lit(idf[0], idf[1]) if idf else None
                            if tid:
                                rf = flds.get("required_approvals")
                                if rf and rf[0] != "None":
                                    mr = re.match(r"^Some\s*\(\s*(\d+)\s*\)$", rf[0])
                                    get_task(store_key, tid)["req"] = int(mr.group(1)) if mr else "unknown"
                            continue

                        idf = flds.get("id")
                        tid = _rg_extract_id_lit(idf[0], idf[1]) if idf else None
                        if not tid:
                            continue
                        st = get_task(store_key, tid)
                        prev_existed, prev_req, prev_sts = batch_prev.setdefault(
                            tid, (st["existed"], st["req"], set(st["status"]))
                        )
                        eff_outcome = outcome
                        eff_caller = caller_kind

                        if kind in ("PutNode", "NodePutReq", "HelperPut"):
                            tf, bf = flds.get("tags"), flds.get("body")
                            if not tf or not bf:
                                continue
                            t_lit, has_task, t_sts = _rg_parse_tags(tf[0], tf[1])
                            if not t_lit:
                                st["req"] = "unknown"
                                continue
                            if not has_task:
                                continue
                            _, raw_req, b_sts, has_ft = _rg_parse_json_body(bf[0], bf[1])
                            next_req: object = "omitted" if raw_req == "absent" else raw_req
                            if kind == "HelperPut":
                                if hname in put_helper_meta:
                                    ret_unit, injects_req, fixed_caller = put_helper_meta[hname]
                                    if injects_req and next_req == "omitted":
                                        next_req = "unknown"
                                    if eff_outcome == "unknown" and ret_unit and called_fn == hname and bound is None:
                                        eff_outcome = "ok"
                                    if eff_caller == "other" and fixed_caller != "other":
                                        eff_caller = fixed_caller
                                elif hname in var_exprs and "required_approvals" in var_exprs[hname][0] and next_req == "omitted":
                                    next_req = "unknown"
                            next_sts = t_sts | b_sts
                        elif kind == "PatchNode":
                            if not st["is_task"]:
                                continue
                            pf = flds.get("patch")
                            if not pf:
                                continue
                            p_lit, p_req, p_sts, p_ft = _rg_parse_json_body(pf[0], pf[1])
                            next_req = (st["req"] if p_req == "absent" else p_req) if p_lit else "unknown"
                            next_sts = p_sts if p_sts else set(st["status"])
                            has_ft = st["has_ft"] or p_ft
                        else:  # AddTags
                            if not st["is_task"]:
                                continue
                            tf = flds.get("tags")
                            if not tf:
                                continue
                            t_lit, _, a_sts = _rg_parse_tags(tf[0], tf[1])
                            if not t_lit:
                                continue
                            next_req = st["req"]
                            next_sts = set(st["status"]) | a_sts
                            has_ft = st["has_ft"]

                        entered = [s for s in ("done", "approved") if s in next_sts and s not in prev_sts]
                        if (
                            entered
                            and q > 0
                            and eff_outcome == "ok"
                            and not is_backend
                            and eff_caller != "store"
                            and not st["is_container"]
                            and not has_ft
                        ):
                            gated = entered[0]
                            apps = st["approvals"]
                            ln = cl.count("\n", 0, sa) + 1
                            if next_req == "omitted" and apps < q:
                                findings.append((
                                    f"{rel}:{ln}",
                                    f"task `{tid}` enters `status:{gated}` under ReviewGate (default quorum {q}) "
                                    f"without explicit `required_approvals` ({apps}/{q} visible approval(s))",
                                ))
                            elif (
                                next_req == 0
                                and eff_caller != "human"
                                and prev_existed
                                and (prev_req == "omitted" or (isinstance(prev_req, int) and prev_req > 0))
                            ):
                                eff_prev = q if prev_req == "omitted" else prev_req
                                if apps < eff_prev:
                                    pdesc = f"omitted (default {q})" if prev_req == "omitted" else str(prev_req)
                                    findings.append((
                                        f"{rel}:{ln}",
                                        f"non-human caller downgrades task `{tid}` to `required_approvals: 0` entering "
                                        f"`status:{gated}` after prior {pdesc} quorum ({apps}/{eff_prev} visible approval(s))",
                                    ))

                        st["is_task"] = True
                        st["existed"] = True
                        st["req"] = next_req
                        st["status"] = next_sts
                        st["has_ft"] = has_ft

            return findings

        for _rg_rel, _rg_raw_lines, _rg_clean_lines, _rg_tmask, _rg_is_test in rust_cache:
            if not _rg_is_test:
                continue
            _rg_raw = "\n".join(_rg_raw_lines)
            if not (
                ("install_hook_plugin" in _rg_raw and ("Swarm" in _rg_raw or "ReviewGate" in _rg_raw))
                or "[plugins.swarm]" in _rg_raw
                or "[plugins.review_gate]" in _rg_raw
            ):
                continue
            if (root / _rg_rel).is_symlink():
                continue
            for _rg_loc, _rg_msg in _rg_scan_file(
                _rg_rel, _rg_raw, _rg_default_q, "\n".join(_rg_clean_lines)
            ):
                add_finding(_RG_CAT, _rg_loc, _rg_msg)

        for _rg_sdir in _scoped_stack_dirs:
            _rg_eval_tasks = f"{_rg_sdir.name}/eval/tasks"
            for _rg_dp, _rg_dns, _rg_fns in os.walk(_rg_sdir, followlinks=False):
                _rg_dpath = Path(_rg_dp)
                _rg_rel_d = _rg_dpath.relative_to(root).as_posix()
                _rg_dns[:] = sorted(
                    d
                    for d in _rg_dns
                    if d not in _RG_STACK_SKIP_DIRS
                    and f"{_rg_rel_d}/{d}" != _rg_eval_tasks
                    and not (_rg_dpath / d).is_symlink()
                )
                for _rg_fn in sorted(_rg_fns):
                    if not _rg_fn.endswith(".rs"):
                        continue
                    _rg_rel = f"{_rg_rel_d}/{_rg_fn}"
                    if not is_test_rs_file(_rg_rel):
                        continue
                    _rg_p = _rg_dpath / _rg_fn
                    if _rg_p.is_symlink():
                        continue
                    _rg_raw = _rg_p.read_text(encoding="utf-8", errors="ignore")
                    for _rg_loc, _rg_msg in _rg_scan_file(_rg_rel, _rg_raw, _rg_default_q):
                        add_finding(_RG_CAT, _rg_loc, _rg_msg)

# 11t: plugin-host-head-seq-race (shift-left guard for
# incident:canary_rollback:test_ui_ui_unit_test; full mode & --ui-only,
# hard-fails under STRICT_ARCH=0, zero legacy baseline).
# While a live UI server / PluginHost loop runs, its periodic reconcile tick can
# emit a `plugin.status` Store event after an unsettled `plugins`-table mutation
# (even a silent `table_put`) or a `hot_reload = true` plugin config/manifest
# write. Reject exact `head_seq` / `sync_meta` equality and unfiltered
# `events_since` emptiness/exact-length assertions across a suspension point
# (or without one on `flavor = "multi_thread"`).
import bisect as _ph_bisect

_PH_CAT = "plugin-host-head-seq-race"
_PH_SKIP_DIRS = frozenset({"target", ".git", "__pycache__", "node_modules", "dist"})
_PH_DIRECT_HOSTS = ("start_server", "Ui::start", "spawn_ui_plugin_host")
_PH_BRIDGE_NAMES = (
    "set_plugin_enabled", "upsert_plugin_spec", "seed_plugins_into_store",
    "remove_plugin", "prune_retired_builtin_plugins", "seed_and_list_plugins",
)
_PH_TABLE_NAMES = (
    "TablePut", "TablePatch", "TableDelete",
    "table_put", "table_patch", "table_delete",
)
_PH_PAT_SKIP = frozenset({"let", "mut", "ref", "_"})

_PH_FN_RE = re.compile(r"\bfn\s+([A-Za-z_]\w*)\s*([<(])")
_PH_FN_QUAL_RE = re.compile(r"(?:pub(?:\s*\([^)]*\))?|async|const|unsafe|extern)\s*$")
_PH_IDENT_RE = re.compile(r"^[A-Za-z_]\w*$")
_PH_IDENT_TOK_RE = re.compile(r"\b([A-Za-z_]\w*)\b")
_PH_CALL_RE = re.compile(r"\b([A-Za-z_]\w*)\s*\(")
_PH_INT_RE = re.compile(r"^\d[\d_]*(?:[iu](?:8|16|32|64|128|size))?$")
_PH_TEST_ATTR_RE = re.compile(r"#\s*\[\s*(?:[A-Za-z_]\w*::)*test\b")
_PH_MT_ATTR_RE = re.compile(r'\bflavor\s*=\s*"multi_thread"')
_PH_MT_BODY_RE = re.compile(r"\bnew_multi_thread\s*\(")
_PH_ITEM_RE = re.compile(
    r"(?:pub(?:\s*\([^)]*\))?\s+)?(?:const\s+|async\s+|unsafe\s+|extern\s+)*"
    r"(?:fn|struct|enum|impl|mod|trait)\b"
)
_PH_CTRL_RE = re.compile(r"(for|while|loop|if|match|unsafe)\b")
_PH_MACRO_BRACE_RE = re.compile(r"(?:[A-Za-z_]\w*::)*[A-Za-z_]\w*!\s*(?:[A-Za-z_]\w*\s*)?\{")
_PH_DELIM_RE = re.compile(r"[()\[\]{};]")
_PH_ARM_TOK_RE = re.compile(r"[()\[\]{},]|=>")
_PH_ASYNC_BLK_RE = re.compile(r"\basync\s*(?:move\s*)?(?:\|[^|]*\|\s*)?\{")
_PH_SUSPEND_RE = re.compile(
    r"\.\s*await\b|\b(?:tokio|futures)::(?:try_)?(?:join|select)!\s*[\({]|\.\s*block_on\s*\("
)
_PH_DIRECT_START_RE = re.compile(
    r"\b(?:start_server|spawn_ui_plugin_host)\s*\(|\bUi\s*::\s*start\w*\s*\("
)
_PH_HOST_LOOP_RE = re.compile(r"\.\s*(?:spawn_loop|run_loop|run)\s*\(")
_PH_HOST_STATIC_RE = re.compile(r"\bPluginHost\s*::\s*(?:spawn_loop|run_loop|run)\s*\(")
_PH_ARC_CLONE_RE = re.compile(r"^(?:std::sync::)?Arc\s*::\s*clone\s*\(\s*&?\s*([A-Za-z_]\w*)")
_PH_STOP_RE = re.compile(r"\.\s*(?:shutdown|end|cancel|abort)\s*\(")
_PH_RECONCILE_RE = re.compile(r"\.\s*reconcile_once\s*\(")
_PH_SETTLE_RE = re.compile(
    r'\b(?:PLUGIN_STATUS_EVENT_KIND|PluginRunState|status_rx)\b|"plugin\.status"'
)
_PH_HOST_STATUS_RE = re.compile(r"\.\s*status(?:es)?\s*\(")
_PH_HOT_RE = re.compile(r"\bhot_reload\s*[:=]\s*(true|false)\b")
_PH_CFG_ASSIGN_RE = re.compile(r"\bconfig_path\s*[:=]\s*Some\s*\(\s*&?\s*([A-Za-z_]\w*)")
_PH_BRIDGE_RE = re.compile(
    r"\b(?:set_plugin_enabled|upsert_plugin_spec|seed_plugins_into_store|remove_plugin"
    r"|prune_retired_builtin_plugins|seed_and_list_plugins(?:_with_builtins(?:_and_issues)?)?)\s*\("
)
_PH_TBL_CALL_RE = re.compile(r"(::|\.)\s*(?:table_put|table_patch|table_delete)\s*(?:::\s*(<))?")
_PH_TBL_STRUCT_RE = re.compile(r"\b(?:TablePut|TablePatch|TableDelete)\s*\{")
_PH_PLUGINS_VAL_RE = re.compile(
    r'^(?:&?\s*"plugins"(?:\s*\.\s*(?:into|to_string|to_owned)\s*\(\s*\))?'
    r'|String\s*::\s*from\s*\(\s*"plugins"\s*\))$'
)
_PH_SQL_RE = re.compile(
    r"\b(?:INSERT\s+(?:OR\s+\w+\s+)?INTO|REPLACE\s+INTO|UPDATE|DELETE\s+FROM)\s+plugins\b",
    re.I,
)
_PH_COMMIT_RE = re.compile(r"\bcommit(?:_batch)?\s*\(")
_PH_PUSH_RE = re.compile(r"^\s*([A-Za-z_]\w*)\s*\.\s*push\s*\(")
_PH_FS_WRITE_RE = re.compile(r"\bfs\s*::\s*(write|remove_file)\s*\(")
_PH_PCFG_RE = re.compile(r"\[\[?plugins\b|\bpaths\s*=|plugin\.toml")
_PH_ASSERT_RE = re.compile(r"\b(assert_eq|debug_assert_eq|assert|debug_assert)!\s*\(")
_PH_EV_SINCE_RE = re.compile(r"\.\s*events_since\s*\(")
_PH_EV_FILT_CALL_RE = re.compile(r"\.\s*(?:filter|filter_map|retain)\s*\(")
_PH_EV_FILT_BODY_RE = re.compile(
    r'\b(?:kind|actor|target|PLUGIN_STATUS_EVENT_KIND|StoreEventKind)\b'
    r'|"plugin\.status"|"table\.'
)
_PH_EV_PASS_RE = re.compile(
    r"^(?:\.\s*(?:clone|as_slice|iter|into_iter|cloned|copied|collect(?:\s*::<[^>]*>)?)\s*\(\s*\)\s*)*$"
)
_PH_RETAIN_RE = re.compile(r"\b([A-Za-z_]\w*)\s*\.\s*retain\s*\(")
_PH_EMPTY_TAIL_RE = re.compile(r"\.\s*is_empty\s*\(\s*\)\s*$")
_PH_LEN_TAIL_RE = re.compile(r"\.\s*(?:len|count)\s*\(\s*\)\s*$")
_PH_CAST_TAIL_RE = re.compile(r"\s+as\s+[iu](?:8|16|32|64|128|size)\s*$")
_PH_UNWRAP_RE = re.compile(
    r"^(?:\s*(?:\.\s*(?:await|unwrap\s*\(\s*\)|ok\s*\(\s*\)|clone\s*\(\s*\)"
    r"|as_ref\s*\(\s*\)|copied\s*\(\s*\)|expect\s*\([^()]*\))|\?))*$"
)
_PH_ARITH_RE = re.compile(r"\.\s*(?:saturating|wrapping|checked)_(?:add|sub)\s*\(")
_PH_ASSIGN_RE = re.compile(r"^\s*([A-Za-z_]\w*)\s*=(?![=>])")
_PH_QUICK_LET_RE = re.compile(r"\blet\s+(?:mut\s+)?([A-Za-z_]\w*)\b([^;]{0,240});")
_PH_TBL_CONST_RE = re.compile(r'\bconst\s+([A-Za-z_]\w*)\s*:[^=;]*=\s*"plugins"\s*;')
_PH_REC_ALIAS_RE = re.compile(r"^[&*\s]*[A-Za-z_]\w*(?:\s*\.\s*(?:clone\s*\(\s*\)|row))?$")
_PH_REC_GET_RE = re.compile(r"\btable_get\w*\s*::<[^>]*\bPluginRecord\b")
_PH_PLUGIN_REC_RE = re.compile(r"\bPluginRecord\b")
_PH_PLUGIN_HOST_RE = re.compile(r"\bPluginHost\b")
_PH_PLUGIN_SCHEMA_RE = re.compile(r"\bPluginRecord\s*::\s*(?:SCHEMA|TABLE)\b")


def _ph_has_seq(text: str) -> bool:
    return "assert" in text and (
        "head_seq" in text or "events_since" in text or "sync_meta" in text
    )


def _ph_has_loop_call(text: str) -> bool:
    return (
        "spawn_loop" in text
        or "run_loop" in text
        or ("run" in text and bool(_PH_HOST_LOOP_RE.search(text) or _PH_HOST_STATIC_RE.search(text)))
    )


def _ph_has_host(text: str) -> bool:
    return any(k in text for k in _PH_DIRECT_HOSTS) or (
        ("PluginHost" in text or "plugin_host" in text) and _ph_has_loop_call(text)
    )


def _ph_has_sql(text: str) -> bool:
    return ("plugins" in text or "PLUGINS" in text) and bool(_PH_SQL_RE.search(text))


def _ph_has_mut(cl: str, nc: str) -> bool:
    return (
        any(k in cl for k in _PH_BRIDGE_NAMES)
        or "hot_reload" in cl
        or (any(k in cl for k in _PH_TABLE_NAMES) and ("PluginRecord" in cl or 'plugins"' in nc))
        or _ph_has_sql(nc)
    )


def _ph_calls_any(cl: str, names: set[str]) -> bool:
    return bool(names) and any(m.group(1) in names for m in _PH_CALL_RE.finditer(cl))


def _ph_refs_any(cl: str, names: set[str]) -> bool:
    return bool(names) and any(m.group(1) in names for m in _PH_IDENT_TOK_RE.finditer(cl))


def _ph_mask_async(cl: str) -> str:
    if "async" not in cl:
        return cl
    out, pos = [], 0
    for m in _PH_ASYNC_BLK_RE.finditer(cl):
        if m.start() < pos:
            continue
        close = _find_matching_delim(cl, m.end(), "{", "}")
        if close == -1:
            break
        out.extend((cl[pos : m.end()], _blank_preserving_nl(cl[m.end() : close]), "}"))
        pos = close + 1
    return ("".join(out) + cl[pos:]) if out else cl


def _ph_has_suspend(cl: str) -> bool:
    if "await" not in cl and "join!" not in cl and "select!" not in cl and "block_on" not in cl:
        return False
    return bool(_PH_SUSPEND_RE.search(_ph_mask_async(cl)))


def _ph_recv_chain(cl: str, i: int) -> str:
    end = i
    while i > 0:
        while i > 0 and cl[i - 1].isspace():
            i -= 1
        if i == 0:
            break
        ch = cl[i - 1]
        if ch in ")]":
            op, depth, i = ("(" if ch == ")" else "["), 1, i - 1
            while i > 0 and depth > 0:
                i -= 1
                depth += 1 if cl[i] == ch else (-1 if cl[i] == op else 0)
        elif ch.isalnum() or ch in "_.:?":
            i -= 1
        else:
            break
    return cl[i:end].strip()


def _ph_recv_root(chain: str) -> str | None:
    m = _PH_ARC_CLONE_RE.match(chain) or re.match(r"^([A-Za-z_]\w*)", chain.lstrip("("))
    return m.group(1) if m else None


def _ph_recv_is_host(chain: str, host_vars: set[str]) -> bool:
    return bool(chain) and (
        bool(_PH_PLUGIN_HOST_RE.search(chain))
        or _ph_recv_root(chain) in host_vars
        or bool(re.search(r"\bplugin_host\b", chain))
    )


def _ph_find_hdr_end(cl: str, start: int, end: int) -> tuple[str, int]:
    depth = 0
    for m in _PH_DELIM_RE.finditer(cl, start, end):
        ch = m.group(0)
        if ch in "([":
            depth += 1
        elif ch in ")]":
            depth = max(0, depth - 1)
        elif depth == 0 and ch in "{;":
            return ch, m.start()
    return "", -1


def _ph_leading_attrs(nc: str, cl: str, p: int) -> str:
    while p > 0:
        while p > 0 and cl[p - 1].isspace():
            p -= 1
        win = cl[max(0, p - 48) : p]
        mq = _PH_FN_QUAL_RE.search(win)
        if not mq or (mq.start() > 0 and (win[mq.start() - 1].isalnum() or win[mq.start() - 1] == "_")):
            break
        p -= len(win) - mq.start()
    attrs: list[str] = []
    while p > 0:
        while p > 0 and cl[p - 1].isspace():
            p -= 1
        if p == 0 or cl[p - 1] != "]":
            break
        end, depth, i = p, 1, p - 1
        while i > 0 and depth > 0:
            i -= 1
            depth += 1 if cl[i] == "]" else (-1 if cl[i] == "[" else 0)
        if depth != 0:
            break
        j = i
        while j > 0 and cl[j - 1].isspace():
            j -= 1
        if j == 0 or cl[j - 1] != "#":
            break
        attrs.append(nc[j - 1 : end])
        p = j - 1
    return "\n".join(reversed(attrs))


def _ph_pat_ident(pat: str) -> str | None:
    s = re.sub(r"^(?:(?:ref|mut)\s+)+", "", pat.strip())
    return s if _PH_IDENT_RE.match(s) and s != "_" else None


def _ph_parse_let(scl: str) -> tuple[str, str, int] | None:
    m = re.match(r"^\s*let\b", scl)
    if not m:
        return None
    depth = ang = 0
    colon, i, n = -1, m.end(), len(scl)
    while i < n:
        ch = scl[i]
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth = max(0, depth - 1)
        elif depth == 0:
            if scl[i : i + 2] in ("->", "=>", "::"):
                i += 2
                continue
            if ch == "<":
                ang += 1
            elif ch == ">" and ang > 0:
                ang -= 1
            elif ang == 0 and ch == ":" and colon == -1:
                colon = i
            elif ang == 0 and ch == "=":
                if (i + 1 < n and scl[i + 1] in "=>") or (i > 0 and scl[i - 1] in "=!<>"):
                    i += 2
                    continue
                if colon == -1:
                    return scl[m.end() : i].strip(), "", i + 1
                return scl[m.end() : colon].strip(), scl[colon + 1 : i].strip(), i + 1
        i += 1
    return None


def _ph_trim_pair(cl: str, nc: str) -> tuple[str, str]:
    ls, rs = len(nc) - len(nc.lstrip()), len(nc.rstrip())
    return cl[ls:rs], nc[ls:rs]


def _ph_strip_parens(cl: str, nc: str) -> tuple[str, str]:
    while True:
        cl, nc = _ph_trim_pair(cl, nc)
        if cl.startswith("(") and cl.endswith(")") and _find_matching_delim(cl, 1, "(", ")") == len(cl) - 1:
            cl, nc = cl[1:-1], nc[1:-1]
            continue
        return cl, nc


def _ph_split_op(cl: str, op: str) -> list[tuple[int, int]]:
    spans, depth, seg, i, n, olen = [], 0, 0, 0, len(cl), len(op)
    while i < n:
        ch = cl[i]
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth = max(0, depth - 1)
        elif depth == 0 and cl[i : i + olen] == op:
            if op == "==" and ((i > 0 and cl[i - 1] in "=!<>") or (i + 2 < n and cl[i + 2] == "=")):
                i += 1
                continue
            if op in ("+", "-") and i + 1 < n and cl[i + 1] in ("=", ">"):
                i += 2
                continue
            spans.append((seg, i))
            i += olen
            seg = i
            continue
        i += 1
    spans.append((seg, n))
    return spans


def _ph_has_ev_filter(cl: str, nc: str) -> bool:
    for m in _PH_EV_FILT_CALL_RE.finditer(cl):
        c = _find_matching_delim(cl, m.end(), "(", ")")
        if c != -1 and _PH_EV_FILT_BODY_RE.search(nc[m.end() : c]):
            return True
    return False


def _ph_seq_expr(expr_cl: str, st: dict) -> tuple[str, int, bool] | None:
    s, _ = _ph_strip_parens(expr_cl, expr_cl)
    mw = re.match(r"^(?:Some|Ok)\s*\(", s)
    if mw and _find_matching_delim(s, mw.end(), "(", ")") == len(s) - 1:
        s, _ = _ph_strip_parens(s[mw.end() : -1], s[mw.end() : -1])
    for op in ("+", "-"):
        if op not in s:
            continue
        parts = _ph_split_op(s, op)
        if len(parts) == 2 and s[parts[0][0] : parts[0][1]].strip():
            a = _ph_seq_expr(s[parts[0][0] : parts[0][1]], st)
            b = _ph_seq_expr(s[parts[1][0] : parts[1][1]], st)
            if a and a[0] == "seq" and b and b[0] == "seq":
                return ("seq_diff_racy", max(a[1], b[1]), a[2] or b[2]) if (op == "-" and a[1] != b[1]) else None
            return a if (a and a[0] == "seq") else (b if (op == "+" and b and b[0] == "seq") else None)
    for ma in _PH_ARITH_RE.finditer(s):
        c = _find_matching_delim(s, ma.end(), "(", ")")
        if c != -1 and _PH_UNWRAP_RE.match(s[c + 1 :]):
            base = _ph_seq_expr(s[: ma.start()], st)
            if base and base[0] == "seq":
                return base
    while s:
        s, _ = _ph_strip_parens(s, s)
        if s.startswith(("&", "*")):
            s = re.sub(r"^(?:&\s*(?:mut\s+)?|\*)", "", s).strip()
        elif (mc := _PH_CAST_TAIL_RE.search(s)):
            s = s[: mc.start()].strip()
        elif (mw := re.match(r"^(?:Some|Ok)\s*\(", s)) and _find_matching_delim(s, mw.end(), "(", ")") == len(s) - 1:
            s = s[mw.end() : -1].strip()
        elif s.endswith(".clone()"):
            s = s[:-8].strip()
        else:
            break
    if not s:
        return None
    if _PH_INT_RE.match(s):
        return ("lit", 0, False)
    if s in st["seq"]:
        return ("seq", st["seq"][s], False)
    if s in st["meta"]:
        return ("meta", st["meta"][s], False)
    ep = st["epoch"]
    if (m_hs := re.search(r"\.\s*head_seq\s*\(\s*\)", s)) and _PH_UNWRAP_RE.match(s[m_hs.end() :]):
        return ("seq", ep, True)
    if (m_sm := re.search(r"\.\s*sync_meta\s*\(\s*\)", s)):
        tail = s[m_sm.end() :]
        if _PH_UNWRAP_RE.match(tail):
            return ("meta", ep, True)
        m_f = re.search(r"\.\s*head_seq\b", tail)
        if m_f and _PH_UNWRAP_RE.match(tail[: m_f.start()]) and _PH_UNWRAP_RE.match(tail[m_f.end() :]):
            return ("seq", ep, True)
        return None
    m_mf = re.match(r"^([A-Za-z_]\w*)(.*)\.\s*head_seq\s*$", s, re.S)
    if m_mf and m_mf.group(1) in st["meta"] and _PH_UNWRAP_RE.match(m_mf.group(2)):
        return ("seq", st["meta"][m_mf.group(1)], False)
    return None


def _ph_is_racy_evs(expr_cl: str, expr_nc: str, st: dict) -> bool:
    cl, nc = _ph_strip_parens(expr_cl, expr_nc)
    while cl.startswith("&"):
        cl, nc = _ph_trim_pair(cl[1:], nc[1:])
    if _ph_has_ev_filter(cl, nc):
        return False
    if (m_ev := _PH_EV_SINCE_RE.search(cl)):
        c = _find_matching_delim(cl, m_ev.end(), "(", ")")
        if c == -1:
            return False
        a0, a1 = _split_top_level_args(cl, m_ev.end(), c)[0]
        since = _ph_seq_expr(cl[a0:a1], st)
        if since is None:
            return False
        return since[1] < st["epoch"] if since[0] == "seq" else (
            since[0] == "lit" and st["epoch"] > 0 and st["unsettled"]
        )
    m_id = re.match(r"^([A-Za-z_]\w*)", cl)
    return bool(
        m_id and m_id.group(1) in st["racy_evs"] and _PH_EV_PASS_RE.match(cl[m_id.end() :].strip())
    )


def _ph_detect_mut(
    cl: str, nc: str, rec_fns: set[str], rec_vars: set[str],
    tbl_vars: set[str], mut_fns: set[str], op_vars: set[str],
) -> tuple[bool, bool]:
    imm = (
        ("plugin" in cl and bool(_PH_BRIDGE_RE.search(cl)))
        or _ph_has_sql(nc)
        or _ph_calls_any(cl, mut_fns)
    )
    op_mut = False
    if "table_" in cl:
        for mt in _PH_TBL_CALL_RE.finditer(cl):
            pos, targs = mt.end(), ""
            if mt.group(2) == "<":
                tend = _skip_angles(cl, pos - 1, len(cl))
                if tend == -1:
                    continue
                targs, pos = cl[pos - 1 : tend], tend
            pos = _skip_ws(cl, pos)
            if pos >= len(cl) or cl[pos] != "(":
                continue
            c = _find_matching_delim(cl, pos + 1, "(", ")")
            if c == -1:
                continue
            acl = cl[pos + 1 : c]
            hit = (
                bool(_PH_PLUGIN_REC_RE.search(targs))
                or bool(_PH_PLUGIN_REC_RE.search(acl))
                or _ph_calls_any(acl, rec_fns)
                or _ph_refs_any(acl, rec_vars)
                or any(
                    _PH_PLUGINS_VAL_RE.match(av) or av in tbl_vars
                    for a0, a1 in _split_top_level_args(cl, pos + 1, c)[:2]
                    for av in (nc[a0:a1].strip(),)
                )
            )
            if hit:
                if mt.group(1) == "::":
                    op_mut = True
                else:
                    imm = True
    if "Table" in cl:
        for ms in _PH_TBL_STRUCT_RE.finditer(cl):
            c = _find_matching_delim(cl, ms.end(), "{", "}")
            if c == -1:
                continue
            for f0, f1 in _split_top_level_args(cl, ms.end(), c):
                if cl[f0:f1].strip() == "table" and "table" in tbl_vars:
                    op_mut = True
                    break
                if (mf := re.match(r"^table\s*:\s*(.+)$", nc[f0:f1].strip(), re.S)):
                    val = mf.group(1).strip()
                    if _PH_PLUGINS_VAL_RE.match(val) or _PH_PLUGIN_SCHEMA_RE.search(val) or val in tbl_vars:
                        op_mut = True
                    break
    if op_vars and "commit" in cl:
        for mc in _PH_COMMIT_RE.finditer(cl):
            c = _find_matching_delim(cl, mc.end(), "(", ")")
            if c != -1 and _ph_refs_any(cl[mc.end() : c], op_vars):
                imm = True
                break
    return imm, op_mut


def _ph_detect_hot_write(
    cl: str, nc: str, man_fns: set[str], man_vars: set[str],
    cfg_vars: set[str], pcfg_vars: set[str],
) -> bool:
    if _ph_calls_any(cl, man_fns):
        return True
    if "fs" not in cl:
        return False
    for mf in _PH_FS_WRITE_RE.finditer(cl):
        c = _find_matching_delim(cl, mf.end(), "(", ")")
        if c == -1:
            continue
        args = _split_top_level_args(cl, mf.end(), c)
        p_cl, p_nc = cl[args[0][0] : args[0][1]], nc[args[0][0] : args[0][1]]
        if "plugin.toml" in p_nc or _ph_refs_any(p_cl, man_vars):
            return True
        if mf.group(1) == "write" and len(args) >= 2 and (
            "config.toml" in p_nc or _ph_refs_any(p_cl, cfg_vars)
        ):
            b_cl, b_nc = cl[args[1][0] : args[1][1]], nc[args[1][0] : args[1][1]]
            if _PH_PCFG_RE.search(b_nc) or _ph_refs_any(b_cl, pcfg_vars):
                return True
    return False


def _ph_has_settle(cl: str, nc: str, host_vars: set[str]) -> bool:
    return (
        bool(_PH_RECONCILE_RE.search(cl))
        or bool(_PH_SETTLE_RE.search(nc))
        or any(
            _ph_recv_is_host(_ph_recv_chain(cl, m.start()), host_vars)
            for m in _PH_HOST_STATUS_RE.finditer(cl)
        )
    )


def _ph_param_vars(params_cl: str, type_re: re.Pattern[str]) -> set[str]:
    out: set[str] = set()
    for p0, p1 in _split_top_level_args(params_cl, 0, len(params_cl)):
        part = params_cl[p0:p1]
        if ":" in part and type_re.search(part):
            if (nm := _ph_pat_ident(part.split(":", 1)[0])):
                out.add(nm)
    return out


def _ph_quick_typed_vars(
    params_cl: str, body_cl: str, type_re: re.Pattern[str], ctor_fns: set[str]
) -> set[str]:
    out = _ph_param_vars(params_cl, type_re)
    if type_re.search(body_cl) or any(fn in body_cl for fn in ctor_fns):
        for ml in _PH_QUICK_LET_RE.finditer(body_cl):
            if type_re.search(ml.group(2)) or _ph_calls_any(ml.group(2), ctor_fns):
                out.add(ml.group(1))
    return out


def _ph_find_starts(
    cl: str, host_vars: set[str], start_fns: set[str], hot_fns: set[str]
) -> tuple[bool, set[str], bool]:
    started = bool(_PH_DIRECT_START_RE.search(cl))
    handles: set[str] = set()
    hot = False

    def _add_args(open_end: int) -> None:
        c = _find_matching_delim(cl, open_end, "(", ")")
        if c != -1:
            for a0, a1 in _split_top_level_args(cl, open_end, c):
                if (aid := _ph_recv_root(cl[a0:a1].strip().lstrip("&"))):
                    handles.add(aid)

    if "spawn_loop" in cl or "run" in cl:
        for ml in _PH_HOST_LOOP_RE.finditer(cl):
            chain = _ph_recv_chain(cl, ml.start())
            if _ph_recv_is_host(chain, host_vars):
                started = True
                if (rid := _ph_recv_root(chain)):
                    handles.add(rid)
                _add_args(ml.end())
        if "PluginHost" in cl:
            for ml in _PH_HOST_STATIC_RE.finditer(cl):
                started = True
                _add_args(ml.end())
    if start_fns:
        for mc in _PH_CALL_RE.finditer(cl):
            if mc.group(1) in start_fns:
                started = True
                hot = hot or mc.group(1) in hot_fns
    return started, handles, hot


def _ph_match_arms(cl: str, start: int, end: int) -> list[tuple[int, int, bool]]:
    arms, ap = [], start
    while ap < end:
        depth, arrow = 0, -1
        for m in _PH_ARM_TOK_RE.finditer(cl, ap, end):
            tok = m.group(0)
            if tok in "([{":
                depth += 1
            elif tok in ")]}":
                depth = max(0, depth - 1)
            elif depth == 0 and tok == "=>":
                arrow = m.start()
                break
        if arrow == -1:
            break
        ab = _skip_ws(cl, arrow + 2, end)
        if ab < end and cl[ab] == "{":
            ac = _find_matching_delim(cl, ab + 1, "{", "}")
            if ac == -1 or ac >= end:
                break
            arms.append((ab + 1, ac, True))
            ap = _skip_ws(cl, ac + 1, end)
            if ap < end and cl[ap] == ",":
                ap += 1
        else:
            depth, ae = 0, end
            for m in _PH_ARM_TOK_RE.finditer(cl, ab, end):
                tok = m.group(0)
                if tok in "([{":
                    depth += 1
                elif tok in ")]}":
                    depth = max(0, depth - 1)
                elif depth == 0 and tok == ",":
                    ae = m.start()
                    break
            arms.append((ab, ae, False))
            ap = ae + 1
    return arms


def _ph_scan_file(
    raw: str, *, is_test: bool, tmask: list[bool] | None = None
) -> list[tuple[str, int, str]]:
    nc, cl = _strip_rust_views(raw, need_no_comments=True)
    if not (_ph_has_seq(cl) and _ph_has_host(cl) and _ph_has_mut(cl, nc)):
        return []
    if not is_test and tmask is None:
        if "test" not in cl:
            return []
        tmask = cfg_test_line_mask(cl.splitlines())
    line_starts, nl = [0], cl.find("\n")
    while nl != -1:
        line_starts.append(nl + 1)
        nl = cl.find("\n", nl + 1)

    fns, n = [], len(cl)
    for m in _PH_FN_RE.finditer(cl):
        pos = m.end() - 1
        if cl[pos] == "<":
            pos = _skip_angles(cl, pos, n)
            if pos == -1:
                continue
            pos = _skip_ws(cl, pos, n)
        if pos >= n or cl[pos] != "(":
            continue
        pc = _find_matching_delim(cl, pos + 1, "(", ")")
        if pc == -1:
            continue
        ch, hp = _ph_find_hdr_end(cl, pc + 1, n)
        if ch != "{":
            continue
        be = _find_matching_delim(cl, hp + 1, "{", "}")
        if be == -1:
            continue
        hdr = cl[pc + 1 : hp]
        ret = re.split(r"\bwhere\b", hdr.split("->", 1)[1], maxsplit=1)[0] if "->" in hdr else ""
        ln = _ph_bisect.bisect_right(line_starts, m.start())
        fns.append((m.group(1), m.start(), ln, cl[pos + 1 : pc], ret, hp + 1, be))
    if not fns:
        return []
    cand_fns = []
    for f in fns:
        if not _ph_has_seq(cl[f[5] : f[6]]):
            continue
        attrs = _ph_leading_attrs(nc, cl, f[1])
        in_tmask = bool(tmask and 0 <= f[2] - 1 < len(tmask) and tmask[f[2] - 1])
        if is_test or in_tmask or _PH_TEST_ATTR_RE.search(attrs):
            cand_fns.append((f, attrs))
    if not cand_fns:
        return []

    file_tbls = {m.group(1) for m in _PH_TBL_CONST_RE.finditer(nc)}
    rec_fns = {f[0] for f in fns if _PH_PLUGIN_REC_RE.search(f[4])}
    host_fns = {f[0] for f in fns if _PH_PLUGIN_HOST_RE.search(f[4])}
    man_fns = {
        f[0] for f in fns
        if "plugin.toml" in nc[f[5] : f[6]] and _PH_FS_WRITE_RE.search(cl[f[5] : f[6]])
    }
    fn_meta = [
        (
            f[0], cl[f[5] : f[6]], nc[f[5] : f[6]],
            _ph_quick_typed_vars(f[3], cl[f[5] : f[6]], _PH_PLUGIN_HOST_RE, host_fns),
            _ph_quick_typed_vars(f[3], cl[f[5] : f[6]], _PH_PLUGIN_REC_RE, rec_fns),
            bool(_PH_STOP_RE.search(cl[f[5] : f[6]])),
        )
        for f in fns
    ]
    start_fns: set[str] = set()
    hot_fns: set[str] = set()
    mut_fns: set[str] = set()
    for _ in range(4):
        changed = False
        for fname, bcl, bnc, hv, rv, has_stop in fn_meta:
            if fname not in start_fns and not has_stop and (
                _ph_has_host(bcl) or hv or any(s in bcl for s in start_fns)
            ):
                ok, _h, is_hot = _ph_find_starts(bcl, hv, start_fns, hot_fns)
                if ok:
                    start_fns.add(fname)
                    if is_hot or any(mh.group(1) == "true" for mh in _PH_HOT_RE.finditer(bcl)):
                        hot_fns.add(fname)
                    changed = True
            if fname not in mut_fns and fname not in start_fns and (
                _ph_has_mut(bcl, bnc) or rv or any(r in bcl for r in rec_fns)
                or any(t in bcl for t in file_tbls) or any(mf in bcl for mf in mut_fns)
            ):
                if not (_ph_has_suspend(bcl) and _ph_has_settle(bcl, bnc, hv)):
                    imm, op_m = _ph_detect_mut(bcl, bnc, rec_fns, rv, file_tbls, mut_fns, set())
                    if imm or (op_m and _PH_COMMIT_RE.search(bcl)):
                        mut_fns.add(fname)
                        changed = True
        if not changed:
            break

    hits: list[tuple[str, int, str]] = []
    next_lid = [1]

    def _clone(st: dict) -> dict:
        return {k: (v.copy() if isinstance(v, (dict, set)) else v) for k, v in st.items()}

    def _merge(base: dict, branches: list[dict]) -> dict:
        if not branches:
            return base
        out = _clone(base)
        live = {
            lid: val for br in branches for lid, val in br["live"].items()
            if lid in base["live"] or not val[0]
        }
        out["live"] = live
        out["unsettled"] = bool(live) and any(br["unsettled"] for br in branches)
        out["epoch"] = max(br["epoch"] for br in branches)
        out["hot_pending"] = any(br["hot_pending"] for br in branches)
        for key in ("seq", "meta"):
            out[key] = {
                k: min(vals) for k in base[key]
                if (vals := [br[key][k] for br in branches if k in br[key]])
            }
        out["racy_evs"] = {k for k in base["racy_evs"] if any(k in br["racy_evs"] for br in branches)}
        return out

    def _check_asserts(fn_name: str, is_mt: bool, scl: str, snc: str, off: int, st: dict) -> None:
        uns = st["unsettled"]
        mt_uns = is_mt and bool(st["live"]) and uns
        when = "on a `multi_thread` runtime" if is_mt else "across a suspension point"

        def _emit(pos: int, what: str) -> None:
            ln = _ph_bisect.bisect_right(line_starts, off + pos)
            hits.append((
                fn_name, ln,
                f"`{fn_name}` asserts {what} {when} after an unsettled plugin mutation "
                "while a live `PluginHost`/UI server may emit `plugin.status`; "
                "filter `PLUGIN_STATUS_EVENT_KIND` via `events_since`, settle/stop the host, "
                "or re-sample `head_seq` on the same `current_thread` tick",
            ))

        def _check_eq(lcl: str, lnc: str, rcl: str, rnc: str, pos: int) -> None:
            lcl, lnc = _ph_strip_parens(lcl, lnc)
            rcl, rnc = _ph_strip_parens(rcl, rnc)
            for acl, anc, bcl in ((lcl, lnc, rcl), (rcl, rnc, lcl)):
                if (ml := _PH_LEN_TAIL_RE.search(acl)) and acl != bcl and _ph_is_racy_evs(
                    acl[: ml.start()], anc[: ml.start()], st
                ):
                    _emit(pos, "unfiltered `events_since` exact length")
                    return
                if (me := _PH_EMPTY_TAIL_RE.search(acl)) and bcl == "true" and _ph_is_racy_evs(
                    acl[: me.start()], anc[: me.start()], st
                ):
                    _emit(pos, "unfiltered `events_since` emptiness")
                    return
            lk, rk = _ph_seq_expr(lcl, st), _ph_seq_expr(rcl, st)
            if (lk and lk[0] == "seq_diff_racy") or (rk and rk[0] == "seq_diff_racy"):
                _emit(pos, "exact `head_seq` delta")
            elif lk and rk:
                if lk[0] == rk[0] and lk[0] in ("seq", "meta") and (
                    lk[1] != rk[1] or (lk[2] and rk[2] and mt_uns)
                ):
                    _emit(pos, "exact `head_seq` equality" if lk[0] == "seq" else "exact `sync_meta` equality")
                elif uns and (
                    (lk[0] == "seq" and rk[0] == "lit" and lk[1] > 0)
                    or (rk[0] == "seq" and lk[0] == "lit" and rk[1] > 0)
                ):
                    _emit(pos, "exact `head_seq` equality")

        for ma in _PH_ASSERT_RE.finditer(scl):
            c = _find_matching_delim(scl, ma.end(), "(", ")")
            if c == -1:
                continue
            args = _split_top_level_args(scl, ma.end(), c)
            if ma.group(1) in ("assert_eq", "debug_assert_eq"):
                if len(args) >= 2:
                    (l0, l1), (r0, r1) = args[0], args[1]
                    _check_eq(scl[l0:l1], snc[l0:l1], scl[r0:r1], snc[r0:r1], ma.start())
            elif args:
                c0, c1 = args[0]
                for p0, p1 in _ph_split_op(scl[c0:c1], "&&"):
                    jcl, jnc = _ph_strip_parens(scl[c0 + p0 : c0 + p1], snc[c0 + p0 : c0 + p1])
                    eqp = _ph_split_op(jcl, "==")
                    if len(eqp) == 2:
                        (l0, l1), (r0, r1) = eqp
                        _check_eq(jcl[l0:l1], jnc[l0:l1], jcl[r0:r1], jnc[r0:r1], ma.start())
                    elif not jcl.startswith("!") and (me := _PH_EMPTY_TAIL_RE.search(jcl)):
                        if _ph_is_racy_evs(jcl[: me.start()], jnc[: me.start()], st):
                            _emit(ma.start(), "unfiltered `events_since` emptiness")

    def _scan_stmt(fn_name: str, is_mt: bool, s0: int, s1: int, st: dict) -> None:
        scl, snc = cl[s0:s1], nc[s0:s1]
        if not scl.strip():
            return
        if "hot_reload" in scl:
            for mh in _PH_HOT_RE.finditer(scl):
                st["hot_pending"] = mh.group(1) == "true"
        if "config_path" in scl:
            for mcp in _PH_CFG_ASSIGN_RE.finditer(scl):
                st["cfg_vars"].add(mcp.group(1))

        let_info = _ph_parse_let(scl) if "let" in scl else None
        has_commit = "commit" in scl and bool(_PH_COMMIT_RE.search(scl))
        imm, op_mut = _ph_detect_mut(
            scl, snc, rec_fns, st["rec_vars"], st["tbl_vars"], mut_fns, st["op_vars"]
        )
        def_op = None
        if op_mut and not has_commit:
            def_op = (
                _ph_pat_ident(let_info[0]) if let_info is not None
                else (pm.group(1) if (pm := _PH_PUSH_RE.match(scl)) else None)
            )
        if def_op is not None:
            st["op_vars"].add(def_op)
        elif op_mut:
            imm = True

        if st["live"] and (
            imm or (
                any(v[1] for v in st["live"].values())
                and _ph_detect_hot_write(scl, snc, man_fns, st["man_vars"], st["cfg_vars"], st["pcfg_vars"])
            )
        ):
            st["unsettled"] = True

        suspended = _ph_has_suspend(scl)
        if suspended and st["live"] and st["unsettled"]:
            st["epoch"] += 1

        started, extra_h, start_hot = _ph_find_starts(scl, st["host_vars"], start_fns, hot_fns)
        if started:
            hset = set(extra_h)
            if let_info is not None:
                hset.update(m.group(1) for m in _PH_IDENT_TOK_RE.finditer(let_info[0]) if m.group(1) not in _PH_PAT_SKIP)
            st["live"][next_lid[0]] = (frozenset(hset), st["hot_pending"] or start_hot)
            next_lid[0] += 1
            st["hot_pending"] = False

        if "assert" in scl and (st["epoch"] > 0 or (is_mt and st["live"] and st["unsettled"])):
            _check_asserts(fn_name, is_mt, scl, snc, s0, st)

        if st["racy_evs"] and "retain" in scl:
            for mr in _PH_RETAIN_RE.finditer(scl):
                c = _find_matching_delim(scl, mr.end(), "(", ")")
                if c != -1 and _PH_EV_FILT_BODY_RE.search(snc[mr.end() : c]):
                    st["racy_evs"].discard(mr.group(1))

        bv, bty, rcl, rnc = None, "", "", ""
        if let_info is not None:
            bv, bty = _ph_pat_ident(let_info[0]), let_info[1]
            rcl, rnc = _ph_trim_pair(scl[let_info[2] :], snc[let_info[2] :])
        elif (ma := _PH_ASSIGN_RE.match(scl)):
            bv = ma.group(1)
            rcl, rnc = _ph_trim_pair(scl[ma.end() :], snc[ma.end() :])
        if bv is not None:
            rid = _ph_recv_root(rcl.lstrip("&*"))
            def _set(key: str, cond: bool) -> None:
                (st[key].add if cond else st[key].discard)(bv)
            _set("rec_vars", bool(
                _PH_PLUGIN_REC_RE.search(bty) or re.search(r"\bPluginRecord\s*\{", rcl)
                or _PH_REC_GET_RE.search(rcl) or _ph_calls_any(rcl, rec_fns)
                or (rid in st["rec_vars"] and _PH_REC_ALIAS_RE.match(rcl))
            ))
            _set("host_vars", bool(
                _PH_PLUGIN_HOST_RE.search(bty) or re.search(r"\bPluginHost\s*::", rcl)
                or _ph_calls_any(rcl, host_fns)
                or (rid in st["host_vars"] and not _PH_HOST_LOOP_RE.search(rcl) and ".status" not in rcl)
            ))
            _set("tbl_vars", bool(_PH_PLUGINS_VAL_RE.match(rnc)))
            _set("man_vars", "plugin.toml" in rnc or _ph_calls_any(rcl, man_fns) or rid in st["man_vars"])
            if "config.toml" in rnc or rid in st["cfg_vars"]:
                st["cfg_vars"].add(bv)
            if _PH_PCFG_RE.search(rnc) or rid in st["pcfg_vars"]:
                st["pcfg_vars"].add(bv)
            if def_op != bv and not (rid in st["op_vars"] and not has_commit):
                st["op_vars"].discard(bv)
            sk = _ph_seq_expr(rcl, st)
            st["seq"].pop(bv, None)
            st["meta"].pop(bv, None)
            if sk and sk[0] in ("seq", "meta"):
                st[sk[0]][bv] = sk[1]
            _set("racy_evs", st["epoch"] > 0 and _ph_is_racy_evs(rcl, rnc, st))

        if suspended and st["unsettled"] and not _PH_ASSERT_RE.match(scl.lstrip()):
            if _ph_has_settle(_ph_mask_async(scl), snc, st["host_vars"]):
                st["unsettled"] = False
        if st["live"]:
            for msp in _PH_STOP_RE.finditer(scl):
                rid = _ph_recv_root(_ph_recv_chain(scl, msp.start()))
                for lid in [k for k, (hs, _) in st["live"].items() if not hs or (rid and rid in hs)]:
                    del st["live"][lid]
            if not st["live"]:
                st["unsettled"] = False
        if is_mt and st["live"] and st["unsettled"]:
            st["epoch"] += 1

    def _scan_block(fn_name: str, is_mt: bool, start: int, end: int, st: dict) -> dict:
        pos = start
        while pos < end:
            pos = _skip_ws(cl, pos, end)
            while pos + 1 < end and cl[pos] == "#":
                ap = _skip_ws(cl, pos + 1, end)
                ac = _find_matching_delim(cl, ap + 1, "[", "]") if (ap < end and cl[ap] == "[") else -1
                if ac == -1 or ac >= end:
                    break
                pos = _skip_ws(cl, ac + 1, end)
            if pos >= end:
                break
            if cl[pos] == ";":
                pos += 1
                continue
            if _PH_ITEM_RE.match(cl, pos):
                ch, hp = _ph_find_hdr_end(cl, pos, end)
                if ch == "{":
                    bc = _find_matching_delim(cl, hp + 1, "{", "}")
                    pos = (bc + 1) if bc != -1 else end
                else:
                    pos = (hp + 1) if ch == ";" else end
                continue
            if (mm := _PH_MACRO_BRACE_RE.match(cl, pos)):
                bc = _find_matching_delim(cl, mm.end(), "{", "}")
                if bc != -1 and bc < end:
                    _scan_stmt(fn_name, is_mt, pos, bc + 1, st)
                    pos = bc + 1
                    continue
            if cl[pos] == "{":
                bc = _find_matching_delim(cl, pos + 1, "{", "}")
                if bc == -1 or bc >= end:
                    break
                st = _merge(st, [_scan_block(fn_name, is_mt, pos + 1, bc, _clone(st))])
                pos = bc + 1
                continue
            if (mc := _PH_CTRL_RE.match(cl, pos)):
                kw = mc.group(1)
                ch, hp = _ph_find_hdr_end(cl, mc.end(), end)
                bc = _find_matching_delim(cl, hp + 1, "{", "}") if ch == "{" else -1
                if bc != -1 and bc < end:
                    pos = bc + 1
                    if kw == "if":
                        branches, has_else = [], False
                        cs, ce, bs, be = mc.end(), hp, hp + 1, bc
                        while True:
                            _scan_stmt(fn_name, is_mt, cs, ce, st)
                            branches.append(_scan_block(fn_name, is_mt, bs, be, _clone(st)))
                            pos = be + 1
                            nxt = _skip_ws(cl, pos, end)
                            if not (me := re.match(r"else\b", cl[nxt:end])):
                                break
                            ep = _skip_ws(cl, nxt + me.end(), end)
                            if (mi := re.match(r"if\b", cl[ep:end])):
                                ech, eh = _ph_find_hdr_end(cl, ep + mi.end(), end)
                                ebc = _find_matching_delim(cl, eh + 1, "{", "}") if ech == "{" else -1
                                if ebc != -1 and ebc < end:
                                    cs, ce, bs, be = ep + mi.end(), eh, eh + 1, ebc
                                    continue
                            elif ep < end and cl[ep] == "{":
                                ebc = _find_matching_delim(cl, ep + 1, "{", "}")
                                if ebc != -1 and ebc < end:
                                    branches.append(_scan_block(fn_name, is_mt, ep + 1, ebc, _clone(st)))
                                    has_else, pos = True, ebc + 1
                            break
                        if not has_else:
                            branches.append(_clone(st))
                        st = _merge(st, branches)
                    elif kw in ("for", "while", "loop"):
                        _scan_stmt(fn_name, is_mt, mc.end(), hp, st)
                        st = _merge(st, [_scan_block(fn_name, is_mt, hp + 1, bc, _clone(st)), _clone(st)])
                        lcl = _ph_mask_async(cl[mc.end() : bc])
                        if _PH_SUSPEND_RE.search(lcl) and _ph_has_settle(lcl, nc[mc.end() : bc], st["host_vars"]):
                            st["unsettled"] = False
                    elif kw == "match":
                        _scan_stmt(fn_name, is_mt, mc.end(), hp, st)
                        arms = []
                        for a0, a1, is_blk in _ph_match_arms(cl, hp + 1, bc):
                            ast = _clone(st)
                            if is_blk:
                                ast = _scan_block(fn_name, is_mt, a0, a1, ast)
                            else:
                                _scan_stmt(fn_name, is_mt, a0, a1, ast)
                            arms.append(ast)
                        st = _merge(st, arms)
                    else:  # unsafe
                        st = _merge(st, [_scan_block(fn_name, is_mt, hp + 1, bc, _clone(st))])
                    continue
            depth, semi = 0, end
            for mt in _PH_DELIM_RE.finditer(cl, pos, end):
                c = mt.group(0)
                if c in "([{":
                    depth += 1
                elif c in ")]}":
                    depth = max(0, depth - 1)
                elif c == ";" and depth == 0:
                    semi = mt.start()
                    break
            _scan_stmt(fn_name, is_mt, pos, semi, st)
            pos = semi + 1
        return st

    for (fname, _fpos, _ln, params_cl, _ret, bs, be), attrs in cand_fns:
        bcl, bnc = cl[bs:be], nc[bs:be]
        init_hosts = _ph_param_vars(params_cl, _PH_PLUGIN_HOST_RE)
        if not (
            _ph_has_host(bcl) or any(h in bcl for h in start_fns)
            or ((init_hosts or any(h in bcl for h in host_fns)) and _ph_has_loop_call(bcl))
        ):
            continue
        init_recs = _ph_param_vars(params_cl, _PH_PLUGIN_REC_RE)
        if not (
            _ph_has_mut(bcl, bnc) or any(m in bcl for m in mut_fns)
            or (any(k in bcl for k in _PH_TABLE_NAMES) and (
                init_recs or any(r in bcl for r in rec_fns) or any(t in bcl for t in file_tbls)
            ))
            or (hot_fns and ("fs" in bcl or any(m in bcl for m in man_fns)))
        ):
            continue
        is_mt = bool(_PH_MT_ATTR_RE.search(attrs)) or bool(_PH_MT_BODY_RE.search(bcl))
        _scan_block(fname, is_mt, bs, be, {
            "live": {}, "unsettled": False, "epoch": 0, "hot_pending": False,
            "seq": {}, "meta": {}, "racy_evs": set(),
            "rec_vars": init_recs, "host_vars": init_hosts, "tbl_vars": set(file_tbls),
            "op_vars": set(), "cfg_vars": set(), "man_vars": set(), "pcfg_vars": set(),
        })
    return hits


def _ph_collect_rs(
    base_dir: Path, *, skip_rel: str | None = None, tests_only: bool = False
) -> list[tuple[str, Path, bool]]:
    if not base_dir.is_dir() or base_dir.is_symlink():
        return []
    out: list[tuple[str, Path, bool]] = []
    stack = [(str(base_dir), base_dir.relative_to(root).as_posix())]
    while stack:
        dpath, drel = stack.pop()
        with os.scandir(dpath) as it:
            for ent in it:
                nm = ent.name
                crel = f"{drel}/{nm}"
                if ent.is_dir(follow_symlinks=False):
                    if nm not in _PH_SKIP_DIRS and crel != skip_rel:
                        stack.append((ent.path, crel))
                elif nm.endswith(".rs") and ent.is_file(follow_symlinks=False):
                    is_t = is_test_rs_file(crel)
                    if not tests_only or is_t:
                        out.append((crel, Path(ent.path), is_t))
    out.sort(key=lambda item: item[0])
    return out


_ph_extra: list[tuple[str, Path, bool]] = []
if ui_only:
    for _ph_sub in ("src", "tests"):
        _ph_extra.extend(_ph_collect_rs(ui_dir / _ph_sub))
else:
    for _ph_rel, _ph_raw_lines, _ph_clean_lines, _ph_tmask, _ph_is_test in rust_cache:
        if not _ph_is_test and not any(_ph_tmask):
            continue
        _ph_cl_join = "\n".join(_ph_clean_lines)
        if not (_ph_has_seq(_ph_cl_join) and _ph_has_host(_ph_cl_join)):
            continue
        if (root / _ph_rel).is_symlink():
            continue
        _ph_raw_join = "\n".join(_ph_raw_lines)
        if not _ph_has_mut(_ph_cl_join, _ph_raw_join):
            continue
        for _ph_fn, _ph_ln, _ph_msg in _ph_scan_file(
            _ph_raw_join, is_test=_ph_is_test, tmask=_ph_tmask
        ):
            add_finding(_PH_CAT, f"{_ph_rel}:{_ph_ln}", _ph_msg)
    for _ph_sdir in _scoped_stack_dirs:
        _ph_extra.extend(
            _ph_collect_rs(_ph_sdir, skip_rel=f"{_ph_sdir.name}/eval/tasks", tests_only=True)
        )
        _ph_extra.extend(it for it in _ph_collect_rs(_ph_sdir / "plugins") if not it[2])

if _ph_extra:
    _prefetch_bytes([_p for _, _p, _ in _ph_extra])
    for _ph_rel, _ph_p, _ph_is_test in _ph_extra:
        _ph_raw = _ph_p.read_text(encoding="utf-8", errors="ignore")
        if not _ph_is_test and "test" not in _ph_raw:
            continue
        if not (_ph_has_seq(_ph_raw) and _ph_has_host(_ph_raw) and _ph_has_mut(_ph_raw, _ph_raw)):
            continue
        for _ph_fn, _ph_ln, _ph_msg in _ph_scan_file(_ph_raw, is_test=_ph_is_test):
            add_finding(_PH_CAT, f"{_ph_rel}:{_ph_ln}", _ph_msg)

# 12: Path-encoded execution-zone guards (*_hot.rs & *_render.ts).
# Single source of truth in tools/verify/_path_guards.py (shared with downstream).
# Record a fail-closed finding (rather than aborting before printing earlier
# arch_findings) when a minimal scratch fixture omits _path_guards.py.
_pg_script_dir = Path(sys.argv[4]).resolve()
_pg_dir = (
    _pg_script_dir
    if (_pg_script_dir / "_path_guards.py").is_file()
    else (root / "tools" / "verify")
)
if not (_pg_dir / "_path_guards.py").is_file():
    add_finding(
        "hot-path-guard",
        "tools/verify/_path_guards.py",
        f"missing shared tools/verify/_path_guards.py (checked {_pg_script_dir} and {root / 'tools' / 'verify'})",
    )
else:
    if str(_pg_dir) not in sys.path:
        sys.path.insert(0, str(_pg_dir))
    from _path_guards import (  # noqa: E402
        mask_ts,
        scan_comment_hygiene_trees,
        scan_commit_before_hooks,
        scan_core_zone_contracts,
        scan_execution_zone_boundaries,
        scan_frontend_cdp_rmsync,
        scan_imp_host_contract_parity,
        scan_ios_purity,
        scan_path_encoded_files,
        scan_pwa_layout_locks,
        scan_role_prompt_budgets,
        scan_rust_prod_allows_trees,
        scan_ts_canonical_edge_kind_parity,
        scan_typed_edge_writes,
        scan_visual_matrix_coverage,
    )

    if ui_only:
        _pg_tops = [ui_dir, mobile_dir] + plugin_ui_dirs
    elif diff_scoped:
        _pg_tops = list(_scoped_rust_tops) + ([ui_dir, mobile_dir] + plugin_ui_dirs if run_ui else [])
    else:
        _pg_tops = [root / "core", root / "imp", state_dir, agent_dir, root / "packages", ui_dir, mobile_dir, eval_dir]
    for _pg_cat, _pg_loc, _pg_msg in scan_path_encoded_files(
        root,
        _pg_tops,
        include_rust=run_rust,
        include_ts=run_ui,
    ):
        add_finding(_pg_cat, _pg_loc, _pg_msg)

    # 12b (R4): Path-encoded execution-zone & import-boundary guards across
    # clients/web/{theme,core,components,shell,gallery}/, plugins/*/ui/, and clients/mobile/.
    if run_ui:
        _zone_tops = [
            ui_dir / "theme",
            ui_dir / "core",
            ui_dir / "components",
            ui_dir / "shell",
            ui_dir / "gallery",
            mobile_dir / "src",
            mobile_dir / "zone-a",
        ] + plugin_ui_dirs
        _zone_findings, _zone_count = scan_execution_zone_boundaries(root, _zone_tops)
        if (root / "tsconfig.json").is_file() and (ui_dir / "core").is_dir() and _zone_count == 0:
            add_finding("execution-zone", "clients/web/core", "execution-zone scanner discovered 0 TypeScript files (fail-closed)")
        for _z_cat, _z_loc, _z_msg in _zone_findings:
            add_finding(_z_cat, _z_loc, _z_msg)
        for _z_cat, _z_loc, _z_msg in scan_core_zone_contracts(root):
            add_finding(_z_cat, _z_loc, _z_msg)

        # 12c: PWA-first branch-free layout lock (zero non-test data-imp-host /
        # dataset.impHost forks in clients/web/** & packages/*/ui/** incl. dist/,
        # zero non-test raw env(safe-area-inset-*) in packages/*/ui/**/*.{css,ts,js}).
        _pwa_findings, _pwa_scanned = scan_pwa_layout_locks(root)
        if (root / "tsconfig.json").is_file() and (ui_dir / "core").is_dir() and _pwa_scanned == 0:
            add_finding("platform-contract-parity", "clients/web", "PWA layout-lock scanner discovered 0 files (fail-closed)")
        for _p_cat, _p_loc, _p_msg in _pwa_findings:
            add_finding(_p_cat, _p_loc, _p_msg)

        # 12e: Ban synchronous rmSync/rmdirSync in frontend CDP/Chrome suites
        # and shared craft_tier_a.ts (Node 22 ENOTEMPTY race on Chrome profile
        # dirs; use stopChromeAndCleanProfile).
        _cdp_findings, _cdp_scanned = scan_frontend_cdp_rmsync(root)
        if (ui_dir / "tests" / "craft_tier_a.ts").is_file() and _cdp_scanned == 0:
            add_finding("cdp-async-cleanup", "clients/web/tests", "frontend CDP rmSync scanner discovered 0 files (fail-closed)")
        for _c_cat, _c_loc, _c_msg in _cdp_findings:
            add_finding(_c_cat, _c_loc, _c_msg)

    # 12d: 1:1 Swift <-> TS <-> Rust ImpHost capability & forbidden-auth-key parity.
    if run_ui or run_mobile or _diff_touches_prefix("state/http/src/auth.rs"):
        for _p_cat, _p_loc, _p_msg in scan_imp_host_contract_parity(root):
            add_finding(_p_cat, _p_loc, _p_msg)

    # 12e: Full-view Web CDP + real iOS Simulator visual matrix coverage gate
    #      (every [[ui.pages]] & specs/feature-map.toml ui.page.* view).
    if (
        run_ui
        or run_mobile
        or _diff_touches_prefix("specs/feature-map.toml")
        or _diff_touches_prefix("tools/verify/visual_matrix.json")
        or any(f.endswith("/plugin.toml") or f.endswith("/package.toml") for f in _diff_files)
    ):
        _vm_findings, _ = scan_visual_matrix_coverage(root)
        for _v_cat, _v_loc, _v_msg in _vm_findings:
            add_finding(_v_cat, _v_loc, _v_msg)

    # 12f: Permanent iOS-purity gate (zero iOS keyboard/inset layout forks).
    if run_ui or run_mobile:
        for _i_cat, _i_loc, _i_msg in scan_ios_purity(root):
            add_finding(_i_cat, _i_loc, _i_msg)

    # 13: Coordination axiom regression gates (Axioms 1, 2 & 5):
    #   - 13a `[commit-before-ratchet]`: subtraction-only `<=` cap + frozen
    #     allowlist on `store.commit.before` hooks (zero new before-commit hooks
    #     or in-gate subprocesses; removing hooks always passes).
    #   - 13b `[typed-edge-writes]`: ban untyped (`kind: None`/`""`) and legacy
    #     `"reply_to"` edge writes in `plugins/`, `clients/web/`, & `clients/mobile/` production
    #     sources (read-compat matchers, delete cleanups, and tests stay allowed).
    #   - 13c `[role-prompt-budget]`: enforce `<= 800` tokens on
    #     versioned `agent/profiles/*/AGENT.md` role prompts (`cos` persona overlay
    #     capped separately).
    if not ui_only:
        _need_cb_scan = run_rust and (
            not diff_scoped
            or any(f.endswith("/plugin.toml") for f in _diff_files)
            or _diff_any_touched_contains("Func")
            or _diff_any_touched_contains("CallbackSpec")
        )
        if _need_cb_scan:
            _cb_tops = (
                list(_scoped_tops((root / "core", root / "imp", state_dir, agent_dir, root / "packages", ui_dir, eval_dir)))
                if diff_scoped
                else [root / "core", root / "imp", state_dir, agent_dir, root / "packages", ui_dir, eval_dir]
            )
            for _ax_cat, _ax_loc, _ax_msg in scan_commit_before_hooks(root, _cb_tops):
                add_finding(_ax_cat, _ax_loc, _ax_msg)
        if _diff_touches_prefix("agent/profiles/"):
            _rp_findings, _, _ = scan_role_prompt_budgets(root)
            for _ax_cat, _ax_loc, _ax_msg in _rp_findings:
                add_finding(_ax_cat, _ax_loc, _ax_msg)
    _touched_reply_to = diff_scoped and _diff_any_touched_contains("reply_to", casefold=True)
    _need_edge_rust = run_rust and (
        not diff_scoped
        or _touched_reply_to
        or _diff_any_touched_contains("PutEdge")
        or _diff_any_touched_contains("edge_put")
    )
    if ui_only:
        _edge_tops = [ui_dir, root / "clients" / "mobile"] + plugin_ui_dirs
    elif diff_scoped and not _touched_reply_to:
        _edge_tops = list(_scoped_tops((state_dir, agent_dir, root / "packages", ui_dir, root / "clients" / "mobile"))) if _need_edge_rust else []
        if run_ui:
            _edge_tops.extend([ui_dir, root / "clients" / "mobile"] + plugin_ui_dirs)
    else:
        _edge_tops = [state_dir, agent_dir, root / "packages", ui_dir, root / "clients" / "mobile"]
    if _edge_tops and (_need_edge_rust or run_ui):
        for _ax_cat, _ax_loc, _ax_msg in scan_typed_edge_writes(
            root,
            _edge_tops,
            include_rust=_need_edge_rust,
            include_ts=run_ui,
        ):
            add_finding(_ax_cat, _ax_loc, _ax_msg)
    if (
        not diff_scoped
        or diff_has_deleted
        or "clients/web/core/idb.ts" in _diff_files
        or _diff_any_touched_contains("TypedEdge")
    ):
        for _ax_cat, _ax_loc, _ax_msg in scan_ts_canonical_edge_kind_parity(
            root,
            check_rust_parity=not ui_only,
        ):
            add_finding(_ax_cat, _ax_loc, _ax_msg)

    # 13d (R8-3): deterministic non-doc `//` comment hygiene across OSS trees.
    # Rejects bare TODO/FIXME/HACK/XXX without tracked refs, dead
    # todo//docs//host/src/ paths, and volatile `§X.Y` spec-section citations
    # while preserving `///`, `//!`, JSDoc `/** */`, string/regex literals,
    # URLs, and `// SAFETY:` comments.
    if ui_only:
        _comment_hyg_tops = [ui_dir, mobile_dir] + plugin_ui_dirs
    elif diff_scoped:
        _comment_hyg_tops = list(_scoped_rust_tops)
        if run_ui:
            _comment_hyg_tops.extend([ui_dir, mobile_dir] + plugin_ui_dirs)
        for _ch_extra in ("tools/scripts", "skills", "agent"):
            if _diff_touches_prefix(f"{_ch_extra}/"):
                _comment_hyg_tops.append(root / _ch_extra)
        for _ch_rel in sorted(_diff_files):
            _ch_parts = _ch_rel.split("/")
            if _ch_parts[0] in ("packages", "state") and len(_ch_parts) >= 2:
                _ch_pdir = root / _ch_parts[0] / _ch_parts[1]
                if _ch_pdir not in _comment_hyg_tops and _ch_pdir.is_dir():
                    _comment_hyg_tops.append(_ch_pdir)
    else:
        _comment_hyg_tops = [
            core_dir,
            imp_dir,
            state_dir,
            agent_dir,
            plugins_dir,
            eval_dir,
            ui_dir,
            mobile_dir,
            root / "tools" / "scripts",
            root / "skills",
            root / "tools" / "verify",
        ]
    # Frozen 1-entry protected-root cap for preexisting `imp/src/cli/setup_tailscale.rs`
    # `§3.2.3` pending owner-approved `imp/` cleanup; any new violation in `core/`
    # or `imp/` (including a 2nd hit in `setup_tailscale.rs`) fails closed.
    _PROTECTED_LEGACY_COMMENT_HYGIENE = {
        "imp/src/cli/setup_tailscale.rs": 1,
    }
    for _ch_cat, _ch_loc, _ch_msg in scan_comment_hygiene_trees(
        root,
        _comment_hyg_tops,
        include_rust=run_rust,
        include_ts=run_ui,
        include_other_comments=not ui_only,
        skip_prefixes=("tools/eval/tasks/", "tools/eval/suites/"),
        protected_legacy_caps=_PROTECTED_LEGACY_COMMENT_HYGIENE,
    ):
        add_finding(_ch_cat, _ch_loc, _ch_msg)

    # 13e (R8-1): zero prod Rust #[allow]/#![allow]/#[expect]/non-test cfg_attr
    # suppressions, and [workspace.lints] adoption parity across workspace
    # members plus standalone clients/mobile/rust/Cargo.toml and clients/mobile/push-relay/Cargo.toml.
    if not ui_only:
        if diff_scoped:
            _rust_allow_tops = list(_scoped_rust_tops)
            for _ra_extra in ("tools/scripts", "skills"):
                if _diff_touches_prefix(f"{_ra_extra}/"):
                    _rust_allow_tops.append(root / _ra_extra)
        else:
            _rust_allow_tops = [*oss_tops, root / "tools" / "scripts", root / "skills"]
        if _rust_allow_tops:
            for _h_cat, _h_loc, _h_msg in scan_rust_prod_allows_trees(
                root,
                _rust_allow_tops,
                skip_prefixes=("tools/eval/tasks/", "tools/eval/suites/"),
            ):
                add_finding(_h_cat, _h_loc, _h_msg)

    if not ui_only and (not diff_scoped or run_rust or run_mobile) and _root_cargo_data is not None and tomllib is not None:
        _ws_root_tbl = _root_cargo_data.get("workspace")
        _ws_lints = _ws_root_tbl.get("lints") if isinstance(_ws_root_tbl, dict) else None
        for _grp in ("rust", "clippy"):
            _gtbl = _ws_lints.get(_grp) if isinstance(_ws_lints, dict) else None
            if not isinstance(_gtbl, dict) or not _gtbl:
                add_finding(
                    "compiler-lint-parity",
                    "Cargo.toml",
                    f"missing or empty `[workspace.lints.{_grp}]` table",
                )
            else:
                for _lname, _lval in sorted(_gtbl.items()):
                    _lvl = _lval.get("level") if isinstance(_lval, dict) else _lval
                    if _lvl == "allow":
                        add_finding(
                            "compiler-lint-parity",
                            "Cargo.toml",
                            f"forbidden `allow` level for `[workspace.lints.{_grp}].{_lname}`",
                        )
        # Frozen protected-root manifests reserved for owner-approved core/imp
        # `[lints] workspace = true` adoption (hygiene-rust-allow above still
        # scans core/ and imp/ unconditionally).
        _PROTECTED_LEGACY_LINTS_MANIFESTS = frozenset({
            "core/Cargo.toml",
            "imp/Cargo.toml",
            "imp/tests/common/Cargo.toml",
        })
        for _mrel in sorted(_ws_crates):
            _mc_rel = f"{_mrel}/Cargo.toml"
            if _mc_rel in _PROTECTED_LEGACY_LINTS_MANIFESTS:
                continue
            if diff_scoped and not _diff_touches_prefix(f"{_mrel}/"):
                continue
            _mc_path = root / _mc_rel
            try:
                _mc_data = tomllib.loads(_mc_path.read_text(encoding="utf-8"))
            except Exception:
                continue
            if _mc_data.get("lints") != {"workspace": True}:
                add_finding(
                    "compiler-lint-parity",
                    _mc_rel,
                    "workspace member must declare `[lints] workspace = true` (no local lint overrides)",
                )
        for _sa_prefix, _sa_rel, _sa_label in (
            ("clients/mobile/rust/", "clients/mobile/rust/Cargo.toml", "standalone mobile workspace"),
            ("clients/mobile/push-relay/", "clients/mobile/push-relay/Cargo.toml", "standalone push-relay workspace"),
        ):
            _sa_cargo_path = root / _sa_rel
            if _sa_cargo_path.is_file() and (not diff_scoped or _diff_touches_prefix(_sa_prefix)):
                try:
                    _sa_data = tomllib.loads(_sa_cargo_path.read_text(encoding="utf-8"))
                except Exception as exc:
                    add_finding("compiler-lint-parity", _sa_rel, f"invalid TOML: {exc}")
                else:
                    if _sa_data.get("lints") != {"workspace": True}:
                        add_finding(
                            "compiler-lint-parity",
                            _sa_rel,
                            f"{_sa_label} must declare `[lints] workspace = true`",
                        )
                    _sa_ws = _sa_data.get("workspace")
                    _sa_lints = _sa_ws.get("lints") if isinstance(_sa_ws, dict) else None
                    if isinstance(_ws_lints, dict) and _sa_lints != _ws_lints:
                        add_finding(
                            "compiler-lint-parity",
                            _sa_rel,
                            "`[workspace.lints]` must match root Cargo.toml `[workspace.lints]`",
                        )

    # 14a: ts-predicate-mutation (shift-left guard for defect:correctness).
    # Runs in both full and --ui-only modes and hard-fails under STRICT_ARCH=0.
    # Forbids `++`/`--` and compound assignments on captured bindings or
    # non-local/parameter properties inside inline callbacks passed to pure
    # array predicate/comparator methods (e.g. `xt.filter((_, i) => !(i % ++st))`).
    _TS_PRED_METHODS = r"filter|some|every|find|findIndex|findLast|findLastIndex|sort|toSorted"
    _TS_MUT_OPS = r"\+\+|--|>>>=|<<=|>>=|\*\*=|&&=|\|\|=|\?\?=|[+\-*/%&|^]="
    _TS_MUT_OP_RE = re.compile(_TS_MUT_OPS)
    _TS_PRED_RAW_RE = re.compile(rf"(?:\.|\*/|\n)\s*(?:{_TS_PRED_METHODS})\s*(?=[<(/])")
    _TS_PRED_CALL_RE = re.compile(rf"\.\s*({_TS_PRED_METHODS})\s*(?=[<(])")
    _TS_PRE_JUMP_RE = re.compile(rf"{_TS_MUT_OPS}|[()'\"`/]")
    _TS_SIMPLE_TPL_RE = re.compile(r"\$\{[A-Za-z_$][\w$.]*\}")
    _TS_SIMPLE_RE_LIT = re.compile(
        r"/(?:\\[^\n]|\[(?:\\[^\n]|[^\]\[\n\\])*\]|[^/\n\\\[])+/[A-Za-z]*"
    )
    _TS_IDENT_RE = re.compile(r"[A-Za-z_$][\w$]*")
    _TS_DECL_START_RE = re.compile(r"\s*(?:[A-Za-z_$][\w$]*|[{[])")
    _TS_SCAN_TOK_RE = re.compile(
        rf"(?P<mut>{_TS_MUT_OPS})"
        r"|(?P<sarrow>[A-Za-z_$][\w$]*)(?=\s*=>)"
        r"|\b(?P<kw>async|function|for|catch|let|const|var)\b"
        r"|(?P<punct>[{(<])"
    )
    _TS_PREFIX_KW = frozenset({
        "await", "case", "delete", "do", "else", "in", "instanceof",
        "new", "of", "return", "throw", "typeof", "void", "yield",
    })
    _TS_CTRL_PAREN_KW = frozenset({"if", "for", "while", "with"})
    _TS_ASI_CONT_CHARS = frozenset(",=+-*/%&|^!?:.<>(")
    _TS_SKIP_DIRS = frozenset({"dist", "node_modules", "target", "tests", ".git", ".jj", "__pycache__"})

    def _find_open_delim_left(text: str, close_pos: int, open_ch: str, close_ch: str) -> int:
        depth = 1
        pos = close_pos - 1
        while pos >= 0:
            ch = text[pos]
            if ch == close_ch:
                depth += 1
            elif ch == open_ch:
                depth -= 1
                if depth == 0:
                    return pos
            pos -= 1
        return -1

    def _is_member_kw(text: str, pos: int) -> bool:
        j = pos - 1
        while j >= 0 and text[j].isspace():
            j -= 1
        return j >= 0 and text[j] == "."

    def _ts_maybe_has_pred_mut(raw: str) -> bool:
        """Sound fast prefilter; returns True whenever mask_ts must inspect `raw`."""
        if not _TS_MUT_OP_RE.search(raw) or not _TS_PRED_RAW_RE.search(raw):
            return False
        n = len(raw)
        for m in _TS_PRED_RAW_RE.finditer(raw):
            i = m.end()
            if i >= n or raw[i] != "(":
                return True
            depth = 1
            i += 1
            while i < n and depth > 0:
                jm = _TS_PRE_JUMP_RE.search(raw, i)
                if jm is None:
                    return True
                tok = jm.group(0)
                js = jm.start()
                if tok == "(":
                    depth += 1
                    i = js + 1
                elif tok == ")":
                    depth -= 1
                    i = js + 1
                elif tok in ("'", '"'):
                    j = raw.find(tok, js + 1)
                    if j == -1 or "\\" in raw[js + 1 : j] or "\n" in raw[js + 1 : j]:
                        return True
                    i = j + 1
                elif tok == "`":
                    j = raw.find("`", js + 1)
                    if j == -1:
                        return True
                    seg = raw[js + 1 : j]
                    if "\\" in seg or ("${" in seg and "${" in _TS_SIMPLE_TPL_RE.sub("", seg)):
                        return True
                    i = j + 1
                elif tok == "/":
                    nxt = raw[js + 1 : js + 2]
                    if nxt == "/":
                        j = raw.find("\n", js + 2)
                        i = n if j == -1 else j + 1
                    elif nxt == "*":
                        j = raw.find("*/", js + 2)
                        if j == -1:
                            return True
                        i = j + 2
                    else:
                        # Same-line lookback avoids crossing `//` comments; `*/` ends in `/` and falls back.
                        pk = js - 1
                        while pk >= 0 and raw[pk] in (" ", "\t"):
                            pk -= 1
                        if pk >= 0 and (
                            raw[pk] in "([,=:|&?{;"
                            or (pk >= 1 and raw[pk - 1 : pk + 1] == "=>")
                        ):
                            rm = _TS_SIMPLE_RE_LIT.match(raw, js)
                            if rm is None:
                                return True
                            i = rm.end()
                        elif pk >= 0 and (raw[pk].isalnum() or raw[pk] in "_$"):
                            ps = pk
                            while ps > 0 and (raw[ps - 1].isalnum() or raw[ps - 1] in "_$"):
                                ps -= 1
                            word = raw[ps : pk + 1]
                            if word in _TS_PREFIX_KW or word == "default":
                                return True
                            i = js + 1
                        else:
                            return True
                else:
                    return True
            if depth != 0:
                return True
        return False

    def _split_ts_decl_list(text: str, start: int, end: int) -> list[tuple[int, int]]:
        """Split comma-separated TS params/declarators, respecting types & parens."""
        spans: list[tuple[int, int]] = []
        grp = 0
        ang = 0
        in_type = False
        in_init = False
        seg = start
        pos = start
        while pos < end:
            two = text[pos : pos + 2]
            if two == "=>":
                pos += 2
                continue
            ch = text[pos]
            if ch in "([{":
                grp += 1
            elif ch in ")]}":
                grp = max(0, grp - 1)
            elif grp == 0:
                if in_type and ch == "<":
                    ang += 1
                elif in_type and ch == ">" and ang > 0:
                    ang -= 1
                elif ang == 0:
                    if ch == ":" and not in_init:
                        in_type = True
                    elif ch == "=" and not in_init and text[pos + 1 : pos + 2] not in ("=", ">"):
                        in_type = False
                        in_init = True
                    elif ch == ",":
                        spans.append((seg, pos))
                        seg = pos + 1
                        in_type = False
                        in_init = False
            pos += 1
        spans.append((seg, end))
        return spans

    def _find_ts_top_char(text: str, start: int, end: int, target: str) -> int:
        grp = 0
        ang = 0
        in_type = False
        pos = start
        while pos < end:
            if text[pos : pos + 2] == "=>":
                pos += 2
                continue
            ch = text[pos]
            if ch in "([{":
                grp += 1
            elif ch in ")]}":
                grp = max(0, grp - 1)
            elif grp == 0:
                if in_type and ch == "<":
                    ang += 1
                elif in_type and ch == ">" and ang > 0:
                    ang -= 1
                elif ang == 0:
                    if ch == target:
                        if target != "=" or (
                            text[pos + 1 : pos + 2] not in ("=", ">")
                            and (pos == start or text[pos - 1] not in ("=", "!", "<", ">"))
                        ):
                            return pos
                    if ch == ":" and target == "=":
                        in_type = True
            pos += 1
        return -1

    def _extract_ts_pattern_names(pat: str) -> set[str]:
        s = pat.strip()
        if s.startswith("..."):
            s = s[3:].strip()
        s = s.rstrip("?!").strip()
        if not s:
            return set()
        if s[0] == "{" and s[-1] == "}":
            out: set[str] = set()
            for a, b in _split_top_level_args(s, 1, len(s) - 1):
                item = s[a:b].strip()
                if not item:
                    continue
                if item.startswith("..."):
                    item = item[3:].strip()
                eq = _find_ts_top_char(item, 0, len(item), "=")
                if eq != -1:
                    item = item[:eq].strip()
                col = _find_ts_top_char(item, 0, len(item), ":")
                if col != -1:
                    out.update(_extract_ts_pattern_names(item[col + 1 :]))
                elif _TS_IDENT_RE.fullmatch(item):
                    out.add(item)
            return out
        if s[0] == "[" and s[-1] == "]":
            out = set()
            for a, b in _split_top_level_args(s, 1, len(s) - 1):
                item = s[a:b].strip()
                if not item:
                    continue
                eq = _find_ts_top_char(item, 0, len(item), "=")
                if eq != -1:
                    item = item[:eq].strip()
                out.update(_extract_ts_pattern_names(item))
            return out
        return {s} if _TS_IDENT_RE.fullmatch(s) else set()

    def _extract_ts_binding_item(text: str, s: int, e: int) -> set[str]:
        eq = _find_ts_top_char(text, s, e, "=")
        lhs_end = eq if eq != -1 else e
        col = _find_ts_top_char(text, s, lhs_end, ":")
        pat_end = col if col != -1 else lhs_end
        return _extract_ts_pattern_names(text[s:pat_end])

    def _find_ts_stmt_end(text: str, start: int, end: int) -> int:
        grp = 0
        prev_ch = ""
        pos = start
        while pos < end:
            ch = text[pos]
            if ch in "([{":
                grp += 1
                prev_ch = ch
            elif ch in ")]}":
                if grp == 0:
                    return pos
                grp -= 1
                prev_ch = ch
            elif grp == 0 and ch == ";":
                return pos + 1
            elif grp == 0 and ch == "\n" and prev_ch and prev_ch not in _TS_ASI_CONT_CHARS:
                nxt = _skip_ws(text, pos + 1, end)
                if nxt >= end or text[nxt] not in (".", ",", "?", ":", ")", "]", ";"):
                    return pos + 1
            elif not ch.isspace():
                prev_ch = ch
            pos += 1
        return end

    def _find_ts_expr_end(text: str, start: int, end: int) -> int:
        grp = 0
        q_depth = 0
        pos = start
        while pos < end:
            ch = text[pos]
            if ch in "([{":
                grp += 1
            elif ch in ")]}":
                if grp == 0:
                    return pos
                grp -= 1
            elif grp == 0:
                if ch in (",", ";"):
                    return pos
                if ch == "?" and text[pos + 1 : pos + 2] not in (".", "?"):
                    q_depth += 1
                elif ch == ":":
                    if q_depth == 0:
                        return pos
                    q_depth -= 1
            pos += 1
        return end

    def _try_parse_ts_fn_at(
        ncs: str, start: int, end: int, *, require_full: bool
    ) -> tuple[str | None, tuple[int, int], tuple[int, int], int] | None:
        """Parse an inline TS arrow or function expression at `start`."""
        p = _skip_ws(ncs, start, end)
        if p >= end:
            return None
        if ncs.startswith("async", p) and (p + 5 == end or not (ncs[p + 5].isalnum() or ncs[p + 5] in "_$")):
            after = _skip_ws(ncs, p + 5, end)
            if not ncs.startswith("=>", after):
                p = after
        if ncs.startswith("function", p) and (p + 8 == end or not (ncs[p + 8].isalnum() or ncs[p + 8] in "_$")):
            p = _skip_ws(ncs, p + 8, end)
            if p < end and ncs[p] == "*":
                p = _skip_ws(ncs, p + 1, end)
            fn_name: str | None = None
            nm = _TS_IDENT_RE.match(ncs, p, end)
            if nm is not None:
                fn_name = nm.group(0)
                p = _skip_ws(ncs, nm.end(), end)
            if p < end and ncs[p] == "<":
                p = _skip_angles(ncs, p, end)
                if p == -1:
                    return None
                p = _skip_ws(ncs, p, end)
            if p >= end or ncs[p] != "(":
                return None
            pclose = _find_matching_delim(ncs, p + 1, "(", ")")
            if pclose == -1 or pclose >= end:
                return None
            params_span = (p + 1, pclose)
            q = _skip_ws(ncs, pclose + 1, end)
            if q < end and ncs[q] == ":":
                q += 1
                grp = 0
                ang = 0
                while q < end:
                    if ncs[q : q + 2] == "=>":
                        q += 2
                        continue
                    ch = ncs[q]
                    if ch in "([":
                        grp += 1
                    elif ch in ")]":
                        if grp == 0:
                            return None
                        grp -= 1
                    elif grp == 0 and ch == "<":
                        ang += 1
                    elif grp == 0 and ch == ">" and ang > 0:
                        ang -= 1
                    elif grp == 0 and ang == 0 and ch == "{":
                        bclose = _find_matching_delim(ncs, q + 1, "{", "}")
                        if bclose == -1 or bclose >= end:
                            return None
                        after_b = _skip_ws(ncs, bclose + 1, end)
                        # Return-type object literal (e.g. `: { a: number } { ... }`).
                        if after_b < end and ncs[after_b] in ("{", "|", "&", "["):
                            q = bclose + 1
                            continue
                        break
                    elif grp == 0 and ang == 0 and ch == ";":
                        return None
                    q += 1
            if q >= end or ncs[q] != "{":
                return None
            bclose = _find_matching_delim(ncs, q + 1, "{", "}")
            if bclose == -1 or bclose >= end:
                return None
            if require_full and _skip_ws(ncs, bclose + 1, end) != end:
                return None
            return (fn_name, params_span, (q + 1, bclose), bclose + 1)

        if p < end and ncs[p] == "<":
            p = _skip_angles(ncs, p, end)
            if p == -1:
                return None
            p = _skip_ws(ncs, p, end)
        if p < end and ncs[p] == "(":
            pclose = _find_matching_delim(ncs, p + 1, "(", ")")
            if pclose == -1 or pclose >= end:
                return None
            params_span = (p + 1, pclose)
            q = _skip_ws(ncs, pclose + 1, end)
            if q < end and ncs[q] == ":":
                q += 1
                grp = 0
                ang = 0
                while q < end:
                    if ncs[q : q + 2] == "=>":
                        if grp == 0 and ang == 0:
                            break
                        q += 2
                        continue
                    ch = ncs[q]
                    if ch in "([{":
                        grp += 1
                    elif ch in ")]}":
                        if grp == 0:
                            return None
                        grp -= 1
                    elif grp == 0 and ch == "<":
                        ang += 1
                    elif grp == 0 and ch == ">" and ang > 0:
                        ang -= 1
                    elif grp == 0 and ang == 0 and ch in (";", ","):
                        return None
                    q += 1
            if not ncs.startswith("=>", q):
                return None
            bs = _skip_ws(ncs, q + 2, end)
        else:
            im = _TS_IDENT_RE.match(ncs, p, end)
            if im is None:
                return None
            q = _skip_ws(ncs, im.end(), end)
            if not ncs.startswith("=>", q):
                return None
            params_span = (im.start(), im.end())
            bs = _skip_ws(ncs, q + 2, end)

        if bs < end and ncs[bs] == "{":
            bclose = _find_matching_delim(ncs, bs + 1, "{", "}")
            if bclose == -1 or bclose >= end:
                return None
            if require_full and _skip_ws(ncs, bclose + 1, end) != end:
                return None
            return (None, params_span, (bs + 1, bclose), bclose + 1)
        be = end if require_full else _find_ts_expr_end(ncs, bs, end)
        return (None, params_span, (bs, be), be)

    def _parse_ts_for_header_decl(ncs: str, hs: int, he: int) -> tuple[str, int, int, int] | None:
        p = _skip_ws(ncs, hs, he)
        km = re.match(r"(let|const|var)\b", ncs[p:he])
        if km is None or not _TS_DECL_START_RE.match(ncs, p + km.end(), he):
            return None
        ds = p + km.end()
        semi = _find_ts_top_char(ncs, ds, he, ";")
        if semi != -1:
            return (km.group(1), ds, semi, semi + 1)
        grp = 0
        q = ds
        while q < he:
            ch = ncs[q]
            if ch in "([{":
                grp += 1
            elif ch in ")]}":
                grp = max(0, grp - 1)
            elif grp == 0:
                om = re.match(r"\b(of|in)\b", ncs[q:he])
                if om is not None and (q == ds or not (ncs[q - 1].isalnum() or ncs[q - 1] in "_$")):
                    return (km.group(1), ds, q, q + om.end())
            q += 1
        return None

    def _collect_ts_hoisted_vars(ncs: str, start: int, end: int) -> set[str]:
        if "var" not in ncs[start:end]:
            return set()
        out: set[str] = set()
        pos = start
        while pos < end:
            tm = _TS_SCAN_TOK_RE.search(ncs, pos, end)
            if tm is None:
                break
            ts = tm.start()
            kw = tm.group("kw")
            if tm.group("sarrow") or kw in ("async", "function") or tm.group("punct") in ("(", "<"):
                if not (kw and _is_member_kw(ncs, ts)):
                    fn = _try_parse_ts_fn_at(ncs, ts, end, require_full=False)
                    if fn is not None:
                        pos = fn[3]
                        continue
            elif kw == "var" and not _is_member_kw(ncs, ts) and _TS_DECL_START_RE.match(ncs, tm.end(), end):
                de = _find_ts_stmt_end(ncs, tm.end(), end)
                hdr = _parse_ts_for_header_decl(ncs, ts, de)
                d_end = hdr[2] if hdr is not None else (de - 1 if de > tm.end() and ncs[de - 1] == ";" else de)
                for a, b in _split_ts_decl_list(ncs, tm.end(), d_end):
                    out.update(_extract_ts_binding_item(ncs, a, b))
                pos = tm.end()
                continue
            pos = tm.end()
        return out

    def _parse_ts_lvalue_right(ncs: str, pos: int, end: int) -> tuple[str, bool, str]:
        p = _skip_ws(ncs, pos, end)
        while p < end and ncs[p] == "(":
            pc = _find_matching_delim(ncs, p + 1, "(", ")")
            if pc == -1:
                break
            inner_root, inner_mem, inner_txt = _parse_ts_lvalue_right(ncs, p + 1, pc)
            after = _skip_ws(ncs, pc + 1, end)
            if after < end and ncs[after] in (".", "["):
                return (inner_root, True, inner_txt + "...")
            return (inner_root, inner_mem, inner_txt)
        im = _TS_IDENT_RE.match(ncs, p, end)
        if im is None:
            return ("", True, "<expr>")
        root = im.group(0)
        is_member = False
        q = im.end()
        while q < end:
            w = _skip_ws(ncs, q, end)
            if w < end and ncs[w] == "!" and ncs[w + 1 : w + 2] != "=":
                q = w + 1
            elif w < end and (ncs[w] == "." or ncs[w : w + 2] == "?."):
                w += 2 if ncs[w] == "?" else 1
                w = _skip_ws(ncs, w, end)
                if w < end and ncs[w] == "#":
                    w += 1
                pm = _TS_IDENT_RE.match(ncs, w, end)
                if pm is None:
                    break
                is_member = True
                q = pm.end()
            elif w < end and ncs[w] == "[":
                bc = _find_matching_delim(ncs, w + 1, "[", "]")
                if bc == -1:
                    break
                is_member = True
                q = bc + 1
            elif w < end and ncs[w] == "(":
                pc = _find_matching_delim(ncs, w + 1, "(", ")")
                if pc == -1:
                    break
                root = ""
                is_member = True
                q = pc + 1
            else:
                break
        return (root, is_member, ncs[p:q].strip())

    def _parse_ts_lvalue_left(ncs: str, pos: int) -> tuple[str, bool, str]:
        end_pos = pos
        while end_pos > 0 and ncs[end_pos - 1].isspace():
            end_pos -= 1
        q = end_pos
        is_member = False
        while q > 0:
            while q > 0 and ncs[q - 1].isspace():
                q -= 1
            while q > 0 and ncs[q - 1] == "!":
                q -= 1
            if q == 0:
                break
            ch = ncs[q - 1]
            if ch == "]":
                bo = _find_open_delim_left(ncs, q - 1, "[", "]")
                if bo == -1:
                    return ("", True, "<expr>")
                is_member = True
                q = bo
                if q >= 2 and ncs[q - 2 : q] == "?.":
                    q -= 2
            elif ch == ")":
                po = _find_open_delim_left(ncs, q - 1, "(", ")")
                if po == -1:
                    return ("", True, "<expr>")
                prev = po - 1
                while prev >= 0 and ncs[prev].isspace():
                    prev -= 1
                if prev >= 0 and (ncs[prev].isalnum() or ncs[prev] in "_$])."):
                    return ("", True, ncs[po:end_pos].strip())
                inner_root, inner_mem, inner_txt = _parse_ts_lvalue_left(ncs, q - 1)
                return (inner_root, is_member or inner_mem, inner_txt)
            elif ch.isalnum() or ch in "_$":
                s = q - 1
                while s > 0 and (ncs[s - 1].isalnum() or ncs[s - 1] in "_$"):
                    s -= 1
                ident = ncs[s:q]
                if s > 0 and ncs[s - 1] == "#":
                    s -= 1
                prev = s - 1
                while prev >= 0 and ncs[prev].isspace():
                    prev -= 1
                if prev >= 0 and ncs[prev] == "." and (prev == 0 or ncs[prev - 1] != "."):
                    is_member = True
                    q = prev - 1 if prev > 0 and ncs[prev - 1] == "?" else prev
                else:
                    return (ident, is_member, ncs[s:end_pos].strip())
            else:
                break
        return ("", True, "<expr>")

    def _is_ts_postfix_update(nc: str, ncs: str, op_pos: int) -> bool:
        j = op_pos - 1
        while j >= 0 and nc[j] in (" ", "\t"):
            j -= 1
        # Distinguish TS non-null assertion (`x!++`, postfix) from logical NOT (`!++x`, prefix).
        while j >= 0 and nc[j] == "!" and ncs[j] == "!":
            j -= 1
            while j >= 0 and nc[j] in (" ", "\t"):
                j -= 1
        if j < 0 or ncs[j] != nc[j]:
            return False
        ch = ncs[j]
        if ch == "]":
            return True
        if ch.isalnum() or ch in "_$":
            s = j
            while s > 0 and (ncs[s - 1].isalnum() or ncs[s - 1] in "_$"):
                s -= 1
            return ncs[s : j + 1] not in _TS_PREFIX_KW or _is_member_kw(ncs, s)
        if ch == ")":
            po = _find_open_delim_left(ncs, j, "(", ")")
            if po == -1:
                return False
            k = po - 1
            while k >= 0 and ncs[k].isspace():
                k -= 1
            if k >= 0 and (ncs[k].isalnum() or ncs[k] in "_$"):
                s = k
                while s > 0 and (ncs[s - 1].isalnum() or ncs[s - 1] in "_$"):
                    s -= 1
                if ncs[s : k + 1] in _TS_CTRL_PAREN_KW:
                    return False
            return True
        return False

    def _scan_ts_predicate_mutations(rel: str, raw: str) -> None:
        if not _ts_maybe_has_pred_mut(raw):
            return
        nc, ncs = mask_ts(raw)
        n = len(ncs)
        reported: set[int] = set()

        def scan_fn(
            method: str,
            fn_name: str | None,
            params_span: tuple[int, int],
            body_span: tuple[int, int],
            outer_params: set[str],
            outer_locals: set[str],
        ) -> None:
            own_params: set[str] = set()
            ps, pe = params_span
            for a, b in _split_ts_decl_list(ncs, ps, pe):
                own_params.update(_extract_ts_binding_item(ncs, a, b))
            fn_params = outer_params | own_params
            fn_locals = outer_locals - own_params
            if fn_name and fn_name not in own_params:
                fn_locals.add(fn_name)
            scan_region(method, ps, pe, fn_params, fn_locals)
            bs, be = body_span
            fn_locals.update(_collect_ts_hoisted_vars(ncs, bs, be))
            scan_region(method, bs, be, fn_params, fn_locals)

        def scan_region(
            method: str, start: int, end: int, params: set[str], locals_in: set[str]
        ) -> None:
            if not _TS_MUT_OP_RE.search(ncs, start, end):
                return
            block_locals = set(locals_in)
            pos = start
            while pos < end:
                tm = _TS_SCAN_TOK_RE.search(ncs, pos, end)
                if tm is None:
                    break
                ts, te = tm.start(), tm.end()
                mut = tm.group("mut")
                if mut is not None:
                    if mut in ("++", "--") and not _is_ts_postfix_update(nc, ncs, ts):
                        root_id, is_mem, target = _parse_ts_lvalue_right(ncs, te, end)
                    else:
                        root_id, is_mem, target = _parse_ts_lvalue_left(ncs, ts)
                    allowed = bool(root_id) and (
                        root_id in block_locals or (not is_mem and root_id in params)
                    )
                    if not allowed and ts not in reported:
                        reported.add(ts)
                        ln = ncs.count("\n", 0, ts) + 1
                        add_finding(
                            "ts-predicate-mutation",
                            f"{rel}:{ln}",
                            f"`.{method}()` callback mutates non-local `{target}` via `{mut}` "
                            f"(hoist the update outside the callback or use a callback-local binding / explicit loop)",
                        )
                    pos = te
                    continue
                kw = tm.group("kw")
                punct = tm.group("punct")
                if tm.group("sarrow") or kw in ("async", "function") or punct in ("(", "<"):
                    if not (kw and _is_member_kw(ncs, ts)):
                        fn = _try_parse_ts_fn_at(ncs, ts, end, require_full=False)
                        if fn is not None:
                            if fn[0]:
                                block_locals.add(fn[0])
                            scan_fn(method, fn[0], fn[1], fn[2], params, block_locals)
                            pos = fn[3]
                            continue
                    pos = te
                    continue
                if punct == "{":
                    bc = _find_matching_delim(ncs, te, "{", "}")
                    if bc != -1 and bc < end:
                        scan_region(method, te, bc, params, block_locals)
                        pos = bc + 1
                        continue
                    pos = te
                    continue
                if kw == "for" and not _is_member_kw(ncs, ts):
                    p = _skip_ws(ncs, te, end)
                    if ncs.startswith("await", p) and (p + 5 == end or not (ncs[p + 5].isalnum() or ncs[p + 5] in "_$")):
                        p = _skip_ws(ncs, p + 5, end)
                    if p < end and ncs[p] == "(":
                        pc = _find_matching_delim(ncs, p + 1, "(", ")")
                        if pc != -1 and pc < end:
                            for_locals = set(block_locals)
                            hdr = _parse_ts_for_header_decl(ncs, p + 1, pc)
                            if hdr is not None:
                                _, ds, de, rest = hdr
                                for a, b in _split_ts_decl_list(ncs, ds, de):
                                    scan_region(method, a, b, params, for_locals)
                                    for_locals.update(_extract_ts_binding_item(ncs, a, b))
                                scan_region(method, rest, pc, params, for_locals)
                            else:
                                scan_region(method, p + 1, pc, params, for_locals)
                            bp = _skip_ws(ncs, pc + 1, end)
                            if bp < end and ncs[bp] == "{":
                                bc = _find_matching_delim(ncs, bp + 1, "{", "}")
                                if bc != -1 and bc < end:
                                    scan_region(method, bp + 1, bc, params, for_locals)
                                    pos = bc + 1
                                    continue
                            se = _find_ts_stmt_end(ncs, bp, end)
                            scan_region(method, bp, se, params, for_locals)
                            pos = se
                            continue
                elif kw == "catch" and not _is_member_kw(ncs, ts):
                    p = _skip_ws(ncs, te, end)
                    if p < end and ncs[p] == "(":
                        pc = _find_matching_delim(ncs, p + 1, "(", ")")
                        if pc != -1 and pc < end:
                            bp = _skip_ws(ncs, pc + 1, end)
                            if bp < end and ncs[bp] == "{":
                                bc = _find_matching_delim(ncs, bp + 1, "{", "}")
                                if bc != -1 and bc < end:
                                    catch_locals = set(block_locals)
                                    catch_locals.update(_extract_ts_binding_item(ncs, p + 1, pc))
                                    scan_region(method, bp + 1, bc, params, catch_locals)
                                    pos = bc + 1
                                    continue
                elif kw in ("let", "const", "var") and not _is_member_kw(ncs, ts) and _TS_DECL_START_RE.match(ncs, te, end):
                    se = _find_ts_stmt_end(ncs, te, end)
                    d_end = se - 1 if se > te and ncs[se - 1] == ";" else se
                    for a, b in _split_ts_decl_list(ncs, te, d_end):
                        scan_region(method, a, b, params, block_locals)
                        block_locals.update(_extract_ts_binding_item(ncs, a, b))
                    pos = se
                    continue
                pos = te

        for m in _TS_PRED_CALL_RE.finditer(ncs):
            p = m.end()
            if p < n and ncs[p] == "<":
                p = _skip_angles(ncs, p, n)
                if p == -1:
                    continue
                p = _skip_ws(ncs, p, n)
            if p >= n or ncs[p] != "(":
                continue
            close = _find_matching_delim(ncs, p + 1, "(", ")")
            if close == -1:
                continue
            a0, a1 = _split_top_level_args(ncs, p + 1, close)[0]
            if not _TS_MUT_OP_RE.search(ncs, a0, a1):
                continue
            a0 = _skip_ws(ncs, a0, a1)
            while a1 > a0 and ncs[a1 - 1].isspace():
                a1 -= 1
            while a0 < a1 and ncs[a0] == "(" and _find_matching_delim(ncs, a0 + 1, "(", ")") == a1 - 1:
                a0 = _skip_ws(ncs, a0 + 1, a1 - 1)
                a1 -= 1
                while a1 > a0 and ncs[a1 - 1].isspace():
                    a1 -= 1
            fn = _try_parse_ts_fn_at(ncs, a0, a1, require_full=True)
            if fn is not None:
                scan_fn(m.group(1), fn[0], fn[1], fn[2], set(), set())

    _ts_pred_roots: list[Path] = ([ui_dir, mobile_dir / "src"] + list(plugin_ui_dirs)) if run_ui else []
    for _sd in (_scoped_stack_dirs if run_ui else ()):
        _sp = _sd / "plugins"
        if _sp.is_dir() and not _sp.is_symlink():
            for _pdir in sorted(_sp.iterdir(), key=lambda p: p.name):
                if _pdir.is_symlink() or not _pdir.is_dir():
                    continue
                _pui = _pdir / "ui"
                if _pui.is_dir() and not _pui.is_symlink():
                    _ts_pred_roots.append(_pui)
    _ts_pred_files: list[tuple[str, str]] = []
    for _troot in _ts_pred_roots:
        if not _troot.is_dir() or _troot.is_symlink():
            continue
        _stack = [(str(_troot), _troot.relative_to(root).as_posix())]
        while _stack:
            _dpath, _drel = _stack.pop()
            with os.scandir(_dpath) as _it:
                for _ent in _it:
                    _nm = _ent.name
                    if _ent.is_dir(follow_symlinks=False):
                        if _nm not in _TS_SKIP_DIRS:
                            _stack.append((_ent.path, f"{_drel}/{_nm}"))
                    elif (
                        _nm.endswith((".ts", ".tsx"))
                        and not _nm.endswith((".d.ts", ".test.ts", ".test.tsx"))
                        and _ent.is_file(follow_symlinks=False)
                    ):
                        _ts_pred_files.append((f"{_drel}/{_nm}", _ent.path))
    _ts_pred_files.sort()
    for _trel, _tpath in _ts_pred_files:
        _scan_ts_predicate_mutations(_trel, Path(_tpath).read_text(encoding="utf-8", errors="ignore"))

# 14b: cursor-parse-fail-open (shift-left guard for defect:correctness).
# Runs in full mode and hard-fails under STRICT_ARCH=0. Rejects non-test Rust
# `*cursor` method chains that swallow `str::parse` errors into `.unwrap_or*()`
# instead of returning a validation error (e.g. `.transpose()?.unwrap_or(0)`).
if not ui_only:
    _RS_CURSOR_RECV_RE = re.compile(r"\b((?:[A-Za-z_][A-Za-z0-9_]*_)?cursor)\s*(?=\.)")
    _RS_IDENT_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
    _RS_PARSE_RE = re.compile(r"(?:\.\s*parse|\bstr\s*::\s*parse)\b")
    _RS_RESULT_OK_RE = re.compile(r"^\s*Result\s*::\s*ok\s*$|\.\s*ok\s*\(\s*\)")
    _RS_UNWRAP_OR = frozenset({"unwrap_or", "unwrap_or_default", "unwrap_or_else"})
    _RS_PASSTHROUGH = frozenset({
        "map_err", "inspect", "inspect_err", "flatten", "filter", "copied",
        "cloned", "as_ref", "as_deref", "as_mut", "trim", "trim_start",
        "trim_end", "strip_prefix", "strip_suffix", "to_string", "to_owned",
        "clone", "as_str",
    })
    _RS_CURSOR_SKIP_DIRS = frozenset({"target", ".git", ".jj", "__pycache__", "node_modules", "tests"})

    def _rs_skip_turbofish(text: str, pos: int) -> int:
        p = _skip_ws(text, pos)
        if text[p : p + 2] != "::":
            return p
        q = _skip_ws(text, p + 2)
        if q >= len(text) or text[q] != "<":
            return p
        after = _skip_angles(text, q, len(text))
        return -1 if after == -1 else _skip_ws(text, after)

    def _rs_next_chain_step(text: str, pos: int) -> tuple[str, str | None, bool, int] | None:
        p = _skip_ws(text, pos)
        if p >= len(text) or text[p] != "." or text[p : p + 2] == "..":
            return None
        p = _skip_ws(text, p + 1)
        im = _RS_IDENT_RE.match(text, p)
        if im is None:
            return None
        meth = im.group(0)
        p = _rs_skip_turbofish(text, im.end())
        if p == -1:
            return None
        arg: str | None = None
        if p < len(text) and text[p] == "(":
            close = _find_matching_delim(text, p + 1, "(", ")")
            if close == -1:
                return None
            arg = text[p + 1 : close]
            p = _skip_ws(text, close + 1)
        has_try = p < len(text) and text[p] == "?"
        if has_try:
            p += 1
        return (meth, arg, has_try, p)

    def _rs_arg_parse_kind(arg: str) -> str:
        if "parse" not in arg:
            return "none"
        rank = {"none": 0, "res": 1, "ok": 2, "unwrap": 3}
        best = "none"
        for pm in _RS_PARSE_RE.finditer(arg):
            is_method = pm.group(0).startswith(".")
            p = _rs_skip_turbofish(arg, pm.end())
            if p == -1:
                continue
            if p < len(arg) and arg[p] == "(":
                close = _find_matching_delim(arg, p + 1, "(", ")")
                if close == -1:
                    continue
                if is_method and arg[p + 1 : close].strip():
                    continue
                p = _skip_ws(arg, close + 1)
            elif is_method:
                continue
            else:
                if rank["res"] > rank[best]:
                    best = "res"
                continue
            if p < len(arg) and arg[p] == "?":
                continue
            st = "res"
            while True:
                step = _rs_next_chain_step(arg, p)
                if step is None:
                    break
                meth, sarg, has_try, p = step
                if sarg is None:
                    break
                if meth in _RS_UNWRAP_OR:
                    return "unwrap"
                if meth == "ok" and st == "res":
                    st = "ok"
                elif meth in ("ok_or", "ok_or_else") and st == "ok":
                    st = "none" if has_try else "res"
                elif meth in ("map", "map_err", "and_then", "inspect", "inspect_err", "filter", "flatten"):
                    if st == "res" and has_try:
                        st = "none"
                else:
                    st = "none"
                if st == "none":
                    break
            if rank[st] > rank[best]:
                best = st
        return best

    def _scan_rs_cursor_parse(rel: str, clean: str) -> None:
        if "cursor" not in clean or "parse" not in clean or "unwrap_or" not in clean:
            return
        for m in _RS_CURSOR_RECV_RE.finditer(clean):
            recv = m.group(1)
            pos = m.end()
            state = "init"
            while True:
                step = _rs_next_chain_step(clean, pos)
                if step is None:
                    break
                meth, arg, has_try, pos = step
                if arg is None:
                    if meth == "await" or state == "init":
                        continue
                    break
                if meth == "parse" and not arg.strip():
                    state = "init" if has_try else "parse_res"
                elif meth in _RS_UNWRAP_OR:
                    if state in ("parse_res", "swallowed_opt"):
                        ln = clean.count("\n", 0, m.start()) + 1
                        add_finding(
                            "cursor-parse-fail-open",
                            f"{rel}:{ln}",
                            f"`{recv}` chain swallows `.parse()` error via `.{meth}()` "
                            f"(validate malformed cursors fail-closed, e.g. `.transpose()?.unwrap_or(0)` or `.map_err(...)?`)",
                        )
                        break
                    if state == "opt_parse_res":
                        state = "init" if has_try else "parse_res"
                elif meth == "ok":
                    if state == "parse_res":
                        state = "init" if has_try else "swallowed_opt"
                elif meth in ("ok_or", "ok_or_else"):
                    if state == "swallowed_opt":
                        state = "init" if has_try else "parse_res"
                    elif has_try:
                        state = "init"
                elif meth == "transpose":
                    if state == "opt_parse_res":
                        state = "init" if has_try else "parse_res"
                elif meth in ("map", "and_then", "filter_map", "map_or", "map_or_else"):
                    kind = _rs_arg_parse_kind(arg)
                    if kind == "unwrap":
                        ln = clean.count("\n", 0, m.start()) + 1
                        add_finding(
                            "cursor-parse-fail-open",
                            f"{rel}:{ln}",
                            f"`{recv}` chain swallows `.parse()` error via `.unwrap_or*()` inside `.{meth}()` "
                            f"(validate malformed cursors fail-closed, e.g. `.transpose()?.unwrap_or(0)` or `.map_err(...)?`)",
                        )
                        break
                    if kind == "ok":
                        state = "init" if has_try else "swallowed_opt"
                    elif kind == "res":
                        if meth == "map" and state == "init":
                            state = "opt_parse_res"
                        else:
                            state = "init" if has_try else "parse_res"
                    elif (
                        state == "opt_parse_res"
                        and meth in ("and_then", "map", "filter_map")
                        and _RS_RESULT_OK_RE.search(arg)
                    ):
                        state = "init" if has_try else "swallowed_opt"
                    elif has_try and state in ("parse_res", "swallowed_opt"):
                        state = "init"
                elif meth in _RS_PASSTHROUGH:
                    if has_try and state in ("parse_res", "swallowed_opt"):
                        state = "init"
                elif state != "init":
                    state = "init"

    for _rrel, _rraw, _rclean, _rtmask, _ris_test in rust_cache:
        if _ris_test:
            continue
        if not any("cursor" in _ln for _ln in _rclean):
            continue
        _nt = "\n".join("" if _rtmask[_i] else _rclean[_i] for _i in range(len(_rclean)))
        if "parse" not in _nt or "unwrap_or" not in _nt:
            continue
        if (root / _rrel).is_symlink():
            continue
        _scan_rs_cursor_parse(_rrel, _nt)

    _stack_rs_files: list[tuple[str, str]] = []
    for _sd in _scoped_stack_dirs:
        _sp = _sd / "plugins"
        if not _sp.is_dir() or _sp.is_symlink():
            continue
        _rstack = [(str(_sp), _sp.relative_to(root).as_posix())]
        while _rstack:
            _dpath, _drel = _rstack.pop()
            with os.scandir(_dpath) as _it:
                for _ent in _it:
                    _nm = _ent.name
                    if _ent.is_dir(follow_symlinks=False):
                        if _nm not in _RS_CURSOR_SKIP_DIRS:
                            _rstack.append((_ent.path, f"{_drel}/{_nm}"))
                    elif _nm.endswith(".rs") and _ent.is_file(follow_symlinks=False):
                        _rel = f"{_drel}/{_nm}"
                        if not is_test_rs_file(_rel):
                            _stack_rs_files.append((_rel, _ent.path))
    _stack_rs_files.sort()
    _stack_rs_texts: list[tuple[str, str]] = [
        (_srel, Path(_spath).read_text(encoding="utf-8", errors="ignore"))
        for _srel, _spath in _stack_rs_files
    ]
    for _srel, _sraw in _stack_rs_texts:
        if "cursor" not in _sraw or "parse" not in _sraw or "unwrap_or" not in _sraw:
            continue
        _scl = strip_rust_literals_and_comments(_sraw).splitlines()
        _stm = cfg_test_line_mask(_scl)
        _snt = "\n".join("" if _stm[_i] else _scl[_i] for _i in range(len(_scl)))
        _scan_rs_cursor_parse(_srel, _snt)

    # 15a: unbounded-image-decode & 15b: view-safety-parity
    # (shift-left guards for defect:safety; full mode, hard-fail under STRICT_ARCH=0).
    _RS_FN_HDR_RE = re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)\s*([<(])")
    _RS_PUB_FN_PREFIX_RE = re.compile(r"\bpub(?!\s*\()\s+(?:(?:const|async|unsafe)\s+)*$")
    _RS_HDR_TOK_RE = re.compile(r"[()\[\]{};]")
    _RS_CALL_IDENT_RE = re.compile(r"\b([A-Za-z_][A-Za-z0-9_]*)\s*\(")

    def _rs_nontest_pair(
        raw: str, *, tmask: list[bool] | None = None, keep_chars: bool = False
    ) -> tuple[str, str]:
        nc, cl = _strip_rust_views(raw, need_no_comments=True, keep_chars=keep_chars)
        if tmask is not None and not any(tmask):
            return nc, cl
        if tmask is None and ("cfg" not in cl or "test" not in cl):
            return nc, cl
        cl_lines = cl.split("\n")
        nc_lines = nc.split("\n")
        mask = tmask if (tmask is not None and len(tmask) == len(cl_lines)) else cfg_test_line_mask(cl_lines)
        for idx, is_t in enumerate(mask):
            if is_t:
                blank = " " * len(cl_lines[idx])
                cl_lines[idx] = blank
                nc_lines[idx] = blank
        return "\n".join(nc_lines), "\n".join(cl_lines)

    def _rs_find_hdr_brace(clean: str, pos: int, end: int, *, stop_arrow: bool = False) -> int:
        depth = 0
        for m in _RS_HDR_TOK_RE.finditer(clean, pos, end):
            ch = m.group(0)
            if ch in "([":
                depth += 1
            elif ch in ")]":
                depth -= 1
            elif ch == "{" and depth == 0:
                if stop_arrow and _rs_find_top_op(clean, pos, m.start(), "=>") != -1:
                    return -1
                return m.start()
            elif ch == ";" and depth == 0:
                return -1
        return -1

    def _rs_find_top_op(clean: str, start: int, end: int, op: str) -> int:
        depth = 0
        pos = start
        oplen = len(op)
        while pos < end:
            ch = clean[pos]
            if ch in "([{":
                depth += 1
            elif ch in ")]}":
                if depth == 0:
                    return -1
                depth -= 1
            elif depth == 0 and clean[pos : pos + oplen] == op:
                return pos
            pos += 1
        return -1

    def _rs_split_top_op(clean: str, op: str) -> list[str]:
        parts: list[str] = []
        pos = 0
        n = len(clean)
        while True:
            hit = _rs_find_top_op(clean, pos, n, op)
            if hit == -1:
                parts.append(clean[pos:])
                return parts
            parts.append(clean[pos:hit])
            pos = hit + len(op)

    def _rs_nonempty_args(clean: str, start: int, end: int) -> list[tuple[int, int]]:
        spans = _split_top_level_args(clean, start, end)
        if spans and not clean[spans[-1][0] : spans[-1][1]].strip():
            spans.pop()
        return spans

    def _rs_extract_fns(clean: str) -> list[tuple[str, str, int, int, int, bool]]:
        fns: list[tuple[str, str, int, int, int, bool]] = []
        n = len(clean)
        for m in _RS_FN_HDR_RE.finditer(clean):
            name = m.group(1)
            if m.group(2) == "<":
                after = _skip_angles(clean, m.end() - 1, n)
                if after == -1:
                    continue
                p_open = _skip_ws(clean, after, n)
                if p_open >= n or clean[p_open] != "(":
                    continue
                p_start = p_open + 1
            else:
                p_start = m.end()
            p_end = _find_matching_delim(clean, p_start, "(", ")")
            if p_end == -1:
                continue
            b_open = _rs_find_hdr_brace(clean, p_end + 1, n)
            if b_open == -1:
                continue
            b_close = _find_matching_delim(clean, b_open + 1, "{", "}")
            if b_close == -1:
                continue
            is_pub = bool(_RS_PUB_FN_PREFIX_RE.search(clean[max(0, m.start() - 48) : m.start()]))
            fns.append((name, clean[p_start:p_end], m.start(), b_open + 1, b_close, is_pub))
        return fns

    def _rs_iter_match_arms(clean: str, start: int, end: int) -> list[tuple[str, int, int]]:
        arms: list[tuple[str, int, int]] = []
        pos = start
        while pos < end:
            while pos < end and (clean[pos].isspace() or clean[pos] == ","):
                pos += 1
            if pos >= end:
                break
            arr = _rs_find_top_op(clean, pos, end, "=>")
            if arr == -1:
                break
            pat = clean[pos:arr].strip()
            ap = _skip_ws(clean, arr + 2, end)
            if ap >= end:
                break
            if clean[ap] == "{":
                bc = _find_matching_delim(clean, ap + 1, "{", "}")
                if bc == -1 or bc > end:
                    break
                arms.append((pat, ap + 1, bc))
                pos = bc + 1
            else:
                comma = _rs_find_top_op(clean, ap, end, ",")
                a_end = end if comma == -1 else comma
                arms.append((pat, ap, a_end))
                pos = a_end + 1
        return arms

    def _rs_strip_pat_guard(pat: str) -> str:
        depth = 0
        for i, ch in enumerate(pat):
            if ch in "([{":
                depth += 1
            elif ch in ")]}":
                depth -= 1
            elif (
                depth == 0
                and pat[i : i + 2] == "if"
                and (i == 0 or not (pat[i - 1].isalnum() or pat[i - 1] == "_"))
                and (i + 2 == len(pat) or not (pat[i + 2].isalnum() or pat[i + 2] == "_"))
            ):
                return pat[:i].strip()
        return pat.strip()

    def _rs_brace_dominates(text: str, start: int, end: int) -> bool:
        rel = 0
        for ch in text[start:end]:
            if ch == "{":
                rel += 1
            elif ch == "}":
                rel -= 1
                if rel < 0:
                    return False
        return True

    # 15a: unbounded-image-decode — image 0.25's PngDecoder::new delegates to
    # Limits::no_limits(), and WebPDecoder leaves image-webp's memory_limit at
    # usize::MAX so orientation/exif_metadata/icc_profile/xmp_metadata allocate
    # from unvalidated 32-bit VP8X chunk headers before read_exact (OOM abort).
    _IMG_PREFILTER = (
        "WebPDecoder", "PngDecoder", "ImageReader", "ImageDecoder",
        "image_webp", "no_limits", "set_memory_limit",
    )
    _IMG_CTX_RE = re.compile(
        r"\b(?:image|image_webp)\s*::|\b(?:WebPDecoder|PngDecoder|ImageReader|ImageDecoder|ImageFormat)\b"
    )
    _IMG_META_METHODS = frozenset({"orientation", "exif_metadata", "icc_profile", "xmp_metadata"})
    _IMG_META_ALT = "orientation|exif_metadata|icc_profile|xmp_metadata"
    _IMG_META_CALL_RE = re.compile(rf"\.\s*({_IMG_META_ALT})\s*\(\s*\)")
    _IMG_PNG_NEW_RE = re.compile(r"\bPngDecoder\s*::\s*new\s*\(")
    _IMG_NO_LIMITS_RE = re.compile(r"(?:\bLimits\s*::|\.)\s*no_limits\s*\(\s*\)")
    _IMG_SET_MEM_RE = re.compile(r"\.\s*set_memory_limit\s*\(")
    _IMG_UNBOUNDED_MAX_RE = re.compile(r"\b(?:usize|u32|u64|u128|isize|i64)\s*::\s*MAX\b")
    _IMG_FMT_ALT_RE = re.compile(r"^(?:image\s*::\s*)?ImageFormat\s*::\s*([A-Za-z_][A-Za-z0-9_]*)$")
    _IMG_WEBP_FMT_RE = re.compile(r"\bImageFormat\s*::\s*WebP\b")
    _IMG_SCRUT_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)*$")
    _IMG_WITH_FMT_RE = re.compile(r"\bImageReader\s*::\s*with_format\s*\(")
    _IMG_INTO_DEC_RE = re.compile(r"\.\s*into_decoder\s*\(")
    _IMG_LET_RE = re.compile(
        r"\blet\s+(?:(?:Ok|Some)\s*\(\s*)?(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*\)?"
    )
    _IMG_ASSIGN_RE = re.compile(r"(?:^|[{;])\s*([A-Za-z_][A-Za-z0-9_]*)\s*=(?![=>])")
    _IMG_RECV_RE = re.compile(r"(?<![.\w:])([A-Za-z_][A-Za-z0-9_]*)\s*$")
    _IMG_MATCHES_RE = re.compile(r"^matches!\s*\(")
    _IMG_DYN_DEC_RE = re.compile(r"\b(?:dyn|impl)\s+(?:image\s*::\s*)?ImageDecoder\b")

    def _img_fmt_variants(pat: str) -> list[str] | None:
        base = _rs_strip_pat_guard(pat)
        alts = [a.strip() for a in _rs_split_top_op(base, "|") if a.strip()]
        if not alts:
            return None
        out: list[str] = []
        for alt in alts:
            m = _IMG_FMT_ALT_RE.match(alt)
            if m is None:
                return None
            out.append(m.group(1))
        return out

    def _img_is_safe_non_webp_pat(pat: str) -> bool:
        vs = _img_fmt_variants(pat)
        return vs is not None and "WebP" not in vs

    def _img_is_only_webp_pat(pat: str) -> bool:
        vs = _img_fmt_variants(pat)
        return vs is not None and all(v == "WebP" for v in vs)

    def _img_norm_scrut(raw: str) -> str | None:
        s = re.sub(r"\s+", "", raw).lstrip("&*")
        return s if _IMG_SCRUT_RE.match(s) else None

    def _img_is_safe_reader_expr(expr: str, safe_readers: set[str]) -> bool:
        if "with_guessed_format" in expr or "set_format" in expr:
            return False
        mw = _IMG_WITH_FMT_RE.search(expr)
        if mw is not None:
            close = _find_matching_delim(expr, mw.end(), "(", ")")
            if close != -1:
                args = _rs_nonempty_args(expr, mw.end(), close)
                if len(args) >= 2 and _img_is_safe_non_webp_pat(expr[args[1][0] : args[1][1]]):
                    return True
        s = expr.strip()
        head = s.split(".", 1)[0].strip()
        return head in safe_readers

    def _img_expr_has_webp(expr: str, webp_new_re: re.Pattern[str], safe_readers: set[str]) -> bool:
        if webp_new_re.search(expr):
            return True
        for mi in _IMG_INTO_DEC_RE.finditer(expr):
            if not _img_is_safe_reader_expr(expr[: mi.start()], safe_readers):
                return True
        return False

    def _img_expr_prefix(body: str, pos: int) -> str:
        depth = 0
        i = pos - 1
        while i >= 0:
            ch = body[i]
            if ch in ")]}":
                depth += 1
            elif ch in "([{":
                if depth == 0:
                    return body[i + 1 : pos]
                depth -= 1
            elif depth == 0 and (ch in ";,=" or (ch == ">" and i > 0 and body[i - 1] == "=")):
                return body[i + 1 : pos]
            i -= 1
        return body[:pos]

    def _img_cond_narrows_non_webp(cond: str, scrut: str) -> bool:
        if _rs_find_top_op(cond, 0, len(cond), "||") != -1:
            return False
        for part in _rs_split_top_op(cond, "&&"):
            c = part.strip()
            while c.startswith("(") and _find_matching_delim(c, 1, "(", ")") == len(c) - 1:
                c = c[1:-1].strip()
            mm = _IMG_MATCHES_RE.match(c)
            if mm is not None and _find_matching_delim(c, mm.end(), "(", ")") == len(c) - 1:
                args = _rs_nonempty_args(c, mm.end(), len(c) - 1)
                if (
                    len(args) == 2
                    and _img_norm_scrut(c[args[0][0] : args[0][1]]) == scrut
                    and _img_is_safe_non_webp_pat(c[args[1][0] : args[1][1]])
                ):
                    return True
            eq = _rs_find_top_op(c, 0, len(c), "==")
            if eq != -1:
                lhs, rhs = c[:eq].strip(), c[eq + 2 :].strip()
                if (
                    (_img_norm_scrut(lhs) == scrut and _img_is_safe_non_webp_pat(rhs))
                    or (_img_norm_scrut(rhs) == scrut and _img_is_safe_non_webp_pat(lhs))
                ):
                    return True
        return False

    def _img_call_narrowed(
        body: str,
        scrut: str,
        bind_end: int,
        call_pos: int,
        matches: list[tuple[str | None, list[tuple[str, int, int]]]],
        ifs: list[tuple[str, int, int]],
    ) -> bool:
        seg = body[bind_end:call_pos]
        targets = {scrut, scrut.split(".", 1)[0]}
        esc = "|".join(sorted(re.escape(t) for t in targets))
        if re.search(
            rf"(?<![.\w])(?:{esc})\s*(?<![=!<>])=(?![=>])|\blet\s+(?:mut\s+)?(?:{esc})\b|&\s*mut\s+(?:{esc})\b",
            seg,
        ):
            return False
        for m_scrut, arms in matches:
            if m_scrut != scrut:
                continue
            for pat, a_s, a_e in arms:
                if a_s <= call_pos < a_e and _img_is_safe_non_webp_pat(pat):
                    return True
        for cond, t_s, t_e in ifs:
            if t_s <= call_pos < t_e and _img_cond_narrows_non_webp(cond, scrut):
                return True
        return False

    def _scan_rs_unbounded_image(rel: str, clean: str) -> None:
        if not any(tok in clean for tok in _IMG_PREFILTER) or not _IMG_CTX_RE.search(clean):
            return
        seen: set[tuple[int, str]] = set()

        def _emit(pos: int, key: str, msg: str) -> None:
            ln = clean.count("\n", 0, pos) + 1
            if (ln, key) not in seen:
                seen.add((ln, key))
                add_finding("unbounded-image-decode", f"{rel}:{ln}", msg)

        for m in _IMG_PNG_NEW_RE.finditer(clean):
            _emit(
                m.start(),
                "png_new",
                "`PngDecoder::new()` uses `Limits::no_limits()` (use `PngDecoder::with_limits(...)` with a bounded `max_alloc`)",
            )
        for m in _IMG_NO_LIMITS_RE.finditer(clean):
            _emit(
                m.start(),
                "no_limits",
                "unbounded image `no_limits()` disables decode/allocation caps (configure explicit `Limits`)",
            )
        for m in _IMG_SET_MEM_RE.finditer(clean):
            close = _find_matching_delim(clean, m.end(), "(", ")")
            if close != -1 and _IMG_UNBOUNDED_MAX_RE.search(clean[m.end() : close]):
                _emit(
                    m.start(),
                    "mem_max",
                    "`set_memory_limit(...)` uses an unbounded `::MAX` cap (pass a finite auxiliary byte limit)",
                )

        if not any(meth in clean for meth in _IMG_META_METHODS):
            return
        webp_names = {"WebPDecoder"}
        for ma in re.finditer(r"\bWebPDecoder\s+as\s+([A-Za-z_][A-Za-z0-9_]*)\b", clean):
            webp_names.add(ma.group(1))
        webp_alt = "|".join(sorted(re.escape(n) for n in webp_names))
        webp_ty_re = re.compile(rf"\b(?:{webp_alt})\b")
        webp_new_re = re.compile(rf"\b(?:{webp_alt})\s*::\s*new\s*\(")
        ufcs_re = re.compile(rf"\b({webp_alt}|ImageDecoder)\s*::\s*({_IMG_META_ALT})\s*\(")
        has_raw_webp = bool(re.search(r"\bimage_webp\s*::", clean))

        for _fname, params, _fs, bs, be, _is_pub in _rs_extract_fns(clean):
            body = clean[bs:be]
            if not any(meth in body for meth in _IMG_META_METHODS):
                continue

            # Collect match and if blocks once per function.
            matches: list[tuple[str | None, list[tuple[str, int, int]]]] = []
            for mm in re.finditer(r"\bmatch\b", body):
                bo = _rs_find_hdr_brace(body, mm.end(), len(body))
                if bo == -1:
                    continue
                bc = _find_matching_delim(body, bo + 1, "{", "}")
                if bc == -1:
                    continue
                matches.append((_img_norm_scrut(body[mm.end() : bo]), _rs_iter_match_arms(body, bo + 1, bc)))
            ifs: list[tuple[str, int, int]] = []
            for im in re.finditer(r"\bif\b", body):
                bo = _rs_find_hdr_brace(body, im.end(), len(body), stop_arrow=True)
                if bo == -1:
                    continue
                bc = _find_matching_delim(body, bo + 1, "{", "}")
                if bc == -1:
                    continue
                ifs.append((body[im.end() : bo], bo + 1, bc))

            # (pos, end, scope_end, is_webp, scrut, is_raw, is_reassign)
            bindings: dict[str, list[tuple[int, int, int, bool, str | None, bool, bool]]] = {}
            safe_readers: set[str] = set()
            for ps, pe in _rs_nonempty_args(params, 0, len(params)):
                p = params[ps:pe]
                if ":" not in p:
                    continue
                pat, ty = p.split(":", 1)
                pm = re.match(r"^\s*(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*$", pat)
                if pm and (webp_ty_re.search(ty) or _IMG_DYN_DEC_RE.search(ty)):
                    raw_ok = has_raw_webp and "image::codecs::webp" not in ty
                    bindings.setdefault(pm.group(1), []).append((0, 0, len(body), True, None, raw_ok, False))

            def _classify_init(init: str) -> tuple[bool, str | None, bool]:
                s = init.strip()
                if not _img_expr_has_webp(s, webp_new_re, safe_readers):
                    return (False, None, False)
                raw_ok = has_raw_webp and "image::codecs::webp" not in s and "into_decoder" not in s
                scrut: str | None = None
                if re.match(r"^match\b", s):
                    bo = _rs_find_hdr_brace(s, 5, len(s))
                    bc = _find_matching_delim(s, bo + 1, "{", "}") if bo != -1 else -1
                    if bo != -1 and bc != -1 and not _img_expr_has_webp(s[bc + 1 :], webp_new_re, safe_readers):
                        cand = _img_norm_scrut(s[5:bo])
                        arms = _rs_iter_match_arms(s, bo + 1, bc)
                        if cand and all(
                            _img_is_only_webp_pat(pat)
                            for pat, a_s, a_e in arms
                            if _img_expr_has_webp(s[a_s:a_e], webp_new_re, safe_readers)
                        ):
                            scrut = cand
                return (True, scrut, raw_ok)

            def _active_binding(var: str, pos: int) -> tuple[int, int, str | None, bool] | None:
                best: tuple[int, int, bool, str | None, bool] | None = None
                for bp, bend, send, is_w, scrut, is_raw, is_re in bindings.get(var, ()):
                    if bend > pos or pos >= send:
                        continue
                    if not is_re and not _rs_brace_dominates(body, bp, pos):
                        continue
                    if is_re and not is_w:
                        continue
                    if best is None or bp >= best[0]:
                        best = (bp, bend, is_w, scrut, is_raw)
                if best is None or not best[2]:
                    return None
                return (best[0], best[1], best[3], best[4])

            for lm in _IMG_LET_RE.finditer(body):
                var = lm.group(1)
                p = _skip_ws(body, lm.end())
                if p < len(body) and body[p] == ":":
                    p += 1
                    depth = 0
                    while p < len(body):
                        ch = body[p]
                        if ch in "([{":
                            depth += 1
                        elif ch in ")]}":
                            depth -= 1
                        elif depth == 0 and ch == "<":
                            nxt = _skip_angles(body, p, len(body))
                            if nxt == -1:
                                break
                            p = nxt
                            continue
                        elif depth == 0 and (ch == ";" or (ch == "=" and body[p : p + 2] not in ("==", "=>"))):
                            break
                        p += 1
                if p >= len(body) or body[p] != "=" or body[p : p + 2] in ("==", "=>"):
                    continue
                is_cond_let = bool(re.search(r"(?:\b(?:if|while)|&&)\s+$", body[max(0, lm.start() - 16) : lm.start()]))
                if is_cond_let:
                    bo = _rs_find_hdr_brace(body, p + 1, len(body), stop_arrow=True)
                    bc = _find_matching_delim(body, bo + 1, "{", "}") if bo != -1 else -1
                    if bo == -1 or bc == -1:
                        continue
                    init_end = bo
                    amp = _rs_find_top_op(body, p + 1, bo, "&&")
                    init = body[p + 1 : amp if amp != -1 else bo]
                    bpos, bend, send = bo + 1, bo + 1, bc
                else:
                    semi = _rs_find_top_op(body, p + 1, len(body), ";")
                    if semi == -1:
                        continue
                    init_end = semi
                    init = body[p + 1 : init_end]
                    bpos, bend, send = lm.start(), semi + 1, len(body)
                if (
                    "into_decoder" not in init
                    and _img_is_safe_reader_expr(init, safe_readers)
                    and not re.search(rf"\b{re.escape(var)}\s*\.\s*set_format\s*\(", body)
                ):
                    safe_readers.add(var)
                is_w, scrut, is_raw = _classify_init(init)
                if not is_w:
                    alias = re.sub(r"\s+", "", init).lstrip("&")
                    if alias.startswith("mut") and re.match(r"^\s*&\s*mut\s+([A-Za-z_][A-Za-z0-9_]*)\s*$", init):
                        alias = re.match(r"^\s*&\s*mut\s+([A-Za-z_][A-Za-z0-9_]*)\s*$", init).group(1)
                    prev = _active_binding(alias, lm.start()) if _RS_IDENT_RE.fullmatch(alias) else None
                    if prev is not None:
                        is_w, scrut, is_raw = True, prev[2], prev[3]
                if is_w or var in bindings:
                    bindings.setdefault(var, []).append((bpos, bend, send, is_w, scrut, is_raw, False))

            for am in _IMG_ASSIGN_RE.finditer(body):
                var = am.group(1)
                semi = _rs_find_top_op(body, am.end(), len(body), ";")
                if semi == -1:
                    continue
                is_w, _scrut, is_raw = _classify_init(body[am.end() : semi])
                if is_w:
                    safe_readers.discard(var)
                    bindings.setdefault(var, []).append((am.start(1), semi + 1, len(body), True, None, is_raw, True))
            for blist in bindings.values():
                blist.sort(key=lambda t: t[0])

            # Statement-level bounded set_memory_limit calls: var -> [pos].
            mem_limits: dict[str, list[int]] = {}
            if has_raw_webp:
                for sm in _IMG_SET_MEM_RE.finditer(body):
                    close = _find_matching_delim(body, sm.end(), "(", ")")
                    if close == -1:
                        continue
                    arg = body[sm.end() : close].strip()
                    if not arg or _IMG_UNBOUNDED_MAX_RE.search(arg):
                        continue
                    rm = _IMG_RECV_RE.search(body[: sm.start()])
                    if rm is None:
                        continue
                    pre = body[: rm.start(1)].rstrip()
                    if pre and pre[-1] not in "{;":
                        continue
                    mem_limits.setdefault(rm.group(1), []).append(rm.start(1))

            def _is_mem_bounded(var: str, bind_pos: int, call_pos: int, is_raw: bool) -> bool:
                if not is_raw:
                    return False
                return any(
                    bind_pos <= lp < call_pos and _rs_brace_dominates(body, lp, call_pos)
                    for lp in mem_limits.get(var, ())
                )

            def _emit_meta(rel_pos: int, meth: str, what: str) -> None:
                _emit(
                    bs + rel_pos,
                    f"meta:{meth}",
                    f"`{what}.{meth}()` is reachable on an unbounded WebP decoder "
                    f"(narrow to a non-WebP `ImageFormat`, parse a bounds-checked slice via "
                    f"`Orientation::from_exif_chunk`, or call `image_webp` `set_memory_limit`)",
                )

            # Direct chained calls on WebPDecoder::new(...) and unsafe .into_decoder().
            def _check_meta_chain(open_end: int, label: str) -> None:
                close = _find_matching_delim(body, open_end, "(", ")")
                if close == -1:
                    return
                p = _skip_ws(body, close + 1)
                if body[p : p + 1] == "?":
                    p += 1
                while (step := _rs_next_chain_step(body, p)) is not None:
                    meth, arg, _ht, np = step
                    if meth in _IMG_META_METHODS and arg is not None and not arg.strip():
                        _emit_meta(p, meth, label)
                        break
                    p = np

            for cm in webp_new_re.finditer(body):
                _check_meta_chain(cm.end(), "WebPDecoder::new(...)")
            for cm in _IMG_INTO_DEC_RE.finditer(body):
                if not _img_is_safe_reader_expr(_img_expr_prefix(body, cm.start()), safe_readers):
                    _check_meta_chain(cm.end(), "into_decoder(...)")

            # UFCS calls: WebPDecoder::meth(d) or ImageDecoder::meth(d).
            for um in ufcs_re.finditer(body):
                ty, meth = um.group(1), um.group(2)
                close = _find_matching_delim(body, um.end(), "(", ")")
                args = _rs_nonempty_args(body, um.end(), close) if close != -1 else []
                recv = ""
                if args:
                    a0 = re.sub(r"^\s*&\s*(?:mut\s+)?", "", body[args[0][0] : args[0][1]]).strip()
                    if _RS_IDENT_RE.fullmatch(a0):
                        recv = a0
                if ty in webp_names:
                    ab = _active_binding(recv, um.start()) if recv else None
                    if recv and ab and _is_mem_bounded(recv, ab[0], um.start(), ab[3]):
                        continue
                    _emit_meta(um.start(), meth, ty)
                elif recv:
                    ab = _active_binding(recv, um.start())
                    if ab and not _is_mem_bounded(recv, ab[0], um.start(), ab[3]):
                        if not (ab[2] and _img_call_narrowed(body, ab[2], ab[1], um.start(), matches, ifs)):
                            _emit_meta(um.start(), meth, recv)

            # Method calls on tracked bindings (or inside an explicit ImageFormat::WebP arm).
            for mc in _IMG_META_CALL_RE.finditer(body):
                meth = mc.group(1)
                rm = _IMG_RECV_RE.search(body[: mc.start()])
                if rm is not None:
                    recv = rm.group(1)
                    ab = _active_binding(recv, mc.start())
                    if ab is not None:
                        bp, bend, scrut, is_raw = ab
                        if _is_mem_bounded(recv, bp, mc.start(), is_raw):
                            continue
                        if scrut and _img_call_narrowed(body, scrut, bend, mc.start(), matches, ifs):
                            continue
                        _emit_meta(mc.start(), meth, recv)
                        continue
                if webp_ty_re.search(clean) and any(
                    a_s <= mc.start() < a_e and _IMG_WEBP_FMT_RE.search(_rs_strip_pat_guard(pat))
                    for _ms, arms in matches
                    for pat, a_s, a_e in arms
                ):
                    _emit_meta(mc.start(), meth, "decoder")

    # 15b: view-safety-parity — guards sandboxed: bool threading, capability-scope
    # separator-split prototype/.. checks, validate_view.py <-> packages/views
    # security constant & predicate parity, UiDocument array commands/nodes +
    # fail-closed door parsing, and ViewClassBody/lkg_version promotion gates.
    _VS_SELF_RE = re.compile(r"^(?:&\s*(?:'[A-Za-z_]\w*\s*)?(?:mut\s+)?|mut\s+)?self\b")
    _VS_SANDBOX_PARAM_RE = re.compile(r"^(?:mut\s+)?_?sandboxed\s*:\s*bool$")
    _VS_SCOPE_FN_RE = re.compile(r"^is_valid_[A-Za-z0-9_]*scope[A-Za-z0-9_]*$")
    _VS_SPLIT_RE = re.compile(r"\.\s*split\s*\(")
    _VS_SEP_CHAR_RE = re.compile(r"b?'([./:])'")
    _VS_SEP_ANY_RE = re.compile(r"b?['\"]([./:])['\"]")
    _VS_DOTDOT_RE = re.compile(r'\bcontains\s*\(\s*"\.\."\s*\)')
    _VS_FOR_SPLIT_RE = re.compile(r"\bfor\s+([A-Za-z_][A-Za-z0-9_]*)\s+in\s+")
    _VS_CONST_SLICE_RE = re.compile(
        r"\bconst\s+([A-Za-z_][A-Za-z0-9_]*)\s*:\s*&?(?:'[A-Za-z_]\w*\s*)?\[\s*&(?:'[A-Za-z_]\w*\s*)?str(?:\s*;[^]]+)?\s*\]\s*=\s*&?\s*\["
    )
    _VS_STR_LIT_RE = re.compile(r'"((?:\\.|[^"\\])*)"')
    _VS_GET_RE = re.compile(r"\.\s*(get(?:_mut)?)\s*\(")
    _VS_AS_OBJ_ARG_RE = re.compile(r"\bas_object(?:_mut)?\b")
    _VS_SECURITY_CONSTS = (
        "PROTO_SEGMENTS",
        "DENIED_CAP_PREFIXES",
        "UI_BARE_CAPS",
        "FORBIDDEN_SANDBOX_CAPS",
        "DISALLOWED_CMD_CAPS",
        "SHELL_RESERVED_PAGES",
        "PROTECTED_DOMAIN_KINDS",
        "DISALLOWED_PROP_KEYS",
    )

    def _vs_crate_prefix(rel: str) -> str:
        idx = rel.find("/src/")
        return rel[: idx + 1] if idx != -1 else rel.rsplit("/", 1)[0] + "/"

    def _vs_collect_sandbox_fns(
        rel: str, clean: str, out: dict[str, list[tuple[int, int, bool, str | None]]]
    ) -> None:
        if "sandboxed" not in clean:
            return
        crate_pfx = _vs_crate_prefix(rel)
        for fname, params, _fs, _bs, _be, is_pub in _rs_extract_fns(clean):
            if "sandboxed" not in params:
                continue
            plist = [params[s:e].strip() for s, e in _rs_nonempty_args(params, 0, len(params))]
            has_self = bool(plist and _VS_SELF_RE.match(plist[0]))
            body_params = plist[1:] if has_self else plist
            for idx, p in enumerate(body_params):
                if _VS_SANDBOX_PARAM_RE.match(p):
                    sig = (len(body_params), idx, has_self, None if is_pub else crate_pfx)
                    sigs = out.setdefault(fname, [])
                    if sig not in sigs:
                        sigs.append(sig)

    def _vs_scan_sandbox_calls(
        rel: str,
        clean: str,
        sandbox_fns: dict[str, list[tuple[int, int, bool, str | None]]],
        call_re: re.Pattern[str],
    ) -> None:
        for m in call_re.finditer(clean):
            if re.search(r"\bfn\s+$", clean[max(0, m.start() - 16) : m.start()]):
                continue
            name = m.group(1)
            p_open = _rs_skip_turbofish(clean, m.end())
            if p_open == -1 or p_open >= len(clean) or clean[p_open] != "(":
                continue
            close = _find_matching_delim(clean, p_open + 1, "(", ")")
            if close == -1:
                continue
            args = _rs_nonempty_args(clean, p_open + 1, close)
            pi = m.start() - 1
            while pi >= 0 and clean[pi].isspace():
                pi -= 1
            is_method = pi >= 0 and clean[pi] == "." and not (pi > 0 and clean[pi - 1] == ".")
            for arity, idx, has_self, scope_pfx in sandbox_fns[name]:
                if scope_pfx is not None and not rel.startswith(scope_pfx):
                    continue
                target_idx: int | None = None
                if is_method == has_self and len(args) == arity:
                    target_idx = idx
                elif not is_method and has_self and len(args) == arity + 1:
                    target_idx = idx + 1
                if target_idx is not None and clean[args[target_idx][0] : args[target_idx][1]].strip() == "false":
                    ln = clean.count("\n", 0, m.start()) + 1
                    add_finding(
                        "view-safety-parity",
                        f"{rel}:{ln}",
                        f"`{name}(...)` passes literal `false` for `sandboxed: bool` "
                        f"(thread sandbox state from the trust ring, e.g. `!ring.is_first_party()`)",
                    )
                    break

    def _vs_scan_scope_validators(rel: str, raw: str, tmask: list[bool] | None = None) -> None:
        nc_plain, cl = _rs_nontest_pair(raw, tmask=tmask)
        if "is_proto_segment" not in cl or "is_valid_" not in cl:
            return
        nc_chars, _ = _rs_nontest_pair(raw, tmask=tmask, keep_chars=True)
        for fname, _params, fs, bs, be, _pub in _rs_extract_fns(cl):
            if not _VS_SCOPE_FN_RE.match(fname):
                continue
            fcl, fnc, fnc_plain = cl[bs:be], nc_chars[bs:be], nc_plain[bs:be]
            if "is_proto_segment" not in fcl:
                continue
            skip_spans: list[tuple[int, int]] = []
            proto_split_seps: set[str] = set()
            empty_split_seps: set[str] = set()
            for sm in _VS_SPLIT_RE.finditer(fcl):
                close = _find_matching_delim(fcl, sm.end(), "(", ")")
                if close == -1:
                    continue
                seps = set(_VS_SEP_ANY_RE.findall(fnc[sm.end() : close]))
                skip_spans.append((sm.end(), close))
                if not seps:
                    continue
                p = _skip_ws(fcl, close + 1)
                while (step := _rs_next_chain_step(fcl, p)) is not None:
                    meth, arg, _ht, p = step
                    if meth in ("any", "all", "filter", "find") and arg is not None:
                        if "is_proto_segment" in arg:
                            proto_split_seps |= seps
                        if "is_empty" in arg:
                            empty_split_seps |= seps
                # Also support `for seg in scope.split(...) { ... }`.
                line_pre = fcl[max(0, sm.start() - 120) : sm.start()]
                fm = None
                for cand in _VS_FOR_SPLIT_RE.finditer(line_pre):
                    fm = cand
                if fm is not None and ";" not in line_pre[fm.end() :] and "{" not in line_pre[fm.end() :]:
                    bo = _rs_find_hdr_brace(fcl, close + 1, len(fcl))
                    bc = _find_matching_delim(fcl, bo + 1, "{", "}") if bo != -1 else -1
                    if bo != -1 and bc != -1:
                        lbody = fcl[bo + 1 : bc]
                        lvar = re.escape(fm.group(1))
                        if re.search(rf"\bis_proto_segment\s*\(\s*&?{lvar}\s*\)", lbody):
                            proto_split_seps |= seps
                        if re.search(rf"\b{lvar}\s*\.\s*is_empty\s*\(\s*\)", lbody):
                            empty_split_seps |= seps
            for cm in re.finditer(r"\.\s*contains\s*\(", fcl):
                cc = _find_matching_delim(fcl, cm.end(), "(", ")")
                if cc != -1:
                    skip_spans.append((cm.end(), cc))
            allowed_seps: set[str] = set()
            for cm in _VS_SEP_CHAR_RE.finditer(fnc):
                cs, ce = cm.start(), cm.end()
                # Real char literals differ between keep_chars=True and keep_chars=False
                # (excludes char-like text inside string literals and comments).
                if fnc_plain[ce - 3 : ce] != "   ":
                    continue
                if any(ss <= cs < se for ss, se in skip_spans):
                    continue
                if fcl[max(0, cs - 8) : cs].rstrip().endswith("!="):
                    continue
                allowed_seps.add(cm.group(1))
            if not allowed_seps:
                continue
            missing_seps = sorted(allowed_seps - proto_split_seps)
            missing_dotdot = (
                "." in allowed_seps
                and not _VS_DOTDOT_RE.search(fnc)
                and "." not in empty_split_seps
            )
            if missing_seps or missing_dotdot:
                reasons: list[str] = []
                if missing_seps:
                    reasons.append(f"does not `.split()` and check `is_proto_segment` on {missing_seps}")
                if missing_dotdot:
                    reasons.append('does not reject `".."` (via `contains("..")` or empty-segment check on `.`)')
                ln = cl.count("\n", 0, fs) + 1
                add_finding("view-safety-parity", f"{rel}:{ln}", f"`{fname}` " + " and ".join(reasons))

    def _vs_extract_rs_const_sets(nc: str, cl: str) -> dict[str, set[str]]:
        out: dict[str, set[str]] = {}
        for m in _VS_CONST_SLICE_RE.finditer(cl):
            close = _find_matching_delim(cl, m.end(), "[", "]")
            if close == -1:
                continue
            if cl[m.end() : close].replace(",", "").strip():
                continue
            out[m.group(1)] = set(_VS_STR_LIT_RE.findall(nc[m.end() : close]))
        return out

    # Single fast pass over OSS rust_cache (joined once for C-level substring checks)
    # and shared _stack_rs_texts for #15a + #15b.
    _sandbox_fns: dict[str, list[tuple[int, int, bool, str | None]]] = {}
    _oss_sym_cache: dict[str, bool] = {}
    _oss_joined: list[tuple[str, list[str], list[bool], str]] = []
    _views_raw_entries: list[tuple[str, list[str], list[bool]]] = []
    _manifest_views_raw_entries: list[tuple[str, list[str], list[bool]]] = []
    _surf_cache_entry: tuple[list[str], list[bool]] | None = None

    def _oss_is_symlink(rel: str) -> bool:
        hit = _oss_sym_cache.get(rel)
        if hit is None:
            hit = (root / rel).is_symlink()
            _oss_sym_cache[rel] = hit
        return hit

    def _oss_nontest_clean(cl_lines: list[str], tmask: list[bool], joined: str) -> str:
        if not any(tmask):
            return joined
        return "\n".join("" if tmask[i] else cl_lines[i] for i in range(len(cl_lines)))

    for _rrel, _rraw, _rclean, _rtmask, _ris_test in rust_cache:
        if _ris_test:
            continue
        if _rrel.startswith("packages/views/src/"):
            _views_raw_entries.append((_rrel, _rraw, _rtmask))
        elif (
            _rrel in ("clients/web/manifest/src/views_validate.rs", "clients/web/manifest/src/views_model.rs")
            or _rrel.startswith("clients/web/manifest/src/views_validate/")
        ):
            _manifest_views_raw_entries.append((_rrel, _rraw, _rtmask))
        elif _rrel == "clients/web/src/surface_verify.rs":
            _surf_cache_entry = (_rraw, _rtmask)
        _rtxt = "\n".join(_rclean)
        _oss_joined.append((_rrel, _rclean, _rtmask, _rtxt))
        _want_img = (
            "Decoder" in _rtxt or "ImageReader" in _rtxt or "image_webp" in _rtxt
            or "no_limits" in _rtxt or "set_memory_limit" in _rtxt
        )
        _want_sb = "sandboxed" in _rtxt
        _want_scope = "is_proto_segment" in _rtxt and "is_valid_" in _rtxt and "scope" in _rtxt
        if not (_want_img or _want_sb or _want_scope):
            continue
        if _oss_is_symlink(_rrel):
            continue
        if _want_img or _want_sb:
            _nt_cl = _oss_nontest_clean(_rclean, _rtmask, _rtxt)
            if _want_img:
                _scan_rs_unbounded_image(_rrel, _nt_cl)
            if _want_sb:
                _vs_collect_sandbox_fns(_rrel, _nt_cl, _sandbox_fns)
        if _want_scope:
            _vs_scan_scope_validators(_rrel, "\n".join(_rraw), _rtmask)

    for _srel, _sraw in _stack_rs_texts:
        _want_img = any(_tok in _sraw for _tok in _IMG_PREFILTER)
        _want_sb = "sandboxed" in _sraw
        _want_scope = "is_proto_segment" in _sraw and "is_valid_" in _sraw and "scope" in _sraw
        if not (_want_img or _want_sb or _want_scope):
            continue
        if _want_img or _want_sb:
            _scl = strip_rust_literals_and_comments(_sraw).splitlines()
            _stm = cfg_test_line_mask(_scl)
            _snt = "\n".join("" if _stm[_i] else _scl[_i] for _i in range(len(_scl)))
            if _want_img:
                _scan_rs_unbounded_image(_srel, _snt)
            if _want_sb:
                _vs_collect_sandbox_fns(_srel, _snt, _sandbox_fns)
        if _want_scope:
            _vs_scan_scope_validators(_srel, _sraw)

    if _sandbox_fns:
        _sb_names = tuple(sorted(_sandbox_fns))
        _sb_call_re = re.compile(r"\b(" + "|".join(re.escape(_n) for _n in _sb_names) + r")\b")
        for _rrel, _rclean, _rtmask, _rtxt in _oss_joined:
            if not any(_n in _rtxt for _n in _sb_names) or "false" not in _rtxt:
                continue
            if _oss_is_symlink(_rrel):
                continue
            _vs_scan_sandbox_calls(
                _rrel, _oss_nontest_clean(_rclean, _rtmask, _rtxt), _sandbox_fns, _sb_call_re
            )
        for _srel, _sraw in _stack_rs_texts:
            if not any(_n in _sraw for _n in _sb_names) or "false" not in _sraw:
                continue
            _scl = strip_rust_literals_and_comments(_sraw).splitlines()
            _stm = cfg_test_line_mask(_scl)
            _snt = "\n".join("" if _stm[_i] else _scl[_i] for _i in range(len(_scl)))
            _vs_scan_sandbox_calls(_srel, _snt, _sandbox_fns, _sb_call_re)

    # packages/views/src/, clients/web/manifest/src/views_validate*, & clients/web/skills/construct-view/scripts/validate_view.py
    # parity and safety gates (each Rust validator copy is checked independently so neither masks drift).
    _views_src_dir = plugins_dir / "views" / "src"
    _views_files: list[tuple[str, str, str]] = []
    if _views_raw_entries and _views_src_dir.is_dir() and not _views_src_dir.is_symlink():
        for _rrel, _rraw, _rtmask in _views_raw_entries:
            if _oss_is_symlink(_rrel):
                continue
            _vnc, _vcl = _rs_nontest_pair("\n".join(_rraw), tmask=_rtmask)
            _views_files.append((_rrel, _vnc, _vcl))

    _manifest_dir = ui_dir / "manifest"
    _manifest_src_dir = _manifest_dir / "src"
    _manifest_views_files: list[tuple[str, str, str]] = []
    if (
        _manifest_views_raw_entries
        and not _manifest_dir.is_symlink()
        and _manifest_src_dir.is_dir()
        and not _manifest_src_dir.is_symlink()
    ):
        for _rrel, _rraw, _rtmask in _manifest_views_raw_entries:
            if _oss_is_symlink(_rrel):
                continue
            _vnc, _vcl = _rs_nontest_pair("\n".join(_rraw), tmask=_rtmask)
            _manifest_views_files.append((_rrel, _vnc, _vcl))

    _val_py = ui_dir / "skills" / "construct-view" / "scripts" / "validate_view.py"
    _has_views_val = any(
        _rel == "packages/views/src/validate.rs" or _rel.startswith("packages/views/src/validate/")
        for _rel, _, _ in _views_files
    )
    _has_manifest_views_val = any(
        _rel == "clients/web/manifest/src/views_validate.rs" or _rel.startswith("clients/web/manifest/src/views_validate/")
        for _rel, _, _ in _manifest_views_files
    )
    _has_surf_rs = _surf_cache_entry is not None and not _oss_is_symlink("clients/web/src/surface_verify.rs")
    if (_has_views_val or _has_manifest_views_val or _has_surf_rs) and _val_py.is_file() and not _val_py.is_symlink():
        import ast as _ast

        _py_text = _val_py.read_text(encoding="utf-8", errors="ignore")
        _py_assign_re = re.compile(
            r"(?m)^(?:" + "|".join(_VS_SECURITY_CONSTS) + r")\s*(?:[:=]|[+|&^-]=)"
        )
        _py_cut = re.search(r"(?m)^(?:def|class)\s+", _py_text)
        _py_tree = None
        _py_consts: dict[str, set[str]] | None = {}
        if (
            _py_cut is not None
            and all(_c in _py_text[: _py_cut.start()] for _c in _VS_SECURITY_CONSTS)
            and not _py_assign_re.search(_py_text, _py_cut.start())
        ):
            try:
                _py_tree = _ast.parse(_py_text[: _py_cut.start()])
            except SyntaxError:
                _py_tree = None
        if _py_tree is None:
            try:
                _py_tree = _ast.parse(_py_text)
            except SyntaxError as _exc:
                _py_consts = None
                add_finding(
                    "view-safety-parity",
                    "clients/web/skills/construct-view/scripts/validate_view.py",
                    f"failed to parse validate_view.py for security constant parity: {_exc}",
                )
        if _py_consts is not None:
            for _node in _py_tree.body:
                _tname: str | None = None
                _val = None
                if isinstance(_node, _ast.Assign) and len(_node.targets) == 1 and isinstance(_node.targets[0], _ast.Name):
                    _tname, _val = _node.targets[0].id, _node.value
                elif isinstance(_node, _ast.AnnAssign) and isinstance(_node.target, _ast.Name):
                    _tname, _val = _node.target.id, _node.value
                if _tname not in _VS_SECURITY_CONSTS or _val is None:
                    continue
                if (
                    isinstance(_val, _ast.Call)
                    and isinstance(_val.func, _ast.Name)
                    and _val.func.id in ("frozenset", "set", "tuple")
                    and len(_val.args) == 1
                ):
                    _val = _val.args[0]
                if isinstance(_val, (_ast.Set, _ast.Tuple, _ast.List)) and all(
                    isinstance(_e, _ast.Constant) and isinstance(_e.value, str) for _e in _val.elts
                ):
                    _py_consts[_tname] = {_e.value for _e in _val.elts}

            _val_targets: list[tuple[str, str, str, list[tuple[str, str, str]]]] = []
            if _has_views_val:
                _val_targets.append((
                    "packages/views",
                    "packages/views/src/validate.rs",
                    "packages/views/src/validate/",
                    _views_files,
                ))
            if _has_manifest_views_val:
                _val_targets.append((
                    "clients/web/manifest",
                    "clients/web/manifest/src/views_validate.rs",
                    "clients/web/manifest/src/views_validate/",
                    _manifest_views_files,
                ))
            if _val_targets:
                _missing_py_consts: set[str] = set()
                _target_labels = " and ".join(_lbl for _lbl, _, _, _ in _val_targets)
                for _lbl, _val_root, _val_dir, _tfiles in _val_targets:
                    _rs_consts: dict[str, set[str]] = {}
                    for _rel, _vnc, _vcl in _tfiles:
                        if _rel == _val_root or _rel.startswith(_val_dir):
                            _rs_consts.update(_vs_extract_rs_const_sets(_vnc, _vcl))
                    for _cname in _VS_SECURITY_CONSTS:
                        _pset = _py_consts.get(_cname)
                        _rset = _rs_consts.get(_cname)
                        if _pset is None:
                            if _cname not in _missing_py_consts:
                                _missing_py_consts.add(_cname)
                                add_finding(
                                    "view-safety-parity",
                                    "clients/web/skills/construct-view/scripts/validate_view.py",
                                    f"missing security constant `{_cname}` required for parity with {_target_labels}",
                                )
                        elif _rset is None:
                            add_finding(
                                "view-safety-parity",
                                _val_root,
                                f"missing security constant `{_cname}` (must match clients/web/skills/construct-view/scripts/validate_view.py)",
                            )
                        elif _rset != _pset:
                            add_finding(
                                "view-safety-parity",
                                _val_root,
                                f"`{_cname}` drifted from validate_view.py "
                                f"(missing_in_rust={sorted(_pset - _rset)}, extra_in_rust={sorted(_rset - _pset)})",
                            )

            if _has_surf_rs and _surf_cache_entry is not None and "DENIED_CAP_PREFIXES" in _py_consts:
                _snc, _scl_txt = _rs_nontest_pair("\n".join(_surf_cache_entry[0]), tmask=_surf_cache_entry[1])
                _sconsts = _vs_extract_rs_const_sets(_snc, _scl_txt)
                for _sname in ("DENIED_PREFIXES", "DENIED_CAP_PREFIXES"):
                    if _sname in _sconsts and _sconsts[_sname] != _py_consts["DENIED_CAP_PREFIXES"]:
                        _pset = _py_consts["DENIED_CAP_PREFIXES"]
                        _sset = _sconsts[_sname]
                        add_finding(
                            "view-safety-parity",
                            "clients/web/src/surface_verify.rs",
                            f"`{_sname}` drifted from validate_view.py `DENIED_CAP_PREFIXES` "
                            f"(missing_in_rust={sorted(_pset - _sset)}, extra_in_rust={sorted(_sset - _pset)})",
                        )

    for _v_group in (_views_files, _manifest_views_files):
        if not _v_group:
            continue
        # (rel, ln, params, fnc, fcl, is_pub, callees)
        _v_fns: dict[str, list[tuple[str, int, list[str], str, str, bool, set[str]]]] = {}
        for _rel, _vnc, _vcl in _v_group:
            for _fn, _params, _fs, _bs, _be, _pub in _rs_extract_fns(_vcl):
                _pnames: list[str] = []
                for _ps, _pe in _rs_nonempty_args(_params, 0, len(_params)):
                    _pt = _params[_ps:_pe].strip()
                    if _VS_SELF_RE.match(_pt):
                        continue
                    _pm = re.match(r"^(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*:", _pt)
                    _pnames.append(_pm.group(1) if _pm else "")
                _fcl = _vcl[_bs:_be]
                _fnc = _vnc[_bs:_be]
                _callees = set(_RS_CALL_IDENT_RE.findall(_fcl))
                _ln = _vcl.count("\n", 0, _fs) + 1
                _v_fns.setdefault(_fn, []).append((_rel, _ln, _pnames, _fnc, _fcl, _pub, _callees))

        def _v_closure(start_name: str, exclude: frozenset[str] = frozenset()) -> tuple[set[str], str, str]:
            visited: set[str] = set()
            queue: list[tuple[str, int]] = [(start_name, 0)]
            nc_parts: list[str] = []
            cl_parts: list[str] = []
            while queue:
                cur, depth = queue.pop(0)
                if cur in visited or cur in exclude or depth > 6:
                    continue
                visited.add(cur)
                for _r, _l, _pn, fnc, fcl, _p, callees in _v_fns.get(cur, ()):
                    nc_parts.append(fnc)
                    cl_parts.append(fcl)
                    for cal in sorted(callees):
                        if cal in _v_fns and cal not in visited:
                            queue.append((cal, depth + 1))
                        elif cal not in exclude:
                            visited.add(cal)
            return visited, "\n".join(nc_parts), "\n".join(cl_parts)

        # Capability-predicate guard-token parity with validate_view.py.
        _pred_reqs: tuple[tuple[str, tuple[str, ...], frozenset[str]], ...] = (
            ("is_denied_surface_capability", ('"plugin.action"', '":*"', '"tools.call:"'), frozenset()),
            ("is_taint_safe_ui_capability", ('":*"',), frozenset()),
            ("is_read_only_view_capability", ('":*"',), frozenset({"is_taint_safe_ui_capability"})),
        )
        for _pname, _tokens, _excl in _pred_reqs:
            if _pname not in _v_fns:
                continue
            _vis, _cnc, _ccl = _v_closure(_pname, _excl)
            _missing = [_t for _t in _tokens if _t not in _cnc]
            if _pname == "is_denied_surface_capability" and "DENIED_CAP_PREFIXES" not in _ccl:
                _missing.append("DENIED_CAP_PREFIXES")
            if _missing:
                _rel, _ln = _v_fns[_pname][0][0], _v_fns[_pname][0][1]
                add_finding(
                    "view-safety-parity",
                    f"{_rel}:{_ln}",
                    f"`{_pname}` is missing required capability guard(s) {_missing} "
                    f"(must stay aligned with validate_view.py)",
                )

        # UiDocument commands/nodes must be handled as arrays; missing door must not default to "read".
        for _rel, _vnc, _vcl in _v_group:
            for _gm in _VS_GET_RE.finditer(_vcl):
                _gclose = _find_matching_delim(_vcl, _gm.end(), "(", ")")
                if _gclose == -1:
                    continue
                _key = _vnc[_gm.end() : _gclose].strip()
                _ln = _vcl.count("\n", 0, _gm.start()) + 1
                if _key == '"door"':
                    _p = _skip_ws(_vcl, _gclose + 1)
                    while (_step := _rs_next_chain_step(_vcl, _p)) is not None:
                        _meth, _arg, _ht, _np = _step
                        if _meth in ("unwrap_or", "unwrap_or_else") and _arg is not None:
                            _seg_nc = _vnc[_p:_np]
                            if re.search(r'\bunwrap_or(?:_else)?\s*\(\s*(?:\|\s*\|\s*)?"read"\s*\)', _seg_nc):
                                add_finding(
                                    "view-safety-parity",
                                    f"{_rel}:{_ln}",
                                    '`.get("door")` defaults missing door via `unwrap_or("read")` '
                                    '(fail closed with `== Some("read")` or `unwrap_or("")`)',
                                )
                            break
                        _p = _np
                elif _key in ('"commands"', '"nodes"'):
                    _field = _key.strip('"')
                    _step = _rs_next_chain_step(_vcl, _gclose + 1)
                    if _step is not None and _step[0] in ("and_then", "map", "filter_map") and _step[1] is not None:
                        if _VS_AS_OBJ_ARG_RE.search(_step[1]):
                            add_finding(
                                "view-safety-parity",
                                f"{_rel}:{_ln}",
                                f'UiDocument `{_field}` decoded as JSON object via `as_object*` '
                                f"(must be treated as an array)",
                            )
                            continue
                    _pre = _vcl[max(0, _gm.start() - 160) : _gm.start()]
                    _bm = re.search(
                        r"\blet\s+Some\s*\(\s*(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*\)\s*=\s*[^;{}]*$",
                        _pre,
                    )
                    if _bm is not None:
                        _bvar = _bm.group(1)
                        _bo = _rs_find_hdr_brace(_vcl, _gclose + 1, len(_vcl), stop_arrow=True)
                        _bc = _find_matching_delim(_vcl, _bo + 1, "{", "}") if _bo != -1 else -1
                        if _bo != -1 and _bc != -1:
                            _scope = _vcl[_bo + 1 : _bc]
                            _bad_obj = bool(
                                re.search(rf"\b{re.escape(_bvar)}\s*\.\s*as_object(?:_mut)?\s*\(", _scope)
                            )
                            if not _bad_obj:
                                for _cm in _RS_CALL_IDENT_RE.finditer(_scope):
                                    _hname = _cm.group(1)
                                    if _hname not in _v_fns:
                                        continue
                                    _hc = _find_matching_delim(_scope, _cm.end(), "(", ")")
                                    if _hc == -1:
                                        continue
                                    _hargs = [
                                        _scope[_a:_b].strip()
                                        for _a, _b in _rs_nonempty_args(_scope, _cm.end(), _hc)
                                    ]
                                    for _ai, _av in enumerate(_hargs):
                                        if _av != _bvar:
                                            continue
                                        for _hr, _hl, _hp, _hnc, _hcl, _hpub, _hcal in _v_fns[_hname]:
                                            if _ai < len(_hp) and _hp[_ai] and re.search(
                                                rf"\b{re.escape(_hp[_ai])}\s*\.\s*as_object(?:_mut)?\s*\(",
                                                _hcl,
                                            ):
                                                _bad_obj = True
                            if _bad_obj:
                                add_finding(
                                    "view-safety-parity",
                                    f"{_rel}:{_ln}",
                                    f"UiDocument `{_field}` bound to `{_bvar}` is decoded as JSON object "
                                    f"via `as_object*` (must be treated as an array)",
                                )

        # compute_widened_capabilities must cover frame/two_way/one_way including on new classes.
        if "compute_widened_capabilities" in _v_fns:
            _rel, _ln = _v_fns["compute_widened_capabilities"][0][:2]
            _vis, _cnc, _ccl = _v_closure("compute_widened_capabilities")
            _miss_w = [
                _tok
                for _tok in ('"paradigm:imp.frame@1"', '"door:two_way"', '"door:one_way"')
                if _tok not in _cnc
            ]
            if _miss_w:
                add_finding(
                    "view-safety-parity",
                    f"{_rel}:{_ln}",
                    f"`compute_widened_capabilities` missing widening marker(s) {_miss_w}",
                )
            if re.search(r"\bprev_paradigm\s*\.\s*is_some\s*\(\s*\)", _ccl):
                add_finding(
                    "view-safety-parity",
                    f"{_rel}:{_ln}",
                    "`compute_widened_capabilities` gates widening on `prev_paradigm.is_some()` "
                    "(new classes must also require approval for `imp.frame@1` and mutating doors)",
                )

        # Every ViewClassBody construction or .lkg_version = assignment must validate & check widening.
        def _v_promo_gaps(fn_name: str) -> list[str]:
            vis, _cnc, _ccl = _v_closure(fn_name)
            gaps: list[str] = []
            has_val = "validate_class_payload" in vis or {
                "validate_spec_for_paradigm",
                "validate_data_ownership",
                "validate_capability_manifest",
            }.issubset(vis)
            if not has_val:
                gaps.append("payload validation (`validate_class_payload`)")
            if "compute_widened_capabilities" not in vis:
                gaps.append("`compute_widened_capabilities`")
            return gaps

        _v_callers: dict[str, set[str]] = {}
        for _fn, _entries in _v_fns.items():
            for _r, _l, _pn, _fnc, _fcl, _pub, _callees in _entries:
                for _cal in _callees:
                    if _cal in _v_fns and _cal != _fn:
                        _v_callers.setdefault(_cal, set()).add(_fn)

        def _v_callers_gated(fn_name: str, seen: frozenset[str] = frozenset()) -> bool:
            if not _v_promo_gaps(fn_name):
                return True
            if fn_name in seen or any(e[5] for e in _v_fns.get(fn_name, ())):
                return False
            cs = _v_callers.get(fn_name, set())
            return bool(cs) and all(_v_callers_gated(c, seen | {fn_name}) for c in cs)

        _v_lkg_re = re.compile(r"\.\s*lkg_version\s*=(?![=>])")
        _v_body_re = re.compile(r"\bViewClassBody\s*\{")
        for _fn, _entries in sorted(_v_fns.items()):
            for _rel, _ln, _pn, _fnc, _fcl, _pub, _callees in _entries:
                _promotes = bool(_v_lkg_re.search(_fcl))
                if not _promotes:
                    for _bm in _v_body_re.finditer(_fcl):
                        _bc = _find_matching_delim(_fcl, _bm.end(), "{", "}")
                        if _bc != -1 and "lkg_version" in _fcl[_bm.end() : _bc]:
                            _promotes = True
                            break
                if not _promotes:
                    continue
                _gaps = _v_promo_gaps(_fn)
                if _gaps and not _pub and _v_callers_gated(_fn):
                    _gaps = []
                if _gaps:
                    add_finding(
                        "view-safety-parity",
                        f"{_rel}:{_ln}",
                        f"`{_fn}` promotes `ViewClassBody`/`lkg_version` without "
                        + " and ".join(_gaps),
                    )

    # 16a: spec-protected-root-parity & 16b: spec-contract-parity
    # (compact structural shift-left guards for defect:spec_gap; full mode,
    # hard-fail under STRICT_ARCH=0). Every rule is anchored on its live
    # authoritative source file and auto-retires when that file is absent or
    # relaxes the contract.
    def _run_spec_gap_guards() -> None:
        cat_a = "spec-protected-root-parity"
        cat_b = "spec-contract-parity"
        store_transport_deps = frozenset({
            "axum", "axum-server", "h2", "hyper", "hyper-rustls", "hyper-util",
            "native-tls", "openssl", "postgres", "reqwest", "rustls",
            "rustls-platform-verifier", "sqlx", "tokio-native-tls",
            "tokio-postgres", "tokio-postgres-rustls", "tokio-rustls",
            "tokio-tungstenite", "tonic", "tower-http", "tungstenite", "ureq",
        })
        legacy_caller_store_max = {"packages/flywheel/src/lib.rs": 1}

        def _read_plain(path: Path) -> str | None:
            if not path.is_file() or path.is_symlink():
                return None
            return path.read_text(encoding="utf-8", errors="ignore")

        def _near(text: str, needle: str, rx: re.Pattern[str], before: int, after: int) -> bool:
            pos = text.find(needle)
            nlen = len(needle)
            tlen = len(text)
            while pos != -1:
                if rx.search(text, max(0, pos - before), min(tlen, pos + nlen + after)):
                    return True
                pos = text.find(needle, pos + nlen)
            return False

        def _near_sub(text: str, needle: str, targets: tuple[str, ...], span: int) -> bool:
            pos = text.find(needle)
            nlen = len(needle)
            while pos != -1:
                win = text[pos : pos + nlen + span]
                if any(t in win for t in targets):
                    return True
                pos = text.find(needle, pos + nlen)
            return False

        # --- #16a (1): state/store/Cargo.toml zero unconditional transport deps ---
        store_cargo_txt = _read_plain(root / "state/store/Cargo.toml")
        if store_cargo_txt is not None:
            if tomllib is None:
                add_finding(
                    cat_a,
                    "state/store/Cargo.toml",
                    "Python >= 3.11 (tomllib) required to verify `state/store` leaf purity",
                )
            else:
                ws_transport_aliases: dict[str, str] = {}
                if isinstance(_root_cargo_data, dict):
                    ws_tbl = _root_cargo_data.get("workspace")
                    ws_deps = ws_tbl.get("dependencies") if isinstance(ws_tbl, dict) else None
                    if isinstance(ws_deps, dict):
                        for wkey, wspec in ws_deps.items():
                            if isinstance(wspec, dict):
                                wpkg = wspec.get("package")
                                if isinstance(wpkg, str) and wpkg in store_transport_deps:
                                    ws_transport_aliases[wkey] = wpkg
                try:
                    sc_data = tomllib.loads(store_cargo_txt)
                except tomllib.TOMLDecodeError as exc:
                    add_finding(cat_a, "state/store/Cargo.toml", f"invalid TOML: {exc}")
                    sc_data = None
                if isinstance(sc_data, dict):
                    feats = sc_data.get("features")
                    default_enabled: set[str] = set()
                    if isinstance(feats, dict) and isinstance(feats.get("default"), list):
                        queue = [str(x) for x in feats["default"]]
                        while queue:
                            item = queue.pop()
                            if item in default_enabled:
                                continue
                            default_enabled.add(item)
                            if "/" in item and "?/" not in item:
                                default_enabled.add(item.split("/", 1)[0])
                            sub = feats.get(item)
                            if isinstance(sub, list):
                                queue.extend(str(x) for x in sub)
                    dep_tables: list[tuple[str, dict]] = []
                    if isinstance(sc_data.get("dependencies"), dict):
                        dep_tables.append(("dependencies", sc_data["dependencies"]))
                    targets = sc_data.get("target")
                    if isinstance(targets, dict):
                        for tname, tval in sorted(targets.items()):
                            if isinstance(tval, dict) and isinstance(tval.get("dependencies"), dict):
                                dep_tables.append((f"target.{tname}.dependencies", tval["dependencies"]))
                    for sec_label, tbl in dep_tables:
                        for dkey, dspec in sorted(tbl.items()):
                            if isinstance(dspec, dict):
                                raw_pkg = dspec.get("package")
                                if raw_pkg is not None and not isinstance(raw_pkg, str):
                                    add_finding(
                                        cat_a,
                                        "state/store/Cargo.toml",
                                        f"`{sec_label}.{dkey}.package` must be a string",
                                    )
                                    continue
                                if raw_pkg:
                                    pkg = raw_pkg
                                elif dspec.get("workspace") is True:
                                    pkg = ws_transport_aliases.get(dkey, dkey)
                                else:
                                    pkg = dkey
                            else:
                                pkg = dkey
                            if pkg not in store_transport_deps:
                                continue
                            is_opt = isinstance(dspec, dict) and dspec.get("optional") is True
                            in_def = dkey in default_enabled or f"dep:{dkey}" in default_enabled
                            if not is_opt or in_def:
                                add_finding(
                                    cat_a,
                                    "state/store/Cargo.toml",
                                    f"unconditional transport dependency `{pkg}` (via `{sec_label}.{dkey}`) "
                                    "violates `state/store` leaf purity; move to a separate gateway "
                                    "plugin or mark `optional = true` outside `default`",
                                )

        # --- #16a (2): exhaustive imp/tests/settings_schema_parity_test.rs disk parity ---
        parity_rel = "imp/tests/settings_schema_parity_test.rs"
        parity_raw = _read_plain(root / parity_rel)
        if parity_raw is not None and '"plugin.toml"' in parity_raw and "assert_eq!" in parity_raw:
            p_nc, p_cl = _strip_rust_views(parity_raw, need_no_comments=True)
            if '"plugin.toml"' in p_nc and "assert_eq!" in p_cl:
                p_sets = _vs_extract_rs_const_sets(p_nc, p_cl)
                p_const = next(
                    (
                        k for k in sorted(p_sets)
                        if k == "ALL_18_BUILTIN_PLUGIN_DIRS"
                        or (k.startswith("ALL_") and k.endswith("_PLUGIN_DIRS"))
                        or k.endswith("_BUILTIN_PLUGIN_DIRS")
                    ),
                    None,
                )
                if p_const is not None:
                    p_dirs = p_sets[p_const]
                    p_root = root / "packages"
                    if p_root.is_dir() and not p_root.is_symlink():
                        with os.scandir(p_root) as it:
                            disk_dirs = {
                                ent.name
                                for ent in it
                                if ent.is_dir(follow_symlinks=False)
                                and (Path(ent.path) / "plugin.toml").is_file()
                            }
                        for nm in sorted(disk_dirs - p_dirs):
                            add_finding(
                                cat_a,
                                f"packages/{nm}/plugin.toml",
                                f"missing from `{p_const}` in `{parity_rel}` "
                                "(requires owner-approved `imp/` test registration)",
                            )
                        for nm in sorted(p_dirs - disk_dirs):
                            add_finding(
                                cat_a,
                                parity_rel,
                                f"`{p_const}` lists stale entry `{nm}` with no "
                                f"`packages/{nm}/plugin.toml` on disk",
                            )
                if "ALL_BUILTIN_STATE_DIRS" in p_sets:
                    s_dirs = p_sets["ALL_BUILTIN_STATE_DIRS"]
                    s_root = root / "state"
                    if s_root.is_dir() and not s_root.is_symlink():
                        with os.scandir(s_root) as it:
                            s_disk_dirs = {
                                ent.name
                                for ent in it
                                if ent.is_dir(follow_symlinks=False)
                                and (Path(ent.path) / "plugin.toml").is_file()
                            }
                        for nm in sorted(s_disk_dirs - s_dirs):
                            add_finding(
                                cat_a,
                                f"state/{nm}/plugin.toml",
                                f"missing from `ALL_BUILTIN_STATE_DIRS` in `{parity_rel}` "
                                "(requires owner-approved `imp/` test registration)",
                            )
                        for nm in sorted(s_dirs - s_disk_dirs):
                            add_finding(
                                cat_a,
                                parity_rel,
                                f"`ALL_BUILTIN_STATE_DIRS` lists stale entry `{nm}` with no "
                                f"`state/{nm}/plugin.toml` on disk",
                            )

        # --- #16b: live-source anchors & structural Rust checks ---
        tp_txt = _read_plain(root / "packages/turn/src/plugin/runtime/tool_proxy.rs")
        has_compact = bool(tp_txt and '"context/compact"' in tp_txt and '.get("patch")' in tp_txt)

        lc_txt = _read_plain(root / "core/src/plugin/lifecycle.rs")
        has_subagent = bool(
            lc_txt
            and "struct HostContext" in lc_txt
            and "pub is_subagent" in lc_txt
            and "pub spawn_depth" in lc_txt
        )

        auth_txt = _read_plain(root / "state/store/src/rpc_server/auth.rs")
        has_reserved_store = bool(auth_txt and "fn ops_claim_reserved_store" in auth_txt)

        if not (has_compact or has_subagent or has_reserved_store):
            return

        stack_dirs = _discover_stack_dirs(root)
        eo_cand_toml: dict[str, str] = {}
        if has_subagent:
            if agent_dir.is_dir() and not agent_dir.is_symlink():
                _ag_pt = _read_plain(agent_dir / "plugin.toml")
                if _ag_pt is not None and "external-only" in _ag_pt:
                    eo_cand_toml["agent/src/"] = _ag_pt
            for pbase in [root / "packages", root / "state", *(sd / "plugins" for sd in stack_dirs)]:
                if not pbase.is_dir() or pbase.is_symlink():
                    continue
                with os.scandir(pbase) as it:
                    for ent in sorted(it, key=lambda e: e.name):
                        if not ent.is_dir(follow_symlinks=False):
                            continue
                        pt_txt = _read_plain(Path(ent.path) / "plugin.toml")
                        if pt_txt is not None and "external-only" in pt_txt:
                            eo_cand_toml[Path(ent.path).relative_to(root).as_posix() + "/src/"] = pt_txt
            if eo_cand_toml and tomllib is None:
                for eo_pfx in sorted(eo_cand_toml):
                    add_finding(
                        cat_b,
                        f"{eo_pfx[:-4]}plugin.toml",
                        "Python >= 3.11 (tomllib) required to verify external-only subagent guards",
                    )
                eo_cand_toml.clear()
        ext_only_prefixes = tuple(eo_cand_toml)

        if not (has_compact or has_reserved_store or ext_only_prefixes):
            return

        # Lazy map from non-test OSS rel -> (raw_lines, tmask) for on-demand _rs_nontest_pair.
        oss_raw_by_rel: dict[str, tuple[list[str], list[bool]]] | None = None

        def _oss_raw(rel: str) -> tuple[list[str], list[bool]] | None:
            nonlocal oss_raw_by_rel
            if oss_raw_by_rel is None:
                oss_raw_by_rel = {
                    r: (raw, tm)
                    for r, raw, _cl, tm, is_t in rust_cache
                    if not is_t and not r.endswith("/tests.rs")
                }
            return oss_raw_by_rel.get(rel)

        mspec_re = re.compile(r"\bMethodSpec::rpc\s*::\s*<")
        compact_arg_re = re.compile(
            r'^(?:(?:[A-Za-z0-9_]+::)*METHOD_CONTEXT_COMPACT|"context/compact")$'
        )
        caller_store_re = re.compile(
            r'\bCaller::new\s*\(\s*'
            r'(?:'
            r'(?:(?:std|alloc)::string::)?String::from\(\s*(?:"store"|(?:[A-Za-z0-9_]+::)*STORE_PRINCIPAL)\s*,?\s*\)'
            r'|(?:"store"|(?:[A-Za-z0-9_]+::)*STORE_PRINCIPAL)(?:\s*\.\s*(?:to_string|to_owned|into|as_ref)\s*\(\s*\))?'
            r')\s*,?\s*\)'
        )
        req_by_store_re = re.compile(
            r'(?:\brequested_by|"requested_by")\s*(:)\s*(?:Some\(\s*)?'
            r'(?:'
            r'(?:(?:std|alloc)::string::)?String::from\(\s*(?:"store"|(?:[A-Za-z0-9_]+::)*STORE_PRINCIPAL\b)\s*,?\s*\)'
            r'|(?:"store"|(?:[A-Za-z0-9_]+::)*STORE_PRINCIPAL\b)'
            r')'
        )
        spawn_key_re = re.compile(
            r'\.(?:contains_key\s*\(\s*"spawn_id"\s*\)'
            r'|get\s*\(\s*"spawn_id"\s*\)\s*\.\s*is_(?:some|some_and|none)\b)'
        )
        host_is_sub_re = re.compile(r"\.is_subagent\b|\bHostContext\b")
        host_depth_re = re.compile(r"\bspawn_depth\b")

        eo_spawn_hits: dict[str, list[tuple[str, int]]] = {}
        eo_has_sub: set[str] = set()
        eo_has_depth: set[str] = set()

        def _scan_rs(
            rel: str, raw: str, tmask: list[bool] | None, eo_pfx: str | None, *, is_oss: bool
        ) -> None:
            want_c = has_compact and "MethodSpec::rpc" in raw and (
                "METHOD_CONTEXT_COMPACT" in raw or '"context/compact"' in raw
            )
            want_s = has_reserved_store and (
                ('"store"' in raw or "STORE_PRINCIPAL" in raw)
                and (
                    _near_sub(raw, "Caller::new", ('"store"', "STORE_PRINCIPAL"), 240)
                    or _near_sub(raw, "requested_by", ('"store"', "STORE_PRINCIPAL"), 240)
                )
            )
            want_e = eo_pfx is not None and (
                ('"spawn_id"' in raw and _near(raw, '"spawn_id"', spawn_key_re, 24, 32))
                or "is_subagent" in raw or "HostContext" in raw or "spawn_depth" in raw
            )
            if not (want_c or want_s or want_e):
                return
            if is_oss and _oss_is_symlink(rel):
                return
            nc, cl = _rs_nontest_pair(raw, tmask=tmask)
            if want_c:
                for m in mspec_re.finditer(cl):
                    a_end = _find_matching_delim(cl, m.end(), "<", ">")
                    if a_end == -1:
                        continue
                    p_open = _skip_ws(cl, a_end + 1)
                    if p_open >= len(cl) or cl[p_open] != "(":
                        continue
                    p_end = _find_matching_delim(cl, p_open + 1, "(", ")")
                    if p_end == -1:
                        continue
                    arg = nc[p_open + 1 : p_end].strip().rstrip(",").strip()
                    if not compact_arg_re.match(arg):
                        continue
                    t_depth = 0
                    t_comma = -1
                    for tp in range(m.end(), a_end):
                        tc = cl[tp]
                        if tc in "([{<":
                            t_depth += 1
                        elif tc in ")]}>":
                            t_depth -= 1
                        elif tc == "," and t_depth == 0:
                            t_comma = tp
                            break
                    if t_comma == -1:
                        continue
                    resp = cl[t_comma + 1 : a_end].strip().rstrip(",").strip()
                    resp = resp.rsplit("::", 1)[-1].strip()
                    if resp != "CompactResult":
                        ln = cl.count("\n", 0, m.start()) + 1
                        add_finding(
                            cat_b,
                            f"{rel}:{ln}",
                            f"`MethodSpec::rpc` for `context/compact` returns `{resp}` "
                            "instead of `CompactResult` (`{ patch: StatePatch }` envelope)",
                        )
            if want_s:
                c_hits = [
                    (cl.count("\n", 0, m.start()) + 1, " ".join(m.group(0).split()))
                    for m in caller_store_re.finditer(nc)
                    if cl[m.start() : m.start() + 6] == "Caller"
                ]
                cap = legacy_caller_store_max.get(rel, 0)
                for ln, snip in c_hits[cap:]:
                    note = f" (exceeds legacy cap {cap})" if cap else ""
                    add_finding(
                        cat_b,
                        f"{rel}:{ln}",
                        f"`{snip}` demotes reserved `\"store\"` to `\"agent:store\"` and "
                        f"fails `ops_claim_reserved_store` over RPC{note}",
                    )
                for m in req_by_store_re.finditer(nc):
                    if cl[m.start(1)] != ":":
                        continue
                    ln = cl.count("\n", 0, m.start()) + 1
                    snip = " ".join(m.group(0).split())
                    add_finding(
                        cat_b,
                        f"{rel}:{ln}",
                        f"`{snip}` claims reserved `\"store\"` principal "
                        "(rejected by `ops_claim_reserved_store` over RPC)",
                    )
            if want_e and eo_pfx is not None:
                if "is_subagent" in cl and host_is_sub_re.search(cl):
                    eo_has_sub.add(eo_pfx)
                if host_depth_re.search(cl):
                    eo_has_depth.add(eo_pfx)
                for m in spawn_key_re.finditer(nc):
                    if cl[m.start() : m.start() + 1] == ".":
                        eo_spawn_hits.setdefault(eo_pfx, []).append(
                            (rel, cl.count("\n", 0, m.start()) + 1)
                        )

        for rrel, _rcl, rtm, rtxt in _oss_joined:
            if rrel.endswith("/tests.rs"):
                continue
            eo_pfx = next((p for p in ext_only_prefixes if rrel.startswith(p)), None)
            maybe = (
                (has_compact and "MethodSpec::rpc" in rtxt)
                or (
                    has_reserved_store
                    and ("Caller::new" in rtxt or "requested_by" in rtxt or "json!" in rtxt)
                )
                or (
                    eo_pfx is not None
                    and (
                        "contains_key" in rtxt or ".get" in rtxt or "is_subagent" in rtxt
                        or "HostContext" in rtxt or "spawn_depth" in rtxt
                    )
                )
            )
            if not maybe:
                continue
            entry = _oss_raw(rrel)
            if entry is not None:
                _scan_rs(rrel, "\n".join(entry[0]), rtm, eo_pfx, is_oss=True)

        for srel, sraw in _stack_rs_texts:
            if srel.endswith("/tests.rs"):
                continue
            eo_pfx = next((p for p in ext_only_prefixes if srel.startswith(p)), None)
            _scan_rs(srel, sraw, None, eo_pfx, is_oss=False)

        for eo_pfx, hits in sorted(eo_spawn_hits.items()):
            if eo_pfx in eo_has_sub and eo_pfx in eo_has_depth:
                continue
            try:
                pt_data = tomllib.loads(eo_cand_toml[eo_pfx])
            except tomllib.TOMLDecodeError as exc:
                add_finding(cat_b, f"{eo_pfx[:-4]}plugin.toml", f"invalid TOML: {exc}")
                continue
            if not (isinstance(pt_data, dict) and pt_data.get("distribution") == "external-only"):
                continue
            for rel, ln in hits:
                add_finding(
                    cat_b,
                    f"{rel}:{ln}",
                    "external-only plugin checks `spawn_id` (in-process only) without "
                    "also checking `HostContext.{is_subagent, spawn_depth}` in the crate",
                )

    _run_spec_gap_guards()

# 14c: boundary-waiting-tag-literal & test-current-exe-parent-lookup
# (shift-left OSS/Cargo-1.101 guards; full mode, hard-fail under STRICT_ARCH=0).
# - boundary-waiting-tag-literal mirrors
#   packages/swarm/tests/waiting_test.rs::waiting_manifest_contract_cleanliness
#   (which hermetic build sandboxes skip when sibling plugin trees are absent).
# - test-current-exe-parent-lookup rejects 2-level current_exe() parent lookups
#   in OSS Rust tests unless backed by a same-crate Cargo.toml [[bin]]
#   CARGO_BIN_EXE_<bin> (Cargo 1.101 places test binaries 4 levels below the
#   profile root under target/debug/build/<crate>/<hash>/out/).
if not ui_only:
    _WT_PREFIX = "waiting:"
    _WT_BAD_PREV = frozenset("_:-/")

    def _wt_is_ascii_alnum(ch: str) -> bool:
        return ("a" <= ch <= "z") or ("A" <= ch <= "Z") or ("0" <= ch <= "9")

    def _wt_is_ascii_ws(ch: str) -> bool:
        return ch in (" ", "\t", "\n", "\x0c", "\r")

    def _wt_literal_has_tag(lit: str) -> bool:
        plen = len(_WT_PREFIX)
        start = 0
        while True:
            idx = lit.find(_WT_PREFIX, start)
            if idx == -1:
                return False
            start = idx + plen
            if idx == 0:
                valid_start = True
            else:
                prev = lit[idx - 1]
                valid_start = not _wt_is_ascii_alnum(prev) and prev not in _WT_BAD_PREV
            if start < len(lit):
                nxt = lit[start]
                valid_end = not _wt_is_ascii_ws(nxt) and nxt != ":"
            else:
                valid_end = idx == 0 or not _wt_is_ascii_ws(lit[idx - 1])
            if valid_start and valid_end:
                return True

    def _wt_skip_char_or_tick(body: str, q: int) -> int:
        n = len(body)
        if q + 1 >= n:
            return q + 1
        if body[q + 1] == "\\":
            if q + 2 >= n:
                return q + 1
            esc = body[q + 2]
            if esc == "x":
                after = q + 5
            elif esc == "u" and q + 3 < n and body[q + 3] == "{":
                end = body.find("}", q + 4)
                if end == -1:
                    return q + 1
                after = end + 1
            else:
                after = q + 3
            return after + 1 if after < n and body[after] == "'" else q + 1
        ch = body[q + 1]
        if ch not in ("'", "\n", "\r") and q + 2 < n and body[q + 2] == "'":
            return q + 3
        return q + 1

    _WT_SIMPLE_ESC = {
        "n": "\n",
        "r": "\r",
        "t": "\t",
        "0": "\0",
        "\\": "\\",
        '"': '"',
        "'": "'",
    }

    def _wt_read_cooked(body: str, start: int) -> tuple[str, int]:
        n = len(body)
        out: list[str] = []
        i = start
        while i < n:
            ch = body[i]
            if ch == '"':
                return "".join(out), i + 1
            if ch == "\\":
                if i + 1 >= n:
                    break
                esc = body[i + 1]
                mapped = _WT_SIMPLE_ESC.get(esc)
                if mapped is not None:
                    out.append(mapped)
                    i += 2
                elif esc == "x":
                    hx = body[i + 2 : i + 4]
                    if len(hx) == 2 and all(c in "0123456789abcdefABCDEF" for c in hx):
                        out.append(chr(int(hx, 16)))
                        i += 4
                    else:
                        out.append("\\x")
                        i += 2
                elif esc in ("\n", "\r"):
                    i += 2
                    while i < n and body[i] in (" ", "\t", "\n", "\r"):
                        i += 1
                else:
                    out.append("\\")
                    out.append(esc)
                    i += 2
            else:
                out.append(ch)
                i += 1
        return "".join(out), n

    def _wt_find_leak_lines(body: str) -> list[int]:
        if _WT_PREFIX not in body:
            return []
        n = len(body)
        i = 0
        hits: list[int] = []
        while i < n:
            ch = body[i]
            if ch == "/" and i + 1 < n and body[i + 1] == "/":
                nl = body.find("\n", i + 2)
                i = n if nl == -1 else nl
            elif ch == "/" and i + 1 < n and body[i + 1] == "*":
                i += 2
                depth = 1
                while i < n and depth > 0:
                    two = body[i : i + 2]
                    if two == "/*":
                        depth += 1
                        i += 2
                    elif two == "*/":
                        depth -= 1
                        i += 2
                    else:
                        i += 1
            elif ch == "'":
                i = _wt_skip_char_or_tick(body, i)
            elif ch == '"':
                tok_start = i
                lit, i = _wt_read_cooked(body, i + 1)
                if _wt_literal_has_tag(lit):
                    hits.append(body.count("\n", 0, tok_start) + 1)
            elif ch in ("r", "b", "c"):
                tok_start = i
                after_r = i + 1 if ch == "r" else (i + 2 if i + 1 < n and body[i + 1] == "r" else -1)
                if after_r != -1:
                    j = after_r
                    while j < n and body[j] == "#":
                        j += 1
                    if j < n and body[j] == '"':
                        closer = '"' + ("#" * (j - after_r))
                        start = j + 1
                        end = body.find(closer, start)
                        if end == -1:
                            end = n
                            i = n
                        else:
                            i = end + len(closer)
                        if _wt_literal_has_tag(body[start:end]):
                            hits.append(body.count("\n", 0, tok_start) + 1)
                        continue
                if ch in ("b", "c") and i + 1 < n and body[i + 1] == '"':
                    lit, i = _wt_read_cooked(body, i + 2)
                    if _wt_literal_has_tag(lit):
                        hits.append(body.count("\n", 0, tok_start) + 1)
                    continue
                i += 1
                while i < n and (_wt_is_ascii_alnum(body[i]) or body[i] == "_"):
                    i += 1
            elif ("a" <= ch <= "z") or ("A" <= ch <= "Z") or ch == "_":
                i += 1
                while i < n and (_wt_is_ascii_alnum(body[i]) or body[i] == "_"):
                    i += 1
            else:
                i += 1
        return sorted(set(hits))

    _wt_dirs = [
        root / "core/src",
        root / "imp/src",
        root / "agent/src",
        root / "clients/web/src",
        root / "packages/services/tests",
    ]
    for _wt_base in (plugins_dir, state_dir):
        if _wt_base.is_dir():
            for _ent in sorted(_wt_base.iterdir()):
                if _ent.name != "swarm" and (_ent / "src").is_dir():
                    _wt_dirs.append(_ent / "src")
    for _wdir in _wt_dirs:
        if not _wdir.is_dir():
            continue
        if diff_scoped and not _diff_touches_prefix(f"{_wdir.relative_to(root).as_posix()}/"):
            continue
        for _wp in sorted(_wdir.rglob("*.rs")):
            if not _wp.is_file():
                continue
            _wraw = _wp.read_text(encoding="utf-8", errors="ignore")
            if _WT_PREFIX not in _wraw:
                continue
            _wrel = _wp.relative_to(root).as_posix()
            for _wline in _wt_find_leak_lines(_wraw):
                add_finding(
                    "boundary-waiting-tag-literal",
                    f"{_wrel}:{_wline}",
                    "raw `waiting:` tag string literal forbidden outside `packages/swarm`; "
                    "reuse `impromptu_swarm::waiting` (or delegate to it across L1 boundaries)",
                )

    _CE_CALL_RE = re.compile(r"\bcurrent_exe\s*\(\s*\)")
    _CE_FN_DEF_RE = re.compile(r"\bfn\s+[A-Za-z_][A-Za-z0-9_]*\b")
    _CE_UNWRAP_ONE = r"(?:\s*\?|\s*\.\s*(?:unwrap|ok)\s*\(\s*\)|\s*\.\s*expect\s*\([^()]*\))"
    _CE_AND_THEN_PARENT = (
        r"\.\s*and_then\s*\(\s*(?:(?:std\s*::\s*path\s*::\s*)?Path\s*::\s*parent"
        r"|\|\s*[A-Za-z_][A-Za-z0-9_]*\s*\|\s*[A-Za-z_][A-Za-z0-9_]*\s*\.\s*parent\s*\(\s*\))\s*\)"
    )
    _CE_TWO_PARENT_CHAIN_RE = re.compile(
        rf"(?:\.\s*parent\s*\(\s*\){_CE_UNWRAP_ONE}*\s*(?:\.\s*parent\s*\(\s*\)|{_CE_AND_THEN_PARENT})"
        rf"|{_CE_AND_THEN_PARENT}{_CE_UNWRAP_ONE}*\s*(?:\.\s*parent\s*\(\s*\)|{_CE_AND_THEN_PARENT}))"
    )
    _CE_CARGO_BIN_RE = re.compile(r"\bCARGO_BIN_EXE_([A-Za-z0-9_-]+)")
    _CE_JOIN_LIT_RE = re.compile(r'\.\s*join\s*\(\s*"([^"]+)"\s*\)')
    _CE_TOML_BIN_RE = re.compile(r"(?ms)^\s*\[\[bin\]\]\s*$(.*?)(?=^\s*\[|\Z)")
    _CE_TOML_NAME_RE = re.compile(r'(?m)^\s*name\s*=\s*["\']([^"\']+)["\']')
    _ce_own_bins_cache: dict[Path, frozenset[str]] = {}

    def _ce_crate_own_bins(rs_path: Path) -> frozenset[str]:
        ct: Path | None = None
        for anc in rs_path.parents:
            cand = anc / "Cargo.toml"
            if cand.is_file():
                ct = cand
                break
            if anc == root:
                break
        if ct is None:
            return frozenset()
        cached = _ce_own_bins_cache.get(ct)
        if cached is not None:
            return cached
        raw_ct = ct.read_text(encoding="utf-8", errors="ignore")
        bins: set[str] = set()
        if tomllib is not None:
            try:
                data = tomllib.loads(raw_ct)
                for b in data.get("bin") or ():
                    if isinstance(b, dict) and isinstance(b.get("name"), str):
                        bins.add(b["name"])
            except Exception:
                pass
        else:
            for sec in _CE_TOML_BIN_RE.findall(raw_ct):
                nm = _CE_TOML_NAME_RE.search(sec)
                if nm:
                    bins.add(nm.group(1))
        res = frozenset(bins)
        _ce_own_bins_cache[ct] = res
        return res

    def _ce_enclosing_fn_span(clean: str, pos: int) -> tuple[int, int]:
        starts = [m.start() for m in _CE_FN_DEF_RE.finditer(clean, 0, pos)]
        for fn_start in reversed(starts):
            brace = clean.find("{", fn_start, pos)
            if brace == -1:
                continue
            if clean.find(";", fn_start, brace) != -1:
                continue
            close = _find_matching_delim(clean, brace + 1, "{", "}")
            if close != -1 and close >= pos:
                return fn_start, close + 1
        return 0, len(clean)

    def _ce_find_two_parent_offset(clean: str, call_start: int, call_end: int, fn_end: int) -> int | None:
        # 1. Direct chain / closure immediately attached to `current_exe()`.
        stmt_end = call_end
        depth = 0
        while stmt_end < fn_end:
            ch = clean[stmt_end]
            if ch in "([":
                depth += 1
            elif ch == "{":
                if depth == 0:
                    break
                depth += 1
            elif ch in ")]}":
                if depth == 0:
                    break
                depth -= 1
            elif depth == 0 and ch in ";,":
                break
            stmt_end += 1
        direct = clean[call_end:stmt_end]
        dm = _CE_TWO_PARENT_CHAIN_RE.search(direct)
        if dm is not None:
            return call_end + dm.start()

        # 2. Bound variable: `let [mut] exe = ... current_exe()` or
        #    `if let Ok(exe) = ... current_exe()` (also `Some(exe)`).
        line_start = clean.rfind("\n", 0, call_start) + 1
        prefix = clean[line_start:call_start]
        bm = re.search(
            r"\blet\s+(?:mut\s+)?(?:(?:Ok|Some)\s*\(\s*(?:mut\s+)?)?"
            r"([A-Za-z_][A-Za-z0-9_]*)\s*\)?\s*(?::[^=]+)?=\s*"
            r"(?:(?:std\s*::\s*)?env\s*::\s*)?$",
            prefix,
        )
        if bm is None:
            return None
        var = re.escape(bm.group(1))
        # Scan up to 24 lines after `current_exe()`, capped at enclosing fn end.
        win_end = call_end
        for _ in range(24):
            nl = clean.find("\n", win_end, fn_end)
            if nl == -1:
                win_end = fn_end
                break
            win_end = nl + 1
        win = clean[call_end:win_end]
        var_chain_re = re.compile(
            rf"\b{var}\b(?:\s*\.\s*(?:as_ref|as_deref|as_path|clone)\s*\(\s*\)|{_CE_UNWRAP_ONE})*"
            rf"\s*(?:{_CE_TWO_PARENT_CHAIN_RE.pattern}"
            rf"|\.\s*(?:and_then|map|filter_map)\s*\(\s*\|\s*([A-Za-z_][A-Za-z0-9_]*)\s*\|"
            rf"[^;]{{0,120}}?\b\1\b\s*{_CE_TWO_PARENT_CHAIN_RE.pattern})"
        )
        vm = var_chain_re.search(win)
        if vm is not None:
            return call_end + vm.start()
        # Two-step `let [Some(]dir[)] = <var>.parent()...; ... dir.parent()`.
        dir_re = re.compile(
            rf"\blet\s+(?:mut\s+)?(?:Some\s*\(\s*)?([A-Za-z_][A-Za-z0-9_]*)\s*\)?\s*=\s*"
            rf"{var}(?:\s*\.\s*(?:as_ref|as_deref)\s*\(\s*\))?\s*\.\s*parent\s*\(\s*\)"
        )
        for d_m in dir_re.finditer(win):
            dvar = re.escape(d_m.group(1))
            pm = re.search(rf"\b{dvar}\b\s*\.\s*parent\s*\(\s*\)", win[d_m.end() :])
            if pm is not None:
                return call_end + d_m.end() + pm.start()
        return None

    _ce_test_dirs = [
        root / "core/tests",
        root / "imp/tests",
        root / "agent/tests",
        root / "clients/web/tests",
        root / "tools/eval/tests",
        root / "clients/mobile/rust/tests",
        root / "clients/mobile/push-relay/tests",
    ]
    for _ce_base in (plugins_dir, state_dir):
        if _ce_base.is_dir():
            for _ent in sorted(_ce_base.iterdir()):
                if (_ent / "tests").is_dir():
                    _ce_test_dirs.append(_ent / "tests")
    for _tdir in _ce_test_dirs:
        if not _tdir.is_dir():
            continue
        if diff_scoped and not _diff_touches_prefix(f"{_tdir.relative_to(root).as_posix()}/"):
            continue
        for _tp in sorted(_tdir.rglob("*.rs")):
            if not _tp.is_file():
                continue
            _traw = _tp.read_text(encoding="utf-8", errors="ignore")
            if "current_exe" not in _traw or "parent" not in _traw:
                continue
            _tnc, _tclean = _strip_rust_views(_traw, need_no_comments=True)
            _own_bins: frozenset[str] | None = None
            _trel = _tp.relative_to(root).as_posix()
            for _cm in _CE_CALL_RE.finditer(_tclean):
                _pre_ln = _tclean[_tclean.rfind("\n", 0, _cm.start()) + 1 : _cm.start()]
                if re.search(r"\bfn\s+$", _pre_ln):
                    continue
                _fn_s, _fn_e = _ce_enclosing_fn_span(_tclean, _cm.start())
                _hit = _ce_find_two_parent_offset(_tclean, _cm.start(), _cm.end(), _fn_e)
                if _hit is None:
                    continue
                if _own_bins is None:
                    _own_bins = _ce_crate_own_bins(_tp)
                if _own_bins:
                    _own_norm = {b.replace("_", "-") for b in _own_bins}
                    _fn_nc = _tnc[_fn_s:_fn_e]
                    _cb_refs = _CE_CARGO_BIN_RE.findall(_fn_nc)
                    _join_slice = _tnc[_hit : min(_fn_e, _hit + 240)]
                    _join_lits = _CE_JOIN_LIT_RE.findall(_join_slice)
                    if (
                        _cb_refs
                        and any(b in _own_bins for b in _cb_refs)
                        and all(b.replace("_", "-") in _own_norm for b in _cb_refs)
                        and all(j.replace("_", "-") in _own_norm for j in _join_lits)
                    ):
                        continue
                _hline = _traw.count("\n", 0, _hit) + 1
                add_finding(
                    "test-current-exe-parent-lookup",
                    f"{_trel}:{_hline}",
                    "brittle 2-level `current_exe()` parent lookup breaks under Cargo 1.101 "
                    "(`target/debug/build/<crate>/<hash>/out/`); walk `ancestors().skip(1).take(6)` instead",
                )

_resolve_pending_vcs()
if _cem_future is not None:
    cem_res = _cem_future.result()
    if cem_res.returncode != 0:
        err_lines = (cem_res.stderr or cem_res.stdout or "gen_cem.ts --check failed").strip().splitlines()
        arch_findings.insert(
            _cem_finding_idx,
            (
                "cem-llms-and-fixture-parity",
                "clients/web/dist/custom-elements.json",
                err_lines[-1].strip() if err_lines else "gen_cem.ts --check failed",
            ),
        )
        _scroll_finding_idx += 1
if _scroll_future is not None:
    _sc_res = _scroll_future.result()
    if _sc_res.returncode != 0:
        _sc_raw = re.sub(r"\x1b\[[0-9;]*m", "", f"{_sc_res.stdout}\n{_sc_res.stderr}")
        _sc_lines = [ln.strip() for ln in _sc_raw.splitlines() if ln.strip()]
        _sc_detail = next(
            (ln for ln in _sc_lines if "AssertionError" in ln or "Error:" in ln or "[ERR_" in ln),
            None,
        ) or next(
            (ln for ln in _sc_lines if ln.startswith("✖") and "failing tests" not in ln),
            _sc_lines[-1] if _sc_lines else "clients/web/tests/scroll_contract.test.ts failed",
        )
        arch_findings.insert(
            _scroll_finding_idx,
            ("ui-scroll-contract", "clients/web/tests/scroll_contract.test.ts", _sc_detail),
        )
_bg_pool.shutdown(wait=True)

if arch_warnings:
    by_warn: dict[str, list[tuple[str, str]]] = {}
    for cat, loc, detail in arch_warnings:
        by_warn.setdefault(cat, []).append((loc, detail))
    for cat, items in by_warn.items():
        print(f"  ⚠ WARN [{cat}] {len(items)} warning(s) (non-fatal):")
        for loc, detail in items:
            print(f"      - {loc}: {detail}")

_HARD_FAIL_CATEGORIES = frozenset({
    "probe-route-compat",
    "retired-widget-frame",
    "workbench-page-isolation",
    "review-gate-quorum-compat",
    "plugin-host-head-seq-race",
    "commit-before-ratchet",
    "typed-edge-writes",
    "role-prompt-budget",
    "ts-predicate-mutation",
    "cursor-parse-fail-open",
    "unbounded-image-decode",
    "view-safety-parity",
    "spec-protected-root-parity",
    "spec-contract-parity",
    "execution-zone",
    "boundary-ratchet-ceiling",
    "boundary-plugin-edge-ratchet",
    "boundary-ui-include-ratchet",
    "boundary-cross-plugin-ts-ratchet",
    "boundary-oss-downstream",
    "boundary-waiting-tag-literal",
    "test-current-exe-parent-lookup",
    "provider-onboarding",
    "store-contract-parity",
    "ui-connection-hygiene",
    "ui-shortcut-ownership",
    "ui-scroll-contract",
    "ui-skills-inventory-sync",
    "ui-primitive-drift",
    "ui-interaction-contract",
    "ui-decision-card-contract",
    "comment-hygiene",
    "hygiene-rust-allow",
    "compiler-lint-parity",
})
mode_label = "STRICT" if strict_arch else "AUDIT"
print(f"=== [arch-audit] Impromptu architecture & boundary audit [{mode_label}] ===")
if not arch_findings:
    print("  ✓ Zero architectural invariant violations detected!")
else:
    by_cat: dict[str, list[tuple[str, str]]] = {}
    for cat, loc, detail in arch_findings:
        by_cat.setdefault(cat, []).append((loc, detail))
    for cat, items in by_cat.items():
        print(f"  ✗ [{cat}] {len(items)} finding(s):")
        lim = len(items) if verbose else min(5, len(items))
        for loc, detail in items[:lim]:
            print(f"      - {loc}: {detail}")
    if strict_arch or any(cat in _HARD_FAIL_CATEGORIES for cat in by_cat):
        sys.exit(1)
PY

if [[ "${UI_ONLY}" == "0" && "${DOCTOR_RUN_ARCH}" == "1" && -f "${ROOT}/tools/verify/arch_ratchet.toml" && -f "${ROOT}/imp/Cargo.toml" ]]; then
  echo "=== [arch-ratchet] Checking architecture health gates (G1-G11) ==="
  _arch_script_root="$(cd "${SCRIPT_DIR}/../.." && pwd -P)"
  _arch_target_root="$(cd "${ROOT}" && pwd -P)"
  _arch_caller_target_dir="${CARGO_TARGET_DIR:-}"
  if [[ -f "${SCRIPT_DIR}/_cargo_env.sh" ]]; then
    # shellcheck source=/dev/null
    source "${SCRIPT_DIR}/_cargo_env.sh"
    scope_cargo_target_dir "$(cd "${SCRIPT_DIR}/../.." && pwd)"
  fi
  _arch_is_fresh() {
    local bin="$1"
    [[ -x "${bin}" ]] || return 1
    "${bin}" inspect arch --help >/dev/null 2>&1 || return 1
    local src
    for src in \
      "${ROOT}"/packages/services/src/contracts/arch*.rs \
      "${ROOT}/packages/services/src/blocks.rs" \
      "${ROOT}/packages/services/src/shortcuts.rs" \
      "${ROOT}"/packages/services/src/shortcuts/*.rs \
      "${ROOT}/clients/web/manifest/Cargo.toml" \
      "${ROOT}/imp/src/cli/inspect.rs" \
      "${ROOT}/packages/services/Cargo.toml"; do
      if [[ -f "${src}" && "${src}" -nt "${bin}" ]]; then
        return 1
      fi
    done
    if [[ -d "${ROOT}/clients/web/manifest/src" ]]; then
      local -a _m_dirs=("${ROOT}/clients/web/manifest/src")
      local _m_i=0
      local _m_dir
      while [[ ${_m_i} -lt ${#_m_dirs[@]} ]]; do
        _m_dir="${_m_dirs[_m_i]}"
        _m_i=$((_m_i + 1))
        for src in "${_m_dir}"/*; do
          if [[ -d "${src}" && ! -L "${src}" ]]; then
            _m_dirs+=("${src}")
          elif [[ -f "${src}" && "${src}" -nt "${bin}" ]]; then
            return 1
          fi
        done
      done
    fi
    return 0
  }
  ARCH_IMP_BIN=""
  if [[ -n "${IMP_BIN:-}" && -x "${IMP_BIN}" ]] && "${IMP_BIN}" inspect arch --help >/dev/null 2>&1; then
    ARCH_IMP_BIN="${IMP_BIN}"
  elif [[ "${DOCTOR_TOUCHED_ARCH_SRC}" == "0" ]]; then
    # Never trust an auto-scoped shared pool-*/{release,debug}/imp by mtime
    # alone (another workspace sharing the slot may have built it more
    # recently, bypassing IMP_ARCH_SKIP_PATH=1 or shadowing IMP_ARCH_BIN).
    # Only reuse an explicit caller-owned CARGO_TARGET_DIR for this repo's own
    # root, plus ${ROOT}/target.
    _arch_cands=()
    if [[ -n "${_arch_caller_target_dir}" && "${_arch_target_root}" == "${_arch_script_root}" ]]; then
      _arch_cands+=("${_arch_caller_target_dir}/release/imp" "${_arch_caller_target_dir}/debug/imp")
    fi
    _arch_cands+=("${ROOT}/target/release/imp" "${ROOT}/target/debug/imp")
    for _cand in "${_arch_cands[@]}"; do
      if _arch_is_fresh "${_cand}"; then
        ARCH_IMP_BIN="${_cand}"
        break
      fi
    done
    if [[ -z "${ARCH_IMP_BIN}" && "${IMP_ARCH_SKIP_PATH:-0}" != "1" && -n "${IMP_ARCH_BIN:-}" ]]; then
      if _arch_is_fresh "${IMP_ARCH_BIN}"; then
        ARCH_IMP_BIN="${IMP_ARCH_BIN}"
      fi
    fi
    if [[ -z "${ARCH_IMP_BIN}" && "${IMP_ARCH_SKIP_PATH:-0}" != "1" ]] && command -v imp >/dev/null 2>&1; then
      _path_imp="$(command -v imp)"
      if _arch_is_fresh "${_path_imp}"; then
        ARCH_IMP_BIN="${_path_imp}"
      fi
    fi
  fi
  if [[ -z "${ARCH_IMP_BIN}" ]]; then
    if [[ "${STRICT_ARCH:-1}" == "0" ]]; then
      echo "  ⚠ WARN [arch-ratchet]: no up-to-date imp binary found and STRICT_ARCH=0; skipping cold cargo build"
    else
      if [[ -f "${SCRIPT_DIR}/_cargo_env.sh" ]]; then
        # Preserve an explicit caller CARGO_TARGET_DIR when building this repo's
        # own root (avoiding a duplicate pooled rebuild); re-scope only when
        # --root points at a different checkout or CARGO_TARGET_DIR was unset.
        if [[ -z "${_arch_caller_target_dir}" || "${_arch_target_root}" != "${_arch_script_root}" ]]; then
          unset CARGO_TARGET_DIR || true
          scope_cargo_target_dir "${ROOT}"
        fi
      fi
      cargo build -q --manifest-path "${ROOT}/Cargo.toml" -p impromptu --bin imp
      _repo_target="${CARGO_TARGET_DIR:-${ROOT}/target}"
      ARCH_IMP_BIN="${_repo_target}/debug/imp"
    fi
  fi
  if [[ -n "${ARCH_IMP_BIN}" ]]; then
    _arch_args=(inspect arch --root "${ROOT}" --ratchet "${ROOT}/tools/verify/arch_ratchet.toml" --check)
    if [[ "${VERBOSE}" == "1" ]]; then
      _arch_args+=(-v)
    fi
    if ! "${ARCH_IMP_BIN}" "${_arch_args[@]}"; then
      echo "  ✗ [arch-ratchet] Architecture ratchet failed! Run \`imp inspect arch -v\` for violations." >&2
      exit 1
    fi
    echo "  ✓ Architecture ratchet (G1-G11) passed"
  fi
fi

if [[ "${UI_ONLY}" == "0" && "${DOCTOR_RUN_ARCH}" == "0" && -f "${ROOT}/tools/verify/arch_ratchet.toml" ]]; then
  echo "  [doctor] Skipping arch-ratchet (--changed-only: no Rust/manifest/arch files touched)"
fi

if [[ -f "${SCRIPT_DIR}/perf_ratchet.sh" || -f "${ROOT}/tools/verify/perf_ratchet.toml" || ( -f "${ROOT}/tools/verify/arch_ratchet.toml" && -f "${ROOT}/clients/web/Cargo.toml" ) ]]; then
  if [[ "${DOCTOR_RUN_PERF}" == "1" ]]; then
    PYTHON3_BIN="${PYTHON_BIN}" PERF_RATCHET_VERBOSE="${VERBOSE}" bash "${SCRIPT_DIR}/perf_ratchet.sh" --root "${ROOT}" --from-doctor
  else
    echo "  [doctor] Skipping perf-ratchet (--changed-only: no UI/manifest files touched)"
  fi
fi

if [[ -f "${SCRIPT_DIR}/coverage.sh" || -f "${ROOT}/tools/verify/coverage_ratchet.toml" ]]; then
  if [[ "${DOCTOR_RUN_UI}" == "1" || "${DOCTOR_RUN_RUST}" == "1" || "${DOCTOR_RUN_ARCH}" == "1" ]]; then
    PYTHON3_BIN="${PYTHON_BIN}" COVERAGE_VERBOSE="${VERBOSE}" bash "${SCRIPT_DIR}/coverage.sh" --root "${ROOT}" --surface --assurance --check-ratchet --from-doctor
  else
    echo "  [doctor] Skipping coverage-ratchet (--changed-only: no UI/Rust/manifest files touched)"
  fi
fi
