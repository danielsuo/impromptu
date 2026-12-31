#!/usr/bin/env bash
# Unified OSS coverage, declarative surface-completeness, assurance, and ratchet runner.
#
# Covers:
#   1. Library code (--lib): Rust line/function/region/branch coverage via native
#      `rustc -C instrument-coverage` + `llvm-profdata` / `llvm-cov` (rustup llvm-tools).
#   2. CLI (--cli): Rust coverage on `imp/` + declarative CLI subcommand coverage.
#   3. UI (--ui): Native Node V8 `--experimental-test-coverage` LCOV across UI TS/JS.
#   4. Surface (--surface): Fast (<2s, zero-compile) CLI subcommand, UI view/block,
#      Web Component (custom-elements.json), and UI->backend RPC/Store action coverage.
#   5. Assurance (--assurance): Fuzz targets vs untrusted-input boundaries, mutation
#      scope & `cargo-mutants` kill rate, proptest/stateright, UI invariants &
#      viewport/theme/state-variant matrix, and protocol fake-harness matrix.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

# Internal RUSTC_WRAPPER mode: instrument only workspace crates (skipping build
# scripts, proc-macros, probes, and third-party dependencies) while forwarding
# through any outer compiler cache wrapper (e.g. sccache).
if [[ "${1:-}" == "--rustc-cov-wrapper" ]]; then
  shift
  rustc_bin="$1"
  shift
  outer="${IMP_COV_OUTER_RUSTC_WRAPPER:-}"
  ws_root="${IMP_COV_WS_ROOT:-}"
  mdir="${CARGO_MANIFEST_DIR:-}"
  instrument=0
  if [[ -n "${ws_root}" && -n "${mdir}" && ( "${mdir}" == "${ws_root}" || "${mdir}" == "${ws_root}/"* ) ]]; then
    instrument=1
    prev=""
    for arg in "$@"; do
      case "${arg}" in
        -vV|--version|--print|--print=*|--crate-name=build_script_build|--crate-type=proc-macro)
          instrument=0
          break
          ;;
        build_script_build)
          if [[ "${prev}" == "--crate-name" ]]; then
            instrument=0
            break
          fi
          ;;
        proc-macro)
          if [[ "${prev}" == "--crate-type" ]]; then
            instrument=0
            break
          fi
          ;;
      esac
      prev="${arg}"
    done
  fi
  if [[ "${instrument}" == "1" ]]; then
    if [[ -n "${outer}" ]]; then
      exec "${outer}" "${rustc_bin}" -C instrument-coverage "$@"
    fi
    exec "${rustc_bin}" -C instrument-coverage "$@"
  fi
  if [[ -n "${outer}" ]]; then
    exec "${outer}" "${rustc_bin}" "$@"
  fi
  exec "${rustc_bin}" "$@"
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENGINE_PY="${SCRIPT_DIR}/_coverage.py"

ROOT=""
RATCHET_PATH=""
WANT_LIB=0
WANT_CLI=0
WANT_UI=0
WANT_SURFACE=0
WANT_ASSURANCE=0
CHECK_RATCHET=0
UPDATE_RATCHET=0
FROM_DOCTOR=0
JSON_MODE=0
JSON_OUT=""
MARKDOWN_OUT=""
LLVM_COV_JSON=""
UI_LCOV=""
SAVE_ARTIFACTS_DIR=""
MUTANTS_OUTCOMES=""
DIFF_BASE=""
CHANGED_FILES=""
VERBOSE="${COVERAGE_VERBOSE:-0}"
QUERY=""

