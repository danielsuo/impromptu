#!/usr/bin/env bash
# Compile and typecheck all Impromptu TypeScript frontend sources into dist/*.js.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
CHECK_ONLY=0
NO_CHECK=0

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
      ROOT="$(cd "$2" && pwd)"
      shift 2
      ;;
    -h|--help)
      cat <<'EOF'
Usage: clients/web/scripts/build_frontend.sh [--check] [--no-check] [--root <DIR>]

Typecheck all frontend TypeScript sources with strict tsconfig and emit or
verify generated JavaScript artifacts under dist/. Pass --no-check to emit
with `tsc --noCheck` when running `tsc --noEmit` in a separate parallel lane.

Env overrides:
  TSC_BIN   Path to tsc executable or tsc script
  NODE_BIN  Optional Node.js binary used to execute TSC_BIN

When node or tsc is still unresolved, optional downstream stack layers under
<DIR> may provide <stack>/deploy/frontend_toolchain.sh (--root <DIR>) printing
NODE_BIN=<path> and/or TSC_BIN=<path> lines (explicit overrides always win).
EOF
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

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

# Discover optional downstream stack toolchain helpers without hardcoding any
# vendor or stack directory name. Mirrors `discover_stack_dirs` in
# packages/services/src/contracts/arch.rs: non-hidden, non-symlink, non-OSS
# top-level directories under ROOT containing `plugins/` or
# `verifiers/arch_ratchet.toml` may provide `deploy/frontend_toolchain.sh`.
# Output is strictly parsed as `NODE_BIN=<abs>` / `TSC_BIN=<abs>` (never sourced
# or evaluated).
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
      agent|agents|clients|core|imp|packages|state|ui|eval|specs|tools|verifiers|scripts|docs|skills|target|node_modules)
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
      echo "  ✗ explicit NODE_BIN='${NODE_BIN}' is missing or not executable (set NODE_BIN to an executable node binary or unset it)" >&2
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
      echo "  ✗ explicit TSC_BIN='${TSC_BIN}' is missing or not a file (set TSC_BIN to a valid tsc executable/script or unset it)" >&2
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
        echo "  ✗ stack toolchain helper '${STACK_NODE_SRC}' returned NODE_BIN='${STACK_NODE_BIN}' which is missing or not executable" >&2
        return 127
      fi
      RESOLVED_NODE="$(resolve_abs_path "${STACK_NODE_BIN}")"
      prepend_path_dir "$(dirname -- "${RESOLVED_NODE}")"
      export NODE_BIN="${RESOLVED_NODE}"
    fi
    if [[ -z "${tsc_path}" && -n "${STACK_TSC_BIN}" ]]; then
      if [[ ! -f "${STACK_TSC_BIN}" ]]; then
        echo "  ✗ stack toolchain helper '${STACK_TSC_SRC}' returned TSC_BIN='${STACK_TSC_BIN}' which is missing or not a file" >&2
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

  RESOLVED_TSC=""
  if [[ -n "${tsc_path}" ]]; then
    RESOLVED_TSC="$(resolve_abs_path "${tsc_path}")"
    set_tsc_cmd "${tsc_label}" "${tsc_path}" || return "$?"
  elif tsc_path="$(command -v npx 2>/dev/null)" && [[ -f "${tsc_path}" ]]; then
    set_tsc_cmd "npx" "${tsc_path}" --no-install tsc || return "$?"
  else
    echo '  ✗ Missing TypeScript compiler (tsc in PATH or TSC_BIN; also set NODE_BIN if node is not in PATH)' >&2
    return 127
  fi
}

run_tsc() {
  "${TSC_CMD[@]}" "$@"
}

run_gen_cem() {
  local gen="${ROOT}/clients/web/scripts/gen_cem.ts"
  [[ -f "${gen}" && -f "${ROOT}/clients/web/theme/theme.ts" && -d "${ROOT}/clients/web/components" ]] || return 0
  local has_v2_css
  has_v2_css="$(find "${ROOT}/clients/web/components" -maxdepth 1 -type f -name '*.css' -print -quit 2>/dev/null || true)"
  [[ -n "${has_v2_css}" ]] || return 0
  if [[ -z "${RESOLVED_NODE}" ]]; then
    echo '  ✗ Missing Node.js runtime for clients/web/scripts/gen_cem.ts (set NODE_BIN to an executable node binary or add node to PATH)' >&2
    return 127
  fi
  if [[ "${CHECK_ONLY}" == "1" ]]; then
    "${RESOLVED_NODE}" --experimental-strip-types --no-warnings "${gen}" --check --root "${ROOT}"
  else
    "${RESOLVED_NODE}" --experimental-strip-types --no-warnings "${gen}" --root "${ROOT}"
  fi
}

resolve_ts_toolchain || exit "$?"

TMP_OUT="$(mktemp -d)"
trap 'rm -rf "${TMP_OUT}"' EXIT

# Run independent tsconfig compilations in parallel into disjoint TMP_OUT subdirs
# to eliminate sequential `tsc` startup/typecheck overhead (~5x faster).
TSC_PIDS=()
TSC_LOGS=()
TSC_LABELS=()
launch_tsc() {
  local label="$1"
  shift
  local log_file="${TMP_OUT}/tsc_${label}.log"
  if [[ "${NO_CHECK}" == "1" ]]; then
    run_tsc "$@" --noCheck >"${log_file}" 2>&1 &
  else
    run_tsc "$@" >"${log_file}" 2>&1 &
  fi
  TSC_PIDS+=("$!")
  TSC_LOGS+=("${log_file}")
  TSC_LABELS+=("${label}")
}

launch_tsc "main" -p "${ROOT}/tsconfig.json" --noEmit false --outDir "${TMP_OUT}/main" --rootDir "${ROOT}"
if [[ -f "${ROOT}/clients/web/theme/tsconfig.json" ]]; then
  launch_tsc "theme" -p "${ROOT}/clients/web/theme/tsconfig.json" --noEmit false --outDir "${TMP_OUT}/theme" --rootDir "${ROOT}/clients/web/theme"
fi
HAS_CORE_SW=0
if [[ -d "${ROOT}/clients/web/core" ]]; then
  if [[ -f "${ROOT}/clients/web/core/sw.ts" ]] || [[ -n "$(find "${ROOT}/clients/web/core" \( -name dist -o -name tests \) -prune -o -type f \( -name '*.sw.ts' -o -name '*.worker.ts' \) ! -name '*.d.ts' -print -quit 2>/dev/null || true)" ]]; then
    HAS_CORE_SW=1
  fi
fi
if [[ "${HAS_CORE_SW}" == "1" ]]; then
  if [[ ! -f "${ROOT}/clients/web/core/tsconfig.sw.json" ]]; then
    echo "  ✗ Missing clients/web/core/tsconfig.sw.json required to typecheck Service Worker/worker sources without DOM lib" >&2
    exit 1
  fi
  launch_tsc "core_sw" -p "${ROOT}/clients/web/core/tsconfig.sw.json" --noEmit false --outDir "${TMP_OUT}/core_sw" --rootDir "${ROOT}/clients/web/core"
fi
if [[ -f "${ROOT}/clients/web/gallery/tsconfig.json" ]]; then
  launch_tsc "gallery" -p "${ROOT}/clients/web/gallery/tsconfig.json" --noEmit false --outDir "${TMP_OUT}/gallery" --rootDir "${ROOT}/clients/web"
fi
if [[ -f "${ROOT}/clients/web/shell/tsconfig.json" && -f "${ROOT}/clients/web/shell/shell_boot.ts" ]]; then
  launch_tsc "shell_boot" -p "${ROOT}/clients/web/shell/tsconfig.json" --noEmit false --outDir "${TMP_OUT}/shell_boot" --rootDir "${ROOT}/clients/web"
fi
if [[ -f "${ROOT}/agent/ui/tsconfig.json" ]]; then
  launch_tsc "plugin_agents" -p "${ROOT}/agent/ui/tsconfig.json" --noEmit false --outDir "${TMP_OUT}/plugin_ui/agents" --rootDir "${ROOT}"
fi
if [[ -d "${ROOT}/packages" ]]; then
  while IFS= read -r -d '' ptsconfig; do
    pui_dir="$(dirname "${ptsconfig}")"
    pname="$(basename "$(dirname "${pui_dir}")")"
    launch_tsc "plugin_${pname}" -p "${ptsconfig}" --noEmit false --outDir "${TMP_OUT}/plugin_ui/${pname}" --rootDir "${ROOT}"
  done < <(find "${ROOT}/packages" -mindepth 3 -maxdepth 3 -type f -path '*/ui/tsconfig.json' -print0 | LC_ALL=C sort -z)
fi

TSC_FAIL=0
for i in "${!TSC_PIDS[@]}"; do
  if ! wait "${TSC_PIDS[$i]}"; then
    TSC_FAIL=1
    echo "  ✗ tsc failed for ${TSC_LABELS[$i]}:" >&2
    cat "${TSC_LOGS[$i]}" >&2
  elif [[ -s "${TSC_LOGS[$i]}" ]]; then
    cat "${TSC_LOGS[$i]}"
  fi
done
if [[ "${TSC_FAIL}" != "0" ]]; then
  exit 1
fi

TS_SOURCES=()
collect_ts_dir() {
  local rel_dir="$1"
  local abs_dir="${ROOT}/${rel_dir}"
  [[ -d "${abs_dir}" ]] || return 0
  while IFS= read -r -d '' f; do
    TS_SOURCES+=("${rel_dir}/$(basename "${f}")")
  done < <(find "${abs_dir}" -maxdepth 1 -type f -name '*.ts' ! -name '*.d.ts' -print0 | LC_ALL=C sort -z)
}

