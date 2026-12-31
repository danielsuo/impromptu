#!/usr/bin/env bash
# Runner for clients/web/tests/surface_crawler_cdp.test.ts (CI & CLI).
# Mirrors clients/web/tests/common.rs require_chrome_or_skip: skips cleanly when
# Node.js (v22+) or headless Chrome is absent unless IMP_REQUIRE_CDP=1.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
REQUIRE_CDP="${IMP_REQUIRE_CDP:-0}"

resolve_node() {
  if [[ -n "${NODE_BIN:-}" ]]; then
    [[ -x "${NODE_BIN}" ]] && { printf '%s\n' "${NODE_BIN}"; return 0; }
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
    local cand="" best=""
    for cand in "${HOME}"/.linuxbrew/Cellar/node/*/bin/node; do
      [[ -x "${cand}" ]] && best="${cand}"
    done
    [[ -n "${best}" ]] && { printf '%s\n' "${best}"; return 0; }
  fi
  return 1
}

resolve_chrome() {
  local explicit="${IMP_CHROME_BIN:-${CHROME_BIN:-}}"
  if [[ -n "${explicit}" ]]; then
    [[ -x "${explicit}" ]] && { printf '%s\n' "${explicit}"; return 0; }
    return 1
  fi
  local c
  for c in google-chrome google-chrome-stable chromium chromium-browser; do
    if command -v "${c}" >/dev/null 2>&1; then
      command -v "${c}"
      return 0
    fi
  done
  return 1
}

NODE_EXE=""
if ! NODE_EXE="$(resolve_node)"; then
  if [[ "${REQUIRE_CDP}" == "1" ]]; then
    echo "surface_crawler_cdp_test: Node.js binary unavailable (IMP_REQUIRE_CDP=1)" >&2
    exit 1
  fi
  echo "skipping surface_crawler_cdp_test: Node.js unavailable (set IMP_REQUIRE_CDP=1 to fail closed)" >&2
  exit 0
fi

CHROME_EXE=""
if ! CHROME_EXE="$(resolve_chrome)"; then
  if [[ "${REQUIRE_CDP}" == "1" ]]; then
    echo "surface_crawler_cdp_test: headless Chrome unavailable (IMP_REQUIRE_CDP=1)" >&2
    exit 1
  fi
  echo "skipping surface_crawler_cdp_test: headless Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)" >&2
  exit 0
fi

cd "${REPO_ROOT}"
exec env \
  IMP_CHROME_BIN="${CHROME_EXE}" \
  IMP_UI_ASSETS_ROOT="${REPO_ROOT}" \
  "${NODE_EXE}" \
  --experimental-strip-types \
  --no-warnings \
  --test \
  --test-timeout=180000 \
  "${SCRIPT_DIR}/surface_crawler_cdp.test.ts"
