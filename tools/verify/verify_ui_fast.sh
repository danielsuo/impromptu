#!/usr/bin/env bash
# Fast single-command UI inner-loop verifier (<45s, zero Rust compilation).
#
# Runs:
#   1. clients/web/scripts/build_frontend.sh (parallel tsc + CEM 2.1.0 + dist/ & asset_manifest.json)
#   2. Pure Node TypeScript unit tests (clients/web/tests/*.test.ts excluding *_cdp.test.ts)
#   3. tools/verify/doctor.sh --ui-only --skip-build-fe --strict (bundle budgets, token/DAG/CEM/skill hygiene)
#   4. Optional (--cdp): headless Chrome CDP smoke (zero Rust compile; exports warm IMP_BIN if present)
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

ROOT=""
SKIP_BUILD=0
RUN_CDP=0
CDP_TEST=""
IMP_BIN_ARG=""
EXPLICIT_TESTS=()

usage() {
  cat <<'EOF'
Usage: tools/verify/verify_ui_fast.sh [OPTIONS]

Fast UI inner-loop verifier (<45s, zero Rust recompile when only .ts/.css changed).

Options:
  --root <DIR>        Workspace root (default: parent of tools/verify/)
  --skip-build        Skip Step 1 (clients/web/scripts/build_frontend.sh) and run --check instead
  --test <PATH>       Run specific pure Node TS unit test file(s) (repeatable;
                      default: all pure Node clients/web/tests/*.test.ts suites)
  --cdp               Also run a headless Chrome CDP smoke suite (IMP_REQUIRE_CDP=1)
  --cdp-test <PATH>   Specific *_cdp.test.ts path relative to --root (implies --cdp;
                      default: clients/web/tests/m1a_core_cdp.test.ts)
  --imp-bin <PATH>    Warm imp binary path exported as IMP_BIN for --cdp runs
                      (fallback: $IMP_BIN, ~/.cargo/bin/imp, target/{debug,release}/imp, PATH)
  -h, --help          Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --root)
      [[ $# -ge 2 ]] || { echo "  ✗ --root requires a directory argument" >&2; exit 2; }
      ROOT="$2"
      shift 2
      ;;
    --skip-build)
      SKIP_BUILD=1
      shift
      ;;
    --test)
      [[ $# -ge 2 ]] || { echo "  ✗ --test requires a file path" >&2; exit 2; }
      EXPLICIT_TESTS+=("$2")
      shift 2
      ;;
    --cdp)
      RUN_CDP=1
      shift
      ;;
    --cdp-test)
      [[ $# -ge 2 ]] || { echo "  ✗ --cdp-test requires a file path" >&2; exit 2; }
      RUN_CDP=1
      CDP_TEST="$2"
      shift 2
      ;;
    --imp-bin)
      [[ $# -ge 2 ]] || { echo "  ✗ --imp-bin requires a binary path" >&2; exit 2; }
      IMP_BIN_ARG="$2"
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

resolve_node() {
  if [[ -n "${NODE_BIN:-}" && -x "${NODE_BIN}" ]]; then
    echo "${NODE_BIN}"
    return 0
  fi
  if command -v node >/dev/null 2>&1; then
    command -v node
    return 0
  fi
  if [[ -x "${HOME}/.linuxbrew/bin/node" ]]; then
    echo "${HOME}/.linuxbrew/bin/node"
    return 0
  fi
  return 1
}

if ! NODE_CMD="$(resolve_node)"; then
  echo "  ✗ Missing Node.js runtime (set NODE_BIN or add node to PATH)" >&2
  exit 127
fi
export NODE_BIN="${NODE_CMD}"

resolve_warm_imp_bin() {
  if [[ -n "${IMP_BIN_ARG}" ]]; then
    if [[ ! -x "${IMP_BIN_ARG}" ]]; then
      echo "  ✗ --imp-bin is not executable: ${IMP_BIN_ARG}" >&2
      return 1
    fi
    echo "${IMP_BIN_ARG}"
    return 0
  fi
  for cand in \
    "${IMP_BIN:-}" \
    "${HOME}/.cargo/bin/imp" \
    "${ROOT}/target/debug/imp" \
    "${ROOT}/target/release/imp"; do
    if [[ -n "${cand}" && -x "${cand}" ]]; then
      echo "${cand}"
      return 0
    fi
  done
  if command -v imp >/dev/null 2>&1; then
    command -v imp
    return 0
  fi
  return 1
}

T_START="$(python3 -c 'import time; print(f"{time.monotonic():.3f}")')"
elapsed_since() {
  python3 -c "import time; print(f'{time.monotonic() - float(\"$1\"):.2f}')"
}

echo "=== [verify_ui_fast] Impromptu fast UI inner loop (zero Rust compile) ==="

# Step 1: Parallel TypeScript compile + CEM 2.1.0 + dist/ & asset_manifest.json pack
T1="$(python3 -c 'import time; print(f"{time.monotonic():.3f}")')"
if [[ "${SKIP_BUILD}" == "1" ]]; then
  echo "[1/3] Checking clients/web/dist/ freshness (build_frontend.sh --check)..."
  "${ROOT}/clients/web/scripts/build_frontend.sh" --check --root "${ROOT}"
else
  echo "[1/3] Building frontend (clients/web/scripts/build_frontend.sh)..."
  "${ROOT}/clients/web/scripts/build_frontend.sh" --root "${ROOT}"
fi
echo "  ✓ Step 1 done in $(elapsed_since "${T1}")s"

# Step 2: Pure Node TypeScript unit tests (no Rust, no browser, no nested 7x full-repo doctor.sh mirrors)
T2="$(python3 -c 'import time; print(f"{time.monotonic():.3f}")')"
UNIT_TESTS=()
if [[ ${#EXPLICIT_TESTS[@]} -gt 0 ]]; then
  for tf in "${EXPLICIT_TESTS[@]}"; do
    if [[ "${tf}" != /* ]]; then
      tf="${ROOT}/${tf}"
    fi
    if [[ ! -f "${tf}" ]]; then
      echo "  ✗ --test file not found: ${tf}" >&2
      exit 1
    fi
    UNIT_TESTS+=("${tf}")
  done
else
  while IFS= read -r -d '' f; do
    case "$(basename "$f")" in
      *_cdp.test.ts|core_runtime.test.ts|m4e_cem_and_gate.test.ts|w6_motion_120hz.test.ts)
        continue
        ;;
    esac
    UNIT_TESTS+=("$f")
  done < <(find "${ROOT}/clients/web/tests" -maxdepth 1 -type f -name '*.test.ts' -print0 | LC_ALL=C sort -z)
fi
if [[ ${#UNIT_TESTS[@]} -eq 0 ]]; then
  echo "  ✗ No pure TypeScript unit tests found under ${ROOT}/clients/web/tests" >&2
  exit 1
fi
echo "[2/3] Running ${#UNIT_TESTS[@]} pure Node TypeScript unit test suite(s)..."
"${NODE_CMD}" --experimental-strip-types --no-warnings --test --test-reporter=dot "${UNIT_TESTS[@]}"
echo "  ✓ Step 2 done in $(elapsed_since "${T2}")s"

# Step 3: UI-only strict doctor hygiene (bundle budgets, token/DAG/CEM/skill sync)
T3="$(python3 -c 'import time; print(f"{time.monotonic():.3f}")')"
echo "[3/3] Running UI-only strict doctor checks (doctor.sh --ui-only --skip-build-fe --strict)..."
"${ROOT}/tools/verify/doctor.sh" --root "${ROOT}" --ui-only --skip-build-fe --strict
echo "  ✓ Step 3 done in $(elapsed_since "${T3}")s"

# Step 4 (optional): Headless Chrome CDP smoke with warm IMP_BIN (zero Rust compile)
if [[ "${RUN_CDP}" == "1" ]]; then
  T4="$(python3 -c 'import time; print(f"{time.monotonic():.3f}")')"
  if WARM_IMP="$(resolve_warm_imp_bin)"; then
    export IMP_BIN="${WARM_IMP}"
    echo "  • Warm IMP_BIN=${IMP_BIN}"
  elif [[ -n "${IMP_BIN_ARG}" ]]; then
    exit 1
  fi
  TARGET_CDP="${CDP_TEST:-ui/tests/m1a_core_cdp.test.ts}"
  if [[ "${TARGET_CDP}" != /* ]]; then
    TARGET_CDP="${ROOT}/${TARGET_CDP}"
  fi
  if [[ ! -f "${TARGET_CDP}" ]]; then
    echo "  ✗ CDP test file not found: ${TARGET_CDP}" >&2
    exit 1
  fi
  echo "[4/4] Running headless Chrome CDP smoke (${TARGET_CDP})..."
  IMP_REQUIRE_CDP=1 "${NODE_CMD}" --experimental-strip-types --no-warnings --test "${TARGET_CDP}"
  echo "  ✓ Step 4 (CDP) done in $(elapsed_since "${T4}")s"
fi

echo "=== [verify_ui_fast] PASS in $(elapsed_since "${T_START}")s ==="
