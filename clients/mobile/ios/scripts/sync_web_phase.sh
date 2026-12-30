#!/usr/bin/env bash
# Sync bundled Zone A static assets (clients/mobile/www/) and copy them into the iOS app bundle.
# Invoked by the Impromptu.xcodeproj "Sync Zone A Web Assets" build phase, or standalone
# with --sync-only. Fails closed with a clear diagnostic if clients/mobile/www/index.html is missing.
set -euo pipefail
set +x

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
IOS_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${IOS_DIR}/../../.." && pwd)"
SYNC_ONLY=0
FORCE_BUILD="${IMP_FORCE_WEB_BUILD:-0}"
SKIP_SYNC="${IMP_SKIP_WEB_SYNC:-0}"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --sync-only)
      SYNC_ONLY=1
      shift
      ;;
    --force-build)
      FORCE_BUILD=1
      shift
      ;;
    --root)
      REPO_ROOT="$(cd "$2" && pwd)"
      shift 2
      ;;
    -h|--help)
      cat <<'EOF'
Usage: clients/mobile/ios/scripts/sync_web_phase.sh [--sync-only] [--force-build] [--root <DIR>]

Ensures clients/mobile/www/index.html is built and synced (running clients/web/scripts/build_frontend.sh,
clients/mobile/scripts/build.sh, and clients/mobile/scripts/sync_web.sh when missing or --force-build is
set, otherwise running clients/mobile/scripts/sync_web.sh unless IMP_SKIP_WEB_SYNC=1). When
invoked from Xcode (TARGET_BUILD_DIR and UNLOCALIZED_RESOURCES_FOLDER_PATH set), copies
clients/mobile/www/ cleanly into <app>/www/.
EOF
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      exit 2
      ;;
  esac
done

# Xcode GUI launches with a minimal PATH; prepend standard Homebrew/local/Cargo locations
# so modern Python 3.10+, Node, and Cargo take precedence over Xcode's minimal environment.
for extra_bin in "${HOME}/.cargo/bin" /usr/local/bin /opt/homebrew/bin; do
  if [[ -d "${extra_bin}" && ":${PATH}:" != *":${extra_bin}:"* ]]; then
    PATH="${extra_bin}:${PATH}"
  fi
done
export PATH

WWW_DIR="${REPO_ROOT}/clients/mobile/www"
WWW_INDEX="${WWW_DIR}/index.html"
BUNDLE_DIR="${REPO_ROOT}/clients/mobile/bundle"
BUNDLE_DB="${BUNDLE_DIR}/demo.sqlite"
BUNDLE_UI="${BUNDLE_DIR}/ui-bundle"
BUNDLE_UI_MANIFEST="${BUNDLE_UI}/ui-bundle-manifest.json"
BUILD_FE="${REPO_ROOT}/clients/web/scripts/build_frontend.sh"
BUILD_MOBILE="${REPO_ROOT}/clients/mobile/scripts/build.sh"
SYNC_WEB="${REPO_ROOT}/clients/mobile/scripts/sync_web.sh"
SYNC_BUNDLE="${REPO_ROOT}/clients/mobile/scripts/sync_bundle.sh"
SYNC_THEME="${REPO_ROOT}/clients/mobile/scripts/sync_theme.py"

require_script() {
  local path="$1"
  local rel="${path#"${REPO_ROOT}/"}"
  if [[ ! -f "${path}" ]]; then
    echo "error: missing required web-sync script '${rel}' and cannot stage Zone A assets (clients/mobile/www/index.html)." >&2
    echo "error: ensure the clients/mobile/ workspace is present, then run clients/web/scripts/build_frontend.sh, clients/mobile/scripts/build.sh, and clients/mobile/scripts/sync_web.sh." >&2
    exit 1
  fi
}

