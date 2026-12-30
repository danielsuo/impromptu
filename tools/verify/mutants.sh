#!/usr/bin/env bash
# Stage 3: Boundary assertions and optional cargo-mutants verification
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
# shellcheck source=_cargo_env.sh
source "${SCRIPT_DIR}/_cargo_env.sh"
scope_cargo_target_dir "${ROOT}"

echo "=== [Stage 3: Mutants & Boundary Assertions] ==="

"${SCRIPT_DIR}/doctor.sh" --strict >/dev/null
echo "  ✓ Boundary and architectural invariants verified via doctor.sh --strict"

OFFLINE_FLAG=()
if [[ "${CARGO_OFFLINE:-0}" == "1" ]]; then
  OFFLINE_FLAG=(--offline)
fi

TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
mkdir -p "${TMP_BASE}"
XDG_STATE_HOME="$(mktemp -d "${TMP_BASE}/mutants_xdg.XXXXXX")"
export XDG_STATE_HOME
DIFF_FILE=""
cleanup() {
  rm -rf "${XDG_STATE_HOME}"
  if [[ -n "${DIFF_FILE}" ]]; then
    rm -f "${DIFF_FILE}"
  fi
}
trap cleanup EXIT

strip_diff_prefix() {
  local prefix="$1"
  if [[ -z "${prefix}" ]]; then
    cat
    return 0
  fi
  DIFF_PREFIX="${prefix}" awk '
    BEGIN { p = ENVIRON["DIFF_PREFIX"]; pl = length(p); in_hunk = 0 }
    /^diff --git / {
      in_hunk = 0
      rest = substr($0, 12)
      if (substr(rest, 1, 2 + pl) == "a/" p) {
        rest = "a/" substr(rest, 3 + pl)
      }
      sep = index(rest, " b/" p)
      if (sep > 0) {
        rest = substr(rest, 1, sep) "b/" substr(rest, sep + 3 + pl)
      }
      print "diff --git " rest
      next
    }
    /^@@ / { in_hunk = 1; print; next }
    !in_hunk && substr($0, 1, 6 + pl) == "--- a/" p { print "--- a/" substr($0, 7 + pl); next }
    !in_hunk && substr($0, 1, 6 + pl) == "+++ b/" p { print "+++ b/" substr($0, 7 + pl); next }
    !in_hunk && substr($0, 1, 12 + pl) == "rename from " p { print "rename from " substr($0, 13 + pl); next }
    !in_hunk && substr($0, 1, 10 + pl) == "rename to " p { print "rename to " substr($0, 11 + pl); next }
    !in_hunk && substr($0, 1, 10 + pl) == "copy from " p { print "copy from " substr($0, 11 + pl); next }
    !in_hunk && substr($0, 1, 8 + pl) == "copy to " p { print "copy to " substr($0, 9 + pl); next }
    { print }
  '
}

# Populates $1 with a workspace-root-relative unified git diff of changed Rust files.
# Prints the detected VCS label ("git" or "jj") on stdout; returns 1 when no VCS
# workspace is detected, or 2 when a detected VCS diff command fails.
collect_rust_diff() {
  local out_file="$1"
  local probe="${ROOT}"
  while true; do
    if [[ -e "${probe}/.git" ]] && command -v git >/dev/null 2>&1 \
      && git -C "${ROOT}" rev-parse --verify HEAD >/dev/null 2>&1; then
      if ! git -C "${ROOT}" diff --relative HEAD -- '*.rs' > "${out_file}"; then
        echo "  ✗ git diff failed while collecting Rust changes" >&2
        return 2
      fi
      printf 'git\n'
      return 0
    fi
    if [[ -e "${probe}/.jj" ]] && command -v jj >/dev/null 2>&1; then
      local jj_root=""
      if jj_root="$(cd "${ROOT}" && jj --no-pager --color=never root 2>/dev/null)" && [[ -n "${jj_root}" ]]; then
        local raw_diff
        raw_diff="$(mktemp "${TMP_BASE}/mutants_raw_diff.XXXXXX")"
        if ! (cd "${ROOT}" && jj --no-pager --color=never diff --git --from 'heads(::@ & immutable())' --to @ -- 'glob:**/*.rs') > "${raw_diff}" 2>/dev/null; then
          if ! (cd "${ROOT}" && jj --no-pager --color=never diff --git -- 'glob:**/*.rs') > "${raw_diff}"; then
            rm -f "${raw_diff}"
            echo "  ✗ jj diff failed while collecting Rust changes" >&2
            return 2
          fi
        fi
        local root_real jj_root_real rel_prefix=""
        root_real="$(cd "${ROOT}" && pwd -P)"
        jj_root_real="$(cd "${jj_root}" && pwd -P)"
        if [[ "${root_real}" != "${jj_root_real}" && "${root_real}" == "${jj_root_real}/"* ]]; then
          rel_prefix="${root_real#"${jj_root_real}/"}/"
        fi
        strip_diff_prefix "${rel_prefix}" < "${raw_diff}" > "${out_file}"
        rm -f "${raw_diff}"
        printf 'jj\n'
        return 0
      fi
    fi
    [[ "${probe}" == "/" ]] && break
    probe="$(dirname "${probe}")"
  done
  return 1
}

cd "${ROOT}"
"${SCRIPT_DIR}/test.sh" >/dev/null
echo "  ✓ Full workspace & fail-closed UI test suite verified via test.sh"

RUN_MUTANTS="${RUN_CARGO_MUTANTS:-auto}"
if [[ "${RUN_MUTANTS}" == "0" || "${RUN_MUTANTS}" == "false" ]]; then
  echo "  ⚠ Skipping cargo-mutants (RUN_CARGO_MUTANTS=${RUN_MUTANTS})"
  exit 0
fi

if cargo mutants --version >/dev/null 2>&1; then
  MUTANT_ARGS=("$@")
  if [[ "${#MUTANT_ARGS[@]}" -eq 0 ]]; then
    DIFF_FILE="$(mktemp "${TMP_BASE}/mutants_diff.XXXXXX")"
    vcs_kind=""
    vcs_rc=0
    vcs_kind="$(collect_rust_diff "${DIFF_FILE}")" || vcs_rc=$?
    if [[ "${vcs_rc}" -eq 0 ]]; then
      if [[ -s "${DIFF_FILE}" ]]; then
        echo "  [mutants] Running cargo mutants --in-diff on pending ${vcs_kind} Rust changes..."
        cargo mutants "${OFFLINE_FLAG[@]}" --in-diff "${DIFF_FILE}"
      else
        echo "  [mutants] Working tree clean (${vcs_kind}); running cargo mutants --list check..."
        cargo mutants "${OFFLINE_FLAG[@]}" --list >/dev/null
      fi
    elif [[ "${vcs_rc}" -eq 1 ]]; then
      echo "  [mutants] Running cargo mutants --workspace..."
      cargo mutants "${OFFLINE_FLAG[@]}" --workspace
    else
      exit 1
    fi
  else
    echo "  [mutants] Running cargo mutants ${MUTANT_ARGS[*]}..."
    cargo mutants "${OFFLINE_FLAG[@]}" "${MUTANT_ARGS[@]}"
  fi
  echo "  ✓ cargo-mutants verification passed"
elif [[ "${REQUIRE_CARGO_MUTANTS:-0}" == "1" ]]; then
  echo "  ✗ cargo-mutants not installed and REQUIRE_CARGO_MUTANTS=1" >&2
  exit 1
else
  echo "  ⚠ cargo-mutants not installed; boundary assertions & workspace tests verified (install: cargo install cargo-mutants)"
fi
