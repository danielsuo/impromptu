#!/usr/bin/env bash
# Stage 1: Fast workspace clippy lint + TypeScript frontend freshness check
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
# shellcheck source=_cargo_env.sh
source "${SCRIPT_DIR}/_cargo_env.sh"
scope_cargo_target_dir "${ROOT}"

if [[ ! -f "${ROOT}/Cargo.toml" ]]; then
  echo "  ✗ Workspace Cargo.toml not found at ${ROOT}" >&2
  exit 1
fi

CARGO_ARGS=(--workspace --all-targets)
if [[ "${CARGO_OFFLINE:-0}" == "1" ]]; then
  CARGO_ARGS+=(--offline)
fi

echo "=== [Stage 1: Compile] Running cargo clippy & frontend TS check ==="
(
  cd "${ROOT}"
  cargo clippy "${CARGO_ARGS[@]}" -- -D warnings
)
echo "  ✓ cargo clippy --workspace --all-targets -- -D warnings passed"

BUILD_FE="${ROOT}/ui/scripts/build_frontend.sh"
if [[ -x "${BUILD_FE}" && -f "${ROOT}/tsconfig.json" ]]; then
  HAS_TSC=0
  if [[ -n "${TSC_BIN:-}" ]] || command -v tsc >/dev/null 2>&1; then
    HAS_TSC=1
  elif command -v npx >/dev/null 2>&1 && npx --no-install tsc --version >/dev/null 2>&1; then
    HAS_TSC=1
  fi

  if [[ "${HAS_TSC}" == "1" ]]; then
    "${BUILD_FE}" --check --root "${ROOT}"
  elif [[ "${REQUIRE_TSC:-0}" == "1" ]]; then
    echo "  ✗ TypeScript compiler (tsc) not found and REQUIRE_TSC=1" >&2
    exit 1
  else
    echo "  ⚠ tsc not found in PATH; skipping ./ui/scripts/build_frontend.sh --check (set TSC_BIN or REQUIRE_TSC=1 to enforce)"
  fi
fi

echo "  ✓ Stage 1 compile checks passed"
