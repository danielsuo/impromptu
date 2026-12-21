#!/usr/bin/env bash
# Compile and typecheck all Impromptu TypeScript frontend sources into dist/*.js.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
CHECK_ONLY=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --check)
      CHECK_ONLY=1
      shift
      ;;
    --root)
      ROOT="$(cd "$2" && pwd)"
      shift 2
      ;;
    -h|--help)
      cat <<'EOF'
Usage: ui/scripts/build_frontend.sh [--check] [--root <DIR>]

Typecheck all frontend TypeScript sources with strict tsconfig and emit or
verify generated JavaScript artifacts under dist/.

Env overrides:
  TSC_BIN   Path to tsc executable or tsc script
  NODE_BIN  Optional Node.js binary used to execute TSC_BIN
EOF
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

run_tsc() {
  if [[ -n "${TSC_BIN:-}" ]]; then
    if [[ -n "${NODE_BIN:-}" ]]; then
      "${NODE_BIN}" "${TSC_BIN}" "$@"
    else
      "${TSC_BIN}" "$@"
    fi
  elif command -v tsc >/dev/null 2>&1; then
    tsc "$@"
  elif command -v npx >/dev/null 2>&1; then
    npx --no-install tsc "$@"
  else
    echo 'Missing TypeScript compiler (tsc in PATH or TSC_BIN)' >&2
    return 127
  fi
}

run_gen_cem() {
  local gen="${ROOT}/ui/scripts/gen_cem.ts"
  [[ -f "${gen}" && -f "${ROOT}/ui/theme/theme.ts" && -d "${ROOT}/ui/components" ]] || return 0
  local has_v2_css
  has_v2_css="$(find "${ROOT}/ui/components" -maxdepth 1 -type f -name '*.css' -print -quit 2>/dev/null || true)"
  [[ -n "${has_v2_css}" ]] || return 0
  local node_cmd=""
  if [[ -n "${NODE_BIN:-}" ]]; then
    node_cmd="${NODE_BIN}"
  elif command -v node >/dev/null 2>&1; then
    node_cmd="$(command -v node)"
  elif [[ -n "${TSC_BIN:-}" && -x "$(dirname "${TSC_BIN}")/node" ]]; then
    node_cmd="$(dirname "${TSC_BIN}")/node"
  else
    echo 'Missing Node.js runtime for ui/scripts/gen_cem.ts (node in PATH or NODE_BIN)' >&2
    return 127
  fi
  if [[ "${CHECK_ONLY}" == "1" ]]; then
    "${node_cmd}" --experimental-strip-types --no-warnings "${gen}" --check --root "${ROOT}"
  else
    "${node_cmd}" --experimental-strip-types --no-warnings "${gen}" --root "${ROOT}"
  fi
}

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
  run_tsc "$@" >"${log_file}" 2>&1 &
  TSC_PIDS+=("$!")
  TSC_LOGS+=("${log_file}")
  TSC_LABELS+=("${label}")
}

launch_tsc "main" -p "${ROOT}/tsconfig.json" --noEmit false --outDir "${TMP_OUT}/main" --rootDir "${ROOT}"
if [[ -f "${ROOT}/ui/theme/tsconfig.json" ]]; then
  launch_tsc "theme" -p "${ROOT}/ui/theme/tsconfig.json" --noEmit false --outDir "${TMP_OUT}/theme" --rootDir "${ROOT}/ui/theme"
fi
if [[ -f "${ROOT}/ui/core/tsconfig.sw.json" && -f "${ROOT}/ui/core/sw.ts" ]]; then
  launch_tsc "core_sw" -p "${ROOT}/ui/core/tsconfig.sw.json" --noEmit false --outDir "${TMP_OUT}/core_sw" --rootDir "${ROOT}/ui/core"
fi
if [[ -f "${ROOT}/ui/gallery/tsconfig.json" ]]; then
  launch_tsc "gallery" -p "${ROOT}/ui/gallery/tsconfig.json" --noEmit false --outDir "${TMP_OUT}/gallery" --rootDir "${ROOT}/ui"