collect_ts_dir "clients/web/theme"
collect_ts_dir "clients/web/components"
collect_ts_dir "clients/web/core"
if [[ -d "${ROOT}/clients/web/core" ]]; then
  while IFS= read -r -d '' cdir; do
    case "$(basename "${cdir}")" in
      dist|tests) continue ;;
    esac
    collect_ts_dir "${cdir#${ROOT}/}"
  done < <(find "${ROOT}/clients/web/core" -mindepth 1 -maxdepth 1 -type d -print0 | LC_ALL=C sort -z)
fi
if [[ -d "${ROOT}/clients/web/shell" ]]; then
  while IFS= read -r -d '' sf; do
    sbase="$(basename "${sf}")"
    case "${sbase}" in
      shell_boot.ts|*.test.ts|*.spec.ts|*.d.ts) continue ;;
    esac
    TS_SOURCES+=("clients/web/shell/${sbase}")
  done < <(find "${ROOT}/clients/web/shell" -maxdepth 1 -type f -name '*.ts' -print0 | LC_ALL=C sort -z)
fi
if [[ -f "${ROOT}/agent/ui/tsconfig.json" ]]; then
  collect_ts_dir "agent/ui"
fi
if [[ -d "${ROOT}/packages" ]]; then
  while IFS= read -r -d '' ptsconfig; do
    pui_dir="$(dirname "${ptsconfig}")"
    collect_ts_dir "${pui_dir#${ROOT}/}"
  done < <(find "${ROOT}/packages" -mindepth 3 -maxdepth 3 -type f -path '*/ui/tsconfig.json' -print0 | LC_ALL=C sort -z)
fi

if [[ "${#TS_SOURCES[@]}" -eq 0 ]]; then
  echo "  ✗ No TypeScript frontend sources found under ${ROOT}" >&2
  exit 1
fi

HAS_JS_MINIFY=0
if [[ -f "${ROOT}/tools/verify/_js_minify.py" ]]; then
  HAS_JS_MINIFY=1
elif [[ -f "${ROOT}/clients/web/theme/tokens.css" ]]; then
  echo "  ✗ Missing tools/verify/_js_minify.py required to minify frontend dist/*.js" >&2
  exit 1
fi

HAS_JS_MANGLE=0
if [[ -f "${ROOT}/clients/web/scripts/mangle_js.ts" ]]; then
  HAS_JS_MANGLE=1
elif [[ -f "${ROOT}/clients/web/theme/tokens.css" ]]; then
  echo "  ✗ Missing clients/web/scripts/mangle_js.ts required to mangle frontend dist/*.js" >&2
  exit 1
fi

