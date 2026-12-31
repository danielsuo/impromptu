#!/usr/bin/env bash
# Compile and typecheck the OSS Zone A mobile companion shell (clients/mobile/src/) into clients/mobile/dist/.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
OUT_DIR=""
CHECK_ONLY=0
NO_CHECK=0

usage() {
  cat <<'EOF'
Usage: clients/mobile/scripts/build.sh [--check] [--no-check] [--root <DIR>] [--out <DIR>]

Typecheck clients/mobile/src/ with strict clients/mobile/tsconfig.json against @imp/{theme,core,components}
and emit (or verify) generated ES2022 modules and stylesheets under clients/mobile/dist/.

In --check mode, strict typechecking always runs; when the output directory exists,
every generated file is also verified byte-for-byte with zero orphaned files.

Env overrides:
  TSC_BIN   Path to tsc executable or tsc script
  NODE_BIN  Optional Node.js binary used to execute TSC_BIN

When node or tsc is still unresolved, optional downstream stack layers under
<DIR> may provide <stack>/deploy/frontend_toolchain.sh (--root <DIR>) printing
NODE_BIN=<path> and/or TSC_BIN=<path> lines (explicit overrides always win).
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --check)
      CHECK_ONLY=1
      shift
      ;;
    --no-check)
      NO_CHECK=1
      shift
      ;;
    --root)
      [[ $# -ge 2 ]] || { echo "  ✗ --root requires a directory argument" >&2; exit 2; }
      ROOT="$(cd "$2" && pwd)"
      shift 2
      ;;
    --out)
      [[ $# -ge 2 ]] || { echo "  ✗ --out requires a directory argument" >&2; exit 2; }
      OUT_DIR="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ -z "${OUT_DIR}" ]]; then
  OUT_DIR="${ROOT}/clients/mobile/dist"
fi

prepend_path_dir() {
  local dir="$1"
  [[ -n "${dir}" ]] || return 0
  local cleaned="" entry=""
  local -a parts=()
  if [[ -n "${PATH:-}" ]]; then
    IFS=':' read -r -a parts <<< "${PATH}"
    for entry in ${parts[@]+"${parts[@]}"}; do
      [[ -z "${entry}" || "${entry}" == "${dir}" ]] && continue
      cleaned+="${cleaned:+:}${entry}"
    done
  fi
  export PATH="${dir}${cleaned:+:${cleaned}}"
}

resolve_abs_path() {
  local target="$1"
  local dir
  dir="$(cd "$(dirname -- "${target}")" 2>/dev/null && pwd)" || return 1
  printf '%s/%s\n' "${dir%/}" "$(basename -- "${target}")"
}

is_node_script() {
  local path="$1"
  case "${path}" in
    *.js|*.mjs|*.cjs) return 0 ;;
  esac
  local first_line=""
  first_line="$(LC_ALL=C head -c 256 -- "${path}" 2>/dev/null | LC_ALL=C tr '\0' ' ' | LC_ALL=C head -n 1 | LC_ALL=C tr -d '\r')" || true
  [[ "${first_line}" =~ ^#![[:space:]]*([^[:space:]]*/)?node([[:space:]]|$) ]] \
    || [[ "${first_line}" =~ ^#![[:space:]]*([^[:space:]]*/)?env[[:space:]]+(.+[[:space:]]+)?node([[:space:]]|$) ]]
}

RESOLVED_NODE=""
TSC_CMD=()
STACK_NODE_BIN=""
STACK_NODE_SRC=""
STACK_TSC_BIN=""
STACK_TSC_SRC=""

# Mirrors clients/web/scripts/build_frontend.sh and discover_stack_dirs in
# packages/services/src/contracts/arch.rs (output strictly parsed, never sourced).
discover_stack_toolchain() {
  local need_node="$1" need_tsc="$2"
  STACK_NODE_BIN=""
  STACK_NODE_SRC=""
  STACK_TSC_BIN=""
  STACK_TSC_SRC=""
  local sdir="" name="" helper="" rel_helper="" out="" line="" key="" val="" rc=0
  while IFS= read -r -d '' sdir; do
    name="${sdir##*/}"
    case "${name}" in
      agent|agents|clients|core|imp|packages|state|ui|eval|mobile|specs|tools|verifiers|scripts|docs|skills|target|node_modules)
        continue
        ;;
    esac
    [[ ! -L "${sdir}" ]] || continue
    [[ -d "${sdir}/plugins" || -f "${sdir}/verifiers/arch_ratchet.toml" ]] || continue
    [[ -d "${sdir}/deploy" && ! -L "${sdir}/deploy" ]] || continue
    helper="${sdir}/deploy/frontend_toolchain.sh"
    [[ -f "${helper}" && ! -L "${helper}" ]] || continue
    rel_helper="${name}/deploy/frontend_toolchain.sh"
    if [[ ! -r "${helper}" ]]; then
      echo "  ✗ stack toolchain helper '${rel_helper}' is not readable" >&2
      return 127
    fi
    rc=0
    out="$("${BASH:-bash}" "${helper}" --root "${ROOT}")" || rc=$?
    if [[ "${rc}" -ne 0 ]]; then
      echo "  ✗ stack toolchain helper '${rel_helper}' failed (exit ${rc})" >&2
      return 127
    fi
    if [[ -n "${out}" ]]; then
      while IFS= read -r line || [[ -n "${line}" ]]; do
        line="${line%$'\r'}"
        [[ -z "${line}" ]] && continue
        case "${line}" in
          NODE_BIN=*|TSC_BIN=*)
            key="${line%%=*}"
            val="${line#*=}"
            if [[ -z "${val}" || "${val}" != /* ]]; then
              echo "  ✗ stack toolchain helper '${rel_helper}' emitted invalid ${key}='${val}' (expected absolute path)" >&2
              return 127
            fi
            if [[ "${key}" == "NODE_BIN" && -z "${STACK_NODE_BIN}" ]]; then
              STACK_NODE_BIN="${val}"
              STACK_NODE_SRC="${rel_helper}"
            elif [[ "${key}" == "TSC_BIN" && -z "${STACK_TSC_BIN}" ]]; then
              STACK_TSC_BIN="${val}"
              STACK_TSC_SRC="${rel_helper}"
            fi
            ;;
          *)
            echo "  ✗ stack toolchain helper '${rel_helper}' emitted unexpected line: ${line}" >&2
            return 127
            ;;
        esac
      done <<< "${out}"
    fi
    if [[ ( "${need_node}" == "0" || -n "${STACK_NODE_BIN}" ) \
       && ( "${need_tsc}" == "0" || -n "${STACK_TSC_BIN}" ) ]]; then
      break
    fi
  done < <(find "${ROOT}" -mindepth 1 -maxdepth 1 -type d ! -name '.*' -print0 | LC_ALL=C sort -z)
}

set_tsc_cmd() {
  local label="$1"
  local bin="$2"
  shift 2
  if is_node_script "${bin}"; then
    if [[ -z "${RESOLVED_NODE}" ]]; then
      echo "  ✗ Missing Node.js runtime required to run '${bin}' (set NODE_BIN to an executable node binary or add node to PATH)" >&2
      return 127
    fi
    TSC_CMD=("${RESOLVED_NODE}" "${bin}" "$@")
  elif [[ -x "${bin}" ]]; then
    TSC_CMD=("${bin}" "$@")
  else
    echo "  ✗ ${label}='${bin}' is not executable (chmod +x it or point TSC_BIN at a tsc JS script with NODE_BIN)" >&2
    return 127
  fi
}

resolve_ts_toolchain() {
  local node_cand="" tsc_path="" tsc_label="" need_node=0 need_tsc=0
  if [[ -n "${NODE_BIN:-}" ]]; then
    if [[ "${NODE_BIN}" == */* ]]; then
      node_cand="${NODE_BIN}"
    else
      node_cand="$(command -v -- "${NODE_BIN}" 2>/dev/null || true)"
    fi
    if [[ -z "${node_cand}" || ! -f "${node_cand}" || ! -x "${node_cand}" ]]; then
      echo "  ✗ explicit NODE_BIN='${NODE_BIN}' is missing or not executable" >&2
      return 127
    fi
    RESOLVED_NODE="$(resolve_abs_path "${node_cand}")"
  elif node_cand="$(command -v node 2>/dev/null)" && [[ -f "${node_cand}" && -x "${node_cand}" ]]; then
    RESOLVED_NODE="$(resolve_abs_path "${node_cand}")"
  elif [[ -n "${TSC_BIN:-}" && "${TSC_BIN}" == */* ]]; then
    node_cand="$(dirname -- "${TSC_BIN}")/node"
    if [[ -f "${node_cand}" && -x "${node_cand}" ]]; then
      RESOLVED_NODE="$(resolve_abs_path "${node_cand}")"
    fi
  fi

  if [[ -n "${RESOLVED_NODE}" ]]; then
    prepend_path_dir "$(dirname -- "${RESOLVED_NODE}")"
    export NODE_BIN="${RESOLVED_NODE}"
  fi

  if [[ -n "${TSC_BIN:-}" ]]; then
    if [[ "${TSC_BIN}" == */* ]]; then
      tsc_path="${TSC_BIN}"
    else
      tsc_path="$(command -v -- "${TSC_BIN}" 2>/dev/null || true)"
    fi
    if [[ -z "${tsc_path}" || ! -f "${tsc_path}" ]]; then
      echo "  ✗ explicit TSC_BIN='${TSC_BIN}' is missing or not a file" >&2
      return 127
    fi
    tsc_label="explicit TSC_BIN"
  elif tsc_path="$(command -v tsc 2>/dev/null)" && [[ -f "${tsc_path}" ]]; then
    tsc_label="TSC_BIN"
  else
    tsc_path=""
  fi

  [[ -z "${RESOLVED_NODE}" ]] && need_node=1
  [[ -z "${tsc_path}" ]] && need_tsc=1
  if [[ "${need_node}" == "1" || "${need_tsc}" == "1" ]]; then
    discover_stack_toolchain "${need_node}" "${need_tsc}" || return "$?"
    if [[ -z "${RESOLVED_NODE}" && -n "${STACK_NODE_BIN}" ]]; then
      if [[ ! -f "${STACK_NODE_BIN}" || ! -x "${STACK_NODE_BIN}" ]]; then
        echo "  ✗ stack toolchain helper '${STACK_NODE_SRC}' returned invalid NODE_BIN='${STACK_NODE_BIN}'" >&2
        return 127
      fi
      RESOLVED_NODE="$(resolve_abs_path "${STACK_NODE_BIN}")"
      prepend_path_dir "$(dirname -- "${RESOLVED_NODE}")"
      export NODE_BIN="${RESOLVED_NODE}"
    fi
    if [[ -z "${tsc_path}" && -n "${STACK_TSC_BIN}" ]]; then
      if [[ ! -f "${STACK_TSC_BIN}" ]]; then
        echo "  ✗ stack toolchain helper '${STACK_TSC_SRC}' returned missing TSC_BIN='${STACK_TSC_BIN}'" >&2
        return 127
      fi
      tsc_path="${STACK_TSC_BIN}"
      tsc_label="stack toolchain helper '${STACK_TSC_SRC}' TSC_BIN"
    elif [[ -z "${tsc_path}" ]] && tsc_path="$(command -v tsc 2>/dev/null)" && [[ -f "${tsc_path}" ]]; then
      tsc_label="TSC_BIN"
    elif [[ -z "${tsc_label}" ]]; then
      tsc_path=""
    fi
  fi

  if [[ -n "${tsc_path}" ]]; then
    set_tsc_cmd "${tsc_label}" "${tsc_path}" || return "$?"
  elif tsc_path="$(command -v npx 2>/dev/null)" && [[ -f "${tsc_path}" ]]; then
    set_tsc_cmd "npx" "${tsc_path}" --no-install tsc || return "$?"
  else
    echo '  ✗ Missing TypeScript compiler (tsc in PATH or TSC_BIN; also set NODE_BIN if node is not in PATH)' >&2
    return 127
  fi
}

TSCONFIG="${ROOT}/clients/mobile/tsconfig.json"
SRC_DIR="${ROOT}/clients/mobile/src"
if [[ ! -f "${TSCONFIG}" ]]; then
  echo "  ✗ Missing ${TSCONFIG}" >&2
  exit 1
fi
if [[ ! -d "${SRC_DIR}" ]]; then
  echo "  ✗ Missing ${SRC_DIR}" >&2
  exit 1
fi

resolve_ts_toolchain || exit "$?"

TMP_OUT="$(mktemp -d)"
trap 'rm -rf "${TMP_OUT}"' EXIT

TSC_ARGS=(-p "${TSCONFIG}" --noEmit false --outDir "${TMP_OUT}/emit" --rootDir "${ROOT}")
if [[ "${NO_CHECK}" == "1" ]]; then
  TSC_ARGS+=(--noCheck)
fi
"${TSC_CMD[@]}" "${TSC_ARGS[@]}"

TS_SOURCES=()
while IFS= read -r -d '' f; do
  TS_SOURCES+=("${f#"${SRC_DIR}/"}")
done < <(find "${SRC_DIR}" -type f -name '*.ts' ! -name '*.d.ts' -print0 | LC_ALL=C sort -z)

if [[ "${#TS_SOURCES[@]}" -eq 0 ]]; then
  echo "  ✗ No TypeScript sources found under ${SRC_DIR}" >&2
  exit 1
fi

CSS_SOURCES=()
while IFS= read -r -d '' f; do
  CSS_SOURCES+=("${f#"${SRC_DIR}/"}")
done < <(find "${SRC_DIR}" -type f -name '*.css' -print0 | LC_ALL=C sort -z)

STAGE_DIR="${TMP_OUT}/stage"
mkdir -p "${STAGE_DIR}"
EXPECTED_RELS=()

for rel_ts in "${TS_SOURCES[@]}"; do
  rel_js="${rel_ts%.ts}.js"
  compiled="${TMP_OUT}/emit/clients/mobile/src/${rel_js}"
  if [[ ! -f "${compiled}" ]]; then
    echo "  ✗ Missing compiled output for clients/mobile/src/${rel_ts}" >&2
    exit 1
  fi
  staged="${STAGE_DIR}/${rel_js}"
  mkdir -p "$(dirname "${staged}")"
  {
    printf '// Code generated by tsc from clients/mobile/src/%s. DO NOT EDIT.\n' "${rel_ts}"
    printf '// @generated\n'
    sed -E \
      -e "s#(from '(\./|\.\./)+[a-zA-Z0-9_/-]+)';#\1.js';#g" \
      -e "s#^(import '(\./|\.\./)+[a-zA-Z0-9_/-]+)';#\1.js';#g" \
      -e "s#(from '@imp/(theme|core|components)/[a-zA-Z0-9_/-]+)';#\1.js';#g" \
      -e "s#^(import '@imp/(theme|core|components)/[a-zA-Z0-9_/-]+)';#\1.js';#g" \
      -e "s#(import\('@imp/(theme|core|components)/[a-zA-Z0-9_/-]+)'\)#\1.js')#g" \
      -e "s#(import\('(\./|\.\./)+[a-zA-Z0-9_/-]+)'\)#\1.js')#g" \
      "${compiled}"
  } > "${staged}"
  chmod 0644 "${staged}"
  EXPECTED_RELS+=("${rel_js}")
done

for rel_css in ${CSS_SOURCES[@]+"${CSS_SOURCES[@]}"}; do
  staged="${STAGE_DIR}/${rel_css}"
  mkdir -p "$(dirname "${staged}")"
  cp "${SRC_DIR}/${rel_css}" "${staged}"
  chmod 0644 "${staged}"
  EXPECTED_RELS+=("${rel_css}")
done

if [[ "${CHECK_ONLY}" == "1" ]]; then
  if [[ ! -d "${OUT_DIR}" ]]; then
    echo "  ✓ clients/mobile/src typechecked (${#TS_SOURCES[@]} TS, ${#CSS_SOURCES[@]} CSS; ${OUT_DIR} absent — run clients/mobile/scripts/build.sh to emit)"
    exit 0
  fi
  DRIFT=0
  for rel in "${EXPECTED_RELS[@]}"; do
    dst="${OUT_DIR}/${rel}"
    if [[ ! -f "${dst}" ]] || ! cmp -s "${STAGE_DIR}/${rel}" "${dst}"; then
      echo "  ✗ Mobile dist drift detected: ${rel} (run clients/mobile/scripts/build.sh)" >&2
      DRIFT=1
    fi
  done
  while IFS= read -r -d '' existing; do
    rel="${existing#"${OUT_DIR}/"}"
    if [[ ! -f "${STAGE_DIR}/${rel}" ]]; then
      echo "  ✗ Stale/orphaned mobile dist file: ${rel} (run clients/mobile/scripts/build.sh)" >&2
      DRIFT=1
    fi
  done < <(find "${OUT_DIR}" -type f -print0 | LC_ALL=C sort -z)
  if [[ "${DRIFT}" != "0" ]]; then
    exit 1
  fi
  echo "  ✓ clients/mobile/src typechecked and ${OUT_DIR} is up to date (${#TS_SOURCES[@]} TS, ${#CSS_SOURCES[@]} CSS)"
  exit 0
fi

mkdir -p "${OUT_DIR}"
for rel in "${EXPECTED_RELS[@]}"; do
  dst="${OUT_DIR}/${rel}"
  if [[ ! -f "${dst}" ]] || ! cmp -s "${STAGE_DIR}/${rel}" "${dst}"; then
    mkdir -p "$(dirname "${dst}")"
    cp "${STAGE_DIR}/${rel}" "${dst}"
    chmod 0644 "${dst}"
  fi
done
while IFS= read -r -d '' existing; do
  rel="${existing#"${OUT_DIR}/"}"
  if [[ ! -f "${STAGE_DIR}/${rel}" ]]; then
    rm -f "${existing}"
  fi
done < <(find "${OUT_DIR}" -type f -print0 | LC_ALL=C sort -z)
find "${OUT_DIR}" -mindepth 1 -type d -empty -delete

echo "  ✓ Built mobile Zone A bundle -> ${OUT_DIR} (${#TS_SOURCES[@]} TS, ${#CSS_SOURCES[@]} CSS)"
