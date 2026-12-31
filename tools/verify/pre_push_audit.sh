#!/usr/bin/env bash
# Manual pre-push audit script (unhooked: do NOT install into .git/hooks/).
# Dynamically enumerates ALL files in the repository so new files and directories
# are automatically audited for internal build/VCS artifacts, monorepo paths,
# workstation home paths, internal domains, and secrets/credentials.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

ROOT=""
FAST_MODE=0
CHANGED_ONLY=0
EXPLICIT_FILES_SET=0
EXPLICIT_FILES=()
SKIP_TESTS=0
SKIP_CLIPPY=0
CHECK_ONLY=0
ALLOW_MONOREPO_LAYOUT=0
DENYLIST_FILES=()

usage() {
  cat <<'EOF'
Usage: tools/verify/pre_push_audit.sh [OPTIONS]

Manual pre-push OSS & secret audit across all repository files.

Options:
  --root <DIR>              Repository root to audit (default: git top-level or script parent)
  --denylist <FILE>         Extra case-insensitive POSIX ERE denylist file (one pattern per line;
                            repeatable; fails closed if missing or empty). In monorepo mode with
                            an internal subdir present, auto-loads `<internal>/verifiers/oss_denylist.txt`
                            when no `--denylist` is given.
  --fast                    Fast inner-loop audit: run all OSS leak/denylist/secret/invariant
                            checks while skipping oss_export_check.sh, downstream adapter doctor,
                            frontend tsc rebuild check, and cargo tests (implies --skip-tests)
  --changed-only, --diff    Diff-scoped inner-loop leak/denylist/secret audit on modified files
                            only (implies --fast; keeps UI invariant write-protection, skips nested
                            UI invariants/doctor; falls back to full --fast scan on missing/errored
                            VCS or edits to tools/verify/, denylists, or root Cargo.toml/Cargo.lock/BUILD)
  --files <LIST>            Explicit comma/semicolon/newline-separated paths to audit (repeatable;
                            implies --changed-only)
  --skip-tests              Skip workspace cargo check/clippy/test step
  --skip-clippy             Skip `cargo clippy --workspace --all-targets -- -D warnings`
  --check-only              Run `cargo check --workspace` instead of `cargo clippy` + `cargo test`
  --allow-monorepo-layout   Allow monorepo layout (`BUILD` and internal subdir) while still
                            auditing all OSS files and running oss_export_check.sh if installed
  -h, --help                Show this help message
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
    --denylist)
      if [[ $# -lt 2 ]]; then
        echo "  ✗ --denylist requires a file argument" >&2
        exit 2
      fi
      DENYLIST_FILES+=("$2")
      shift 2
      ;;
    --fast)
      FAST_MODE=1
      SKIP_TESTS=1
      shift
      ;;
    --changed-only|--diff)
      CHANGED_ONLY=1
      FAST_MODE=1
      SKIP_TESTS=1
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
      FAST_MODE=1
      SKIP_TESTS=1
      shift 2
      ;;
    --skip-tests)
      SKIP_TESTS=1
      shift
      ;;
    --skip-clippy)
      SKIP_CLIPPY=1
      shift
      ;;
    --check-only)
      CHECK_ONLY=1
      shift
      ;;
    --allow-monorepo-layout)
      ALLOW_MONOREPO_LAYOUT=1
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

INTERNAL_DIR="goo""gle"
INTERNAL_VCS_DIR=".c""itc"
COPYBARA_CFG="copy"".bara.sky"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -z "${ROOT}" ]]; then
  PARENT_DIR="$(cd "${SCRIPT_DIR}/../.." && pwd)"
  if [[ ! -e "${PARENT_DIR}/.git" && -d "${PARENT_DIR}/${INTERNAL_DIR}" && -f "${PARENT_DIR}/BUILD" && -f "${PARENT_DIR}/${INTERNAL_DIR}/BUILD" ]]; then
    ROOT="${PARENT_DIR}"
  elif command -v git >/dev/null 2>&1 && git_root="$(git rev-parse --show-toplevel 2>/dev/null)"; then
    ROOT="${git_root}"
  else
    ROOT="${PARENT_DIR}"
  fi
fi

if [[ ! -d "${ROOT}" ]]; then
  echo "  ✗ Repository root does not exist: ${ROOT}" >&2
  exit 1
fi
ROOT="$(cd "${ROOT}" && pwd)"

IS_GIT_REPO=0
if [[ -e "${ROOT}/.git" ]] && command -v git >/dev/null 2>&1; then
  IS_GIT_REPO=1
fi

MONOREPO_MODE=0
if [[ "${ALLOW_MONOREPO_LAYOUT}" == "1" ]]; then
  MONOREPO_MODE=1
elif [[ "${IS_GIT_REPO}" == "0" && -d "${ROOT}/${INTERNAL_DIR}" && -f "${ROOT}/BUILD" && -f "${ROOT}/${INTERNAL_DIR}/BUILD" ]]; then
  MONOREPO_MODE=1
fi

echo "=== [pre-push-audit] Auditing ${ROOT} (git=${IS_GIT_REPO}, monorepo=${MONOREPO_MODE}) ==="

# Enumerate ALL files dynamically so new files and directories are never missed.
AUDIT_TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
mkdir -p "${AUDIT_TMP_BASE}"
TMP_LIST="$(mktemp "${AUDIT_TMP_BASE}/pre_push_audit.XXXXXX")"
TMP_SCAN_LIST="$(mktemp "${AUDIT_TMP_BASE}/pre_push_audit.XXXXXX")"
TMP_SCAN_MD_LIST="$(mktemp "${AUDIT_TMP_BASE}/pre_push_audit.XXXXXX")"
TMP_DENY_LIST="$(mktemp "${AUDIT_TMP_BASE}/pre_push_audit.XXXXXX")"
trap 'rm -f "${TMP_LIST}" "${TMP_SCAN_LIST}" "${TMP_SCAN_MD_LIST}" "${TMP_DENY_LIST}"' EXIT

if [[ "${MONOREPO_MODE}" == "1" && -d "${ROOT}/${INTERNAL_DIR}" && "${#DENYLIST_FILES[@]}" -eq 0 ]]; then
  DEFAULT_DENYLIST="${ROOT}/${INTERNAL_DIR}/verifiers/oss_denylist.txt"
  if [[ ! -f "${DEFAULT_DENYLIST}" || ! -r "${DEFAULT_DENYLIST}" ]]; then
    echo "  ✗ Monorepo mode requires readable denylist: ${DEFAULT_DENYLIST}" >&2
    exit 1
  fi
  DENYLIST_FILES+=("${DEFAULT_DENYLIST}")
fi