usage() {
  cat <<'EOF'
Usage: tools/verify/coverage.sh [OPTIONS]

Unified Library, CLI, UI (V8 + declarative surface/action), and assurance
(fuzz, mutants, invariants/variants) coverage runner and non-regression ratchet.

Surfaces (default when none specified: --surface --assurance):
  --lib                     Rust library crates (discovered from Cargo.toml)
  --cli                     Rust CLI crate (imp/) + CLI subcommand coverage
  --ui                      UI TS/JS code coverage (native Node V8 LCOV)
  --surface                 Fast (<2s) CLI subcommands + UI views/components/RPCs
  --assurance               Fuzz, mutants, proptest/stateright, UI & protocol variants
  --all                     Run --lib --cli --ui --surface --assurance (one Rust pass)

Ratchet & diff gates:
  --check-ratchet           Fail if any measured metric regresses past coverage_ratchet.toml
  --update-ratchet          Tighten coverage_ratchet.toml monotonically (waiver to relax)
  --diff-base <REF>         Check coverage of Rust/TS files changed vs git <REF>
  --changed-files <SPEC>    Check coverage of files (CSV or @<manifest>; optional A:/M: prefix)
  --from-doctor             Compact output; skip minimal fixture roots lacking ratchet

Inputs & outputs:
  --root <DIR>              Workspace root (default: parent of tools/verify/)
  --ratchet <PATH>          Ratchet TOML (default: <root>/tools/verify/coverage_ratchet.toml)
  --llvm-cov-json <PATH>    Reuse existing `llvm-cov export --summary-only` JSON
  --ui-lcov <PATH>          Reuse existing Node V8 LCOV file
  --mutants-outcomes <PATH> Ingest `cargo-mutants` outcomes.json for kill-rate ratchet
  --save-artifacts <DIR>    Persist generated llvm-cov.json and ui.lcov into <DIR>
  --json                    Emit JSON report to stdout
  --json-out <PATH>         Write JSON report to <PATH>
  --markdown-out <PATH>     Append Markdown scoreboard to <PATH> (e.g. GITHUB_STEP_SUMMARY)
  --query <KIND>            Print workspace-features | property-targets | ui-unit-tests
  -v, --verbose             Print per-crate rows and full uncovered item lists
  -h, --help                Show this help text

Environment:
  IMPROMPTU_COVERAGE_RATCHET_CHANGE=1
  IMPROMPTU_COVERAGE_RATCHET_REASON="[ratchet-waiver] <reason>"
                            Required together to relax any bound via --update-ratchet.
  IMP_COVERAGE_TARGET_DIR   Override dedicated Cargo target dir for instrumented builds.
  NODE_BIN                  Explicit Node.js binary (v22+ with --experimental-test-coverage).
  LLVM_PROFDATA / LLVM_COV  Explicit LLVM coverage tool paths (default: rustc sysroot).
EOF
}

require_arg() {
  if [[ "$1" -lt 2 ]]; then
    echo "  ✗ $2 requires an argument" >&2
    exit 2
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --lib) WANT_LIB=1; shift ;;
    --cli) WANT_CLI=1; shift ;;
    --ui) WANT_UI=1; shift ;;
    --surface) WANT_SURFACE=1; shift ;;
    --assurance) WANT_ASSURANCE=1; shift ;;
    --all)
      WANT_LIB=1; WANT_CLI=1; WANT_UI=1; WANT_SURFACE=1; WANT_ASSURANCE=1
      shift
      ;;
    --check-ratchet) CHECK_RATCHET=1; shift ;;
    --update-ratchet) UPDATE_RATCHET=1; shift ;;
    --from-doctor) FROM_DOCTOR=1; shift ;;
    --json) JSON_MODE=1; shift ;;
    -v|--verbose) VERBOSE=1; shift ;;
    --root) require_arg $# "$1"; ROOT="$2"; shift 2 ;;
    --ratchet) require_arg $# "$1"; RATCHET_PATH="$2"; shift 2 ;;
    --llvm-cov-json) require_arg $# "$1"; LLVM_COV_JSON="$2"; shift 2 ;;
    --ui-lcov) require_arg $# "$1"; UI_LCOV="$2"; shift 2 ;;
    --mutants-outcomes) require_arg $# "$1"; MUTANTS_OUTCOMES="$2"; shift 2 ;;
    --save-artifacts) require_arg $# "$1"; SAVE_ARTIFACTS_DIR="$2"; shift 2 ;;
    --json-out) require_arg $# "$1"; JSON_OUT="$2"; shift 2 ;;
    --markdown-out) require_arg $# "$1"; MARKDOWN_OUT="$2"; shift 2 ;;
    --diff-base) require_arg $# "$1"; DIFF_BASE="$2"; shift 2 ;;
    --changed-files) require_arg $# "$1"; CHANGED_FILES="$2"; shift 2 ;;
    --query) require_arg $# "$1"; QUERY="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *)
      echo "  ✗ Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ -z "${ROOT}" ]]; then
  ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd -P)"