fi
if [[ -d "${ROOT}/plugins" ]]; then
  while IFS= read -r -d '' ptsconfig; do
    pui_dir="$(dirname "${ptsconfig}")"
    pname="$(basename "$(dirname "${pui_dir}")")"
    launch_tsc "plugin_${pname}" -p "${ptsconfig}" --noEmit false --outDir "${TMP_OUT}/plugin_ui/${pname}" --rootDir "${ROOT}"
  done < <(find "${ROOT}/plugins" -mindepth 3 -maxdepth 3 -type f -path '*/ui/tsconfig.json' -print0 | LC_ALL=C sort -z)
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

collect_ts_dir "ui/theme"
collect_ts_dir "ui/components"
collect_ts_dir "ui/core"
if [[ -d "${ROOT}/ui/core" ]]; then
  while IFS= read -r -d '' cdir; do
    case "$(basename "${cdir}")" in
      dist|tests) continue ;;
    esac
    collect_ts_dir "${cdir#${ROOT}/}"
  done < <(find "${ROOT}/ui/core" -mindepth 1 -maxdepth 1 -type d -print0 | LC_ALL=C sort -z)
fi
if [[ -d "${ROOT}/plugins" ]]; then
  while IFS= read -r -d '' ptsconfig; do
    pui_dir="$(dirname "${ptsconfig}")"
    collect_ts_dir "${pui_dir#${ROOT}/}"
  done < <(find "${ROOT}/plugins" -mindepth 3 -maxdepth 3 -type f -path '*/ui/tsconfig.json' -print0 | LC_ALL=C sort -z)
fi

if [[ "${#TS_SOURCES[@]}" -eq 0 ]]; then
  echo "  ✗ No TypeScript frontend sources found under ${ROOT}" >&2
  exit 1
fi