DENYLIST_COUNT=0
for df in "${DENYLIST_FILES[@]}"; do
  if [[ ! -f "${df}" || ! -r "${df}" ]]; then
    echo "  ✗ Denylist file missing or unreadable: ${df}" >&2
    exit 1
  fi
  file_pats=0
  while IFS= read -r raw_line || [[ -n "${raw_line}" ]]; do
    raw_line="${raw_line%$'\r'}"
    trimmed="${raw_line#"${raw_line%%[![:space:]]*}"}"
    trimmed="${trimmed%"${trimmed##*[![:space:]]}"}"
    [[ -z "${trimmed}" || "${trimmed}" == \#* ]] && continue
    printf '%s\n' "${trimmed}" >> "${TMP_DENY_LIST}"
    file_pats=$((file_pats + 1))
  done < "${df}"
  if [[ "${file_pats}" -eq 0 ]]; then
    echo "  ✗ Denylist file contains zero active patterns: ${df}" >&2
    exit 1
  fi
  DENYLIST_COUNT=$((DENYLIST_COUNT + file_pats))
done
if [[ "${DENYLIST_COUNT}" -gt 0 ]]; then
  deny_check_rc=0
  grep -Ei -f "${TMP_DENY_LIST}" /dev/null >/dev/null 2>&1 || deny_check_rc=$?
  if [[ "${deny_check_rc}" -gt 1 ]]; then
    echo "  ✗ Invalid POSIX ERE pattern in denylist file(s)" >&2
    exit 1
  fi
fi

find_ancestor_marker() {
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

has_ancestor_marker() {
  find_ancestor_marker "$1" "$2" >/dev/null
}

normalize_changed_paths() {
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

detect_scoped_changed_files() {
  if [[ "${EXPLICIT_FILES_SET}" == "1" ]]; then
    local joined=""
    local item=""
    for item in "${EXPLICIT_FILES[@]+"${EXPLICIT_FILES[@]}"}"; do
      joined+="${item}"$'\n'
    done
    local out=""
    out="$(printf '%s' "${joined}" | tr ',;' '\n\n' | normalize_changed_paths)"
    [[ -n "${out}" ]] || return 1
    printf '%s\n' "${out}"
    return 0
  fi
  if [[ -n "${IMP_CHANGED_FILES:-}" ]]; then
    local out=""
    out="$(printf '%s\n' "${IMP_CHANGED_FILES}" | tr ',;' '\n\n' | normalize_changed_paths)"
    [[ -n "${out}" ]] || return 1
    printf '%s\n' "${out}"
    return 0
  fi
  if [[ "${IS_GIT_REPO}" == "1" ]]; then
    local diff_out=""
    local untracked_out=""
    if git -C "${ROOT}" rev-parse --verify HEAD >/dev/null 2>&1; then
      diff_out="$(git -C "${ROOT}" diff --no-renames --name-only HEAD 2>/dev/null)" || return 1
    else
      diff_out="$(git -C "${ROOT}" diff --no-renames --cached --name-only 2>/dev/null)" || return 1
    fi
    untracked_out="$(git -C "${ROOT}" ls-files --others --exclude-standard 2>/dev/null)" || return 1
    printf '%s\n%s\n' "${diff_out}" "${untracked_out}" | normalize_changed_paths
    return 0
  fi
  local vcs_root=""
  if vcs_root="$(find_ancestor_marker "${ROOT}" ".jj")"; then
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
      | normalize_changed_paths
    return 0
  fi
  if vcs_root="$(find_ancestor_marker "${ROOT}" "${INTERNAL_VCS_DIR}")"; then
    local manifest="${vcs_root}/${INTERNAL_VCS_DIR}/manifest"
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
    done < "${manifest}" | normalize_changed_paths
    return 0
  fi
  return 1
}

SCOPED_SCAN=0
SCOPED_CHANGED_FILES=""
SCOPED_HAS_DELETED=0
SCOPED_TOUCHED_RELEASE_YML=0
SCOPED_TOUCHED_IMP_SRC=0
SCOPED_TOUCHED_CORE_SRC=0
SCOPED_TOUCHED_SPECS=()

if [[ "${CHANGED_ONLY}" == "1" ]]; then
  if SCOPED_CHANGED_FILES="$(detect_scoped_changed_files)"; then
    SCOPED_SCAN=1
    scoped_fallback_reason=""
    while IFS= read -r cf; do
      [[ -z "${cf}" ]] && continue
      case "${cf}" in
        /*|..|../*|*/../*|*/..)
          scoped_fallback_reason="path outside root (${cf})"
          break
          ;;
        tools/verify/*|Cargo.toml|Cargo.lock|BUILD|BUILD.bazel|oss_denylist.txt|*/oss_denylist.txt)
          scoped_fallback_reason="touched ${cf}"
          break
          ;;
      esac
      for df in "${DENYLIST_FILES[@]+"${DENYLIST_FILES[@]}"}"; do
        if [[ "${df}" == "${ROOT}/${cf}" || "${df}" == "${cf}" ]]; then
          scoped_fallback_reason="touched denylist ${cf}"
          break 2
        fi
      done
      if [[ ! -e "${ROOT}/${cf}" && ! -L "${ROOT}/${cf}" ]]; then
        SCOPED_HAS_DELETED=1
      fi
      [[ "${cf}" == ".github/workflows/release.yml" ]] && SCOPED_TOUCHED_RELEASE_YML=1
      [[ "${cf}" == imp/src/* ]] && SCOPED_TOUCHED_IMP_SRC=1
      [[ "${cf}" == core/src/* ]] && SCOPED_TOUCHED_CORE_SRC=1
      if [[ "${cf}" == specs/*.md && -f "${ROOT}/${cf}" && ! -L "${ROOT}/${cf}" ]]; then
        SCOPED_TOUCHED_SPECS+=("${ROOT}/${cf}")
      fi
    done <<< "${SCOPED_CHANGED_FILES}"
    if [[ -n "${scoped_fallback_reason}" ]]; then
      SCOPED_SCAN=0
      echo "  [audit] --changed-only: ${scoped_fallback_reason}; falling back to full --fast scan"
    fi
  else
    echo "  [audit] --changed-only: no changed-file metadata available; falling back to full --fast scan"
  fi
fi

if [[ "${SCOPED_SCAN}" == "1" ]]; then
  while IFS= read -r cf; do
    [[ -z "${cf}" ]] && continue
    case "${cf}" in
      .git/*|*/.git/*|target/*|*/target/*) continue ;;
    esac
    if [[ "${MONOREPO_MODE}" == "1" ]]; then
      case "${cf}" in
        "${INTERNAL_DIR}"/*|*/"${INTERNAL_DIR}"/*|"${INTERNAL_VCS_DIR}"/*|*/"${INTERNAL_VCS_DIR}"/*) continue ;;
      esac
    fi
    printf '%s\0' "${cf}"
  done <<< "${SCOPED_CHANGED_FILES}" | LC_ALL=C sort -zu > "${TMP_LIST}"
elif [[ "${IS_GIT_REPO}" == "1" ]]; then
  git -C "${ROOT}" ls-files -z -co --exclude-standard | LC_ALL=C sort -z > "${TMP_LIST}"
elif [[ "${MONOREPO_MODE}" == "1" ]]; then
  (
    cd "${ROOT}"
    find . \
      -type d \( -path './.git' -o -path '*/.git' -o -path './target' -o -path '*/target' \
         -o -path "./${INTERNAL_DIR}" -o -path "*/${INTERNAL_DIR}" \
         -o -path "./${INTERNAL_VCS_DIR}" -o -path "*/${INTERNAL_VCS_DIR}" \) -prune \
      -o -type f -print0 | sed -z 's|^\./||' | LC_ALL=C sort -z
  ) > "${TMP_LIST}"
else
  (
    cd "${ROOT}"
    find . \
      \( -path './.git' -o -path '*/.git' -o -path './target' -o -path '*/target' \) -prune \
      -o -type f -print0 | sed -z 's|^\./||' | LC_ALL=C sort -z
  ) > "${TMP_LIST}"
fi

FAILURES=0
SCANNED_COUNT=0
SCANNABLE_FILES=0
SCANNABLE_MD_FILES=0

report_fail() {
  echo "  ✗ $1" >&2
  FAILURES=$((FAILURES + 1))
}

# In strict OSS mode (git checkout or non-monorepo export), even gitignored internal dirs must fail.
if [[ "${MONOREPO_MODE}" == "0" ]]; then
  if [[ -e "${ROOT}/${INTERNAL_DIR}" ]]; then
    report_fail "Forbidden internal directory present: ${INTERNAL_DIR}/"
  fi
  if [[ -e "${ROOT}/${INTERNAL_VCS_DIR}" ]]; then
    report_fail "Forbidden VCS state directory present: ${INTERNAL_VCS_DIR}/"
  fi
fi

while IFS= read -r -d '' rel; do
  [[ -z "${rel}" ]] && continue
  # Skip broken symlinks or deleted-but-cached paths in git mode; non-git `find -type f` already
  # yields only regular non-symlink files.
  if [[ "${IS_GIT_REPO}" == "1" || "${SCOPED_SCAN}" == "1" ]]; then
    full="${ROOT}/${rel}"
    [[ -f "${full}" && ! -L "${full}" ]] || continue
  fi

  base="${rel##*/}"
  is_monorepo_artifact=0

  if [[ "${rel}" == "${INTERNAL_DIR}/"* || "${rel}" == *"/${INTERNAL_DIR}/"* ]]; then
    is_monorepo_artifact=1
  elif [[ "${rel}" == "${INTERNAL_VCS_DIR}/"* || "${rel}" == *"/${INTERNAL_VCS_DIR}/"* ]]; then
    is_monorepo_artifact=1
  elif [[ "${base}" == "BUILD" || "${base}" == "BUILD.bazel" || "${base}" == "METADATA" || "${base}" == "OWNERS" || "${base}" == "${COPYBARA_CFG}" || "${base}" == *.blueprint ]]; then
    is_monorepo_artifact=1
  fi

  if [[ "${is_monorepo_artifact}" == "1" ]]; then
    if [[ "${MONOREPO_MODE}" == "0" ]]; then
      SCANNED_COUNT=$((SCANNED_COUNT + 1))
      report_fail "Forbidden internal/build/VCS artifact: ${rel}"
    fi
    continue
  fi

  SCANNED_COUNT=$((SCANNED_COUNT + 1))
  if [[ "${MONOREPO_MODE}" == "1" && "${rel}" == *.md ]]; then
    SCANNABLE_MD_FILES=$((SCANNABLE_MD_FILES + 1))
    printf './%s\0' "${rel}" >> "${TMP_SCAN_MD_LIST}"
  else
    SCANNABLE_FILES=$((SCANNABLE_FILES + 1))
    printf './%s\0' "${rel}" >> "${TMP_SCAN_LIST}"
  fi
done < "${TMP_LIST}"

if [[ "${SCOPED_SCAN}" == "1" ]]; then
  echo "  [audit] Scanned ${SCANNED_COUNT} changed file(s) (--changed-only)"
else
  echo "  [audit] Scanned ${SCANNED_COUNT} file(s)"
  if [[ "${SCANNED_COUNT}" -eq 0 ]]; then
    report_fail "Zero files discovered under ${ROOT}"
  fi
fi

# Content regex constructed with character-class brackets so this script never
# contains literal forbidden strings and safely audits itself.
PAT_MONOREPO_CORE='//[d]epot/|//[e]xperimental/|//[t]hird_party/'
PAT_MONOREPO_PROTO='//[p]rototypes/'
PAT_HOME='/usr/local/[g]oogle/|(^|[^A-Za-z0-9_.-])/Users/[A-Za-z0-9._-]+/|(^|[^A-Za-z0-9_.-])/home/[a-z][a-z0-9._-]*/'
PAT_DOMAIN='[A-Za-z0-9._-]+\.[c]orp\.[A-Za-z0-9._-]+|[A-Za-z0-9._-]+\.[g]oogleplex\.[A-Za-z0-9._-]+'
PAT_SECRETS='-----BEGIN ([A-Z0-9 ]+ )?PRIVATE KEY-----|(^|[^A-Za-z0-9_])(gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,}|AIza[0-9A-Za-z_-]{35}|AKIA[0-9A-Z]{16}|xox[baprs]-[0-9]{10,}-[0-9A-Za-z-]+|sk-(ant-|proj-)?[A-Za-z0-9_-]{32,})([^A-Za-z0-9_-]|$)|[Aa]uthorization:[[:space:]]*[Bb]earer[[:space:]]+[A-Za-z0-9._~+/=-]{32,}'
PAT_INTERNAL_SYMS='(^|[^A-Za-z0-9_.-])[g]oogle3(/|[^A-Za-z0-9_-]|$)|(^|[^A-Za-z0-9_./-])[b]/[0-9]{6,}([^0-9]|$)|(^|[^A-Za-z0-9_-])([s]panner|[b]eekeeper|[b]limp|[c]itc|[s]tubby|[b]orgcfg|[g]cert|[p]iper)([^A-Za-z0-9_-]|$)'
COMBINED_RE="(${PAT_MONOREPO_CORE}|${PAT_MONOREPO_PROTO}|${PAT_HOME}|${PAT_DOMAIN}|${PAT_SECRETS}|${PAT_INTERNAL_SYMS})"
COMBINED_RE_MONOREPO_MD="(${PAT_MONOREPO_CORE}|${PAT_HOME}|${PAT_DOMAIN}|${PAT_SECRETS}|${PAT_INTERNAL_SYMS})"

run_grep_scan() {
  local list_file="$1"
  local pattern="$2"
  local out=""
  local rc=0
  out="$(
    cd "${ROOT}" && xargs -0 -n 64 -P 16 sh -c '
      pattern="$1"
      shift
      rc=0
      LC_ALL=C grep -nEIH -- "$pattern" "$@" || rc=$?
      if [ "$rc" -eq 1 ]; then
        exit 0
      fi
      exit "$rc"
    ' _ "${pattern}" < "${list_file}" 2>&1
  )" || rc=$?
  if [[ "${rc}" -ne 0 ]]; then
    echo "  ✗ Content scan failed (exit ${rc}): ${out}" >&2
    FAILURES=$((FAILURES + 1))
    return 1
  elif [[ -n "${out}" ]]; then
    echo "  ✗ Forbidden path, internal domain, or secret detected:" >&2
    echo "${out}" | sed -e 's|^\./||' -e 's|^|    |' >&2
    FAILURES=$((FAILURES + 1))
    return 1
  fi
  return 0
}

CONTENT_FAILED=0
if [[ "${SCANNABLE_FILES}" -gt 0 ]]; then
  run_grep_scan "${TMP_SCAN_LIST}" "${COMBINED_RE}" || CONTENT_FAILED=1
fi
if [[ "${SCANNABLE_MD_FILES}" -gt 0 ]]; then
  run_grep_scan "${TMP_SCAN_MD_LIST}" "${COMBINED_RE_MONOREPO_MD}" || CONTENT_FAILED=1
fi
if [[ "${CONTENT_FAILED}" -eq 0 && ( "${SCANNABLE_FILES}" -gt 0 || "${SCANNABLE_MD_FILES}" -gt 0 ) ]]; then
  echo "  ✓ Zero monorepo paths, workstation home paths, internal domains, internal symbols, or secrets"
fi

run_denylist_scan() {
  local list_file="$1"
  local out=""
  local rc=0
  local failed=0
  out="$(
    cd "${ROOT}" && xargs -0 -n 64 -P 16 sh -c '
      deny_file="$1"
      shift
      rc=0
      LC_ALL=C grep -nEiIH -f "$deny_file" -- "$@" || rc=$?
      if [ "$rc" -eq 1 ]; then
        exit 0
      fi
      exit "$rc"
    ' _ "${TMP_DENY_LIST}" < "${list_file}" 2>&1
  )" || rc=$?
  if [[ "${rc}" -ne 0 ]]; then
    echo "  ✗ Denylist content scan failed (exit ${rc}): ${out}" >&2
    FAILURES=$((FAILURES + 1))
    failed=1
  elif [[ -n "${out}" ]]; then
    echo "  ✗ Forbidden denylist term detected in file content:" >&2
    echo "${out}" | sed -e 's|^\./||' -e 's|^|    |' >&2
    FAILURES=$((FAILURES + 1))
    failed=1
  fi

  local path_out=""
  local path_rc=0
  path_out="$(tr '\0' '\n' < "${list_file}" | sed 's|^\./||' | LC_ALL=C grep -Ei -f "${TMP_DENY_LIST}" 2>&1)" || path_rc=$?
  if [[ "${path_rc}" -gt 1 ]]; then
    echo "  ✗ Denylist path scan failed (exit ${path_rc}): ${path_out}" >&2
    FAILURES=$((FAILURES + 1))
    failed=1
  elif [[ -n "${path_out}" ]]; then
    echo "  ✗ Forbidden denylist term detected in file path:" >&2
    echo "${path_out}" | sed 's|^|    |' >&2
    FAILURES=$((FAILURES + 1))
    failed=1
  fi
  return "${failed}"
}

if [[ "${DENYLIST_COUNT}" -gt 0 ]]; then
  DENY_FAILED=0
  if [[ "${SCANNABLE_FILES}" -gt 0 ]]; then
    run_denylist_scan "${TMP_SCAN_LIST}" || DENY_FAILED=1
  fi
  if [[ "${SCANNABLE_MD_FILES}" -gt 0 ]]; then
    run_denylist_scan "${TMP_SCAN_MD_LIST}" || DENY_FAILED=1
  fi
  if [[ "${DENY_FAILED}" -eq 0 ]]; then
    echo "  ✓ Zero external denylist hits (${DENYLIST_COUNT} case-insensitive pattern(s), content + paths)"
  fi
fi

# G1-OSS: Scoped internal-symbol leaks across specs/**/*.md + OSS tests and release.yml path existence (pure bash).
G1_FAIL=0
PAT_SPEC_EXTRA='(^|[^A-Za-z0-9_.-])[g]oogle/|(^|[^A-Za-z0-9_./-])[c]l/[0-9]{6,}([^0-9]|$)'
if [[ -d "${ROOT}/specs" ]]; then
  while IFS= read -r -d '' spec_file; do
    rel_spec="${spec_file#${ROOT}/}"
    if spec_hits="$(grep -nEi "${PAT_SPEC_EXTRA}" "${spec_file}" || true)" && [[ -n "${spec_hits}" ]]; then
      echo "  ✗ Forbidden internal symbol/reference in ${rel_spec}:" >&2
      echo "${spec_hits}" | sed "s|^|    ${rel_spec}:|" >&2
      FAILURES=$((FAILURES + 1))
      G1_FAIL=1
    fi
  done < <(
    if [[ "${SCOPED_SCAN}" == "1" ]]; then
      if [[ "${#SCOPED_TOUCHED_SPECS[@]}" -gt 0 ]]; then
        printf '%s\0' "${SCOPED_TOUCHED_SPECS[@]}"
      fi
    else
      find "${ROOT}/specs" -type f -name '*.md' -print0 | LC_ALL=C sort -z
    fi
  )
fi

# Ratcheted legacy OSS test files that pre-date the cl/<digits> gate (0 new allowed).
PAT_TEST_CL='(^|[^A-Za-z0-9_./-])[c]l/[0-9]{6,}([^0-9]|$)'
TEST_CL_DIRS=()
for top in core imp state agent packages clients/web tools/eval tools/fuzz clients/mobile/push-relay skills; do
  [[ -d "${ROOT}/${top}" ]] && TEST_CL_DIRS+=("${ROOT}/${top}")
done
if [[ "${#TEST_CL_DIRS[@]}" -gt 0 ]]; then
  while IFS= read -r -d '' tf; do
    rel_tf="${tf#./}"
    tf="${ROOT}/${rel_tf}"
    [[ "${rel_tf}" == */dist/* ]] && continue
    case "${rel_tf}" in
      */tests/*|*_test.rs|*_tests.rs|tools/fuzz/src/*|tools/fuzz/fuzz_targets/*) ;;
      *) continue ;;
    esac
    cl_hits="$(LC_ALL=C grep -nEi "${PAT_TEST_CL}" "${tf}" || true)"
    [[ -n "${cl_hits}" ]] || continue
    hit_count="$(printf '%s\n' "${cl_hits}" | wc -l | tr -d ' ')"
    limit=0
    case "${rel_tf}" in
      tools/eval/tests/suite/loader.rs) limit=2 ;;
      packages/turn/tests/plugin_test.rs) limit=1 ;;
      clients/web/tests/mobile_topbar_forehead_test.rs) limit=17 ;;
    esac
    if [[ "${hit_count}" -gt "${limit}" ]]; then
      first_hit="$(printf '%s\n' "${cl_hits}" | head -n 1)"
      report_fail "${rel_tf}:${first_hit%%:*}: internal change ref in OSS test (${hit_count} hit(s), limit ${limit})"
      G1_FAIL=1
    fi
  done < <(
    cd "${ROOT}" && cat "${TMP_SCAN_LIST}" "${TMP_SCAN_MD_LIST}" \
      | LC_ALL=C grep -zE '^\./(core|imp|state|agent|packages|clients/web|tools/eval|tools/fuzz|clients/mobile/push-relay|skills)/' \
      | LC_ALL=C grep -zvE '/(dist|node_modules)/' \
      | LC_ALL=C grep -zE '(/tests/|_(test|tests)\.rs$|^\./tools/fuzz/(src|fuzz_targets)/)' \
      | LC_ALL=C grep -zE '\.(rs|ts|py|sh|toml|md)$' \
      | xargs -0 -r -n 128 -P 8 sh -c '
          pat="$1"; shift
          LC_ALL=C grep -lEiZ -- "$pat" "$@" || true
        ' _ "${PAT_TEST_CL}" \
      | LC_ALL=C sort -z || true
  )
fi

# Verify local repo paths and globs referenced in .github/workflows/release.yml exist on disk.
RELEASE_YML="${ROOT}/.github/workflows/release.yml"
if [[ -f "${RELEASE_YML}" && ( "${SCOPED_SCAN}" == "0" || "${SCOPED_TOUCHED_RELEASE_YML}" == "1" || "${SCOPED_HAS_DELETED}" == "1" ) ]]; then
  _rel_is_repo_path() {
    local tok="$1"
    [[ -n "${tok}" ]] || return 1
    case "${tok}" in
      -*|\$*|/*|http://*|https://*|target/*) return 1 ;;
      *\$*|*"{{"*|*"}}"*) return 1 ;;
      true|false|then|do|done|fi|else|elif|if|'!'|'('|')'|'|'|';'|'&&'|'||') return 1 ;;
    esac
    return 0
  }

  _rel_path_exists() {
    local tok="$1"
    local clean="${tok#./}"
    clean="${clean%/}"
    [[ -n "${clean}" ]] || return 0
    if [[ "${clean}" == *[\*\?\[]* ]]; then
      (
        shopt -s nullglob
        cd "${ROOT}"
        # shellcheck disable=SC2206
        local matches=( ${clean} )
        (( ${#matches[@]} > 0 ))
      )
      return $?
    fi
    [[ -e "${ROOT}/${clean}" ]]
  }

  _rel_check_cmd() {
    local ln="$1"
    local cmd="$2"
    local toks=()
    set -f
    # shellcheck disable=SC2206
    toks=( ${cmd} )
    set +f
    local n="${#toks[@]}"
    (( n > 0 )) || return 0

    local t clean_t idx=0
    # 1. Explicit ./<path> invocations.
    for t in "${toks[@]}"; do
      t="${t%\"}"
      t="${t#\"}"
      t="${t%\'}"
      t="${t#\'}"
      if [[ "${t}" == ./* ]]; then
        if _rel_is_repo_path "${t#./}" && ! _rel_path_exists "${t}"; then
          report_fail ".github/workflows/release.yml:${ln}: missing local path \`${t}\`"
          G1_FAIL=1
        fi
      fi
    done

    # 2. find <paths...> [-flags...|!|(|...]
    for (( idx = 0; idx < n; idx++ )); do
      if [[ "${toks[idx]}" == "find" ]]; then
        local j
        for (( j = idx + 1; j < n; j++ )); do
          t="${toks[j]}"
          case "${t}" in
            -*|'!'|'('|')'|'|'|';'|'&&'|'||') break ;;
          esac
          if _rel_is_repo_path "${t}" && ! _rel_path_exists "${t}"; then
            report_fail ".github/workflows/release.yml:${ln}: missing \`find\` path \`${t}\`"
            G1_FAIL=1
          fi
        done
        break
      fi
    done

    # 3. cp [flags] <src...> <dst>
    if [[ "${toks[0]}" == "cp" ]]; then
      local cp_args=()
      for (( idx = 1; idx < n; idx++ )); do
        [[ "${toks[idx]}" == -* ]] && continue
        cp_args+=("${toks[idx]}")
      done
      local cn="${#cp_args[@]}"
      for (( idx = 0; idx < cn - 1; idx++ )); do
        t="${cp_args[idx]}"
        if _rel_is_repo_path "${t}" && ! _rel_path_exists "${t}"; then
          report_fail ".github/workflows/release.yml:${ln}: missing \`cp\` source \`${t}\`"
          G1_FAIL=1
        fi
      done
    fi

    # 4. git diff ... -- <paths...>
    if (( n >= 4 )) && [[ "${toks[0]}" == "git" && "${toks[1]}" == "diff" ]]; then
      local seen_dd=0
      for (( idx = 2; idx < n; idx++ )); do
        t="${toks[idx]}"
        if [[ "${seen_dd}" == "0" ]]; then
          [[ "${t}" == "--" ]] && seen_dd=1
          continue
        fi
        case "${t}" in
          '|'|';'|'&&'|'||') break ;;
        esac
        if _rel_is_repo_path "${t}" && ! _rel_path_exists "${t}"; then
          report_fail ".github/workflows/release.yml:${ln}: missing \`git diff\` path \`${t}\`"
          G1_FAIL=1
        fi
      done
    fi

    # 5. for <var> in <globs...>; do
    if (( n >= 4 )) && [[ "${toks[0]}" == "for" && "${toks[2]}" == "in" ]]; then
      for (( idx = 3; idx < n; idx++ )); do
        t="${toks[idx]}"
        clean_t="${t%;}"
        case "${clean_t}" in
          do|done|"") break ;;
        esac
        if _rel_is_repo_path "${clean_t}" && ! _rel_path_exists "${clean_t}"; then
          report_fail ".github/workflows/release.yml:${ln}: missing/unmatched loop path \`${clean_t}\`"
          G1_FAIL=1
        fi
        [[ "${t}" == *";" ]] && break
      done
    fi
  }

  in_run=0
  run_indent=0
  in_ext_dir=0
  sub_depth=0
  sub_ext_depth=-1
  in_if_f=0
  if_f_ln=0
  if_f_has_elif=0
  if_f_cands=()
  buf=""
  buf_ln=0
  ln=0

  _rel_process_cmd() {
    local cln="$1"
    local ccmd="$2"
    if [[ "${ccmd}" == "(" ]]; then
      sub_depth=$((sub_depth + 1))
      return 0
    fi
    if [[ "${ccmd}" == ")" ]]; then
      if [[ "${sub_ext_depth}" -ge 0 && "${sub_depth}" -eq "${sub_ext_depth}" ]]; then
        in_ext_dir=0
        sub_ext_depth=-1
      fi
      if [[ "${sub_depth}" -gt 0 ]]; then
        sub_depth=$((sub_depth - 1))
      fi
      return 0
    fi
    if [[ "${in_if_f}" == "1" ]]; then
      if [[ "${ccmd}" =~ ^elif[[:space:]]+\[\[[[:space:]]+-f[[:space:]]+([^][:space:]]+)[[:space:]]+\]\] ]]; then
        if_f_has_elif=1
        local ep="${BASH_REMATCH[1]}"
        ep="${ep%\"}"; ep="${ep#\"}"; ep="${ep%\'}"; ep="${ep#\'}"
        if_f_cands+=("${ep}")
      elif [[ "${ccmd}" == fi || "${ccmd}" == fi\;* ]]; then
        if [[ "${if_f_has_elif}" == "1" && "${in_ext_dir}" == "0" ]]; then
          local any_ok=0 checked_any=0 cand
          for cand in "${if_f_cands[@]}"; do
            if _rel_is_repo_path "${cand}"; then
              checked_any=1
              if _rel_path_exists "${cand}"; then
                any_ok=1
                break
              fi
            fi
          done
          if [[ "${checked_any}" == "1" && "${any_ok}" == "0" ]]; then
            report_fail ".github/workflows/release.yml:${if_f_ln}: none of fallback paths exist: ${if_f_cands[*]}"
            G1_FAIL=1
          fi
        fi
        in_if_f=0
        if_f_has_elif=0
        if_f_cands=()
      fi
      return 0
    fi
    if [[ "${ccmd}" =~ ^if[[:space:]]+\[\[[[:space:]]+-f[[:space:]]+([^][:space:]]+)[[:space:]]+\]\] ]]; then
      in_if_f=1
      if_f_ln="${cln}"
      if_f_has_elif=0
      local fp="${BASH_REMATCH[1]}"
      fp="${fp%\"}"; fp="${fp#\"}"; fp="${fp%\'}"; fp="${fp#\'}"
      if_f_cands=("${fp}")
      return 0
    fi
    if [[ "${ccmd}" =~ ^cd[[:space:]]+([^[:space:]]+) ]]; then
      local cd_tgt="${BASH_REMATCH[1]}"
      cd_tgt="${cd_tgt%\"}"; cd_tgt="${cd_tgt#\"}"; cd_tgt="${cd_tgt%\'}"; cd_tgt="${cd_tgt#\'}"
      if [[ "${cd_tgt}" == *\$* || "${cd_tgt}" == /* ]]; then
        in_ext_dir=1
        if [[ "${sub_depth}" -gt 0 && "${sub_ext_depth}" -lt 0 ]]; then
          sub_ext_depth="${sub_depth}"
        fi
      fi
      return 0
    fi
    if [[ "${in_ext_dir}" == "0" ]]; then
      _rel_check_cmd "${cln}" "${ccmd}"
    fi
  }

  while IFS= read -r raw || [[ -n "${raw}" ]]; do
    ln=$((ln + 1))
    trimmed="${raw#"${raw%%[![:space:]]*}"}"
    indent=$(( ${#raw} - ${#trimmed} ))
    if [[ "${in_run}" == "1" ]]; then
      if [[ -n "${trimmed}" && "${indent}" -le "${run_indent}" ]]; then
        if [[ -n "${buf}" ]]; then
          _rel_process_cmd "${buf_ln}" "${buf}"
          buf=""
        fi
        in_run=0
        in_ext_dir=0
        sub_depth=0
        sub_ext_depth=-1
        in_if_f=0
      else
        [[ -z "${trimmed}" || "${trimmed}" == \#* ]] && continue
        [[ -z "${buf}" ]] && buf_ln="${ln}"
        if [[ "${trimmed}" == *\\ ]]; then
          buf+="${trimmed%\\} "
        else
          _rel_process_cmd "${buf_ln}" "${buf}${trimmed}"
          buf=""
        fi
        continue
      fi
    fi
    if [[ "${raw}" =~ ^[[:space:]]*(-\ +)?run:[[:space:]]*(.*)$ ]]; then
      rest="${BASH_REMATCH[2]}"
      rest="${rest%"${rest##*[![:space:]]}"}"
      case "${rest}" in
        '|'|'|-'|'|+'|'>'|'>-'|'>+')
          in_run=1
          run_indent="${indent}"
          in_ext_dir=0
          sub_depth=0
          sub_ext_depth=-1
          in_if_f=0
          buf=""
          ;;
        "") ;;
        *)
          in_ext_dir=0
          sub_depth=0
          sub_ext_depth=-1
          in_if_f=0
          _rel_process_cmd "${ln}" "${rest}"
          ;;
      esac
    fi
  done < "${RELEASE_YML}"
  if [[ -n "${buf}" ]]; then
    _rel_process_cmd "${buf_ln}" "${buf}"
  fi
fi

if [[ "${G1_FAIL}" -eq 0 ]]; then
  echo "  ✓ G1-OSS checks passed (specs/ & OSS test internal-symbol leaks & release.yml paths)"
fi

# Architectural invariants for `Agent = core + plugins`, thin `imp` CLI, and `core` trims.
if [[ -d "${ROOT}/imp/src" || -d "${ROOT}/core/src" ]]; then
  ARCH_FAIL=0
  ARCH_AGENT_RE='(^|[^A-Za-z0-9_])impl[^;]*[^A-Za-z0-9_](Model|NativePlugin|Plugin|Func|Source)[[:space:]]+for([^A-Za-z0-9_]|$)|\.(on|observe|source|tool)\('
  ARCH_CORE_RE='NoopModel|has_model|RecordPolicy|#\[serde\(alias|set_tap|clear_tap|as_observer|drain_observers'
  if [[ -d "${ROOT}/imp/src" && ( "${SCOPED_SCAN}" == "0" || "${SCOPED_TOUCHED_IMP_SRC}" == "1" ) ]]; then
    imp_scan_files=(imp/src/lib.rs imp/src/wiring.rs)
    if [[ -d "${ROOT}/imp/src/wiring" ]]; then
      while IFS= read -r -d '' wfile; do
        [[ "${wfile##*/}" == "tests.rs" ]] && continue
        imp_scan_files+=("${wfile#${ROOT}/}")
      done < <(find "${ROOT}/imp/src/wiring" -type f -name '*.rs' -print0 | sort -z)
    fi
    for rel_rs in "${imp_scan_files[@]}"; do
      rs_file="${ROOT}/${rel_rs}"
      [[ -f "${rs_file}" ]] || continue
      if hits="$(grep -nE "${ARCH_AGENT_RE}" <(sed 's|//.*||' "${rs_file}") || true)" && [[ -n "${hits}" ]]; then
        echo "  ✗ Architecture violation in ${rel_rs} (Agent = core + plugins):" >&2
        echo "${hits}" | sed 's/^/    /' >&2
        FAILURES=$((FAILURES + 1))
        ARCH_FAIL=1
      fi
    done
  fi
  if [[ -f "${ROOT}/imp/src/bin/imp.rs" && ( "${SCOPED_SCAN}" == "0" || "${SCOPED_TOUCHED_IMP_SRC}" == "1" ) ]]; then
    for rs_file in "${ROOT}/imp/src/bin/imp.rs"; do
      rel_rs="${rs_file#${ROOT}/}"
      if hits="$(grep -nE "${ARCH_AGENT_RE}" <(sed 's|//.*||' "${rs_file}") || true)" && [[ -n "${hits}" ]]; then
        echo "  ✗ Architecture violation in ${rel_rs} (thin imp CLI):" >&2
        echo "${hits}" | sed 's/^/    /' >&2
        FAILURES=$((FAILURES + 1))
        ARCH_FAIL=1
      fi
    done
  fi
  for trim_root in core/src; do
    [[ -d "${ROOT}/${trim_root}" ]] || continue
    [[ "${SCOPED_SCAN}" == "0" || "${SCOPED_TOUCHED_CORE_SRC}" == "1" ]] || continue
    while IFS= read -r -d '' rs_rel; do
      rel_rs="${rs_rel#./}"
      rs_file="${ROOT}/${rel_rs}"
      if hits="$(LC_ALL=C grep -nE "${ARCH_CORE_RE}" <(sed 's|//.*||' "${rs_file}") || true)" && [[ -n "${hits}" ]]; then
        echo "  ✗ Architecture violation in ${rel_rs} (${trim_root%/src} trims):" >&2
        echo "${hits}" | sed 's/^/    /' >&2
        FAILURES=$((FAILURES + 1))
        ARCH_FAIL=1
      fi
    done < <(
      cd "${ROOT}" && LC_ALL=C grep -zE "^\./${trim_root}/.*\.rs$" "${TMP_SCAN_LIST}" \
        | LC_ALL=C xargs -0 -r grep -lEZ -- "${ARCH_CORE_RE}" \
        | LC_ALL=C sort -z || true
    )
  done
  NO_NATIVE_PLUGIN_RE='(^|[^A-Za-z0-9_])(trait[[:space:]]+NativePlugin|impl([^;]*[[:space:]]+)?NativePlugin[[:space:]]+for)([^A-Za-z0-9_]|$)'
  NP_DIRS=()
  for np_root in core state agent packages imp clients/web tools/eval; do
    [[ -d "${ROOT}/${np_root}" ]] && NP_DIRS+=("${ROOT}/${np_root}")
  done
  if [[ "${#NP_DIRS[@]}" -gt 0 ]]; then
    while IFS= read -r -d '' rs_file; do
      rel_rs="${rs_file#./}"
      rs_file="${ROOT}/${rel_rs}"
      [[ "${rel_rs}" == "imp/tests/architecture_test.rs" ]] && continue
      if hits="$(LC_ALL=C grep -nE "${NO_NATIVE_PLUGIN_RE}" <(sed 's|//.*||' "${rs_file}") || true)" && [[ -n "${hits}" ]]; then
        echo "  ✗ Architecture violation in ${rel_rs} (NativePlugin deleted):" >&2
        echo "${hits}" | sed 's/^/    /' >&2
        FAILURES=$((FAILURES + 1))
        ARCH_FAIL=1
      fi
    done < <(
      cd "${ROOT}" && LC_ALL=C grep -zE '^\./(core|state|agent|packages|imp|clients/web|tools/eval)/.*\.rs$' "${TMP_SCAN_LIST}" \
        | xargs -0 -r -n 128 -P 8 sh -c '
            LC_ALL=C grep -lFZ -- "NativePlugin" "$@" || true
          ' _ \
        | LC_ALL=C sort -z || true
    )
  fi
  if [[ "${ARCH_FAIL}" -eq 0 ]]; then
    echo "  ✓ Architectural invariants passed (Agent = core + plugins, thin imp CLI, core trimmed, zero NativePlugin)"
  fi
fi

# TypeScript-only frontend invariant for clients/web/ and plugins/*/ui/.
if [[ -d "${ROOT}/clients/web" || -d "${ROOT}/agent/ui" || -d "${ROOT}/packages" ]]; then
  FE_FAIL=0
  while IFS= read -r -d '' js_rel; do
    rel_js="${js_rel#./}"
    js_file="${ROOT}/${rel_js}"
    # Node build wrapper invoked directly as `node clients/web/tools/build_ui.mjs` (not browser frontend code).
    [[ "${rel_js}" == "clients/web/tools/build_ui.mjs" ]] && continue
    if [[ "${rel_js}" == */dist/*.js ]]; then
      first_line=""
      IFS= read -r first_line < "${js_file}" || true
      if [[ "${first_line}" != "// Code generated by tsc from "* ]]; then
        report_fail "Frontend TS violation: ${rel_js} in dist/ lacks tsc generated header"
        FE_FAIL=1
      fi
      continue
    fi
    report_fail "Frontend TS violation: hand-authored JS ${rel_js} must be TypeScript (.ts)"
    FE_FAIL=1
  done < <(
    LC_ALL=C grep -zE '^\./(clients/web|agent/ui|packages/[^/]+/ui)/.*\.(js|mjs|cjs|jsx)$' "${TMP_SCAN_LIST}" \
      | LC_ALL=C sort -z || true
  )
  if [[ "${FAST_MODE}" == "0" && -x "${ROOT}/clients/web/scripts/build_frontend.sh" && -f "${ROOT}/tsconfig.json" ]]; then
    if [[ -n "${TSC_BIN:-}" ]] || command -v tsc >/dev/null 2>&1; then
      if ! "${ROOT}/clients/web/scripts/build_frontend.sh" --check --root "${ROOT}"; then
        report_fail "Frontend TS check failed (clients/web/scripts/build_frontend.sh --check)"
        FE_FAIL=1
      fi
    fi
  fi
  if [[ "${FE_FAIL}" -eq 0 ]]; then
    echo "  ✓ Frontend TypeScript invariant passed (clients/web/ & packages/*/ui/)"
  fi
fi

# Write-protection guard for clients/web/tests/invariants*.test.ts and unbypassable UI invariant gate
# for any pending diff touching clients/web/** or plugins/*/ui/** (including plugin-only and mixed diffs).
collect_audit_changed_files() {
  {
    if [[ -n "${IMP_CHANGED_FILES:-}" ]]; then
      printf '%s\n' "${IMP_CHANGED_FILES}" | tr ',;' '\n\n'
    fi
    if [[ "${IS_GIT_REPO}" == "1" ]]; then
      if git -C "${ROOT}" rev-parse --verify HEAD >/dev/null 2>&1; then
        git -C "${ROOT}" diff --no-renames --name-only HEAD 2>/dev/null || true
      else
        git -C "${ROOT}" diff --no-renames --cached --name-only 2>/dev/null || true
      fi
      git -C "${ROOT}" ls-files --others --exclude-standard 2>/dev/null || true
    elif has_ancestor_marker "${ROOT}" ".jj" && command -v jj >/dev/null 2>&1; then
      (cd "${ROOT}" && jj --no-pager diff --name-only --from 'heads(::@ & immutable())' --to @ . 2>/dev/null) || true
      (cd "${ROOT}" && jj --no-pager diff --summary --from 'heads(::@ & immutable())' --to @ clients/web/tests 2>/dev/null) \
        | sed -nE 's/^[RCDMA] (.*)\{([^{}]*) => ([^{}]*)\}(.*)$/\1\2\4\n\1\3\4/p; s/^[RCDMA] ([^{}]+)$/\1/p' || true
    fi
  } | sed -e 's|^[[:space:]]*||' -e 's|[[:space:]]*$||' -e 's|^\./||' -e '/^$/d' | LC_ALL=C sort -u
}

resolve_audit_node_bin() {
  if [[ -n "${NODE_BIN:-}" ]]; then
    if [[ -x "${NODE_BIN}" ]]; then
      printf '%s\n' "${NODE_BIN}"
      return 0
    fi
    return 1
  fi
  if command -v node >/dev/null 2>&1; then
    command -v node
    return 0
  fi
  if [[ -n "${HOME:-}" && -x "${HOME}/.linuxbrew/bin/node" ]]; then
    printf '%s\n' "${HOME}/.linuxbrew/bin/node"
    return 0
  fi
  if [[ -n "${HOME:-}" && -d "${HOME}/.linuxbrew/Cellar/node" ]]; then
    local cand=""
    local best=""
    for cand in "${HOME}"/.linuxbrew/Cellar/node/*/bin/node; do
      [[ -x "${cand}" ]] && best="${cand}"
    done
    if [[ -n "${best}" ]]; then
      printf '%s\n' "${best}"
      return 0
    fi
  fi
  return 1
}

select_ui_cdp_invariant_pattern() {
  local changed_list="$1"
  local tags=()
  local f=""
  add_tag() {
    local t="$1"
    local existing=""
    for existing in "${tags[@]+"${tags[@]}"}"; do
      [[ "${existing}" == "${t}" ]] && return 0
    done
    tags+=("${t}")
  }
  while IFS= read -r f; do
    [[ -z "${f}" ]] && continue
    case "${f}" in
      clients/web/tests/invariants_cdp.test.ts)
        add_tag "INV-SCROLL-01"; add_tag "INV-FOCUS-02"; add_tag "INV-COMPOSER-03"; add_tag "INV-FEED-04"; add_tag "INV-LAYOUT-05" ;;
      clients/web/theme/*|clients/web/dist/boot.css|clients/web/dist/theme.css)
        add_tag "INV-SCROLL-01"; add_tag "INV-LAYOUT-05" ;;
      clients/web/core/gesture*|clients/web/core/dist/gesture*)
        add_tag "INV-SCROLL-01" ;;
      clients/web/core/focus*|clients/web/core/dist/focus*|\
      clients/web/components/nav_stack*|clients/web/components/dist/nav_stack*|\
      clients/web/components/dialog*|clients/web/components/dist/dialog*|\
      clients/web/components/drawer*|clients/web/components/dist/drawer*|\
      clients/web/components/popover*|clients/web/components/dist/popover*|\
      clients/web/components/menu*|clients/web/components/dist/menu*|\
      clients/web/components/sheet*|clients/web/components/dist/sheet*|\
      clients/web/components/select*|clients/web/components/dist/select*)
        add_tag "INV-FOCUS-02" ;;
      clients/web/components/scroll*|clients/web/components/dist/scroll*|\
      clients/web/components/feed*|clients/web/components/dist/feed*)
        add_tag "INV-SCROLL-01"; add_tag "INV-FEED-04" ;;
      clients/web/components/shell*|clients/web/components/dist/shell*|\
      clients/web/components/pane*|clients/web/components/dist/pane*)
        add_tag "INV-SCROLL-01"; add_tag "INV-LAYOUT-05" ;;
      clients/web/components/omnibox*|clients/web/components/dist/omnibox*|\
      clients/web/components/composer*|clients/web/components/dist/composer*|\
      packages/workbench/ui/omnibox*|packages/workbench/ui/dist/omnibox*)
        add_tag "INV-COMPOSER-03"; add_tag "INV-FOCUS-02" ;;
      clients/web/components/message*|clients/web/components/dist/message*|\
      clients/web/components/chip*|clients/web/components/dist/chip*|\
      clients/web/components/markdown*|clients/web/components/dist/markdown*)
        add_tag "INV-FEED-04"; add_tag "INV-LAYOUT-05" ;;
      packages/workbench/ui/shell*|packages/workbench/ui/dist/shell*|\
      packages/workbench/ui/topbar*|packages/workbench/ui/dist/topbar*|\
      packages/workbench/ui/bottombar*|packages/workbench/ui/dist/bottombar*|\
      packages/workbench/ui/boot*|packages/workbench/ui/dist/boot*|\
      packages/workbench/ui/index*|packages/workbench/ui/dist/index*)
        add_tag "INV-SCROLL-01"; add_tag "INV-FOCUS-02"; add_tag "INV-LAYOUT-05" ;;
      packages/swarm/ui/feed*|packages/swarm/ui/dist/feed*|\
      packages/swarm/ui/thread*|packages/swarm/ui/dist/thread*)
        add_tag "INV-SCROLL-01"; add_tag "INV-FOCUS-02"; add_tag "INV-FEED-04"; add_tag "INV-LAYOUT-05" ;;
      packages/swarm/ui/bus*|packages/swarm/ui/dist/bus*|\
      packages/swarm/ui/channel_crud*|packages/swarm/ui/dist/channel_crud*|\
      packages/swarm/ui/channels*|packages/swarm/ui/dist/channels*)
        add_tag "INV-FOCUS-02" ;;
      packages/swarm/ui/graph*|packages/swarm/ui/dist/graph*|\
      packages/swarm/ui/tokens*|packages/swarm/ui/dist/tokens*|\
      packages/swarm/ui/message_body*|packages/swarm/ui/dist/message_body*|\
      packages/swarm/ui/message_status*|packages/swarm/ui/dist/message_status*|\
      packages/swarm/ui/reactions*|packages/swarm/ui/dist/reactions*)
        add_tag "INV-FEED-04"; add_tag "INV-LAYOUT-05" ;;
    esac
  done <<< "${changed_list}"
  if [[ "${#tags[@]}" -gt 0 ]]; then
    local IFS='|'
    printf '%s\n' "${tags[*]}"
  fi
}

if [[ "${SCOPED_SCAN}" == "1" ]]; then
  AUDIT_CHANGED_FILES="${SCOPED_CHANGED_FILES}"
  if [[ "${EXPLICIT_FILES_SET}" == "1" || -n "${IMP_CHANGED_FILES:-}" ]]; then
    # Never let --files or IMP_CHANGED_FILES mask a real VCS edit to clients/web/tests/invariants*.test.ts.
    _vcs_inv_files="$(
      EXPLICIT_FILES_SET=0 IMP_CHANGED_FILES="" detect_scoped_changed_files 2>/dev/null \
        | grep -E '^clients/web/tests/invariants[^/]*\.test\.ts$' || true
    )"
    if [[ -n "${_vcs_inv_files}" ]]; then
      AUDIT_CHANGED_FILES="$(printf '%s\n%s\n' "${AUDIT_CHANGED_FILES}" "${_vcs_inv_files}" | LC_ALL=C sort -u)"
    fi
  fi
else
  AUDIT_CHANGED_FILES="$(collect_audit_changed_files)"
fi
if [[ -n "${AUDIT_CHANGED_FILES}" ]]; then
  TOUCHED_UI_INVARIANTS=()
  HAS_UI_DIFF=0
  while IFS= read -r cf; do
    [[ -z "${cf}" ]] && continue
    if [[ "${cf}" =~ ^clients/web/tests/invariants[^/]*\.test\.ts$ ]]; then
      TOUCHED_UI_INVARIANTS+=("${cf}")
    fi
    if [[ "${cf}" == clients/web/* || "${cf}" == agent/ui/* || "${cf}" =~ ^packages/[^/]+/ui/ ]]; then
      HAS_UI_DIFF=1
    fi
  done <<< "${AUDIT_CHANGED_FILES}"

  if [[ "${#TOUCHED_UI_INVARIANTS[@]}" -gt 0 ]]; then
    INV_REASON_TRIMMED="${IMPROMPTU_UI_INVARIANT_REASON:-}"
    INV_REASON_TRIMMED="${INV_REASON_TRIMMED#"${INV_REASON_TRIMMED%%[![:space:]]*}"}"
    INV_REASON_TRIMMED="${INV_REASON_TRIMMED%"${INV_REASON_TRIMMED##*[![:space:]]}"}"
    if [[ "${IMPROMPTU_UI_INVARIANT_CHANGE:-}" == "1" && -n "${INV_REASON_TRIMMED}" ]]; then
      echo "  ⚠ UI invariant write-protection unlocked via IMPROMPTU_UI_INVARIANT_CHANGE=1 (${TOUCHED_UI_INVARIANTS[*]}): ${INV_REASON_TRIMMED}"
    elif [[ "${IMPROMPTU_UI_INVARIANT_CHANGE:-}" == "1" ]]; then
      report_fail "UI invariant write-protection: ${TOUCHED_UI_INVARIANTS[*]} touched with IMPROMPTU_UI_INVARIANT_CHANGE=1 but empty IMPROMPTU_UI_INVARIANT_REASON. Provide IMPROMPTU_UI_INVARIANT_REASON=\"<feature change or additive invariant justification>\" (always requires 1/1 review)."
    else
      report_fail "UI invariant write-protection: unapproved change to ${TOUCHED_UI_INVARIANTS[*]}. Modify clients/web/tests/invariants*.test.ts ONLY when explicitly changing the feature or appending a new invariant; re-run with IMPROMPTU_UI_INVARIANT_CHANGE=1 IMPROMPTU_UI_INVARIANT_REASON=\"<justification>\" (always requires 1/1 review)."
    fi
  fi

  if [[ "${HAS_UI_DIFF}" == "1" && "${SCOPED_SCAN}" == "1" ]]; then
    echo "  [audit] Skipping nested UI invariants/doctor (--changed-only; run doctor.sh --changed-only and clients/web/tests/invariants.test.ts)"
  elif [[ "${HAS_UI_DIFF}" == "1" ]]; then
    UI_INV_STATIC="${ROOT}/clients/web/tests/invariants.test.ts"
    UI_INV_CDP="${ROOT}/clients/web/tests/invariants_cdp.test.ts"
    UI_DOCTOR_SH="${ROOT}/tools/verify/doctor.sh"
    AUDIT_NODE_BIN=""
    if [[ -f "${UI_INV_STATIC}" || ( "${FAST_MODE}" == "0" && -f "${UI_INV_CDP}" ) ]]; then
      if ! AUDIT_NODE_BIN="$(resolve_audit_node_bin)"; then
        report_fail "UI invariant gate: node runtime not found or NODE_BIN is not executable (set NODE_BIN to run clients/web/tests/invariants.test.ts)"
      fi
    fi
    if [[ -f "${UI_INV_STATIC}" && -n "${AUDIT_NODE_BIN}" ]]; then
      if (cd "${ROOT}" && "${AUDIT_NODE_BIN}" --experimental-strip-types --no-warnings clients/web/tests/invariants.test.ts); then
        echo "  ✓ UI static invariant suite passed (clients/web/tests/invariants.test.ts)"
      else
        report_fail "UI static invariant suite failed (clients/web/tests/invariants.test.ts)"
      fi
    fi
    if [[ -x "${UI_DOCTOR_SH}" ]]; then
      DOCTOR_ENV=()
      if [[ -z "${NODE_BIN:-}" && -n "${AUDIT_NODE_BIN}" ]]; then
        DOCTOR_ENV=(env "NODE_BIN=${AUDIT_NODE_BIN}")
      fi
      if "${DOCTOR_ENV[@]+"${DOCTOR_ENV[@]}"}" "${UI_DOCTOR_SH}" --root "${ROOT}" --ui-only --skip-build-fe --strict; then
        echo "  ✓ UI doctor gate passed (tools/verify/doctor.sh --ui-only --skip-build-fe --strict)"
      else
        report_fail "UI doctor gate failed (tools/verify/doctor.sh --ui-only --skip-build-fe --strict)"
      fi
    fi
    if [[ "${FAST_MODE}" == "0" && -f "${UI_INV_CDP}" && -n "${AUDIT_NODE_BIN}" ]]; then
      CDP_INV_PATTERN="$(select_ui_cdp_invariant_pattern "${AUDIT_CHANGED_FILES}")"
      if [[ -n "${CDP_INV_PATTERN}" ]]; then
        if (cd "${ROOT}" && "${AUDIT_NODE_BIN}" --experimental-strip-types --no-warnings --test-name-pattern="${CDP_INV_PATTERN}" clients/web/tests/invariants_cdp.test.ts); then
          echo "  ✓ UI CDP invariant subtests passed (${CDP_INV_PATTERN})"
        else
          report_fail "UI CDP invariant subtests failed (${CDP_INV_PATTERN})"
        fi
      fi
    fi
  fi
fi

# Isolate shared Cargo target-dir per workspace before running OSS export or workspace Cargo tests.
if [[ "${SKIP_TESTS}" == "0" ]]; then
  CARGO_ENV_SH="${ROOT}/tools/verify/_cargo_env.sh"
  if [[ ! -f "${CARGO_ENV_SH}" && -f "${SCRIPT_DIR}/_cargo_env.sh" ]]; then
    CARGO_ENV_SH="${SCRIPT_DIR}/_cargo_env.sh"
  fi
  if [[ -f "${CARGO_ENV_SH}" ]]; then
    # shellcheck source=_cargo_env.sh
    source "${CARGO_ENV_SH}"
    scope_cargo_target_dir "${ROOT}"
  fi
fi

# Optional downstream adapter doctor in monorepo mode.
INTERNAL_DOCTOR="${ROOT}/${INTERNAL_DIR}/verifiers/doctor_${INTERNAL_DIR}.sh"
if [[ "${MONOREPO_MODE}" == "1" && -x "${INTERNAL_DOCTOR}" ]]; then
  if [[ "${FAST_MODE}" == "1" ]]; then
    echo "  [audit] Skipping downstream adapter doctor (--fast)"
  elif ! "${INTERNAL_DOCTOR}" --root "${ROOT}"; then
    FAILURES=$((FAILURES + 1))
  fi
fi

# Optional workstation verifier delegation in monorepo mode.
OSS_CHECK="${HOME:-}/.config/impromptu/verifiers/oss_export_check.sh"
if [[ "${MONOREPO_MODE}" == "1" && -n "${HOME:-}" && -x "${OSS_CHECK}" && "${FAST_MODE}" == "1" ]]; then
  echo "  [audit] Skipping ${OSS_CHECK} (--fast)"
elif [[ "${MONOREPO_MODE}" == "1" && -n "${HOME:-}" && -x "${OSS_CHECK}" ]]; then
  echo "  [audit] Delegating to ${OSS_CHECK}"
  OSS_ARGS=(--imp-dir "${ROOT}")
  OSS_ENV=()
  if [[ "${SKIP_TESTS}" == "0" && "${CHECK_ONLY}" == "0" && -f "${ROOT}/${COPYBARA_CFG}" ]]; then
    OSS_CARGO_TARGET_DIR=""
    if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
      OSS_CARGO_TARGET_DIR="${CARGO_TARGET_DIR}-oss"
    else
      OSS_POOL_NAME="pool-default-0"
      if declare -F cargo_pool_dir_name >/dev/null 2>&1; then
        OSS_POOL_NAME="$(cargo_pool_dir_name "${ROOT}")"
      fi
      OSS_CARGO_TARGET_DIR="${XDG_CACHE_HOME:-${HOME}/.cache}/impromptu_oss_cargo_target/${OSS_POOL_NAME}"
    fi
    OSS_ENV=(env "CARGO_INCREMENTAL=${CARGO_INCREMENTAL:-0}")
    if [[ -n "${OSS_CARGO_TARGET_DIR}" ]]; then
      OSS_ENV+=("CARGO_TARGET_DIR=${OSS_CARGO_TARGET_DIR}")
    fi
  fi
  if [[ ! -f "${ROOT}/${COPYBARA_CFG}" ]]; then
    if ! "${OSS_CHECK}" "${OSS_ARGS[@]}" --mode build-deps || ! "${OSS_CHECK}" "${OSS_ARGS[@]}" --mode scan-legacy; then
      FAILURES=$((FAILURES + 1))
    fi
  else
    if [[ "${SKIP_TESTS}" == "1" || "${CHECK_ONLY}" == "1" ]]; then
      OSS_ARGS+=(--skip-cargo)
    fi
    if ! "${OSS_ENV[@]+"${OSS_ENV[@]}"}" "${OSS_CHECK}" "${OSS_ARGS[@]}"; then
      FAILURES=$((FAILURES + 1))
    fi
  fi
fi

if [[ "${FAILURES}" -gt 0 ]]; then
  echo "=== [pre-push-audit] FAILED (${FAILURES} check group(s) failed) ===" >&2
  exit 1
fi

if [[ "${SKIP_TESTS}" == "1" ]]; then
  echo "  [audit] Skipping cargo tests (--skip-tests)"
elif [[ -f "${ROOT}/Cargo.toml" ]]; then
  if ! command -v cargo >/dev/null 2>&1; then
    echo "  ✗ Cargo.toml present at ${ROOT}/Cargo.toml but cargo binary not found in PATH" >&2
    exit 1
  fi
  OFFLINE_ARGS=()
  if [[ "${CARGO_OFFLINE:-0}" == "1" ]]; then
    OFFLINE_ARGS+=(--offline)
  fi
  CARGO_ARGS=(--workspace "${OFFLINE_ARGS[@]}")
  if [[ "${CHECK_ONLY}" == "1" ]]; then
    echo "  [audit] Running cargo check ${CARGO_ARGS[*]}"
    (cd "${ROOT}" && cargo check "${CARGO_ARGS[@]}")
    if [[ -f "${ROOT}/clients/mobile/rust/Cargo.toml" ]]; then
      MOBILE_RUST_TARGET="${CARGO_TARGET_DIR:-${ROOT}/target}/mobile-rust"
      echo "  [audit] Running cargo check --manifest-path clients/mobile/rust/Cargo.toml"
      (cd "${ROOT}" && cargo check "${OFFLINE_ARGS[@]}" --manifest-path clients/mobile/rust/Cargo.toml --target-dir "${MOBILE_RUST_TARGET}")
      echo "  [audit] Running cargo check --manifest-path clients/mobile/rust/Cargo.toml --features demo"
      (cd "${ROOT}" && cargo check "${OFFLINE_ARGS[@]}" --manifest-path clients/mobile/rust/Cargo.toml --target-dir "${MOBILE_RUST_TARGET}" --features demo)
    fi
    if [[ -f "${ROOT}/clients/mobile/push-relay/Cargo.toml" ]]; then
      PUSH_RELAY_TARGET="${CARGO_TARGET_DIR:-${ROOT}/target}/push-relay"
      echo "  [audit] Running cargo check --manifest-path clients/mobile/push-relay/Cargo.toml"
      (cd "${ROOT}" && cargo check "${OFFLINE_ARGS[@]}" --manifest-path clients/mobile/push-relay/Cargo.toml --target-dir "${PUSH_RELAY_TARGET}")
    fi
  else
    if [[ "${SKIP_CLIPPY}" == "0" ]] && cargo clippy --version >/dev/null 2>&1; then
      echo "  [audit] Running cargo clippy ${CARGO_ARGS[*]} --all-targets -- -D warnings"
      (cd "${ROOT}" && cargo clippy "${CARGO_ARGS[@]}" --all-targets -- -D warnings)
      if [[ -f "${ROOT}/clients/mobile/rust/Cargo.toml" ]]; then
        MOBILE_RUST_TARGET="${CARGO_TARGET_DIR:-${ROOT}/target}/mobile-rust"
        echo "  [audit] Running cargo clippy --manifest-path clients/mobile/rust/Cargo.toml --all-targets -- -D warnings"
        (cd "${ROOT}" && cargo clippy "${OFFLINE_ARGS[@]}" --manifest-path clients/mobile/rust/Cargo.toml --target-dir "${MOBILE_RUST_TARGET}" --all-targets -- -D warnings)
        echo "  [audit] Running cargo clippy --manifest-path clients/mobile/rust/Cargo.toml --features demo --all-targets -- -D warnings"
        (cd "${ROOT}" && cargo clippy "${OFFLINE_ARGS[@]}" --manifest-path clients/mobile/rust/Cargo.toml --target-dir "${MOBILE_RUST_TARGET}" --features demo --all-targets -- -D warnings)
      fi
      if [[ -f "${ROOT}/clients/mobile/push-relay/Cargo.toml" ]]; then
        PUSH_RELAY_TARGET="${CARGO_TARGET_DIR:-${ROOT}/target}/push-relay"
        echo "  [audit] Running cargo clippy --manifest-path clients/mobile/push-relay/Cargo.toml --all-targets -- -D warnings"
        (cd "${ROOT}" && cargo clippy "${OFFLINE_ARGS[@]}" --manifest-path clients/mobile/push-relay/Cargo.toml --target-dir "${PUSH_RELAY_TARGET}" --all-targets -- -D warnings)
      fi
    fi
    if [[ -f "${ROOT}/state/store/Cargo.toml" ]]; then
      echo "  [audit] Building impromptu-store (sqlite) + impromptu-swarm (store) + impromptu-rbac and running cargo test ${CARGO_ARGS[*]}"
      (
        cd "${ROOT}" \
          && cargo build "${OFFLINE_ARGS[@]}" -p impromptu_store --features sqlite --bin impromptu-store \
          && if [[ -f "${ROOT}/packages/swarm/Cargo.toml" ]]; then
               cargo build "${OFFLINE_ARGS[@]}" -p impromptu_swarm --features store --bin impromptu-swarm
             fi \
          && if [[ -f "${ROOT}/packages/services/Cargo.toml" ]]; then
               cargo build "${OFFLINE_ARGS[@]}" -p impromptu_services --bin impromptu-rbac
             fi \
          && cargo test "${CARGO_ARGS[@]}" \
          && if [[ -f "${ROOT}/packages/swarm/Cargo.toml" ]]; then
               cargo test "${OFFLINE_ARGS[@]}" -p impromptu_swarm --features store
             fi
      )
    else
      echo "  [audit] Running cargo test ${CARGO_ARGS[*]}"
      (cd "${ROOT}" && cargo test "${CARGO_ARGS[@]}")
    fi
    if [[ -f "${ROOT}/clients/mobile/rust/Cargo.toml" ]]; then
      MOBILE_RUST_TARGET="${CARGO_TARGET_DIR:-${ROOT}/target}/mobile-rust"
      MOBILE_AUDIT_TMP="$(mktemp -d "${AUDIT_TMP_BASE}/imp-audit-mobile-rust.XXXXXX")"
      echo "  [audit] Running clients/mobile/rust cargo test (default + demo) + imp-mobile-demo seed/verify-store"
      if (
        cd "${ROOT}" \
          && cargo test "${OFFLINE_ARGS[@]}" --manifest-path clients/mobile/rust/Cargo.toml --target-dir "${MOBILE_RUST_TARGET}" \
          && cargo test "${OFFLINE_ARGS[@]}" --manifest-path clients/mobile/rust/Cargo.toml --target-dir "${MOBILE_RUST_TARGET}" --features demo \
          && cargo run "${OFFLINE_ARGS[@]}" --manifest-path clients/mobile/rust/Cargo.toml --target-dir "${MOBILE_RUST_TARGET}" \
               --features demo --bin imp-mobile-demo -- seed \
               --output "${MOBILE_AUDIT_TMP}/demo.sqlite" \
               --manifest-out "${MOBILE_AUDIT_TMP}/demo.manifest.json" \
               --ui-version audit-verify >/dev/null \
          && cargo run "${OFFLINE_ARGS[@]}" --manifest-path clients/mobile/rust/Cargo.toml --target-dir "${MOBILE_RUST_TARGET}" \
               --features demo --bin imp-mobile-demo -- verify-store \
               --db "${MOBILE_AUDIT_TMP}/demo.sqlite" >/dev/null
      ); then
        rm -rf "${MOBILE_AUDIT_TMP}"
      else
        rm -rf "${MOBILE_AUDIT_TMP}"
        exit 1
      fi
    fi
    if [[ -f "${ROOT}/clients/mobile/push-relay/Cargo.toml" ]]; then
      PUSH_RELAY_TARGET="${CARGO_TARGET_DIR:-${ROOT}/target}/push-relay"
      echo "  [audit] Running clients/mobile/push-relay cargo test"
      (cd "${ROOT}" && cargo test "${OFFLINE_ARGS[@]}" --manifest-path clients/mobile/push-relay/Cargo.toml --target-dir "${PUSH_RELAY_TARGET}")
    fi
  fi
  echo "  ✓ Cargo workspace check passed"
fi

echo "=== [pre-push-audit] PASSED (${SCANNED_COUNT} file(s) scanned, 0 leaks) ==="
