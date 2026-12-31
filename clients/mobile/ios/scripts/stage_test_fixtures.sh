#!/usr/bin/env bash
# Stage canonical visual-matrix test fixtures into ImpromptuTests.xctest ONLY
# (never into the shipped Impromptu.app bundle).
#
# Invoked by the ImpromptuTests "Stage Visual Matrix Test Fixtures" Xcode build
# phase, or standalone via `--out <DIR>`.
set -euo pipefail
set +x

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../../.." && pwd)"
OUT_DIR=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --root)
      REPO_ROOT="$(cd "$2" && pwd)"
      shift 2
      ;;
    --out)
      OUT_DIR="$2"
      shift 2
      ;;
    *)
      echo "error: unknown option: $1" >&2
      exit 2
      ;;
  esac
done

if [[ -z "${OUT_DIR}" ]]; then
  if [[ -z "${TARGET_BUILD_DIR:-}" || -z "${UNLOCALIZED_RESOURCES_FOLDER_PATH:-}" ]]; then
    echo "error: pass --out <DIR> or run inside an Xcode build phase" >&2
    exit 2
  fi
  OUT_DIR="${TARGET_BUILD_DIR}/${UNLOCALIZED_RESOURCES_FOLDER_PATH}"
fi

# Pick a Python 3.11+ interpreter with stdlib tomllib (Xcode's default PATH can
# place an older /usr/bin/python3 ahead of Homebrew Python on macOS).
PY_BIN=""
for cand in \
  "${PYTHON3_BIN:-}" \
  python3 \
  /opt/homebrew/bin/python3 \
  /usr/local/bin/python3 \
  python3.14 \
  python3.13 \
  python3.12 \
  python3.11 \
  /opt/homebrew/bin/python3.13 \
  /opt/homebrew/bin/python3.12 \
  /opt/homebrew/bin/python3.11; do
  if [[ -n "${cand}" ]] && command -v "${cand}" >/dev/null 2>&1; then
    if "${cand}" -c 'import tomllib' >/dev/null 2>&1; then
      PY_BIN="${cand}"
      break
    fi
  fi
done

if [[ -z "${PY_BIN}" ]]; then
  echo "error: Python 3.11+ (with stdlib tomllib) is required to stage visual matrix fixtures" >&2
  exit 1
fi

MATRIX_SRC="${REPO_ROOT}/tools/verify/visual_matrix.json"
SEED_SRC="${REPO_ROOT}/tools/verify/visual_matrix_seed.mjs"
VISUAL_CHECKS_PY="${REPO_ROOT}/tools/verify/_visual_checks.py"

for req in "${MATRIX_SRC}" "${SEED_SRC}" "${VISUAL_CHECKS_PY}"; do
  if [[ ! -f "${req}" ]]; then
    echo "error: missing required visual matrix fixture input: ${req}" >&2
    exit 1
  fi
done

mkdir -p "${OUT_DIR}"
cp "${MATRIX_SRC}" "${OUT_DIR}/visual_matrix.json"
cp "${SEED_SRC}" "${OUT_DIR}/visual_matrix_seed.mjs"
EMIT_ARGS=(--root "${REPO_ROOT}" --omit-pkg-dir --out "${OUT_DIR}/visual_matrix_plugins.json")
STAGED_MF="${REPO_ROOT}/clients/mobile/bundle/ui-bundle/ui/dist/asset_manifest.json"
if [[ -f "${STAGED_MF}" ]]; then
  STAGED_SHA="$("${PY_BIN}" -c 'import json, sys; print(json.load(open(sys.argv[1], encoding="utf-8")).get("asset_manifest_hash", ""))' "${STAGED_MF}")"
  if [[ -n "${STAGED_SHA}" ]]; then
    EMIT_ARGS+=(--sha "${STAGED_SHA}")
  fi
fi
"${PY_BIN}" "${VISUAL_CHECKS_PY}" emit-plugins "${EMIT_ARGS[@]}"

echo "[stage_test_fixtures] Staged visual_matrix.{json,seed.mjs,plugins.json} -> ${OUT_DIR}"
