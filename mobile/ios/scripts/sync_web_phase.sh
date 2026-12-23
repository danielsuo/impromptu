#!/usr/bin/env bash
# Sync bundled Zone A static assets (mobile/www/) and copy them into the iOS app bundle.
# Invoked by the Impromptu.xcodeproj "Sync Zone A Web Assets" build phase, or standalone
# with --sync-only. Fails closed with a clear diagnostic if mobile/www/index.html is missing.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
IOS_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${IOS_DIR}/../.." && pwd)"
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
Usage: mobile/ios/scripts/sync_web_phase.sh [--sync-only] [--force-build] [--root <DIR>]

Ensures mobile/www/index.html is built and synced (running ui/scripts/build_frontend.sh,
mobile/scripts/build.sh, and mobile/scripts/sync_web.sh when missing or --force-build is
set, otherwise running mobile/scripts/sync_web.sh unless IMP_SKIP_WEB_SYNC=1). When
invoked from Xcode (TARGET_BUILD_DIR and UNLOCALIZED_RESOURCES_FOLDER_PATH set), copies
mobile/www/ cleanly into <app>/www/.
EOF
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      exit 2
      ;;
  esac
done

# Xcode GUI launches with a minimal PATH; prepend standard Homebrew/local tool locations
# so modern Python 3.10+/Node take precedence over Xcode's bundled /usr/bin/python3.
for extra_bin in /usr/local/bin /opt/homebrew/bin; do
  if [[ -d "${extra_bin}" && ":${PATH}:" != *":${extra_bin}:"* ]]; then
    PATH="${extra_bin}:${PATH}"
  fi
done
export PATH

WWW_DIR="${REPO_ROOT}/mobile/www"
WWW_INDEX="${WWW_DIR}/index.html"
BUILD_FE="${REPO_ROOT}/ui/scripts/build_frontend.sh"
BUILD_MOBILE="${REPO_ROOT}/mobile/scripts/build.sh"
SYNC_WEB="${REPO_ROOT}/mobile/scripts/sync_web.sh"
SYNC_THEME="${REPO_ROOT}/mobile/scripts/sync_theme.py"

require_script() {
  local path="$1"
  local rel="${path#"${REPO_ROOT}/"}"
  if [[ ! -f "${path}" ]]; then
    echo "error: missing required web-sync script '${rel}' and cannot stage Zone A assets (mobile/www/index.html)." >&2
    echo "error: ensure the mobile/ workspace is present, then run ui/scripts/build_frontend.sh, mobile/scripts/build.sh, and mobile/scripts/sync_web.sh." >&2
    exit 1
  fi
}

if [[ "${SKIP_SYNC}" != "1" ]]; then
  if [[ ! -s "${WWW_INDEX}" || "${FORCE_BUILD}" == "1" ]]; then
    require_script "${BUILD_FE}"
    require_script "${BUILD_MOBILE}"
    require_script "${SYNC_WEB}"
    echo "[ios-sync] Building frontend and Zone A assets..."
    (cd "${REPO_ROOT}" && bash "${BUILD_FE}")
    (cd "${REPO_ROOT}" && bash "${BUILD_MOBILE}")
    (cd "${REPO_ROOT}" && bash "${SYNC_WEB}" --skip-build)
  else
    require_script "${SYNC_WEB}"
    echo "[ios-sync] Syncing Zone A assets via mobile/scripts/sync_web.sh..."
    (cd "${REPO_ROOT}" && bash "${SYNC_WEB}")
  fi
  if [[ -f "${SYNC_THEME}" ]]; then
    python3 "${SYNC_THEME}" --root "${REPO_ROOT}" --check --check-bundle
  fi
fi

if [[ ! -f "${WWW_INDEX}" || ! -s "${WWW_INDEX}" ]]; then
  echo "error: Zone A entry point 'mobile/www/index.html' is missing or empty after sync." >&2
  echo "error: run ./ui/scripts/build_frontend.sh && ./mobile/scripts/build.sh && ./mobile/scripts/sync_web.sh before building Impromptu.app." >&2
  exit 1
fi

if find "${WWW_DIR}" -type l -print -quit | grep -q .; then
  echo "error: refusing to bundle symbolic links found inside mobile/www/." >&2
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
  echo "error: failed to copy mobile/www/index.html into app bundle at ${DEST_WWW}/index.html." >&2
  exit 1
fi

echo "[ios-sync] Staged Zone A bundle into ${DEST_WWW}"
