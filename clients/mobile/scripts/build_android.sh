#!/usr/bin/env bash
# Sync Zone A web assets and build/test the Impromptu Android companion app.
#
# While clients/mobile/android/gradlew has not yet landed, validates the staged Zone A
# bundle (clients/mobile/www/index.html) and skips the Gradle step cleanly with a clear
# notice and step summary. Once clients/mobile/android/gradlew exists, runs Gradle
# unit tests (unless --skip-tests) plus release APK and AAB builds immediately.
#
# Configuration (environment variables; never pass signing secrets in argv):
#   VERSION_NAME                Optional X.Y.Z override (defaults to lockstep
#                               clients/mobile/android/gradle.properties or Cargo.toml)
#   VERSION_CODE                Optional positive integer <= 2100000000 (default: 1)
#   IMP_ANDROID_APPLICATION_ID  Optional applicationId override (default: is.suo.impromptu)
#   ANDROID_KEYSTORE_PATH       Optional path to release upload keystore, OR
#   ANDROID_KEYSTORE_BASE64     Optional base64-encoded release upload keystore
#   ANDROID_KEYSTORE_PASSWORD   Keystore password (required when signing)
#   ANDROID_KEY_ALIAS           Signing key alias (required when signing)
#   ANDROID_KEY_PASSWORD        Signing key password (required when signing)
#   OUTPUT_DIR                  Optional output directory (default: clients/mobile/android/build/release)
set -euo pipefail
set +x
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
RELEASE_META="${SCRIPT_DIR}/release_meta.py"
PYTHON_BIN="${PYTHON3_BIN:-python3}"
OUTPUT_DIR="${OUTPUT_DIR:-}"
GITHUB_OUT_FILE=""
SYNC_ONLY=0
FORCE_BUILD=0
SKIP_WEB_SYNC=0
SKIP_TESTS=0
REQUIRE_SIGNING=0
DRY_RUN=0

