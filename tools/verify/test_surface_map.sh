#!/usr/bin/env bash
# Runner for tools/verify/surface_map.test.ts.
# Mirrors clients/web/tests/run_surface_crawler_cdp.sh: skips cleanly only when
# Node.js or tsc is unavailable in a minimal sandbox unless REQUIRE_TSC=1.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
REQUIRE_TOOLCHAIN="${REQUIRE_TSC:-0}"

RESOLVED_NODE="${NODE_BIN:-}"
RESOLVED_TSC="${TSC_BIN:-}"

if [[ -z "${RESOLVED_NODE}" ]] && command -v node >/dev/null 2>&1; then
  RESOLVED_NODE="$(command -v node)"
fi
if [[ -z "${RESOLVED_TSC}" ]] && command -v tsc >/dev/null 2>&1; then
  RESOLVED_TSC="$(command -v tsc)"
fi

if [[ -z "${RESOLVED_NODE}" || -z "${RESOLVED_TSC}" ]]; then
  while IFS= read -r -d '' sdir; do
    name="${sdir##*/}"
    case "${name}" in
      agent|agents|clients|core|imp|packages|state|ui|eval|specs|tools|verifiers|scripts|docs|skills|target|node_modules)
        continue
        ;;
    esac
    [[ -L "${sdir}" ]] && continue
    [[ -d "${sdir}/plugins" || -f "${sdir}/verifiers/arch_ratchet.toml" ]] || continue
    helper="${sdir}/deploy/frontend_toolchain.sh"
    [[ -x "${helper}" ]] || continue
    out="$("${helper}" --root "${REPO_ROOT}" 2>/dev/null || true)"
    while IFS= read -r line; do
      line="${line%$'\r'}"
      case "${line}" in
        NODE_BIN=/*)
          [[ -z "${RESOLVED_NODE}" ]] && RESOLVED_NODE="${line#NODE_BIN=}"
          ;;
        TSC_BIN=/*)
          [[ -z "${RESOLVED_TSC}" ]] && RESOLVED_TSC="${line#TSC_BIN=}"
          ;;
      esac
    done <<< "${out}"
    if [[ -n "${RESOLVED_NODE}" && -n "${RESOLVED_TSC}" ]]; then
      break
    fi
  done < <(find "${REPO_ROOT}" -mindepth 1 -maxdepth 1 -type d ! -name '.*' -print0 | LC_ALL=C sort -z)
fi

if [[ -z "${RESOLVED_NODE}" || ! -x "${RESOLVED_NODE}" ]]; then
  if [[ "${REQUIRE_TOOLCHAIN}" == "1" ]]; then
    echo "test_surface_map.sh: Node.js unavailable (REQUIRE_TSC=1)" >&2
    exit 1
  fi
  echo "skipping surface_map_test: Node.js unavailable (set REQUIRE_TSC=1 to fail closed)" >&2
  exit 0
fi

if [[ -z "${RESOLVED_TSC}" || ! -e "${RESOLVED_TSC}" ]]; then
  if [[ "${REQUIRE_TOOLCHAIN}" == "1" ]]; then
    echo "test_surface_map.sh: tsc unavailable (REQUIRE_TSC=1)" >&2
    exit 1
  fi
  echo "skipping surface_map_test: tsc unavailable (set REQUIRE_TSC=1 to fail closed)" >&2
  exit 0
fi

export NODE_BIN="${RESOLVED_NODE}"
export TSC_BIN="${RESOLVED_TSC}"

exec "${RESOLVED_NODE}" \
  --experimental-strip-types \
  --no-warnings \
  "${SCRIPT_DIR}/surface_map.test.ts"