EXPECTED_SRCS="|"
DRIFT=0
for src_rel in "${TS_SOURCES[@]}"; do
  EXPECTED_SRCS+="${src_rel}|"
  dir_rel="$(dirname "${src_rel}")"
  stem="$(basename "${src_rel}" .ts)"
  dst_rel="${dir_rel}/dist/${stem}.js"
  if [[ "${src_rel}" == "ui/core/sw.ts" && -f "${TMP_OUT}/core_sw/sw.js" ]]; then
    compiled="${TMP_OUT}/core_sw/sw.js"
  elif [[ "${src_rel}" == ui/theme/* && -f "${TMP_OUT}/theme/${stem}.js" ]]; then
    compiled="${TMP_OUT}/theme/${stem}.js"
  elif [[ "${src_rel}" == plugins/*/ui/* ]]; then
    pname="${src_rel#plugins/}"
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
  stage="${TMP_OUT}/staged.js"
  {
    printf '%s\n' "${banner}"
    printf '%s\n' "// @generated"
    if [[ "${src_rel}" == plugins/*/ui/* ]]; then
      sed -E \
        -e "s#(from '(\./|\.\./)+[a-z0-9_/]+)';#\1.js';#g" \
        -e "s#(from '@imp/(core|components)/[a-z0-9_/]+)';#\1.js';#g" \
        -e "s#^(import '@imp/(core|components)/[a-z0-9_/]+)';#\1.js';#g" \
        -e "s#(import\('@imp/(core|components)/[a-z0-9_/]+)'\)#\1.js')#g" \
        -e "s#(import\('(\./|\.\./)+[a-z0-9_/]+)'\)#\1.js')#g" \
        "${compiled}"
    elif [[ "${src_rel}" == ui/theme/* || "${src_rel}" == ui/components/* || "${src_rel}" == ui/core/* ]]; then
      sed -E "s#(from '(\./|\.\./)+[a-z0-9_/]+)';#\1.js';#g" "${compiled}"
    else
      cat "${compiled}"
    fi
  } > "${stage}"

  dst="${ROOT}/${dst_rel}"
  if [[ "${CHECK_ONLY}" == "1" ]]; then
    if [[ ! -f "${dst}" ]] || ! cmp -s "${stage}" "${dst}"; then
      echo "  ✗ Frontend dist drift detected: ${dst_rel} (run ui/scripts/build_frontend.sh)" >&2
      DRIFT=1
    fi
  else
    if [[ ! -f "${dst}" ]] || ! cmp -s "${stage}" "${dst}"; then
      mkdir -p "$(dirname "${dst}")"
      cp "${stage}" "${dst}"
    fi
  fi
done

# Sync/check paired plugin `ui/dist/*.css` mirrors (e.g. `plugins/swarm/ui/dist/*.css`)
# when a plugin ships compiled stylesheets alongside its `ui/dist/*.js` bundle.
if [[ -d "${ROOT}/plugins" ]]; then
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
        echo "  ✗ Frontend dist drift detected: ${rel_dist} (run ui/scripts/build_frontend.sh)" >&2
        DRIFT=1
      else
        cp "${psrc_css}" "${pdist_css}"
      fi
    fi
  done < <(find "${ROOT}/plugins" -mindepth 4 -maxdepth 4 -type f -path '*/ui/dist/*.css' -print0 | LC_ALL=C sort -z)
fi

# Emit/check the dev-only Component Gallery module map (`ui/gallery/dist/dev_modules.json`)
# served strictly by `/__gallery/*` when `hot_reload` is active. Excluded from production
# `ui/dist/asset_manifest.json` and `ui/dist/embedded_assets.in` (ui/SPEC.md §§1.1, 1.2, 8.4).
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
  GALLERY_DST="${ROOT}/ui/gallery/dist/dev_modules.json"
  if [[ "${CHECK_ONLY}" == "1" ]]; then
    if [[ ! -f "${GALLERY_DST}" ]] || ! cmp -s "${GALLERY_STAGE}" "${GALLERY_DST}"; then
      echo "  ✗ Frontend dist drift detected: ui/gallery/dist/dev_modules.json (run ui/scripts/build_frontend.sh)" >&2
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
  [[ -f "${ROOT}/ui/theme/tokens.css" ]] || return 0
  PYTHONDONTWRITEBYTECODE=1 python3 - "${ROOT}" "${CHECK_ONLY}" <<'PY'
import ast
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
ui_dir = root / "ui"
dist_dir = ui_dir / "dist"

sys.path.insert(0, str(root / "verifiers"))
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
# Zero-dep first-paint @imp/core reactive/queue kernel packed with @imp/theme into ui/dist/boot.js
# so critical boot (index.html + theme.css + boot.css + boot.js) stays strictly <= 30 KiB gz.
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

def opt_semi(toks: list[tuple[str, str, bool, int, int]], idx: int) -> int:
    if idx < len(toks) and toks[idx][0] == "punct" and toks[idx][1] == ";":
        return toks[idx][4]
    return toks[idx - 1][4]

def transform_boot_module(
    mod_id: str,
    src: str,
    var_by_mod: dict[str, str],
    exports_by_mod: dict[str, dict[str, str]],
) -> tuple[str, dict[str, str]]:
    toks = tokenize_js(src)
    edits: list[tuple[int, int, str]] = []
    exports: dict[str, str] = {}
    depth = 0
    i = 0
    while i < len(toks):
        k, v, _, s, e = toks[i]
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
        if depth == 0 and k == "id" and v == "import" and i + 1 < len(toks):
            nk, nv = toks[i + 1][0], toks[i + 1][1]
            if nk == "punct" and nv in ("(", "."):
                i += 1
                continue
            if nk == "str":
                edits.append((s, opt_semi(toks, i + 2), ""))
                i += 2
                continue
            j = i + 1
            bindings: list[str] = []
            def_name: str | None = None
            ns_name: str | None = None
            named: list[tuple[str, str]] = []
            if toks[j][0] == "id" and toks[j][1] != "from":
                def_name = toks[j][1]
                j += 1
                if j < len(toks) and toks[j][0] == "punct" and toks[j][1] == ",":
                    j += 1
            if j < len(toks) and toks[j][0] == "punct" and toks[j][1] == "*":
                ns_name = toks[j + 2][1]
                j += 3
            elif j < len(toks) and toks[j][0] == "punct" and toks[j][1] == "{":
                named, j = parse_brace_specs(toks, j)
            assert toks[j][1] == "from" and toks[j + 1][0] == "str", f"malformed import in {mod_id}"
            dep = resolve_boot_spec(mod_id, unquote_js_str(toks[j + 1][1]))
            assert dep and dep in var_by_mod, f"unresolved boot dep {dep} in {mod_id}"
            dvar = var_by_mod[dep]
            if def_name:
                bindings.append(f"const {def_name}={dvar}.default;")
            if ns_name:
                bindings.append(f"const {ns_name}={dvar};")
            if named:
                fields = ",".join(o if o == a else f"{o}:{a}" for o, a in named)
                bindings.append(f"const {{{fields}}}={dvar};")
            edits.append((s, opt_semi(toks, j + 2), "".join(bindings)))
            i = j + 2
            continue
        if depth == 0 and k == "id" and v == "export" and i + 1 < len(toks):
            nk, nv, _, ns, ne = toks[i + 1]
            if nk == "punct" and nv == "*":
                j = i + 2
                ns_alias: str | None = None
                if j + 1 < len(toks) and toks[j][0] == "id" and toks[j][1] == "as":
                    ns_alias = unquote_js_str(toks[j + 1][1]) if toks[j + 1][0] == "str" else toks[j + 1][1]
                    j += 2
                dep = resolve_boot_spec(mod_id, unquote_js_str(toks[j + 1][1]))
                assert dep and dep in var_by_mod, f"unresolved re-export {dep} in {mod_id}"
                dvar = var_by_mod[dep]
                if ns_alias:
                    exports[ns_alias] = dvar
                else:
                    for ename in exports_by_mod[dep]:
                        if ename != "default":
                            exports[ename] = f"{dvar}.{ename}"
                edits.append((s, opt_semi(toks, j + 2), ""))
                i = j + 2
                continue
            if nk == "punct" and nv == "{":
                pairs, j = parse_brace_specs(toks, i + 1)
                if j + 1 < len(toks) and toks[j][0] == "id" and toks[j][1] == "from" and toks[j + 1][0] == "str":
                    dep = resolve_boot_spec(mod_id, unquote_js_str(toks[j + 1][1]))
                    assert dep and dep in var_by_mod, f"unresolved re-export {dep} in {mod_id}"
                    dvar = var_by_mod[dep]
                    for orig, alias in pairs:
                        exports[alias] = f"{dvar}.{orig}"
                    edits.append((s, opt_semi(toks, j + 2), ""))
                    i = j + 2
                else:
                    for orig, alias in pairs:
                        exports[alias] = orig
                    edits.append((s, opt_semi(toks, j), ""))
                    i = j
                continue
            if nk == "id" and nv == "default":
                t2 = toks[i + 2] if i + 2 < len(toks) else ("", "", False, 0, 0)
                if t2[0] == "id" and t2[1] in ("function", "class", "async"):
                    name_idx = i + 3
                    if t2[1] == "async":
                        name_idx += 1
                    if name_idx < len(toks) and toks[name_idx][0] == "punct" and toks[name_idx][1] == "*":
                        name_idx += 1
                    if name_idx < len(toks) and toks[name_idx][0] == "id":
                        exports["default"] = toks[name_idx][1]
                        edits.append((s, ne, ""))
                        i += 2
                        continue
                exports["default"] = "__imp_default"
                edits.append((s, ne, "const __imp_default="))
                i += 2
                continue
            if nk == "id" and nv in ("function", "class", "async"):
                name_idx = i + 2
                if nv == "async":
                    name_idx += 1
                if name_idx < len(toks) and toks[name_idx][0] == "punct" and toks[name_idx][1] == "*":
                    name_idx += 1
                fname = toks[name_idx][1]
                exports[fname] = fname
                edits.append((s, e, ""))
                i += 2
                continue
            if nk == "id" and nv in ("const", "let", "var"):
                edits.append((s, e, ""))
                j = i + 2
                while j < len(toks):
                    names, j = extract_pattern_names(toks, j)
                    for nm in names:
                        exports[nm] = nm
                    if j < len(toks) and toks[j][0] == "punct" and toks[j][1] == "=":
                        j = skip_init_expr(toks, j + 1)
                    if j < len(toks) and toks[j][0] == "punct" and toks[j][1] == ",":
                        j += 1
                        continue
                    break
                i = j
                continue
        i += 1

    rebuilt: list[str] = []
    pos = 0
    for es, ee, rep in edits:
        rebuilt.append(src[pos:es])
        rebuilt.append(rep)
        pos = ee
    rebuilt.append(src[pos:])
    body = "".join(rebuilt)
    getters: list[str] = []
    for ename in sorted(exports):
        expr = exports[ename]
        key = ename if re.fullmatch(r"[A-Za-z_$][A-Za-z0-9_$]*", ename) else json.dumps(ename)
        getters.append(f"get {key}(){{return {expr};}}")
    wrapped = f"(()=>{{{body}\nreturn Object.freeze({{{','.join(getters)}}});}})()"
    return wrapped, exports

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

def build_boot_js(theme_mods: dict[str, pathlib.Path], core_mods: dict[str, pathlib.Path]) -> bytes:
    candidates: dict[str, str] = {}
    for mid, p in sorted(theme_mods.items()):
        candidates[mid] = p.read_text(encoding="utf-8")
    for mid, p in sorted(core_mods.items()):
        if mid not in BOOT_CORE_MODULES:
            continue
        candidates[mid] = p.read_text(encoding="utf-8")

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
    exports_by_mod: dict[str, dict[str, str]] = {}
    chunks: list[str] = []
    for mid in order:
        expr, exps = transform_boot_module(mid, candidates[mid], var_by_mod, exports_by_mod)
        exports_by_mod[mid] = exps
        chunks.append(f"const {var_by_mod[mid]}={expr};")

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
    header = "// Code generated by tsc from ui/theme/index.ts (packed by build_frontend.sh). DO NOT EDIT.\n// @generated\n"
    return (header + minified + "\n").encode("utf-8")

def extract_theme_bootstrap(theme_js_path: pathlib.Path) -> str:
    src = theme_js_path.read_text(encoding="utf-8")
    m_key = re.search(r"export const THEME_STORAGE_KEY\s*=\s*('[^']+'|\"[^\"]+\")\s*;", src)
    if not m_key:
        raise SystemExit("  ✗ Missing THEME_STORAGE_KEY in ui/theme/dist/theme.js")
    storage_key = ast.literal_eval(m_key.group(1))
    m_fn = re.search(
        r"export function getThemeBootstrapScript\b[\s\S]*?return\s*\[([\s\S]*?)\]\.join\(('\\n'|\"\\n\")\)\s*;",
        src,
    )
    if not m_fn:
        raise SystemExit("  ✗ Missing getThemeBootstrapScript() array in ui/theme/dist/theme.js")
    arr_src = m_fn.group(1).replace("JSON.stringify(storageKey)", repr(json.dumps(storage_key)))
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
        raise SystemExit("  ✗ Invalid THEME_BOOTSTRAP_SCRIPT extracted from ui/theme/dist/theme.js")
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
    raise SystemExit(f"  ✗ ui/dist/theme.css {theme_css_gz}B gz exceeds {THEME_CSS_BUDGET_GZ}B (4KiB) budget")
boot_css_gz = gz_len(boot_css)
if boot_css_gz > BOOT_CSS_BUDGET_GZ:
    raise SystemExit(f"  ✗ ui/dist/boot.css {boot_css_gz}B gz exceeds {BOOT_CSS_BUDGET_GZ}B (8KiB) budget")

theme_mods: dict[str, pathlib.Path] = {}
theme_dist = ui_dir / "theme" / "dist"
if theme_dist.is_dir():
    for p in sorted(theme_dist.glob("*.js")):
        theme_mods[f"theme/{p.name}"] = p
core_mods = collect_v2_core_modules()
boot_js = build_boot_js(theme_mods, core_mods)
critical_boot_gz = theme_css_gz + boot_css_gz + gz_len(boot_js)
if critical_boot_gz > CRITICAL_BOOT_BUDGET_GZ:
    raise SystemExit(
        f"  ✗ critical boot pack (theme.css + boot.css + boot.js) {critical_boot_gz}B gz exceeds {CRITICAL_BOOT_BUDGET_GZ}B (30KiB) budget"
    )

theme_js_file = theme_dist / "theme.js"
if not theme_js_file.is_file():
    raise SystemExit("  ✗ Missing compiled ui/theme/dist/theme.js")
theme_bootstrap = extract_theme_bootstrap(theme_js_file)

assets: dict[str, dict[str, object]] = {
    "ui/boot.css": manifest_entry(boot_css, "text/css; charset=utf-8"),
    "ui/boot.js": manifest_entry(boot_js, "text/javascript; charset=utf-8"),
    "ui/theme.css": manifest_entry(theme_css, "text/css; charset=utf-8"),
}
embed_sources: dict[str, str] = {
    "ui/boot.css": "boot.css",
    "ui/boot.js": "boot.js",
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
    if mid == "core/sw.js":
        continue
    key = f"ui/{mid}"
    assets[key] = manifest_entry(p.read_bytes(), "text/javascript; charset=utf-8")
    embed_sources[key] = f"../{p.relative_to(ui_dir).as_posix()}"
# Pack v2 Light-DOM components (every ui/components/*.css and every compiled ui/components/dist/*.js).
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

# Enforce ui/SPEC.md §1.1–§1.2: zero gallery or plugin entries in public /assets/<sha16>/ui/*.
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
    "// @generated by ui/scripts/build_frontend.sh — do not edit by hand.",
    "&[",
]
for key in sorted(embed_sources):
    src_rel = embed_sources[key]
    embed_lines.append(
        f'    EmbeddedUiAsset {{ path: {json.dumps(key)}, bytes: include_bytes!({json.dumps(src_rel)}) }},'
    )
embed_lines.append("]")
embedded_assets_bytes = ("\n".join(embed_lines) + "\n").encode("utf-8")

expected_outputs: dict[str, bytes] = {
    "asset_manifest.json": manifest_bytes,
    "boot.css": boot_css,
    "boot.js": boot_js,
    "embedded_assets.in": embedded_assets_bytes,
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
            print(f"  ✗ Frontend asset pack drift detected: ui/dist/{fname} (run ui/scripts/build_frontend.sh)", file=sys.stderr)
            drift = True
    if dist_dir.is_dir():
        for extra in sorted(p for p in dist_dir.rglob("*") if p.is_file()):
            rel = extra.relative_to(dist_dir).as_posix()
            if rel not in expected_outputs and rel not in preserved_dist_files:
                print(f"  ✗ Stale/orphaned packed asset: ui/dist/{rel}", file=sys.stderr)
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
  check_stale_dist_dir "ui/theme/dist"
  check_stale_dist_dir "ui/components/dist"
  check_stale_dist_dir "ui/core/dist"
  if [[ -d "${ROOT}/ui/core" ]]; then
    while IFS= read -r -d '' cdist; do
      check_stale_dist_dir "${cdist#${ROOT}/}"
    done < <(find "${ROOT}/ui/core" -mindepth 2 -maxdepth 2 -type d -name 'dist' -print0 | LC_ALL=C sort -z)
  fi
  if [[ -d "${ROOT}/plugins" ]]; then
    while IFS= read -r -d '' pdist; do
      check_stale_dist_dir "${pdist#${ROOT}/}"
    done < <(find "${ROOT}/plugins" -mindepth 3 -maxdepth 3 -type d -path '*/ui/dist' -print0 | LC_ALL=C sort -z)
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
  echo "  ✓ Compiled ${#TS_SOURCES[@]} TypeScript frontend file(s) into dist/ and packed ui/dist/asset_manifest.json"
fi