usage() {
  sed -n '2,19p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
  echo
  echo "Usage: clients/mobile/scripts/build_android.sh [--root <DIR>] [--sync-only] [--force-build] [--skip-web-sync] [--skip-tests] [--require-signing] [--output-dir <DIR>] [--github-output <FILE>] [--dry-run]"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --root)
      [[ $# -ge 2 ]] || { echo "error: --root requires a directory" >&2; exit 2; }
      REPO_ROOT="$(cd "$2" && pwd)"
      shift 2
      ;;
    --sync-only)
      SYNC_ONLY=1
      shift
      ;;
    --force-build)
      FORCE_BUILD=1
      shift
      ;;
    --skip-web-sync)
      SKIP_WEB_SYNC=1
      shift
      ;;
    --skip-tests)
      SKIP_TESTS=1
      shift
      ;;
    --require-signing)
      REQUIRE_SIGNING=1
      shift
      ;;
    --output-dir)
      [[ $# -ge 2 ]] || { echo "error: --output-dir requires a directory" >&2; exit 2; }
      OUTPUT_DIR="$2"
      shift 2
      ;;
    --github-output)
      [[ $# -ge 2 ]] || { echo "error: --github-output requires a file path" >&2; exit 2; }
      GITHUB_OUT_FILE="$2"
      shift 2
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      exit 2
      ;;
  esac
done

emit_output() {
  local key="$1" val="$2"
  if [[ -n "${GITHUB_OUT_FILE}" ]]; then
    printf '%s=%s\n' "${key}" "${val}" >> "${GITHUB_OUT_FILE}"
  fi
}

append_summary() {
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    printf '%s\n' "$1" >> "${GITHUB_STEP_SUMMARY}"
  fi
}

WWW_DIR="${REPO_ROOT}/clients/mobile/www"
WWW_INDEX="${WWW_DIR}/index.html"
BUILD_FE="${REPO_ROOT}/clients/web/scripts/build_frontend.sh"
BUILD_MOBILE="${REPO_ROOT}/clients/mobile/scripts/build.sh"
SYNC_WEB="${REPO_ROOT}/clients/mobile/scripts/sync_web.sh"

require_script() {
  local path="$1"
  if [[ ! -f "${path}" ]]; then
    echo "error: missing required web-sync script '${path#"${REPO_ROOT}/"}'." >&2
    exit 1
  fi
}

if [[ "${SKIP_WEB_SYNC}" != "1" ]]; then
  if [[ ! -s "${WWW_INDEX}" || "${FORCE_BUILD}" == "1" ]]; then
    require_script "${BUILD_FE}"
    require_script "${BUILD_MOBILE}"
    require_script "${SYNC_WEB}"
    echo "[android-sync] Building frontend and Zone A assets..."
    (cd "${REPO_ROOT}" && bash "${BUILD_FE}") || exit $?
    (cd "${REPO_ROOT}" && bash "${BUILD_MOBILE}") || exit $?
    (cd "${REPO_ROOT}" && bash "${SYNC_WEB}") || exit $?
  else
    require_script "${SYNC_WEB}"
    echo "[android-sync] Syncing Zone A assets via clients/mobile/scripts/sync_web.sh..."
    (cd "${REPO_ROOT}" && bash "${SYNC_WEB}") || exit $?
  fi
fi

if [[ ! -f "${WWW_INDEX}" || ! -s "${WWW_INDEX}" ]]; then
  echo "error: Zone A entry point 'clients/mobile/www/index.html' is missing or empty." >&2
  echo "error: run ./clients/web/scripts/build_frontend.sh && ./clients/mobile/scripts/build.sh && ./clients/mobile/scripts/sync_web.sh first." >&2
  exit 1
fi

if find "${WWW_DIR}" -type l -print -quit | grep -q .; then
  echo "error: refusing to bundle symbolic links found inside clients/mobile/www/." >&2
  exit 1
fi

if [[ "${SYNC_ONLY}" == "1" ]]; then
  echo "[android-sync] Verified ${WWW_INDEX}"
  exit 0
fi

META_SCRIPT="${REPO_ROOT}/clients/mobile/scripts/release_meta.py"
if [[ ! -f "${META_SCRIPT}" ]]; then
  META_SCRIPT="${RELEASE_META}"
fi

RESOLVED_VERSION_NAME="${VERSION_NAME:-}"
if [[ -z "${RESOLVED_VERSION_NAME}" ]]; then
  RESOLVED_VERSION_NAME="$("${PYTHON_BIN}" "${META_SCRIPT}" read-version --root "${REPO_ROOT}" --source android)"
fi
SEMVER_RE='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
if [[ ! "${RESOLVED_VERSION_NAME}" =~ ${SEMVER_RE} ]]; then
  echo "error: VERSION_NAME must be canonical X.Y.Z semver (got '${RESOLVED_VERSION_NAME}')." >&2
  exit 1
fi

RESOLVED_VERSION_CODE="${VERSION_CODE:-1}"
if [[ ! "${RESOLVED_VERSION_CODE}" =~ ^[1-9][0-9]*$ ]] || (( ${#RESOLVED_VERSION_CODE} > 10 || RESOLVED_VERSION_CODE > 2100000000 )); then
  echo "error: VERSION_CODE must be a positive integer <= 2100000000 (got '${RESOLVED_VERSION_CODE}')." >&2
  exit 1
fi

APP_ID="${IMP_ANDROID_APPLICATION_ID:-}"
if [[ -n "${APP_ID}" && ! "${APP_ID}" =~ ^[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)+$ ]]; then
  echo "error: IMP_ANDROID_APPLICATION_ID is malformed (got '${APP_ID}')." >&2
  exit 1
fi

ANDROID_DIR="${REPO_ROOT}/clients/mobile/android"
GRADLEW="${ANDROID_DIR}/gradlew"
if [[ -z "${OUTPUT_DIR}" ]]; then
  OUTPUT_DIR="${ANDROID_DIR}/build/release"
fi

emit_output "version_name" "${RESOLVED_VERSION_NAME}"
emit_output "version_code" "${RESOLVED_VERSION_CODE}"

if [[ ! -e "${GRADLEW}" && ! -L "${GRADLEW}" ]]; then
  echo "::notice::Skipping Android Gradle build: clients/mobile/android/gradlew has not landed yet (Zone A web sync verified for v${RESOLVED_VERSION_NAME})."
  echo "[android] Zone A web sync verified; skipping Gradle build (clients/mobile/android/gradlew absent)."
  append_summary "### Android build"
  append_summary "- Zone A web sync: **passed** (\`clients/mobile/www/index.html\`)"
  append_summary "- Gradle build: **skipped** (\`clients/mobile/android/gradlew\` has not landed yet)"
  append_summary "- Resolved version: \`${RESOLVED_VERSION_NAME}\` (code \`${RESOLVED_VERSION_CODE}\`)"
  emit_output "has_gradlew" "false"
  emit_output "built" "false"
  emit_output "signed" "false"
  exit 0
fi

if [[ ! -f "${GRADLEW}" || -L "${GRADLEW}" || ! -x "${GRADLEW}" ]]; then
  echo "error: clients/mobile/android/gradlew exists but is not an executable regular file." >&2
  exit 1
fi

HAS_KS_PATH=0
HAS_KS_B64=0
[[ -n "${ANDROID_KEYSTORE_PATH:-}" ]] && HAS_KS_PATH=1
[[ -n "${ANDROID_KEYSTORE_BASE64:-}" ]] && HAS_KS_B64=1
HAS_ANY_SIGNING=0
if (( HAS_KS_PATH == 1 || HAS_KS_B64 == 1 )) \
  || [[ -n "${ANDROID_KEYSTORE_PASSWORD:-}" || -n "${ANDROID_KEY_ALIAS:-}" || -n "${ANDROID_KEY_PASSWORD:-}" ]]; then
  HAS_ANY_SIGNING=1
fi

WORK_DIR=""
cleanup() {
  if [[ -n "${WORK_DIR}" && -d "${WORK_DIR}" ]]; then
    rm -rf "${WORK_DIR}"
  fi
}
trap cleanup EXIT INT TERM

SIGNING_ENABLED=0
KS_FILE=""
if (( REQUIRE_SIGNING == 1 || HAS_ANY_SIGNING == 1 )); then
  if (( HAS_KS_PATH == 0 && HAS_KS_B64 == 0 )) \
    || [[ -z "${ANDROID_KEYSTORE_PASSWORD:-}" || -z "${ANDROID_KEY_ALIAS:-}" || -z "${ANDROID_KEY_PASSWORD:-}" ]]; then
    echo "error: incomplete Android signing configuration; provide ANDROID_KEYSTORE_PATH or ANDROID_KEYSTORE_BASE64 plus ANDROID_KEYSTORE_PASSWORD, ANDROID_KEY_ALIAS, and ANDROID_KEY_PASSWORD." >&2
    exit 1
  fi
  TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
  mkdir -p "${TMP_BASE}"
  OLD_UMASK="$(umask)"
  umask 077
  WORK_DIR="$(mktemp -d "${TMP_BASE}/impromptu-android-sign.XXXXXX")"
  KS_FILE="${WORK_DIR}/upload-keystore.jks"
  if (( HAS_KS_PATH == 1 )); then
    if [[ ! -f "${ANDROID_KEYSTORE_PATH}" || ! -s "${ANDROID_KEYSTORE_PATH}" ]]; then
      echo "error: ANDROID_KEYSTORE_PATH does not point to a readable non-empty file." >&2
      exit 1
    fi
    cp "${ANDROID_KEYSTORE_PATH}" "${KS_FILE}"
  else
    "${PYTHON_BIN}" - "${KS_FILE}" <<'PY'
import base64, os, pathlib, sys
raw = "".join(os.environ.get("ANDROID_KEYSTORE_BASE64", "").split())
try:
    data = base64.b64decode(raw, validate=True)
except Exception as exc:
    raise SystemExit(f"error: ANDROID_KEYSTORE_BASE64 is not valid base64: {exc}") from exc
if not data:
    raise SystemExit("error: decoded ANDROID_KEYSTORE_BASE64 is empty.")
pathlib.Path(sys.argv[1]).write_bytes(data)
PY
  fi
  chmod 0600 "${KS_FILE}"
  umask "${OLD_UMASK}"
  SIGNING_ENABLED=1
fi

GRADLE_TASKS=()
if [[ "${SKIP_TESTS}" != "1" ]]; then
  GRADLE_TASKS+=(test)
fi
GRADLE_TASKS+=(assembleRelease bundleRelease)

GRADLE_ARGS=(
  --no-daemon
  "${GRADLE_TASKS[@]}"
  "-PVERSION_NAME=${RESOLVED_VERSION_NAME}"
  "-PVERSION_CODE=${RESOLVED_VERSION_CODE}"
)
if [[ -n "${APP_ID}" ]]; then
  GRADLE_ARGS+=("-PIMP_ANDROID_APPLICATION_ID=${APP_ID}")
fi

if [[ "${DRY_RUN}" == "1" ]]; then
  echo "[android] Dry-run validation passed (version=${RESOLVED_VERSION_NAME}, code=${RESOLVED_VERSION_CODE}, signed=${SIGNING_ENABLED}, tasks=${GRADLE_TASKS[*]})."
  emit_output "has_gradlew" "true"
  emit_output "built" "false"
  emit_output "signed" "$( (( SIGNING_ENABLED == 1 )) && echo true || echo false )"
  exit 0
fi

echo "[android] Running ./gradlew ${GRADLE_TASKS[*]} (version=${RESOLVED_VERSION_NAME}, code=${RESOLVED_VERSION_CODE}, signed=${SIGNING_ENABLED})..."
(
  cd "${ANDROID_DIR}" || exit $?
  unset ANDROID_KEYSTORE_BASE64
  export VERSION_NAME="${RESOLVED_VERSION_NAME}"
  export VERSION_CODE="${RESOLVED_VERSION_CODE}"
  export IMP_MOBILE_WWW_DIR="${WWW_DIR}"
  export IMP_SKIP_WEB_SYNC=1
  if (( SIGNING_ENABLED == 1 )); then
    export ANDROID_KEYSTORE_PATH="${KS_FILE}"
    export ANDROID_KEYSTORE_PASSWORD
    export ANDROID_KEY_ALIAS
    export ANDROID_KEY_PASSWORD
  fi
  ./gradlew "${GRADLE_ARGS[@]}"
) || exit $?

rm -rf "${OUTPUT_DIR}"
mkdir -p "${OUTPUT_DIR}"
chmod 0755 "${OUTPUT_DIR}"
OUTPUT_DIR="$(cd "${OUTPUT_DIR}" && pwd)"

APK_COUNT=0
AAB_COUNT=0
UNSIGNED_COUNT=0
FIRST_APK=""
FIRST_AAB=""
while IFS= read -r -d '' artifact; do
  base="$(basename "${artifact}")"
  if [[ -e "${OUTPUT_DIR}/${base}" ]]; then
    echo "error: duplicate Android release artifact basename '${base}'." >&2
    exit 1
  fi
  cp "${artifact}" "${OUTPUT_DIR}/${base}"
  chmod 0644 "${OUTPUT_DIR}/${base}"
  case "${base}" in
    *-unsigned.apk|*-unsigned.aab)
      UNSIGNED_COUNT=$((UNSIGNED_COUNT + 1))
      ;;
  esac
  case "${base}" in
    *.apk)
      APK_COUNT=$((APK_COUNT + 1))
      [[ -n "${FIRST_APK}" ]] || FIRST_APK="${OUTPUT_DIR}/${base}"
      ;;
    *.aab)
      AAB_COUNT=$((AAB_COUNT + 1))
      [[ -n "${FIRST_AAB}" ]] || FIRST_AAB="${OUTPUT_DIR}/${base}"
      ;;
  esac
done < <(
  find "${ANDROID_DIR}" -maxdepth 7 -type f \
    \( -ipath '*/build/outputs/apk/*release*/*.apk' -o -ipath '*/build/outputs/bundle/*release*/*.aab' \) \
    -print0 | LC_ALL=C sort -z
)

if (( APK_COUNT == 0 || AAB_COUNT == 0 )); then
  echo "error: expected at least one release APK and AAB under clients/mobile/android/*/build/outputs (found apk=${APK_COUNT}, aab=${AAB_COUNT})." >&2
  exit 1
fi

if (( SIGNING_ENABLED == 1 )); then
  if (( AAB_COUNT != 1 )); then
    echo "error: expected exactly 1 signed release AAB for upload (found ${AAB_COUNT})." >&2
    exit 1
  fi
  if (( UNSIGNED_COUNT > 0 )); then
    echo "error: signing was enabled but Gradle produced an unsigned release artifact." >&2
    exit 1
  fi
fi

emit_output "has_gradlew" "true"
emit_output "built" "true"
emit_output "signed" "$( (( SIGNING_ENABLED == 1 )) && echo true || echo false )"
emit_output "apk_path" "${FIRST_APK}"
emit_output "aab_path" "${FIRST_AAB}"

append_summary "### Android build"
append_summary "- Zone A web sync: **passed** (\`clients/mobile/www/index.html\`)"
append_summary "- Gradle tasks: \`${GRADLE_TASKS[*]}\` (**passed**)"
append_summary "- Version: \`${RESOLVED_VERSION_NAME}\` (code \`${RESOLVED_VERSION_CODE}\`, signed=\`${SIGNING_ENABLED}\`)"
append_summary "- Artifacts: ${APK_COUNT} APK(s), ${AAB_COUNT} AAB(s)"
echo "[android] Completed (version=${RESOLVED_VERSION_NAME}, code=${RESOLVED_VERSION_CODE}, apk=${APK_COUNT}, aab=${AAB_COUNT}, out=${OUTPUT_DIR})."