if [[ "${SKIP_SYNC}" != "1" ]]; then
  if [[ ! -s "${WWW_INDEX}" || "${FORCE_BUILD}" == "1" ]]; then
    require_script "${BUILD_FE}"
    require_script "${BUILD_MOBILE}"
    require_script "${SYNC_WEB}"
    echo "[ios-sync] Building frontend and Zone A assets..."
    # Explicit `|| exit $?` is required because macOS Bash 3.2 `set -e` does not
    # exit when a subshell compound command returns non-zero.
    (cd "${REPO_ROOT}" && bash "${BUILD_FE}") || exit $?
    (cd "${REPO_ROOT}" && bash "${BUILD_MOBILE}") || exit $?
    (cd "${REPO_ROOT}" && bash "${SYNC_WEB}" --skip-build) || exit $?
  else
    require_script "${SYNC_WEB}"
    echo "[ios-sync] Syncing Zone A assets via clients/mobile/scripts/sync_web.sh..."
    (cd "${REPO_ROOT}" && bash "${SYNC_WEB}") || exit $?
  fi
  if [[ -f "${SYNC_THEME}" ]]; then
    python3 "${SYNC_THEME}" --root "${REPO_ROOT}" --check --check-bundle
  fi
  if [[ -f "${SYNC_BUNDLE}" ]]; then
    BUNDLE_EXTRA_ARGS=()
    if [[ -n "${IMP_UI_BUNDLE_PUBLIC_KEY_HEX:-}" ]]; then
      if [[ "${IMP_REQUIRE_BUNDLE_SIGNATURE:-0}" == "1" || -n "${IMP_UI_BUNDLE_ED25519_PRIVATE_KEY:-}" ]]; then
        BUNDLE_EXTRA_ARGS+=(--expected-public-key-hex "${IMP_UI_BUNDLE_PUBLIC_KEY_HEX}")
      fi
    fi
    if [[ "${IMP_REQUIRE_BUNDLE_SIGNATURE:-0}" == "1" ]]; then
      BUNDLE_EXTRA_ARGS+=(--require-signature)
    fi
    if [[ "${IMP_SYNC_DEMO_STORE:-0}" == "1" || -n "${IMP_MOBILE_DEMO_BIN:-}" || "${#BUNDLE_EXTRA_ARGS[@]}" -gt 0 ]]; then
      echo "[ios-sync] Syncing bundled Impromptu Web UI pack & demo.sqlite..."
      (cd "${REPO_ROOT}" && bash "${SYNC_BUNDLE}" --root "${REPO_ROOT}" --out "${BUNDLE_DIR}" --skip-frontend-build --skip-zone-a ${BUNDLE_EXTRA_ARGS[@]+"${BUNDLE_EXTRA_ARGS[@]}"}) || exit $?
    else
      echo "[ios-sync] Syncing bundled Impromptu Web UI pack..."
      (cd "${REPO_ROOT}" && bash "${SYNC_BUNDLE}" --root "${REPO_ROOT}" --out "${BUNDLE_DIR}" --skip-frontend-build --skip-zone-a --skip-store) || exit $?
    fi
  fi
fi

if [[ ! -f "${WWW_INDEX}" || ! -s "${WWW_INDEX}" ]]; then
  echo "error: Zone A entry point 'clients/mobile/www/index.html' is missing or empty after sync." >&2
  echo "error: run ./clients/web/scripts/build_frontend.sh && ./clients/mobile/scripts/build.sh && ./clients/mobile/scripts/sync_web.sh before building Impromptu.app." >&2
  exit 1
fi

if find "${WWW_DIR}" -type l -print -quit | grep -q .; then
  echo "error: refusing to bundle symbolic links found inside clients/mobile/www/." >&2
  exit 1
fi

if [[ "${SYNC_ONLY}" == "1" ]]; then
  echo "[ios-sync] Verified ${WWW_INDEX}"
  exit 0
fi

if [[ -z "${TARGET_BUILD_DIR:-}" || -z "${UNLOCALIZED_RESOURCES_FOLDER_PATH:-}" ]]; then
  echo "error: TARGET_BUILD_DIR and UNLOCALIZED_RESOURCES_FOLDER_PATH must be set (or pass --sync-only)." >&2
  exit 1
fi

DEST_RESOURCES="${TARGET_BUILD_DIR}/${UNLOCALIZED_RESOURCES_FOLDER_PATH}"
DEST_WWW="${DEST_RESOURCES}/www"
mkdir -p "${DEST_RESOURCES}"
rm -rf "${DEST_WWW}"
mkdir -p "${DEST_WWW}"
cp -R "${WWW_DIR}/." "${DEST_WWW}/"

if [[ ! -s "${DEST_WWW}/index.html" ]]; then
  echo "error: failed to copy clients/mobile/www/index.html into app bundle at ${DEST_WWW}/index.html." >&2
  exit 1
fi

if [[ -f "${BUNDLE_UI_MANIFEST}" ]]; then
  if find "${BUNDLE_UI}" -type l -print -quit | grep -q .; then
    echo "error: refusing to bundle symbolic links found inside ${BUNDLE_UI}." >&2
    exit 1
  fi
  DEST_UI="${DEST_RESOURCES}/ui-bundle"
  rm -rf "${DEST_UI}"
  mkdir -p "${DEST_UI}"
  cp -R "${BUNDLE_UI}/." "${DEST_UI}/"
  if [[ ! -s "${DEST_UI}/ui-bundle-manifest.json" ]]; then
    echo "error: failed to copy ui-bundle-manifest.json into ${DEST_UI}." >&2
    exit 1
  fi
  echo "[ios-sync] Staged Impromptu Web UI bundle into ${DEST_UI}"
fi

if [[ -s "${BUNDLE_DB}" ]]; then
  if [[ -L "${BUNDLE_DB}" ]]; then
    echo "error: refusing to bundle symbolic link ${BUNDLE_DB}." >&2
    exit 1
  fi
  cp -f "${BUNDLE_DB}" "${DEST_RESOURCES}/demo.sqlite"
  if [[ -f "${BUNDLE_DIR}/demo.manifest.json" && ! -L "${BUNDLE_DIR}/demo.manifest.json" ]]; then
    cp -f "${BUNDLE_DIR}/demo.manifest.json" "${DEST_RESOURCES}/demo.manifest.json"
  fi
  echo "[ios-sync] Staged bundled Sudoku demo Store into ${DEST_RESOURCES}/demo.sqlite"
fi

echo "[ios-sync] Staged Zone A bundle into ${DEST_WWW}"