else
  ROOT="$(cd "${ROOT}" && pwd -P)"
fi

PYTHON_BIN="${PYTHON3_BIN:-python3}"
if ! command -v "${PYTHON_BIN}" >/dev/null 2>&1; then
  echo "  ✗ Missing required binary in PATH: ${PYTHON_BIN}" >&2
  exit 1
fi

if [[ ! -f "${ENGINE_PY}" ]]; then
  echo "  ✗ Missing coverage engine: ${ENGINE_PY}" >&2
  exit 1
fi

# Invoke _coverage.py via stdin `-` so hermetic single-file PYTHON3_BIN test
# launchers (matching perf_ratchet.sh) work while keeping _coverage importable
# by name for ProcessPoolExecutor workers. Clear synthetic `__file__` ('<stdin>')
# so Python 3.14's default forkserver/spawn start method does not try to run it.
run_engine() {
  PYTHONPATH="${SCRIPT_DIR}${PYTHONPATH:+:${PYTHONPATH}}" \
    "${PYTHON_BIN}" - "${SCRIPT_DIR}" "$@" <<'PY'
import sys
globals().pop("__file__", None)
sys.path.insert(0, sys.argv[1])
import _coverage
sys.exit(_coverage.main(sys.argv[2:]))
PY
}

if [[ -n "${QUERY}" ]]; then
  run_engine --root "${ROOT}" --query "${QUERY}"
  exit $?
fi

if [[ "${WANT_LIB}" == "0" && "${WANT_CLI}" == "0" && "${WANT_UI}" == "0" \
   && "${WANT_SURFACE}" == "0" && "${WANT_ASSURANCE}" == "0" ]]; then
  WANT_SURFACE=1
  WANT_ASSURANCE=1
fi

log() {
  if [[ "${JSON_MODE}" == "1" ]]; then
    printf '%s\n' "$*" >&2
  elif [[ "${FROM_DOCTOR}" == "0" ]]; then
    printf '%s\n' "$*" >&2
  fi
}

resolve_llvm_tool() {
  local tool="$1"
  local env_val="$2"
  if [[ -n "${env_val}" ]]; then
    [[ -x "${env_val}" ]] && { printf '%s\n' "${env_val}"; return 0; }
    return 1
  fi
  if command -v rustc >/dev/null 2>&1; then
    local sysroot host cand
    sysroot="$(rustc --print sysroot 2>/dev/null || true)"
    host="$(rustc -vV 2>/dev/null | awk '/^host:/ {print $2}')"
    if [[ -n "${sysroot}" && -n "${host}" ]]; then
      cand="${sysroot}/lib/rustlib/${host}/bin/${tool}"
      if [[ -x "${cand}" ]]; then
        printf '%s\n' "${cand}"
        return 0
      fi
    fi
  fi
  if command -v "${tool}" >/dev/null 2>&1; then
    command -v "${tool}"
    return 0
  fi
  return 1
}