EXPECTED_SRCS="|"
DRIFT=0
STAGE_ROOT="${TMP_OUT}/stage_js"
STAGE_MANIFEST="${TMP_OUT}/stage_js.tsv"
: > "${STAGE_MANIFEST}"
for src_rel in "${TS_SOURCES[@]}"; do
  EXPECTED_SRCS+="${src_rel}|"
  dir_rel="$(dirname "${src_rel}")"
  stem="$(basename "${src_rel}" .ts)"
  dst_rel="${dir_rel}/dist/${stem}.js"
  if [[ "${src_rel}" == "clients/web/core/sw.ts" || "${src_rel}" == clients/web/core/*.sw.ts || "${src_rel}" == clients/web/core/*.worker.ts || "${src_rel}" == "clients/web/core/host/sse_worker.ts" ]]; then
    sw_rel="${src_rel#clients/web/core/}"
    compiled="${TMP_OUT}/core_sw/${sw_rel%.ts}.js"
    if [[ "${src_rel}" == "clients/web/core/host/sse_worker.ts" && "${HAS_CORE_SW}" == "0" ]]; then
      compiled="${TMP_OUT}/main/${dir_rel}/${stem}.js"
    fi
  elif [[ "${src_rel}" == clients/web/theme/* && -f "${TMP_OUT}/theme/${stem}.js" ]]; then
    compiled="${TMP_OUT}/theme/${stem}.js"
  elif [[ "${src_rel}" == clients/web/shell/* ]]; then
    compiled="${TMP_OUT}/shell_boot/shell/${stem}.js"
  elif [[ "${src_rel}" == agent/ui/* ]]; then
    compiled="${TMP_OUT}/plugin_ui/agents/${dir_rel}/${stem}.js"
  elif [[ "${src_rel}" == packages/*/ui/* ]]; then
    pname="${src_rel#packages/}"
    pname="${pname%%/*}"
    compiled="${TMP_OUT}/plugin_ui/${pname}/${dir_rel}/${stem}.js"
  else
    compiled="${TMP_OUT}/main/${dir_rel}/${stem}.js"
  fi
  if [[ ! -f "${compiled}" ]]; then
    echo "  ✗ Missing compiled output for ${src_rel}: ${compiled}" >&2
    exit 1
  fi
  banner="// Code generated by tsc from ${src_rel}. DO NOT EDIT."
  if [[ "${HAS_JS_MINIFY}" == "1" ]]; then
    stage="${STAGE_ROOT}/${dst_rel}"
    mkdir -p "$(dirname "${stage}")"
  else
    stage="${TMP_OUT}/staged.js"
  fi
  {
    printf '%s\n' "${banner}"
    printf '%s\n' "// @generated"
    if [[ "${src_rel}" == agent/ui/* || "${src_rel}" == packages/*/ui/* ]]; then
      sed -E \
        -e "s#(from '(\./|\.\./)+[a-z0-9_/]+)';#\1.js';#g" \
        -e "s#(from '@imp/(core|components)/[a-z0-9_/]+)';#\1.js';#g" \
        -e "s#^(import '@imp/(core|components)/[a-z0-9_/]+)';#\1.js';#g" \
        -e "s#(import\('@imp/(core|components)/[a-z0-9_/]+)'\)#\1.js')#g" \
        -e "s#(import\('(\./|\.\./)+[a-z0-9_/]+)'\)#\1.js')#g" \
        "${compiled}"
    elif [[ "${src_rel}" == clients/web/theme/* || "${src_rel}" == clients/web/components/* || "${src_rel}" == clients/web/core/* || "${src_rel}" == clients/web/shell/* ]]; then
      sed -E "s#(from '(\./|\.\./)+[a-z0-9_/]+)';#\1.js';#g" "${compiled}"
    else
      cat "${compiled}"
    fi
  } > "${stage}"

  if [[ "${HAS_JS_MINIFY}" == "1" ]]; then
    printf '%s\t%s\n' "${dst_rel}" "${stage}" >> "${STAGE_MANIFEST}"
  else
    dst="${ROOT}/${dst_rel}"
    if [[ "${CHECK_ONLY}" == "1" ]]; then
      if [[ ! -f "${dst}" ]] || ! cmp -s "${stage}" "${dst}"; then
        echo "  ✗ Frontend dist drift detected: ${dst_rel} (run clients/web/scripts/build_frontend.sh)" >&2
        DRIFT=1
      fi
    else
      if [[ ! -f "${dst}" ]] || ! cmp -s "${stage}" "${dst}"; then
        mkdir -p "$(dirname "${dst}")"
        cp "${stage}" "${dst}"
      fi
    fi
  fi
done

# Deterministically minify staged dist/*.js bodies with tools/verify/_js_minify.py
# while keeping the 2-line generated banner, single-line spaced top-level static
# ESM import/export-from statements, depth-0 newlines (so line-based ESM
# scanners and per-statement source maps stay exact), true ASI newlines, and
# `export const <id> =` spacing.
if [[ "${HAS_JS_MINIFY}" == "1" ]]; then
  if [[ "${HAS_JS_MANGLE}" == "1" ]]; then
    if [[ -z "${RESOLVED_NODE}" ]]; then
      echo '  ✗ Missing Node.js runtime for clients/web/scripts/mangle_js.ts (set NODE_BIN to an executable node binary or add node to PATH)' >&2
      exit 127
    fi
    MANGLE_ARGS=(--tsc "${RESOLVED_TSC:-}" --manifest "${STAGE_MANIFEST}")
    if [[ -f "${TMP_OUT}/shell_boot/shell/shell_boot.js" ]]; then
      MANGLE_ARGS+=(--file "${TMP_OUT}/shell_boot/shell/shell_boot.js")
    fi
    "${RESOLVED_NODE}" --experimental-strip-types --no-warnings "${ROOT}/clients/web/scripts/mangle_js.ts" "${MANGLE_ARGS[@]}"
  fi
  MIN_RC=0
  PYTHONDONTWRITEBYTECODE=1 python3 - "${ROOT}" "${CHECK_ONLY}" "${STAGE_MANIFEST}" <<'PY' || MIN_RC=$?
import multiprocessing
import os
import pathlib
import re
import sys

root = pathlib.Path(sys.argv[1]).resolve()
check_only = sys.argv[2] == "1"
manifest_path = pathlib.Path(sys.argv[3])

sys.path.insert(0, str(root / "tools" / "verify"))
from _js_minify import minify_js, tokenize_js  # noqa: E402

_NS_AS_RE = re.compile(r"^(\*|[A-Za-z_$][A-Za-z0-9_$]*,\*)as\b")
_LONG_DIGITS_RE = re.compile(r"^[0-9]{6,}")
_IDENT_NAME_RE = re.compile(r"^[A-Za-z_$][A-Za-z0-9_$]*$")
_NUM_LIT_RE = re.compile(
    r"^(?:0[xX][0-9a-fA-F_]+n?|0[bB][01_]+n?|0[oO][0-7_]+n?"
    r"|(?:[0-9][0-9_]*(?:\.[0-9_]*)?|\.[0-9][0-9_]*)(?:[eE][+-]?[0-9_]+)?n?)$"
)
_COND_KW = frozenset({"if", "while", "for", "with"})
_BLOCK_PREV_KW = frozenset({"else", "do", "try", "catch", "finally", "static"})
_STMT_START_PREV_PUNCT = frozenset({"{", "}", ";"})
_NO_BRACKET_PREV_KW = frozenset({
    "accessor", "as", "async", "await", "break", "case", "catch", "class",
    "const", "continue", "debugger", "default", "delete", "do", "else",
    "export", "extends", "finally", "for", "from", "function", "get", "if",
    "import", "in", "instanceof", "let", "new", "of", "return", "set",
    "static", "switch", "throw", "try", "typeof", "using", "var", "void",
    "while", "with", "yield",
})
_NO_BARE_ARROW_PARAM = frozenset({
    "arguments", "async", "await", "eval", "let", "static", "yield",
})


def format_dist_js(src: str) -> str:
    minified = minify_js(src).strip()
    if not minified:
        return ""
    toks = tokenize_js(minified)
    n = len(toks)

    def is_after_dot(idx: int) -> bool:
        return idx > 0 and toks[idx - 1][0] == "punct" and toks[idx - 1][1] in (".", "?.")

    # Classify closing parens (control-flow conditions, possible do-while, and
    # function expressions) and closing braces that definitely end a block or
    # declaration/method body rather than an expression needing ASI.
    paren_is_cond: dict[int, bool] = {}
    paren_maybe_do_while: dict[int, bool] = {}
    paren_is_expr_fn: dict[int, bool] = {}
    brace_is_block: dict[int, bool] = {}
    pstack: list[tuple[bool, bool, bool]] = []
    bstack: list[bool] = []
    for idx, (tk, tv, _, _, _) in enumerate(toks):
        if tk != "punct":
            continue
        if tv == "(":
            is_cond = False
            maybe_dw = False
            if idx > 0 and toks[idx - 1][0] == "id" and toks[idx - 1][1] in _COND_KW and not is_after_dot(idx - 1):
                is_cond = True
                if toks[idx - 1][1] == "while" and idx >= 2 and toks[idx - 2][:2] == ("punct", "}"):
                    maybe_dw = True
            elif (
                idx > 1
                and toks[idx - 1][:2] == ("id", "await")
                and toks[idx - 2][:2] == ("id", "for")
                and not is_after_dot(idx - 2)
            ):
                is_cond = True
            # Walk back over optional `name` and `*` to detect `function` expressions.
            is_expr_fn = False
            fi = idx - 1
            if fi >= 0 and toks[fi][0] == "id" and toks[fi][1] != "function":
                fi -= 1
            if fi >= 0 and toks[fi][:2] == ("punct", "*"):
                fi -= 1
            if fi >= 0 and toks[fi][:2] == ("id", "function") and not is_after_dot(fi):
                lead = fi - 1 if (fi > 0 and toks[fi - 1][:2] == ("id", "async") and not is_after_dot(fi - 1)) else fi
                if lead > 0:
                    lk, lv = toks[lead - 1][0], toks[lead - 1][1]
                    is_decl = (lk == "punct" and lv in _STMT_START_PREV_PUNCT) or (
                        lk == "id" and lv in ("export", "default")
                    )
                    is_expr_fn = not is_decl
            pstack.append((is_cond, maybe_dw, is_expr_fn))
        elif tv == ")" and pstack:
            ic, mdw, ief = pstack.pop()
            if ic:
                paren_is_cond[idx] = True
            if mdw:
                paren_maybe_do_while[idx] = True
            if ief:
                paren_is_expr_fn[idx] = True
        elif tv == "{":
            if idx == 0:
                is_blk = True
            else:
                pk, pv = toks[idx - 1][0], toks[idx - 1][1]
                is_blk = (
                    (pk == "punct" and pv in _STMT_START_PREV_PUNCT)
                    or (pk == "id" and pv in _BLOCK_PREV_KW and not is_after_dot(idx - 1))
                    or (pk == "punct" and pv == ")" and not paren_is_expr_fn.get(idx - 1, False))
                )
            bstack.append(is_blk)
        elif tv == "}" and bstack:
            if bstack.pop():
                brace_is_block[idx] = True

    stack: list[str] = []
    out: list[str] = []
    pos = 0
    i = 0
    prev_short_id = False

    def ensure_nl() -> None:
        if out and not out[-1].endswith("\n"):
            out.append("\n")

    def emit_esm_stmt(start_i: int, end_i: int) -> None:
        sub = toks[start_i:end_i]
        if sub and sub[-1][:2] == ("punct", ";"):
            sub = sub[:-1]
        kw = sub[0][1]
        ensure_nl()
        if kw == "import" and len(sub) == 2 and sub[1][0] == "str":
            out.append(f"import {sub[1][1]};\n")
            return
        spec = sub[-1][1]
        mid = minified[sub[1][3]:sub[-3][4]].replace("\n", " ")
        mid = _NS_AS_RE.sub(r"\1 as", mid)
        out.append(f"{kw} {mid} from {spec};\n")

    while i < n:
        k, v, _, s, e = toks[i]
        depth = len(stack)
        after_dot = is_after_dot(i)
        if depth == 0 and not after_dot and k == "id" and v == "import" and i + 1 < n:
            nk, nv = toks[i + 1][0], toks[i + 1][1]
            if not (nk == "punct" and nv in ("(", ".")):
                if nk == "str":
                    j = i + 2
                    if j < n and toks[j][:2] == ("punct", ";"):
                        j += 1
                    emit_esm_stmt(i, j)
                    pos = toks[j - 1][4]
                    i = j
                    continue
                j = i + 1
                bd = 0
                while j < n:
                    if toks[j][:2] == ("punct", "{"):
                        bd += 1
                    elif toks[j][:2] == ("punct", "}"):
                        bd = max(0, bd - 1)
                    elif bd == 0 and (
                        toks[j][:2] == ("punct", ";")
                        or (toks[j][:2] == ("id", "from") and j + 1 < n and toks[j + 1][0] == "str")
                    ):
                        break
                    j += 1
                if j + 1 < n and toks[j][:2] == ("id", "from") and toks[j + 1][0] == "str":
                    end_j = j + 2
                    if end_j < n and toks[end_j][:2] == ("punct", ";"):
                        end_j += 1
                    emit_esm_stmt(i, end_j)
                    pos = toks[end_j - 1][4]
                    i = end_j
                    continue
        elif depth == 0 and not after_dot and k == "id" and v == "export" and i + 1 < n:
            nk, nv = toks[i + 1][0], toks[i + 1][1]
            if nk == "punct" and nv == "*":
                j = i + 2
                if j + 1 < n and toks[j][:2] == ("id", "as"):
                    j += 2
                if j + 1 < n and toks[j][:2] == ("id", "from") and toks[j + 1][0] == "str":
                    end_j = j + 2
                    if end_j < n and toks[end_j][:2] == ("punct", ";"):
                        end_j += 1
                    emit_esm_stmt(i, end_j)
                    pos = toks[end_j - 1][4]
                    i = end_j
                    continue
            elif nk == "punct" and nv == "{":
                j = i + 2
                while j < n and toks[j][:2] != ("punct", "}"):
                    j += 1
                if j + 2 < n and toks[j + 1][:2] == ("id", "from") and toks[j + 2][0] == "str":
                    end_j = j + 3
                    if end_j < n and toks[end_j][:2] == ("punct", ";"):
                        end_j += 1
                    emit_esm_stmt(i, end_j)
                    pos = toks[end_j - 1][4]
                    i = end_j
                    continue

        gap = minified[pos:s]
        if out and out[-1].endswith("\n"):
            gap = gap.lstrip(" \n")
        elif depth > 0 and i > 0 and "\n" in gap:
            pk, pv = toks[i - 1][0], toks[i - 1][1]
            # Drop conservative ASI newlines inside nested bodies after control-flow
            # condition `)` and non-expression block `}`; keep all other ASI newlines.
            if (
                pk == "punct"
                and pv == ")"
                and paren_is_cond.get(i - 1, False)
                and not paren_maybe_do_while.get(i - 1, False)
            ) or (
                pk == "punct"
                and pv == "}"
                and brace_is_block.get(i - 1, False)
                and not (k == "punct" and v in ("++", "--"))
            ):
                gap = ""
        if gap:
            out.append(gap)

        # Rewrite `x['ident']` -> `x.ident` and `x?.['ident']` -> `x?.ident`.
        if (
            i > 0
            and i + 2 < n
            and k == "punct"
            and v == "["
            and not toks[i][2]
            and toks[i + 1][0] == "str"
            and toks[i + 2][:2] == ("punct", "]")
        ):
            pk, pv = toks[i - 1][0], toks[i - 1][1]
            prev_ok = (
                (pk == "id" and (pv not in _NO_BRACKET_PREV_KW or is_after_dot(i - 1)))
                or (pk == "punct" and pv == ")" and not paren_is_cond.get(i - 1, False))
                or (pk == "punct" and pv in ("]", "?."))
            )
            inner = toks[i + 1][1][1:-1]
            if prev_ok and inner != "__proto__" and _IDENT_NAME_RE.match(inner):
                out.append(inner if pv == "?." else f".{inner}")
                if (
                    i + 3 < n
                    and toks[i + 3][0] in ("id", "num")
                    and toks[i + 2][4] == toks[i + 3][3]
                ):
                    out.append(" ")
                prev_short_id = len(inner) <= 2
                pos = toks[i + 2][4]
                i += 3
                continue

        # Rewrite single-identifier arrow parameters `(e)=>` -> `e=>`.
        if (
            i + 3 < n
            and k == "punct"
            and v == "("
            and toks[i + 1][0] == "id"
            and toks[i + 2][:2] == ("punct", ")")
            and toks[i + 3][:2] == ("punct", "=>")
            and not toks[i + 3][2]
        ):
            param = toks[i + 1][1]
            if param not in _NO_BARE_ARROW_PARAM and _IDENT_NAME_RE.match(param):
                if (
                    i > 0
                    and toks[i - 1][0] in ("id", "num", "re")
                    and not (out and out[-1].endswith((" ", "\n")))
                ):
                    out.append(" ")
                out.append(param)
                prev_short_id = len(param) <= 2
                pos = toks[i + 2][4]
                i += 3
                continue

        if k == "tpl_head":
            stack.append("tpl")
        elif k == "tpl_end":
            if stack:
                stack.pop()
        elif k == "punct" and v in "([{":
            stack.append(v)
        elif k == "punct" and v in ")]}":
            if stack:
                stack.pop()

        if (
            depth == 0
            and k == "punct"
            and v == "="
            and i >= 3
            and toks[i - 3][:2] == ("id", "export")
            and toks[i - 2][:2] == ("id", "const")
            and toks[i - 1][0] == "id"
        ):
            if not (out and out[-1].endswith((" ", "\n"))):
                out.append(" ")
            out.append("=")
            if e < len(minified) and minified[e] not in (" ", "\n"):
                out.append(" ")
            prev_short_id = False
        elif (
            k == "punct"
            and v == "/"
            and 0 < i < n - 1
            and prev_short_id
            and toks[i + 1][0] == "num"
            and _LONG_DIGITS_RE.match(toks[i + 1][1].replace("_", ""))
        ):
            # Keep short `<id> / <6+ digits>` divisions from resembling issue/change shortlinks.
            if not (out and out[-1].endswith((" ", "\n"))):
                out.append(" ")
            out.append("/")
            if e < len(minified) and minified[e] not in (" ", "\n"):
                out.append(" ")
            prev_short_id = False
        elif (
            k == "punct"
            and v == ","
            and i + 1 < n
            and (
                toks[i + 1][:2] == ("punct", "}")
                or (
                    toks[i + 1][:2] == ("punct", "]")
                    and i > 0
                    and toks[i - 1][:2] not in (("punct", ","), ("punct", "["))
                )
            )
        ):
            pass
        elif (
            depth > 0
            and stack
            and stack[-1] == "{"
            and k == "punct"
            and v == ";"
            and 0 < i < n - 1
            and toks[i + 1][:2] == ("punct", "}")
            and toks[i - 1][:2] not in (("punct", ":"), ("id", "else"), ("id", "do"))
            and not (toks[i - 1][:2] == ("punct", ")") and paren_is_cond.get(i - 1, False))
        ):
            pass
        elif depth == 0 and k == "punct" and v == ";":
            out.append(";\n")
            prev_short_id = False
        elif k == "num" and "_" in v and _NUM_LIT_RE.match(v):
            out.append(v.replace("_", ""))
            prev_short_id = False
        else:
            out.append(v)
            prev_short_id = k == "id" and len(v) <= 2
        pos = e
        i += 1

    res = "".join(out)
    return res if res.endswith("\n") else res + "\n"


def write_bytes_atomic(path: pathlib.Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f".{path.name}.{os.getpid()}.tmp")
    try:
        tmp.write_bytes(data)
        os.replace(tmp, path)
    finally:
        if tmp.exists():
            tmp.unlink()


def process_one(item: tuple[str, str]) -> tuple[str, bool]:
    dst_rel, stage_str = item
    raw = pathlib.Path(stage_str).read_text(encoding="utf-8")
    hdr1, hdr2, body = raw.split("\n", 2)
    want = f"{hdr1}\n{hdr2}\n{format_dist_js(body)}".encode("utf-8")
    dst = root / dst_rel
    same = dst.is_file() and dst.read_bytes() == want
    if same:
        return dst_rel, False
    if check_only:
        return dst_rel, True
    write_bytes_atomic(dst, want)
    return dst_rel, False


items = [
    tuple(line.split("\t", 1))
    for line in manifest_path.read_text(encoding="utf-8").splitlines()
    if line
]
results: list[tuple[str, bool]] | None = None
if len(items) >= 8 and "fork" in multiprocessing.get_all_start_methods():
    workers = min(8, os.cpu_count() or 1, len(items))
    if workers > 1:
        try:
            pool = multiprocessing.get_context("fork").Pool(workers)
        except OSError:
            pool = None
        if pool is not None:
            with pool:
                results = pool.map(process_one, items)
if results is None:
    results = [process_one(item) for item in items]

drifted = [dst_rel for dst_rel, is_drift in results if is_drift]
for dst_rel in drifted:
    print(f"  ✗ Frontend dist drift detected: {dst_rel} (run clients/web/scripts/build_frontend.sh)", file=sys.stderr)
if drifted:
    raise SystemExit(3)
PY
  if [[ "${MIN_RC}" -eq 3 ]]; then
    DRIFT=1
  elif [[ "${MIN_RC}" -ne 0 ]]; then
    exit "${MIN_RC}"
  fi
fi

# Sync/check paired plugin `ui/dist/*.css` mirrors (e.g. `packages/swarm/ui/dist/*.css`)
# when a plugin ships compiled stylesheets alongside its `ui/dist/*.js` bundle.
if [[ -d "${ROOT}/packages" || -d "${ROOT}/agent/ui/dist" ]]; then
  while IFS= read -r -d '' pdist_css; do
    pdist_dir="$(dirname "${pdist_css}")"
    pui_dir="$(dirname "${pdist_dir}")"
    css_name="$(basename "${pdist_css}")"
    psrc_css="${pui_dir}/${css_name}"
    rel_dist="${pdist_css#"${ROOT}/"}"
    if [[ ! -f "${psrc_css}" ]]; then
      echo "  ✗ Stale/orphaned plugin dist stylesheet: ${rel_dist}" >&2
      DRIFT=1
    elif ! cmp -s "${psrc_css}" "${pdist_css}"; then
      if [[ "${CHECK_ONLY}" == "1" ]]; then
        echo "  ✗ Frontend dist drift detected: ${rel_dist} (run clients/web/scripts/build_frontend.sh)" >&2
        DRIFT=1
      else
        cp "${psrc_css}" "${pdist_css}"
      fi
    fi
  done < <({
    if [[ -d "${ROOT}/agent/ui/dist" ]]; then
      find "${ROOT}/agent/ui/dist" -mindepth 1 -maxdepth 1 -type f -name '*.css' -print0
    fi
    if [[ -d "${ROOT}/packages" ]]; then
      find "${ROOT}/packages" -mindepth 4 -maxdepth 4 -type f -path '*/ui/dist/*.css' -print0
    fi
  } | LC_ALL=C sort -z)
fi

# Emit/check the dev-only Component Gallery module map (`clients/web/gallery/dist/dev_modules.json`)
# served strictly by `/__gallery/*` when `hot_reload` is active. Excluded from production
# `clients/web/dist/asset_manifest.json` and `clients/web/dist/embedded_assets.in` (clients/web/SPEC.md §§1.1, 1.2, 8.4).
if [[ -d "${TMP_OUT}/gallery/gallery" ]]; then
  GALLERY_STAGE="${TMP_OUT}/dev_modules.json"
  PYTHONDONTWRITEBYTECODE=1 python3 - "${TMP_OUT}/gallery/gallery" "${GALLERY_STAGE}" <<'PY'
import json
import pathlib
import re
import sys

gal_out = pathlib.Path(sys.argv[1])
out_path = pathlib.Path(sys.argv[2])

FROM_RE = re.compile(r"""((?:from|import)\s+['"]|import\(\s*['"])(\.\.?/[a-zA-Z0-9_./-]+)(['"])""")


def rewrite_spec(rel_key: str, spec: str) -> str:
    depth = rel_key.count("/")
    theme_prefixes = ("../theme/",) if depth == 0 else ("../../theme/",)
    core_prefix = "../core/" if depth == 0 else "../../core/"
    comp_prefix = "../components/" if depth == 0 else "../../components/"
    if any(spec.startswith(p) for p in theme_prefixes):
        return "@imp/theme"
    if spec.startswith(core_prefix):
        tail = spec[len(core_prefix):]
        return f"@imp/core/{tail if tail.endswith('.js') else tail + '.js'}"
    if spec.startswith(comp_prefix):
        tail = spec[len(comp_prefix):]
        return f"@imp/components/{tail if tail.endswith('.js') else tail + '.js'}"
    return spec if spec.endswith(".js") else f"{spec}.js"


modules: dict[str, str] = {}
for js_file in sorted(gal_out.rglob("*.js")):
    rel = js_file.relative_to(gal_out).as_posix()
    raw = js_file.read_text(encoding="utf-8")
    rewritten = FROM_RE.sub(
        lambda m: f"{m.group(1)}{rewrite_spec(rel, m.group(2))}{m.group(3)}",
        raw,
    )
    modules[rel] = rewritten

out_path.write_text(
    json.dumps(modules, sort_keys=True, ensure_ascii=False, indent=2) + "\n",
    encoding="utf-8",
)
PY
  GALLERY_DST="${ROOT}/clients/web/gallery/dist/dev_modules.json"
  if [[ "${CHECK_ONLY}" == "1" ]]; then
    if [[ ! -f "${GALLERY_DST}" ]] || ! cmp -s "${GALLERY_STAGE}" "${GALLERY_DST}"; then
      echo "  ✗ Frontend dist drift detected: clients/web/gallery/dist/dev_modules.json (run clients/web/scripts/build_frontend.sh)" >&2
      DRIFT=1
    fi
  else
    if [[ ! -f "${GALLERY_DST}" ]] || ! cmp -s "${GALLERY_STAGE}" "${GALLERY_DST}"; then
      mkdir -p "$(dirname "${GALLERY_DST}")"
      cp "${GALLERY_STAGE}" "${GALLERY_DST}"
    fi
  fi
fi

check_stale_dist_dir() {
  local dist_dir="$1"
  local abs_dist="${ROOT}/${dist_dir}"
  [[ -d "${abs_dist}" ]] || return 0
  local src_dir="${dist_dir%/dist}"
  while IFS= read -r -d '' js_file; do
    local base expected_ts
    base="$(basename "${js_file}" .js)"
    expected_ts="${src_dir}/${base}.ts"
    if [[ "${EXPECTED_SRCS}" != *"|${expected_ts}|"* ]]; then
      echo "  ✗ Stale/orphaned frontend dist artifact: ${dist_dir}/${base}.js (missing ${expected_ts})" >&2
      DRIFT=1
    fi
  done < <(find "${abs_dist}" -maxdepth 1 -type f -name '*.js' -print0 | LC_ALL=C sort -z)
}

pack_v2_assets() {
  [[ -f "${ROOT}/clients/web/theme/tokens.css" ]] || return 0
  local py_bin="${PYTHON3_BIN:-python3}"
  # Prefer stock zlib over zlib-ng (e.g. Homebrew zlib-ng-compat) so recorded
  # gzip -9 sizes in asset_manifest.json (and shell.html) stay deterministic.
  if [[ -z "${PYTHON3_BIN:-}" && -x /usr/bin/python3 ]] \
    && command -v "${py_bin}" >/dev/null 2>&1 \
    && "${py_bin}" -c 'import sys, zlib; sys.exit(0 if "zlib-ng" in zlib.ZLIB_RUNTIME_VERSION else 1)' 2>/dev/null \
    && /usr/bin/python3 -c 'import sys, tomllib, zlib; sys.exit(0 if "zlib-ng" not in zlib.ZLIB_RUNTIME_VERSION else 1)' 2>/dev/null; then
    py_bin="/usr/bin/python3"
  fi
  PYTHONDONTWRITEBYTECODE=1 "${py_bin}" - "${ROOT}" "${CHECK_ONLY}" "${TMP_OUT}" <<'PY'
import ast
import base64
import gzip
import hashlib
import heapq
import json
import os
import pathlib
import posixpath
import re
import sys

root = pathlib.Path(sys.argv[1]).resolve()
check_only = sys.argv[2] == "1"
ui_dir = root / "clients" / "web"
dist_dir = ui_dir / "dist"

sys.path.insert(0, str(root / "tools" / "verify"))
from _js_minify import (  # noqa: E402
    compute_asset_manifest_hash,
    is_id_cont,
    is_id_start,
    minify_css,
    minify_js,
    tokenize_js,
)

THEME_CSS_BUDGET_GZ = 4 * 1024
BOOT_CSS_BUDGET_GZ = 8 * 1024
CRITICAL_BOOT_BUDGET_GZ = 30 * 1024
# Zero-dep first-paint @imp/core reactive/queue kernel re-exported with @imp/theme from
# clients/web/dist/boot.js (an exact-namespace ESM facade over the canonical hashed modules so
# esm_bundle.rs chunks share one instance with zero duplicate embedded/precached bytes).
# The full transitive closure (theme.css + boot.css + boot.js + these modules) stays <= 30 KiB gz.
# All other @imp/core modules ship as content-hashed ESM entries under /assets/<sha16>/ui/core/*.
BOOT_CORE_MODULES = frozenset({
    "core/reactive.js",
    "core/queue.js",
})

LAYER_ORDER_DECL = "@layer reset,tokens,base,components,widgets;"

def pack_css(rel_files: list[str]) -> bytes:
    merged = "\n".join((ui_dir / "theme" / rel).read_text(encoding="utf-8") for rel in rel_files)
    packed = minify_css(merged)
    rest = packed.replace(LAYER_ORDER_DECL, "")
    return (LAYER_ORDER_DECL + rest.lstrip()).encode("utf-8")

def unquote_js_str(lit: str) -> str:
    q = lit[0]
    inner = lit[1:-1]
    out: list[str] = []
    i = 0
    while i < len(inner):
        if inner[i] == "\\" and i + 1 < len(inner):
            nxt = inner[i + 1]
            esc = {"n": "\n", "r": "\r", "t": "\t", "\\": "\\", "'": "'", '"': '"', "0": "\0"}.get(nxt)
            out.append(esc if esc is not None else nxt)
            i += 2
        else:
            assert inner[i] != q
            out.append(inner[i])
            i += 1
    return "".join(out)

def resolve_boot_spec(importer: str, spec: str) -> str | None:
    if spec == "@imp/theme":
        return "theme/index.js"
    if spec.startswith("@imp/core/"):
        sub = spec[len("@imp/core/"):].replace("plot-math", "plot_math")
        return f"core/{sub if sub.endswith('.js') else sub + '.js'}"
    if spec == "@imp/core":
        return "core/index.js"
    if spec.startswith(("./", "../")):
        norm = posixpath.normpath(posixpath.join(posixpath.dirname(importer), spec))
        return norm if norm.endswith(".js") else norm + ".js"
    return None

def parse_brace_specs(toks: list[tuple[str, str, bool, int, int]], idx: int) -> tuple[list[tuple[str, str]], int]:
    # toks[idx] is "{" -> returns ([(orig, alias), ...], index_after_"}")
    pairs: list[tuple[str, str]] = []
    i = idx + 1
    while i < len(toks) and not (toks[i][0] == "punct" and toks[i][1] == "}"):
        if toks[i][0] == "punct" and toks[i][1] == ",":
            i += 1
            continue
        orig = unquote_js_str(toks[i][1]) if toks[i][0] == "str" else toks[i][1]
        i += 1
        alias = orig
        if i + 1 < len(toks) and toks[i][0] == "id" and toks[i][1] == "as":
            alias = unquote_js_str(toks[i + 1][1]) if toks[i + 1][0] == "str" else toks[i + 1][1]
            i += 2
        pairs.append((orig, alias))
    return pairs, i + 1

def extract_pattern_names(toks: list[tuple[str, str, bool, int, int]], i: int) -> tuple[list[str], int]:
    names: list[str] = []
    k, v = toks[i][0], toks[i][1]
    if k == "id":
        return [v], i + 1
    if k == "punct" and v == "{":
        i += 1
        while i < len(toks) and not (toks[i][0] == "punct" and toks[i][1] == "}"):
            if toks[i][0] == "punct" and toks[i][1] == ",":
                i += 1
            elif toks[i][0] == "punct" and toks[i][1] == "...":
                sub, i = extract_pattern_names(toks, i + 1)
                names.extend(sub)
            else:
                prop_k, prop_v = toks[i][0], toks[i][1]
                if prop_k == "punct" and prop_v == "[":
                    d = 1
                    i += 1
                    while i < len(toks) and d > 0:
                        if toks[i][0] == "punct" and toks[i][1] == "[":
                            d += 1
                        elif toks[i][0] == "punct" and toks[i][1] == "]":
                            d -= 1
                        i += 1
                else:
                    i += 1
                if i < len(toks) and toks[i][0] == "punct" and toks[i][1] == ":":
                    sub, i = extract_pattern_names(toks, i + 1)
                    names.extend(sub)
                elif prop_k == "id":
                    names.append(prop_v)
                if i < len(toks) and toks[i][0] == "punct" and toks[i][1] == "=":
                    i = skip_init_expr(toks, i + 1)
        return names, i + 1
    if k == "punct" and v == "[":
        i += 1
        while i < len(toks) and not (toks[i][0] == "punct" and toks[i][1] == "]"):
            if toks[i][0] == "punct" and toks[i][1] == ",":
                i += 1
            elif toks[i][0] == "punct" and toks[i][1] == "...":
                sub, i = extract_pattern_names(toks, i + 1)
                names.extend(sub)
            else:
                sub, i = extract_pattern_names(toks, i)
                names.extend(sub)
                if i < len(toks) and toks[i][0] == "punct" and toks[i][1] == "=":
                    i = skip_init_expr(toks, i + 1)
        return names, i + 1
    return names, i + 1

def skip_init_expr(toks: list[tuple[str, str, bool, int, int]], i: int) -> int:
    d = 0
    while i < len(toks):
        k, v = toks[i][0], toks[i][1]
        if k in ("tpl_head",):
            d += 1
        elif k in ("tpl_end",):
            d -= 1
        elif k == "punct":
            if v in "([{":
                d += 1
            elif v in ")]}":
                if d == 0:
                    return i
                d -= 1
            elif d == 0 and v in (",", ";"):
                return i
        i += 1
    return i

def scan_module_deps(mod_id: str, src: str) -> list[str | None]:
    toks = tokenize_js(src)
    deps: list[str | None] = []
    depth = 0
    i = 0
    while i < len(toks):
        k, v = toks[i][0], toks[i][1]
        if k == "tpl_head":
            depth += 1
        elif k == "tpl_end":
            depth -= 1
        elif k == "punct" and v == "{":
            depth += 1
        elif k == "punct" and v == "}":
            depth = max(0, depth - 1)
        elif depth == 0 and k == "id" and v == "import":
            if i + 1 < len(toks) and not (toks[i + 1][0] == "punct" and toks[i + 1][1] in ("(", ".")):
                if toks[i + 1][0] == "str":
                    deps.append(resolve_boot_spec(mod_id, unquote_js_str(toks[i + 1][1])))
                    i += 2
                    continue
                j = i + 1
                while j < len(toks) and not (toks[j][0] == "id" and toks[j][1] == "from"):
                    j += 1
                if j + 1 < len(toks) and toks[j + 1][0] == "str":
                    deps.append(resolve_boot_spec(mod_id, unquote_js_str(toks[j + 1][1])))
                    i = j + 2
                    continue
        elif depth == 0 and k == "id" and v == "export" and i + 1 < len(toks):
            if toks[i + 1][0] == "punct" and toks[i + 1][1] == "*":
                j = i + 2
                if j + 1 < len(toks) and toks[j][0] == "id" and toks[j][1] == "as":
                    j += 2
                if j + 1 < len(toks) and toks[j][0] == "id" and toks[j][1] == "from" and toks[j + 1][0] == "str":
                    deps.append(resolve_boot_spec(mod_id, unquote_js_str(toks[j + 1][1])))
                    i = j + 2
                    continue
            elif toks[i + 1][0] == "punct" and toks[i + 1][1] == "{":
                _, j = parse_brace_specs(toks, i + 1)
                if j + 1 < len(toks) and toks[j][0] == "id" and toks[j][1] == "from" and toks[j + 1][0] == "str":
                    deps.append(resolve_boot_spec(mod_id, unquote_js_str(toks[j + 1][1])))
                    i = j + 2
                    continue
        i += 1
    return deps

def collect_boot_exports(
    mod_id: str,
    src: str,
    exports_by_mod: dict[str, list[str]],
) -> list[str]:
    toks = tokenize_js(src)
    exports: set[str] = set()
    depth = 0
    i = 0
    while i < len(toks):
        k, v, _, _, _ = toks[i]
        if k == "tpl_head":
            depth += 1
            i += 1
            continue
        if k == "tpl_end":
            depth -= 1
            i += 1
            continue
        if k == "punct" and v == "{":
            depth += 1
            i += 1
            continue
        if k == "punct" and v == "}":
            depth = max(0, depth - 1)
            i += 1
            continue
        if depth == 0 and k == "id" and v == "export" and i + 1 < len(toks):
            nk, nv = toks[i + 1][0], toks[i + 1][1]
            if nk == "punct" and nv == "*":
                j = i + 2
                ns_alias: str | None = None
                if j + 1 < len(toks) and toks[j][0] == "id" and toks[j][1] == "as":
                    ns_alias = unquote_js_str(toks[j + 1][1]) if toks[j + 1][0] == "str" else toks[j + 1][1]
                    j += 2
                dep = resolve_boot_spec(mod_id, unquote_js_str(toks[j + 1][1]))
                assert dep and dep in exports_by_mod, f"unresolved re-export {dep} in {mod_id}"
                if ns_alias:
                    exports.add(ns_alias)
                else:
                    for ename in exports_by_mod[dep]:
                        if ename != "default":
                            exports.add(ename)
                i = j + 2
                continue
            if nk == "punct" and nv == "{":
                pairs, j = parse_brace_specs(toks, i + 1)
                if j + 1 < len(toks) and toks[j][0] == "id" and toks[j][1] == "from" and toks[j + 1][0] == "str":
                    dep = resolve_boot_spec(mod_id, unquote_js_str(toks[j + 1][1]))
                    assert dep and dep in exports_by_mod, f"unresolved re-export {dep} in {mod_id}"
                    i = j + 2
                else:
                    i = j
                for _, alias in pairs:
                    exports.add(alias)
                continue
            if nk == "id" and nv == "default":
                exports.add("default")
                i += 2
                continue
            if nk == "id" and nv in ("function", "class", "async"):
                name_idx = i + 2
                if nv == "async":
                    name_idx += 1
                if name_idx < len(toks) and toks[name_idx][0] == "punct" and toks[name_idx][1] == "*":
                    name_idx += 1
                exports.add(toks[name_idx][1])
                i += 2
                continue
            if nk == "id" and nv in ("const", "let", "var"):
                j = i + 2
                while j < len(toks):
                    names, j = extract_pattern_names(toks, j)
                    exports.update(names)
                    if j < len(toks) and toks[j][0] == "punct" and toks[j][1] == "=":
                        j = skip_init_expr(toks, j + 1)
                    if j < len(toks) and toks[j][0] == "punct" and toks[j][1] == ",":
                        j += 1
                        continue
                    break
                i = j
                continue
        i += 1
    return sorted(exports)

def collect_v2_core_modules() -> dict[str, pathlib.Path]:
    mods: dict[str, pathlib.Path] = {}
    core_dir = ui_dir / "core"
    core_dist = core_dir / "dist"
    if core_dist.is_dir():
        for p in sorted(core_dist.rglob("*.js")):
            rel = p.relative_to(core_dist).as_posix()
            mods[f"core/{rel}"] = p
    if core_dir.is_dir():
        for sub in sorted(d for d in core_dir.iterdir() if d.is_dir() and d.name not in ("dist", "tests")):
            sdist = sub / "dist"
            if not sdist.is_dir():
                continue
            for p in sorted(sdist.glob("*.js")):
                mods.setdefault(f"core/{sub.name}/{p.name}", p)
    return mods

def build_boot_js(
    theme_mods: dict[str, pathlib.Path], core_mods: dict[str, pathlib.Path]
) -> tuple[bytes, list[pathlib.Path]]:
    candidate_paths: dict[str, pathlib.Path] = {}
    for mid, p in sorted(theme_mods.items()):
        candidate_paths[mid] = p
    for mid, p in sorted(core_mods.items()):
        if mid not in BOOT_CORE_MODULES:
            continue
        candidate_paths[mid] = p
    candidates = {mid: p.read_text(encoding="utf-8") for mid, p in candidate_paths.items()}

    # Fail closed if any @imp/theme or BOOT_CORE_MODULES candidate imports an unbundled dependency.
    raw_deps = {mid: scan_module_deps(mid, src) for mid, src in candidates.items()}
    for mid, deps in sorted(raw_deps.items()):
        missing = sorted({d if d is not None else "<unresolvable>" for d in deps if d is None or d not in candidates})
        if missing:
            raise SystemExit(
                f"  ✗ Boot bundle module {mid} imports non-boot dependency {missing}; "
                "keep @imp/theme and BOOT_CORE_MODULES self-contained"
            )

    deps_map = {mid: sorted({d for d in deps if d is not None and d != mid}) for mid, deps in raw_deps.items()}
    rev: dict[str, list[str]] = {mid: [] for mid in candidates}
    indeg: dict[str, int] = {mid: len(deps_map[mid]) for mid in candidates}
    for mid, deps in deps_map.items():
        for d in deps:
            rev[d].append(mid)

    def sort_key(mid: str) -> tuple[int, str]:
        return (0 if mid.startswith("theme/") else 1, mid)

    heap = [sort_key(mid) for mid, deg in indeg.items() if deg == 0]
    heapq.heapify(heap)
    order: list[str] = []
    while heap:
        _, mid = heapq.heappop(heap)
        order.append(mid)
        for nxt in rev[mid]:
            indeg[nxt] -= 1
            if indeg[nxt] == 0:
                heapq.heappush(heap, sort_key(nxt))
    if len(order) != len(candidates):
        cycle = sorted(m for m, d in indeg.items() if d > 0)
        raise SystemExit(f"  ✗ Intra-boot ESM dependency cycle detected: {cycle}")

    var_by_mod = {mid: f"__imp_m{idx}" for idx, mid in enumerate(order)}
    exports_by_mod: dict[str, list[str]] = {}
    import_lines: list[str] = []
    chunks: list[str] = []
    for idx, mid in enumerate(order):
        exps = collect_boot_exports(mid, candidates[mid], exports_by_mod)
        exports_by_mod[mid] = exps
        # Emit one spaced static import per line so line-based ESM scanners
        # (asset_pack.rs and perf_ratchet.sh) trace the full boot closure, and
        # project exact sorted frozen getter namespaces so union-exported
        # esm_bundle.rs chunks never leak sibling exports through boot.js.
        if not exps:
            import_lines.append(f"import './{mid}';")
            chunks.append(f"const {var_by_mod[mid]}=Object.freeze({{}});")
            continue
        ns = f"__imp_n{idx}"
        import_lines.append(f"import * as {ns} from './{mid}';")
        getters: list[str] = []
        for ename in exps:
            if re.fullmatch(r"[A-Za-z_$][A-Za-z0-9_$]*", ename):
                getters.append(f"get {ename}(){{return {ns}.{ename};}}")
            else:
                q = json.dumps(ename)
                getters.append(f"get {q}(){{return {ns}[{q}];}}")
        chunks.append(f"const {var_by_mod[mid]}=Object.freeze({{{','.join(getters)}}});")

    if "theme/index.js" in var_by_mod:
        chunks.append(f"export const theme={var_by_mod['theme/index.js']};")
    else:
        chunks.append("export const theme=Object.freeze({});")

    if "core/index.js" in var_by_mod:
        chunks.append(f"export const core={var_by_mod['core/index.js']};")
    else:
        core_entries: list[str] = []
        for mid in sorted(m for m in order if m.startswith("core/")):
            stem = mid[len("core/"):-len(".js")]
            key = stem if re.fullmatch(r"[A-Za-z_$][A-Za-z0-9_$]*", stem) else json.dumps(stem)
            core_entries.append(f"{key}:{var_by_mod[mid]}")
        chunks.append(f"export const core=Object.freeze({{{','.join(core_entries)}}});")

    mod_entries = ",".join(f"{json.dumps(mid)}:{var_by_mod[mid]}" for mid in order)
    chunks.append(f"export const modules=Object.freeze({{{mod_entries}}});")

    minified = minify_js("\n".join(chunks))
    header = "// Code generated by tsc from clients/web/theme/index.ts (packed by build_frontend.sh). DO NOT EDIT.\n// @generated\n"
    imports_block = ("\n".join(import_lines) + "\n") if import_lines else ""
    return (header + imports_block + minified + "\n").encode("utf-8"), [candidate_paths[m] for m in order]

def extract_theme_bootstrap(theme_js_path: pathlib.Path) -> str:
    src = theme_js_path.read_text(encoding="utf-8")

    def _export_local(exported: str) -> str:
        m_alias = re.search(
            rf"\bexport\s*\{{[^}}]*?(?<![A-Za-z0-9_$])([A-Za-z_$][A-Za-z0-9_$]*)\s+as\s+{re.escape(exported)}(?![A-Za-z0-9_$])",
            src,
        )
        return m_alias.group(1) if m_alias else exported

    key_local = re.escape(_export_local("THEME_STORAGE_KEY"))
    fn_local = re.escape(_export_local("getThemeBootstrapScript"))
    m_key = re.search(
        rf"^(?:export\s+)?const\s+{key_local}\s*=\s*('[^']+'|\"[^\"]+\")\s*;",
        src,
        re.M,
    )
    if not m_key:
        raise SystemExit("  ✗ Missing THEME_STORAGE_KEY in clients/web/theme/dist/theme.js")
    storage_key = ast.literal_eval(m_key.group(1))
    m_fn = re.search(
        rf"(?:^|(?<=[;}}]))(?:export\s+)?function\s+{fn_local}\s*\(\s*([A-Za-z_$][A-Za-z0-9_$]*)(?![A-Za-z0-9_$])[\s\S]*?return\s*\[([\s\S]*?)\]\.join\(('\\n'|\"\\n\")\)\s*[;}}]",
        src,
        re.M,
    )
    if not m_fn:
        raise SystemExit("  ✗ Missing getThemeBootstrapScript() array in clients/web/theme/dist/theme.js")
    param_name = m_fn.group(1)
    arr_src = m_fn.group(2).replace(f"JSON.stringify({param_name})", repr(json.dumps(storage_key)))
    toks = tokenize_js(arr_src)
    lines: list[str] = []
    cur: list[str] = []
    for k, v, _, _, _ in toks:
        if k == "punct" and v == ",":
            if cur:
                lines.append("".join(cur))
                cur = []
        elif k == "punct" and v == "+":
            continue
        elif k == "str":
            cur.append(unquote_js_str(v))
        else:
            raise SystemExit(f"  ✗ Non-literal token `{v}` in getThemeBootstrapScript()")
    if cur:
        lines.append("".join(cur))
    script = "\n".join(lines)
    if not script or len(lines) > 14 or "</script" in script.lower() or storage_key not in script:
        raise SystemExit("  ✗ Invalid THEME_BOOTSTRAP_SCRIPT extracted from clients/web/theme/dist/theme.js")
    return script

def gz_len(data: bytes) -> int:
    return len(gzip.compress(data, compresslevel=9, mtime=0))

def manifest_entry(data: bytes, mime: str) -> dict[str, object]:
    digest = hashlib.sha256(data).hexdigest()
    return {
        "bytes": len(data),
        "gzip_bytes": gz_len(data),
        "mime": mime,
        "sha16": digest[:16],
        "sha256": digest,
    }

theme_css = pack_css(["layers.css", "scales.css", "tokens.css", "themes/default.css"])
boot_css = pack_css(["layers.css", "reset.css", "base.css"])

theme_css_gz = gz_len(theme_css)
if theme_css_gz > THEME_CSS_BUDGET_GZ:
    raise SystemExit(f"  ✗ clients/web/dist/theme.css {theme_css_gz}B gz exceeds {THEME_CSS_BUDGET_GZ}B (4KiB) budget")
boot_css_gz = gz_len(boot_css)
if boot_css_gz > BOOT_CSS_BUDGET_GZ:
    raise SystemExit(f"  ✗ clients/web/dist/boot.css {boot_css_gz}B gz exceeds {BOOT_CSS_BUDGET_GZ}B (8KiB) budget")

theme_mods: dict[str, pathlib.Path] = {}
theme_dist = ui_dir / "theme" / "dist"
if theme_dist.is_dir():
    for p in sorted(theme_dist.glob("*.js")):
        theme_mods[f"theme/{p.name}"] = p
core_mods = collect_v2_core_modules()
boot_js, boot_closure_paths = build_boot_js(theme_mods, core_mods)
boot_closure_blobs = [boot_js, *(p.read_bytes() for p in boot_closure_paths)]
critical_boot_gz = theme_css_gz + boot_css_gz + sum(gz_len(b) for b in boot_closure_blobs)
critical_boot_concat_gz = theme_css_gz + boot_css_gz + gz_len(b"\n".join(boot_closure_blobs))
if critical_boot_gz > CRITICAL_BOOT_BUDGET_GZ or critical_boot_concat_gz > CRITICAL_BOOT_BUDGET_GZ:
    raise SystemExit(
        f"  ✗ critical boot pack (theme.css + boot.css + boot.js closure) "
        f"{critical_boot_gz}B per-file / {critical_boot_concat_gz}B concat gz "
        f"exceeds {CRITICAL_BOOT_BUDGET_GZ}B (30KiB) budget"
    )

theme_js_file = theme_dist / "theme.js"
if not theme_js_file.is_file():
    raise SystemExit("  ✗ Missing compiled clients/web/theme/dist/theme.js")
theme_bootstrap = extract_theme_bootstrap(theme_js_file)

# Standalone static-shell loader for GET /shell.html (specs/offline.md §4.1), compiled from clients/web/shell/shell_boot.ts.
# Kept outside clients/web/core/ and clients/web/dist/boot.js so critical-boot and @imp/core budgets stay tight.
shell_boot_compiled = pathlib.Path(sys.argv[3]) / "shell_boot" / "shell" / "shell_boot.js"
if not shell_boot_compiled.is_file():
    raise SystemExit("  ✗ Missing compiled clients/web/shell/shell_boot.ts output")
shell_boot_min = (
    minify_js(shell_boot_compiled.read_text(encoding="utf-8"))
    .strip()
    .replace("'./direct_store_boot.js'", "'./shell/direct_store_boot.js'")
    .replace('"./direct_store_boot.js"', '"./shell/direct_store_boot.js"')
)
shell_boot_js = (
    "// Code generated by tsc from clients/web/shell/shell_boot.ts. DO NOT EDIT.\n"
    "// @generated\n"
    + shell_boot_min
    + "\n"
).encode("utf-8")

assets: dict[str, dict[str, object]] = {
    "ui/boot.css": manifest_entry(boot_css, "text/css; charset=utf-8"),
    "ui/boot.js": manifest_entry(boot_js, "text/javascript; charset=utf-8"),
    "ui/shell_boot.js": manifest_entry(shell_boot_js, "text/javascript; charset=utf-8"),
    "ui/theme.css": manifest_entry(theme_css, "text/css; charset=utf-8"),
}
embed_sources: dict[str, str] = {
    "ui/boot.css": "boot.css",
    "ui/boot.js": "boot.js",
    "ui/shell_boot.js": "shell_boot.js",
    "ui/theme.css": "theme.css",
}
for mid, p in sorted(theme_mods.items()):
    key = f"ui/{mid}"
    assets[key] = manifest_entry(p.read_bytes(), "text/javascript; charset=utf-8")
    embed_sources[key] = f"../{p.relative_to(ui_dir).as_posix()}"
for css_p in sorted((ui_dir / "theme").glob("*.css")):
    key = f"ui/theme/{css_p.name}"
    assets[key] = manifest_entry(css_p.read_bytes(), "text/css; charset=utf-8")
    embed_sources[key] = f"../{css_p.relative_to(ui_dir).as_posix()}"
for css_p in sorted((ui_dir / "theme" / "themes").glob("*.css")):
    key = f"ui/theme/themes/{css_p.name}"
    assets[key] = manifest_entry(css_p.read_bytes(), "text/css; charset=utf-8")
    embed_sources[key] = f"../{css_p.relative_to(ui_dir).as_posix()}"
for mid, p in sorted(core_mods.items()):
    key = f"ui/{mid}"
    assets[key] = manifest_entry(p.read_bytes(), "text/javascript; charset=utf-8")
    embed_sources[key] = f"../{p.relative_to(ui_dir).as_posix()}"
# Pack v2 Light-DOM components (every clients/web/components/*.css and every compiled clients/web/components/dist/*.js).
comp_dir = ui_dir / "components"
if comp_dir.is_dir():
    for css_p in sorted(comp_dir.glob("*.css")):
        css_key = f"ui/components/{css_p.name}"
        assets[css_key] = manifest_entry(css_p.read_bytes(), "text/css; charset=utf-8")
        embed_sources[css_key] = f"../{css_p.relative_to(ui_dir).as_posix()}"
    comp_dist = comp_dir / "dist"
    if comp_dist.is_dir():
        for js_p in sorted(comp_dist.glob("*.js")):
            js_key = f"ui/components/{js_p.name}"
            assets[js_key] = manifest_entry(js_p.read_bytes(), "text/javascript; charset=utf-8")
            embed_sources[js_key] = f"../{js_p.relative_to(ui_dir).as_posix()}"
shell_dist = ui_dir / "shell" / "dist"
if shell_dist.is_dir():
    for js_p in sorted(shell_dist.glob("*.js")):
        js_key = f"ui/shell/{js_p.name}"
        assets[js_key] = manifest_entry(js_p.read_bytes(), "text/javascript; charset=utf-8")
        embed_sources[js_key] = f"../{js_p.relative_to(ui_dir).as_posix()}"

# Enforce clients/web/SPEC.md §1.1–§1.2: zero gallery or plugin entries in public /assets/<sha16>/ui/*.
generated_docs: dict[str, dict[str, object]] = {}
preserved_dist_files: set[str] = set()
cem_fp = dist_dir / "custom-elements.json"
llms_fp = dist_dir / "llms.txt"
if cem_fp.is_file():
    cem_bytes = cem_fp.read_bytes()
    generated_docs["custom-elements.json"] = manifest_entry(cem_bytes, "application/json")
    preserved_dist_files.add("custom-elements.json")
if llms_fp.is_file():
    llms_bytes = llms_fp.read_bytes()
    generated_docs["llms.txt"] = manifest_entry(llms_bytes, "text/plain; charset=utf-8")
    preserved_dist_files.add("llms.txt")

for key in assets:
    if not key.startswith("ui/") or key.startswith("ui/gallery/") or ".." in key.split("/"):
        raise SystemExit(f"  ✗ Forbidden asset key in asset_manifest.json: {key}")

manifest_hash = compute_asset_manifest_hash(assets)
manifest_obj: dict[str, object] = {
    "asset_manifest_hash": manifest_hash,
    "assets": dict(sorted(assets.items())),
    "schema_version": 1,
    "theme_bootstrap": theme_bootstrap,
    "ui_version": manifest_hash,
}
if generated_docs:
    manifest_obj["generated_docs"] = dict(sorted(generated_docs.items()))
manifest_bytes = (json.dumps(manifest_obj, indent=2, sort_keys=True, ensure_ascii=True) + "\n").encode("utf-8")

embed_lines = [
    "// @generated by clients/web/scripts/build_frontend.sh — do not edit by hand.",
    "&[",
]
for key in sorted(embed_sources):
    src_rel = embed_sources[key]
    embed_lines.append(
        f'    EmbeddedUiAsset {{ path: {json.dumps(key)}, bytes: include_bytes!({json.dumps(src_rel)}) }},'
    )
embed_lines.append("]")
embedded_assets_bytes = ("\n".join(embed_lines) + "\n").encode("utf-8")

def csp_sha256(src: str) -> str:
    return "'sha256-" + base64.b64encode(hashlib.sha256(src.encode("utf-8")).digest()).decode("ascii") + "'"

def extract_rust_str_const(rs_path: pathlib.Path, name: str) -> str:
    src = rs_path.read_text(encoding="utf-8")
    m = re.search(rf'\bconst\s+{re.escape(name)}\s*:\s*&str\s*=\s*"((?:[^"\\]|\\[\s\S])*)"\s*;', src)
    if not m:
        raise SystemExit(f"  ✗ Missing {name} in {rs_path}")
    body = re.sub(r"\\\r?\n[ \t]*", "", m.group(1))
    return body.replace('\\"', '"').replace("\\\\", "\\")

asset_pack_rs = ui_dir / "src" / "asset_pack.rs"
shell_skeleton_css = extract_rust_str_const(asset_pack_rs, "SHELL_SKELETON_CSS")
shell_skeleton_html = extract_rust_str_const(asset_pack_rs, "SHELL_SKELETON_HTML")

static_importmap = json.dumps(
    {
        "imports": {
            "@imp/theme": f"./assets/{manifest_hash}/ui/theme/index.js",
            "@imp/core/": f"./assets/{manifest_hash}/ui/core/",
            "@imp/components/": f"./assets/{manifest_hash}/ui/components/",
        }
    },
    separators=(",", ":"),
)
static_csp = (
    f"default-src 'self'; script-src 'self' {csp_sha256(theme_bootstrap)} {csp_sha256(static_importmap)}; "
    f"style-src 'self' {csp_sha256(shell_skeleton_css)}; img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self'; connect-src 'self'; "
    "worker-src 'self'; frame-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'"
)
shell_html_bytes = (
    "<!doctype html>\n"
    '<html lang="en" dir="ltr" data-theme="terminal-one-dark" data-scheme="dark">\n'
    "<head>\n"
    '  <meta charset="utf-8">\n'
    '  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content">\n'
    f'  <meta http-equiv="Content-Security-Policy" content="{static_csp}">\n'
    '  <meta name="color-scheme" content="dark">\n'
    '  <meta name="theme-color" content="#282c34">\n'
    f'  <meta name="imp-asset-manifest" content="{manifest_hash}">\n'
    f'  <meta name="imp-ui-build-id" content="{manifest_hash}">\n'
    '  <meta name="imp-instance-id" content="">\n'
    '  <meta name="imp-base-path" content="">\n'
    '  <meta name="imp-static-shell" content="1">\n'
    "  <title>Impromptu</title>\n"
    '  <link rel="manifest" href="./manifest.webmanifest" crossorigin="use-credentials">\n'
    f"  <script>{theme_bootstrap}</script>\n"
    f'  <script type="importmap">{static_importmap}</script>\n'
    f"  <style>{shell_skeleton_css}</style>\n"
    f'  <link rel="stylesheet" href="./assets/{manifest_hash}/ui/bundle.css" data-imp-ui-bundle="1">\n'
    "</head>\n"
    "<body>\n"
    f'  <div id="imp-root" data-imp-shell="mvp">{shell_skeleton_html}</div>\n'
    f'  <script type="module" src="./assets/{manifest_hash}/ui/shell_boot.js"></script>\n'
    "</body>\n"
    "</html>\n"
).encode("utf-8")

expected_outputs: dict[str, bytes] = {
    "asset_manifest.json": manifest_bytes,
    "boot.css": boot_css,
    "boot.js": boot_js,
    "embedded_assets.in": embedded_assets_bytes,
    "shell.html": shell_html_bytes,
    "shell_boot.js": shell_boot_js,
    "theme.css": theme_css,
}

def write_bytes_atomic(path: pathlib.Path, data: bytes) -> None:
    tmp = path.with_name(f".{path.name}.{os.getpid()}.tmp")
    try:
        tmp.write_bytes(data)
        os.replace(tmp, path)
    finally:
        if tmp.exists():
            tmp.unlink()

drift = False
if check_only:
    for fname, want in expected_outputs.items():
        fp = dist_dir / fname
        if not fp.is_file() or fp.read_bytes() != want:
            print(f"  ✗ Frontend asset pack drift detected: clients/web/dist/{fname} (run clients/web/scripts/build_frontend.sh)", file=sys.stderr)
            drift = True
    if dist_dir.is_dir():
        for extra in sorted(p for p in dist_dir.rglob("*") if p.is_file()):
            rel = extra.relative_to(dist_dir).as_posix()
            if rel not in expected_outputs and rel not in preserved_dist_files:
                print(f"  ✗ Stale/orphaned packed asset: clients/web/dist/{rel}", file=sys.stderr)
                drift = True
    if drift:
        raise SystemExit(1)
else:
    dist_dir.mkdir(parents=True, exist_ok=True)
    for fname, want in expected_outputs.items():
        fp = dist_dir / fname
        if not fp.is_file() or fp.read_bytes() != want:
            write_bytes_atomic(fp, want)
    for extra in sorted(p for p in dist_dir.rglob("*") if p.is_file()):
        rel = extra.relative_to(dist_dir).as_posix()
        if rel not in expected_outputs and rel not in preserved_dist_files:
            extra.unlink()
PY
}

if [[ "${CHECK_ONLY}" == "1" ]]; then
  check_stale_dist_dir "clients/web/theme/dist"
  check_stale_dist_dir "clients/web/components/dist"
  check_stale_dist_dir "clients/web/core/dist"
  check_stale_dist_dir "clients/web/shell/dist"
  if [[ -d "${ROOT}/clients/web/core" ]]; then
    while IFS= read -r -d '' cdist; do
      check_stale_dist_dir "${cdist#${ROOT}/}"
    done < <(find "${ROOT}/clients/web/core" -mindepth 2 -maxdepth 2 -type d -name 'dist' -print0 | LC_ALL=C sort -z)
  fi
  if [[ -d "${ROOT}/agent/ui/dist" ]]; then
    check_stale_dist_dir "agent/ui/dist"
  fi
  if [[ -d "${ROOT}/packages" ]]; then
    while IFS= read -r -d '' pdist; do
      check_stale_dist_dir "${pdist#${ROOT}/}"
    done < <(find "${ROOT}/packages" -mindepth 3 -maxdepth 3 -type d -path '*/ui/dist' -print0 | LC_ALL=C sort -z)
  fi
  if ! run_gen_cem; then
    DRIFT=1
  fi
  if ! pack_v2_assets; then
    DRIFT=1
  fi
  if [[ "${DRIFT}" -ne 0 ]]; then
    exit 1
  fi
  echo "  ✓ TypeScript strict typecheck + frontend dist/ & asset_manifest.json check passed (${#TS_SOURCES[@]} files)"
else
  run_gen_cem
  pack_v2_assets
  echo "  ✓ Compiled ${#TS_SOURCES[@]} TypeScript frontend file(s) into dist/ and packed clients/web/dist/asset_manifest.json"
fi
