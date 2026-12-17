#!/usr/bin/env bash
# Stage 3: Boundary assertions and optional cargo-mutants verification
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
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

XDG_STATE_HOME="$(mktemp -d)"
export XDG_STATE_HOME
DIFF_FILE=""
cleanup() {
  rm -rf "${XDG_STATE_HOME}"
  if [[ -n "${DIFF_FILE}" ]]; then
    rm -f "${DIFF_FILE}"
  fi
}
trap cleanup EXIT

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
  if [[ "${#MUTANT_ARGS[@]}" -eq 0 ]] && command -v git >/dev/null 2>&1 && git -C "${ROOT}" rev-parse --verify HEAD >/dev/null 2>&1; then
    DIFF_FILE="$(mktemp)"
    git -C "${ROOT}" diff HEAD -- '*.rs' > "${DIFF_FILE}"
    if [[ -s "${DIFF_FILE}" ]]; then
      echo "  [mutants] Running cargo mutants --in-diff on uncommitted Rust changes..."
      cargo mutants "${OFFLINE_FLAG[@]}" --in-diff "${DIFF_FILE}"
    else
      echo "  [mutants] Working tree clean vs HEAD; running cargo mutants --list check..."
      cargo mutants "${OFFLINE_FLAG[@]}" --list >/dev/null
    fi
  else
    echo "  [mutants] Running cargo mutants ${MUTANT_ARGS[*]:---workspace}..."
    if [[ "${#MUTANT_ARGS[@]}" -gt 0 ]]; then
      cargo mutants "${OFFLINE_FLAG[@]}" "${MUTANT_ARGS[@]}"
    else
      cargo mutants "${OFFLINE_FLAG[@]}" --workspace
    fi
  fi
  echo "  ✓ cargo-mutants verification passed"
elif [[ "${REQUIRE_CARGO_MUTANTS:-0}" == "1" ]]; then
  echo "  ✗ cargo-mutants not installed and REQUIRE_CARGO_MUTANTS=1" >&2
  exit 1
else
  echo "  ⚠ cargo-mutants not installed; boundary assertions & workspace tests verified (install: cargo install cargo-mutants)"
fi