resolve_node_bin() {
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

WORK_DIR=""
IMP_COV_RT=""
RAN_RUST_COV=0
cleanup() {
  if [[ "${RAN_RUST_COV}" == "1" && -d "${ROOT}" ]]; then
    find "${ROOT}" -maxdepth 3 -path "${ROOT}/target" -prune -o \
      -type f -name 'default_*.profraw' -exec rm -f {} + 2>/dev/null || true
  fi
  if [[ -n "${WORK_DIR}" ]]; then
    rm -rf "${WORK_DIR}"
  fi
  if [[ -n "${IMP_COV_RT}" ]]; then
    rm -rf "${IMP_COV_RT}"
  fi
}
trap cleanup EXIT

ensure_work_dir() {
  if [[ -z "${WORK_DIR}" ]]; then
    local tmp_base="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
    mkdir -p "${tmp_base}"
    WORK_DIR="$(mktemp -d "${tmp_base}/imp_cov.XXXXXX")"
  fi
}

extract_executables() {
  local json_log="$1"
  local out_list="$2"
  "${PYTHON_BIN}" - "${json_log}" "${out_list}" <<'PY'
import json, os, sys
src, dst = sys.argv[1], sys.argv[2]
seen = set()
if os.path.isfile(dst):
    with open(dst, "r", encoding="utf-8") as fh:
        seen.update(ln.strip() for ln in fh if ln.strip())
with open(src, "r", encoding="utf-8", errors="replace") as fh:
    for ln in fh:
        ln = ln.strip()
        if not ln.startswith("{"):
            continue
        try:
            obj = json.loads(ln)
        except json.JSONDecodeError:
            continue
        if obj.get("reason") != "compiler-artifact":
            continue
        exe = obj.get("executable")
        if isinstance(exe, str) and exe and os.path.isfile(exe):
            seen.add(exe)
with open(dst, "w", encoding="utf-8") as fh:
    for exe in sorted(seen):
        fh.write(exe + "\n")
PY
}

run_rust_coverage() {
  ensure_work_dir
  local profdata_bin cov_bin
  if ! profdata_bin="$(resolve_llvm_tool llvm-profdata "${LLVM_PROFDATA:-}")"; then
    echo "  ✗ Missing llvm-profdata (install: rustup component add llvm-tools)" >&2
    exit 127
  fi
  if ! cov_bin="$(resolve_llvm_tool llvm-cov "${LLVM_COV:-}")"; then
    echo "  ✗ Missing llvm-cov (install: rustup component add llvm-tools)" >&2
    exit 127
  fi

  # shellcheck source=_cargo_env.sh
  source "${SCRIPT_DIR}/_cargo_env.sh"
  scope_cargo_target_dir "${ROOT}"

  local cov_target_dir
  if [[ -n "${IMP_COVERAGE_TARGET_DIR:-}" ]]; then
    cov_target_dir="${IMP_COVERAGE_TARGET_DIR}"
  elif [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
    cov_target_dir="${CARGO_TARGET_DIR}-cov"
  else
    cov_target_dir="${ROOT}/target/llvm-cov"
  fi
  mkdir -p "${cov_target_dir}"

  local wrapper_shim="${cov_target_dir}/.imp_rustc_cov_wrapper.sh"
  local wrapper_body
  printf -v wrapper_body '#!/usr/bin/env bash\nexec %q --rustc-cov-wrapper "$@"\n' "${SCRIPT_DIR}/coverage.sh"
  if [[ ! -x "${wrapper_shim}" ]] || [[ "$(cat "${wrapper_shim}")"$'\n' != "${wrapper_body}" ]]; then
    printf '%s' "${wrapper_body}" > "${wrapper_shim}"
    chmod +x "${wrapper_shim}"
  fi

  local outer_wrapper="${RUSTC_WRAPPER:-}"
  local prof_dir="${WORK_DIR}/profraw"
  local xdg_dir="${WORK_DIR}/xdg"
  local exe_list="${WORK_DIR}/executables.txt"
  local msg_log="${WORK_DIR}/cargo_msg.jsonl"
  mkdir -p "${prof_dir}" "${xdg_dir}"
  : > "${exe_list}"

  local rt_dir="${IMP_RUNTIME_DIR:-}"
  if [[ -z "${rt_dir}" ]]; then
    IMP_COV_RT="$(mktemp -d /tmp/imp_crt.XXXXXX)"
    rt_dir="${IMP_COV_RT}"
  fi

  local -a offline_flag=()
  if [[ "${CARGO_OFFLINE:-0}" == "1" ]]; then
    offline_flag=(--offline)
  fi

  local ws_feats
  ws_feats="$(run_engine --root "${ROOT}" --query workspace-features)"
  local -a feat_flag=()
  if [[ -n "${ws_feats}" ]]; then
    feat_flag=(--features "${ws_feats}")
  fi

  RAN_RUST_COV=1
  local -a cov_env=(
    env
    -u IMP_UI_ASSETS_ROOT
    "CARGO_TARGET_DIR=${cov_target_dir}"
    "CARGO_INCREMENTAL=0"
    "CARGO_PROFILE_DEV_OPT_LEVEL=${CARGO_PROFILE_DEV_OPT_LEVEL:-1}"
    # llvm-cov reads __llvm_covmap rather than DWARF; omit debuginfo by
    # default so the instrumented workspace target stays compact on CI.
    "CARGO_PROFILE_DEV_DEBUG=${CARGO_PROFILE_DEV_DEBUG:-0}"
    "CARGO_PROFILE_TEST_DEBUG=${CARGO_PROFILE_TEST_DEBUG:-0}"
    "RUST_TEST_THREADS=${RUST_TEST_THREADS:-8}"
    "RUSTC_WRAPPER=${wrapper_shim}"
    "IMP_COV_OUTER_RUSTC_WRAPPER=${outer_wrapper}"
    "IMP_COV_WS_ROOT=${ROOT}"
    "LLVM_PROFILE_FILE=${prof_dir}/imp-%p-%m.profraw"
    "XDG_STATE_HOME=${xdg_dir}"
    "IMP_RUNTIME_DIR=${rt_dir}"
  )

  local -a ui_stage_flags=(
    --lib --bins
    --test ui_test
    --test health_probes_test
    --test ui_cdp_feedback_test
    --test ui_cdp_layout_test
    --test impromptu_ui_test
    --test static_host_test
    --test shell_http2_cache_test
    --test device_auth_test
    --test tailscale_test
    --test speech2text_api_test
  )

  local test_rc=0
  (
    cd "${ROOT}" || exit 1
    local sub_rc=0
    log "  ▶ [coverage:rust] Building instrumented workspace binaries (${cov_target_dir})..."
    "${cov_env[@]}" cargo build "${offline_flag[@]}" --workspace --bins "${feat_flag[@]}" \
      --message-format=json > "${msg_log}" || exit $?
    extract_executables "${msg_log}" "${exe_list}" || exit $?

    if [[ "${WANT_LIB}" == "1" && "${WANT_CLI}" == "1" ]]; then
      log "  ▶ [coverage:rust] Compiling & running workspace tests (lib + cli)..."
      "${cov_env[@]}" cargo test "${offline_flag[@]}" --no-run --workspace \
        --exclude impromptu_ui "${feat_flag[@]}" --message-format=json > "${msg_log}" || exit $?
      extract_executables "${msg_log}" "${exe_list}" || exit $?
      "${cov_env[@]}" cargo test "${offline_flag[@]}" --no-fail-fast --workspace \
        --exclude impromptu_ui "${feat_flag[@]}" >&2 || sub_rc=$?
    elif [[ "${WANT_CLI}" == "1" ]]; then
      log "  ▶ [coverage:rust] Compiling & running CLI tests (impromptu)..."
      "${cov_env[@]}" cargo test "${offline_flag[@]}" --no-run -p impromptu \
        --message-format=json > "${msg_log}" || exit $?
      extract_executables "${msg_log}" "${exe_list}" || exit $?
      "${cov_env[@]}" cargo test "${offline_flag[@]}" --no-fail-fast -p impromptu >&2 || sub_rc=$?
    else
      log "  ▶ [coverage:rust] Compiling & running library tests (excluding impromptu)..."
      "${cov_env[@]}" cargo test "${offline_flag[@]}" --no-run --workspace \
        --exclude impromptu --exclude impromptu_ui "${feat_flag[@]}" \
        --message-format=json > "${msg_log}" || exit $?
      extract_executables "${msg_log}" "${exe_list}" || exit $?
      "${cov_env[@]}" cargo test "${offline_flag[@]}" --no-fail-fast --workspace \
        --exclude impromptu --exclude impromptu_ui "${feat_flag[@]}" >&2 || sub_rc=$?
    fi

    if [[ "${WANT_LIB}" == "1" && -f "${ROOT}/clients/web/Cargo.toml" ]]; then
      log "  ▶ [coverage:rust] Compiling & running impromptu_ui tests..."
      "${cov_env[@]}" cargo test "${offline_flag[@]}" --no-run -p impromptu_ui \
        --features bin-assets "${ui_stage_flags[@]}" --message-format=json > "${msg_log}" || exit $?
      extract_executables "${msg_log}" "${exe_list}" || exit $?
      "${cov_env[@]}" cargo test "${offline_flag[@]}" --no-fail-fast -p impromptu_ui \
        --features bin-assets "${ui_stage_flags[@]}" -- --test-threads=1 >&2 || sub_rc=$?
    fi
    exit "${sub_rc}"
  ) || test_rc=$?

  # Collect stray default_*.profraw files emitted into crate CWDs by tests that
  # spawn instrumented binaries with env_clear() (stripping LLVM_PROFILE_FILE).
  local stray_idx=0 stray_pf
  while IFS= read -r -d '' stray_pf; do
    stray_idx=$((stray_idx + 1))
    mv -f "${stray_pf}" "${prof_dir}/stray-${stray_idx}-$(basename "${stray_pf}")" 2>/dev/null || true
  done < <(find "${ROOT}" -maxdepth 3 -path "${ROOT}/target" -prune -o \
    -type f -name 'default_*.profraw' -print0 2>/dev/null)
  if (( stray_idx > 0 )); then
    log "  ℹ [coverage:rust] Swept ${stray_idx} env_clear() default_*.profraw file(s) from workspace"
  fi

  local -a prof_files=()
  while IFS= read -r -d '' pf; do
    prof_files+=("${pf}")
  done < <(find "${prof_dir}" -maxdepth 1 -type f -name '*.profraw' -size +0c -print0)

  if [[ "${#prof_files[@]}" -eq 0 ]]; then
    echo "  ✗ [coverage:rust] No non-empty .profraw files produced (test rc=${test_rc})" >&2
    exit $(( test_rc != 0 ? test_rc : 1 ))
  fi

  local profdata="${WORK_DIR}/merged.profdata"
  local prof_list="${WORK_DIR}/profraw.list"
  printf '%s\n' "${prof_files[@]}" > "${prof_list}"
  log "  ▶ [coverage:rust] Merging ${#prof_files[@]} profile file(s)..."
  # --failure-mode=all warns on and skips truncated .profraw files left by
  # crash-recovery tests that SIGKILL a child mid-exit, failing only if zero
  # profiles can be merged. Guard explicitly because callers invoke this
  # function on the LHS of `||` (which disables `set -e` in bash).
  if ! "${profdata_bin}" merge -sparse --failure-mode=all \
      -f "${prof_list}" -o "${profdata}" >&2 || [[ ! -s "${profdata}" ]]; then
    echo "  ✗ [coverage:rust] llvm-profdata merge failed (test rc=${test_rc})" >&2
    exit $(( test_rc != 0 ? test_rc : 1 ))
  fi

  if [[ -n "${SAVE_ARTIFACTS_DIR}" ]]; then
    mkdir -p "${SAVE_ARTIFACTS_DIR}"
    cp "${profdata}" "${SAVE_ARTIFACTS_DIR}/merged.profdata"
    cp "${exe_list}" "${SAVE_ARTIFACTS_DIR}/executables.txt"
  fi

  local -a obj_args=()
  local exe
  while IFS= read -r exe; do
    [[ -n "${exe}" && -f "${exe}" ]] || continue
    obj_args+=("--object=${exe}")
  done < "${exe_list}"

  if [[ "${#obj_args[@]}" -eq 0 ]]; then
    echo "  ✗ [coverage:rust] No instrumented executables collected" >&2
    exit 1
  fi

  LLVM_COV_JSON="${WORK_DIR}/llvm-cov.json"
  log "  ▶ [coverage:rust] Exporting summary JSON across ${#obj_args[@]} object(s)..."
  if ! "${cov_bin}" export --summary-only \
      --instr-profile="${profdata}" \
      --ignore-filename-regex='(/\.cargo/|/rustc/|/target/|/tests/)' \
      "${obj_args[@]}" > "${LLVM_COV_JSON}" || [[ ! -s "${LLVM_COV_JSON}" ]]; then
    echo "  ✗ [coverage:rust] llvm-cov export failed (test rc=${test_rc})" >&2
    exit $(( test_rc != 0 ? test_rc : 1 ))
  fi

  if [[ -n "${SAVE_ARTIFACTS_DIR}" ]]; then
    cp "${LLVM_COV_JSON}" "${SAVE_ARTIFACTS_DIR}/llvm-cov.json"
  fi

  if [[ "${test_rc}" -ne 0 ]]; then
    echo "  ✗ [coverage:rust] Instrumented Rust test suite exited ${test_rc}" >&2
    return "${test_rc}"
  fi
  return 0
}

run_ui_coverage() {
  ensure_work_dir
  local node_bin
  if ! node_bin="$(resolve_node_bin)"; then
    echo "  ✗ Missing Node.js runtime (set NODE_BIN or add node to PATH)" >&2
    exit 127
  fi

  local -a unit_tests=()
  while IFS= read -r tf; do
    [[ -n "${tf}" ]] && unit_tests+=("${tf}")
  done < <(run_engine --root "${ROOT}" --query ui-unit-tests)

  if [[ "${#unit_tests[@]}" -eq 0 ]]; then
    echo "  ✗ [coverage:ui] No UI unit *.test.ts files found under ${ROOT}" >&2
    exit 1
  fi

  # Wall-clock microbenchmark subtests whose millisecond budgets assume
  # uninstrumented V8 (block-counter coverage slows hot loops ~10x).
  local -a v8_perf_skips=(
    'decimates well under 4 ms p95'
    '<= 10 ms at 10k nodes'
    'indexes a 10k-node snapshot in <= 15 ms'
  )
  # Pre-existing failing UI subtest quarantine (mirrors test.sh
  # KNOWN_BROKEN_CDP_QUARANTINE; set IMP_COVERAGE_INCLUDE_QUARANTINED=1 to run).
  local -a known_broken_ui_skips=(
    'debounces revalidatingVisible on fast SSE/manual revalidations'
  )
  local -a skip_flags=()
  local pat
  if [[ "${IMP_COVERAGE_INCLUDE_PERF:-0}" != "1" ]]; then
    for pat in "${v8_perf_skips[@]}"; do
      skip_flags+=("--test-skip-pattern=${pat}")
    done
    log "  ℹ [coverage:ui] Skipping ${#v8_perf_skips[@]} uninstrumented-V8 perf-budget subtest(s) (IMP_COVERAGE_INCLUDE_PERF=1 to run)"
  fi
  if [[ "${IMP_COVERAGE_INCLUDE_QUARANTINED:-0}" != "1" && "${#known_broken_ui_skips[@]}" -gt 0 ]]; then
    for pat in "${known_broken_ui_skips[@]}"; do
      skip_flags+=("--test-skip-pattern=${pat}")
    done
    log "  ⚠ [KNOWN_BROKEN_UI_QUARANTINE] Skipping ${#known_broken_ui_skips[@]} pre-existing failing subtest(s) (packages/flywheel/ui/tests/flywheel.test.ts; IMP_COVERAGE_INCLUDE_QUARANTINED=1 to run)"
  fi

  UI_LCOV="${WORK_DIR}/ui.lcov"
  local ui_rc=0
  log "  ▶ [coverage:ui] Running ${#unit_tests[@]} Node UI unit suite(s) with V8 coverage..."
  (
    cd "${ROOT}"
    IMP_UI_ASSETS_ROOT="${ROOT}" "${node_bin}" \
      --experimental-strip-types \
      --no-warnings \
      --test \
      --test-concurrency="${IMP_UI_TEST_CONCURRENCY:-8}" \
      --experimental-test-coverage \
      "${skip_flags[@]}" \
      --test-reporter=dot --test-reporter-destination=stderr \
      --test-reporter=lcov --test-reporter-destination="${UI_LCOV}" \
      "${unit_tests[@]}"
  ) || ui_rc=$?

  if [[ -n "${SAVE_ARTIFACTS_DIR}" && -f "${UI_LCOV}" ]]; then
    mkdir -p "${SAVE_ARTIFACTS_DIR}"
    cp "${UI_LCOV}" "${SAVE_ARTIFACTS_DIR}/ui.lcov"
  fi

  if [[ ! -s "${UI_LCOV}" ]]; then
    echo "  ✗ [coverage:ui] Node V8 coverage produced empty LCOV (rc=${ui_rc})" >&2
    exit $(( ui_rc != 0 ? ui_rc : 1 ))
  fi

  if [[ "${ui_rc}" -ne 0 ]]; then
    echo "  ✗ [coverage:ui] Node UI test suite exited ${ui_rc}" >&2
    return "${ui_rc}"
  fi
  return 0
}

SUITE_RC=0
if [[ ( "${WANT_LIB}" == "1" || "${WANT_CLI}" == "1" ) && -z "${LLVM_COV_JSON}" ]]; then
  run_rust_coverage || SUITE_RC=$?
fi

if [[ "${WANT_UI}" == "1" && -z "${UI_LCOV}" ]]; then
  run_ui_coverage || SUITE_RC=$?
fi

ENGINE_ARGS=(--root "${ROOT}")
[[ -n "${RATCHET_PATH}" ]] && ENGINE_ARGS+=(--ratchet "${RATCHET_PATH}")
[[ "${WANT_LIB}" == "1" ]] && ENGINE_ARGS+=(--lib)
[[ "${WANT_CLI}" == "1" ]] && ENGINE_ARGS+=(--cli)
[[ "${WANT_UI}" == "1" ]] && ENGINE_ARGS+=(--ui)
[[ "${WANT_SURFACE}" == "1" ]] && ENGINE_ARGS+=(--surface)
[[ "${WANT_ASSURANCE}" == "1" ]] && ENGINE_ARGS+=(--assurance)
[[ -n "${LLVM_COV_JSON}" ]] && ENGINE_ARGS+=(--llvm-cov-json "${LLVM_COV_JSON}")
[[ -n "${UI_LCOV}" ]] && ENGINE_ARGS+=(--ui-lcov "${UI_LCOV}")
[[ -n "${MUTANTS_OUTCOMES}" ]] && ENGINE_ARGS+=(--mutants-outcomes "${MUTANTS_OUTCOMES}")
[[ -n "${DIFF_BASE}" ]] && ENGINE_ARGS+=(--diff-base "${DIFF_BASE}")
[[ -n "${CHANGED_FILES}" ]] && ENGINE_ARGS+=(--changed-files "${CHANGED_FILES}")
[[ "${CHECK_RATCHET}" == "1" ]] && ENGINE_ARGS+=(--check-ratchet)
if [[ "${UPDATE_RATCHET}" == "1" ]]; then
  if [[ "${SUITE_RC}" -eq 0 ]]; then
    ENGINE_ARGS+=(--update-ratchet)
  else
    echo "  ✗ [coverage] Skipping --update-ratchet because a test suite failed (rc=${SUITE_RC})" >&2
  fi
fi
[[ "${SUITE_RC}" -ne 0 ]] && ENGINE_ARGS+=(--suite-failed)
[[ "${FROM_DOCTOR}" == "1" ]] && ENGINE_ARGS+=(--from-doctor)
[[ "${JSON_MODE}" == "1" ]] && ENGINE_ARGS+=(--json)
[[ -n "${JSON_OUT}" ]] && ENGINE_ARGS+=(--json-out "${JSON_OUT}")
[[ -n "${MARKDOWN_OUT}" ]] && ENGINE_ARGS+=(--markdown-out "${MARKDOWN_OUT}")
[[ "${VERBOSE}" == "1" ]] && ENGINE_ARGS+=(--verbose)

ENGINE_RC=0
run_engine "${ENGINE_ARGS[@]}" || ENGINE_RC=$?

if [[ "${ENGINE_RC}" -ne 0 ]]; then
  exit "${ENGINE_RC}"
fi
if [[ "${SUITE_RC}" -ne 0 ]]; then
  exit "${SUITE_RC}"
fi
exit 0
