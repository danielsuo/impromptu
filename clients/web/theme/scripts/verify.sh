#!/usr/bin/env bash
# Strict typecheck + WCAG/APCA/sRGB/CVD/parity/manifest + headless Chrome verification for clients/web/theme/.
set -euo pipefail

THEME_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

NODE_BIN="${NODE_BIN:-}"
if [[ -z "${NODE_BIN}" ]]; then
  if command -v node >/dev/null 2>&1; then
    NODE_BIN="$(command -v node)"
  else
    echo "error: node not found (set NODE_BIN)" >&2
    exit 1
  fi
fi

TSC_BIN="${TSC_BIN:-}"
if [[ -z "${TSC_BIN}" ]]; then
  if command -v tsc >/dev/null 2>&1; then
    TSC_BIN="$(command -v tsc)"
  else
    echo "error: tsc not found (set TSC_BIN)" >&2
    exit 1
  fi
fi

IMP_REQUIRE_CDP="${IMP_REQUIRE_CDP:-1}"
export NODE_BIN TSC_BIN IMP_REQUIRE_CDP

echo "==> [1/3] Strict TypeScript check (clients/web/theme/tsconfig.json)"
if [[ "${TSC_BIN}" == *.js ]] || head -n 1 "${TSC_BIN}" 2>/dev/null | grep -q 'node'; then
  "${NODE_BIN}" "${TSC_BIN}" -p "${THEME_DIR}/tsconfig.json" --noEmit --pretty false
else
  "${TSC_BIN}" -p "${THEME_DIR}/tsconfig.json" --noEmit --pretty false
fi

echo "==> [2/3] Deterministic sRGB/WCAG/APCA/CVD/parity/manifest suite"
"${NODE_BIN}" "${THEME_DIR}/tests/theme.test.ts"

echo "==> [3/3] Live headless Chrome CDP suite"
"${NODE_BIN}" "${THEME_DIR}/tests/theme_chrome.test.ts"
