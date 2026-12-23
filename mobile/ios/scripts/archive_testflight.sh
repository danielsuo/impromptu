#!/usr/bin/env bash
# Build, archive, and export/upload the Impromptu iOS companion app to TestFlight.
#
# Configuration (environment variables; never pass private key material in argv):
#   DEVELOPMENT_TEAM          10-char Apple Developer Team ID (or set in Config/Local.xcconfig)
#   ASC_API_KEY_ID            App Store Connect API Key ID
#   ASC_API_ISSUER_ID         App Store Connect API Issuer UUID
#   ASC_API_KEY_PATH          Path to existing AuthKey_<ID>.p8 file, OR
#   ASC_API_KEY_P8            Raw PEM contents of the .p8 key (written to 0600 temp file), OR
#   ASC_API_KEY_P8_BASE64     Base64-encoded .p8 key (decoded to 0600 temp file)
#   IMP_BUNDLE_IDENTIFIER     Optional bundle ID override (default: is.suo.impromptu)
#   IMP_APP_GROUP_IDENTIFIER  Optional App Group override (default: group.is.suo.impromptu)
#   MARKETING_VERSION         Optional CFBundleShortVersionString override (e.g. 0.1.0)
#   CURRENT_PROJECT_VERSION   Optional CFBundleVersion override (e.g. 42)
#   OUTPUT_DIR                Optional output directory (default: mobile/ios/build)
set -euo pipefail
set +x

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
IOS_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
PROJECT_PATH="${IOS_DIR}/Impromptu.xcodeproj"
LOCAL_XCCONFIG="${IOS_DIR}/Config/Local.xcconfig"
BASE_EXPORT_OPTIONS="${IOS_DIR}/ExportOptions.plist"
OUTPUT_DIR="${OUTPUT_DIR:-${IOS_DIR}/build}"
DESTINATION="upload"
SKIP_WEB_SYNC=0
DRY_RUN=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --export-only)
      DESTINATION="export"
      shift
      ;;
    --skip-web-sync)
      SKIP_WEB_SYNC=1
      shift
      ;;
    --output-dir)
      OUTPUT_DIR="$2"
      shift 2
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -h|--help)
      sed -n '2,15p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      echo
      echo "Usage: mobile/ios/scripts/archive_testflight.sh [--export-only] [--skip-web-sync] [--output-dir <DIR>] [--dry-run]"
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      exit 2
      ;;
  esac
done

read_local_xcconfig_key() {
  local key="$1"
  [[ -f "${LOCAL_XCCONFIG}" ]] || return 0
  python3 - "${LOCAL_XCCONFIG}" "${key}" <<'PY'
import pathlib, re, sys
text = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
key = sys.argv[2]
val = ""
for raw in text.splitlines():
    line = raw.split("//", 1)[0].strip()
    m = re.match(rf"^{re.escape(key)}\s*=\s*(.*)$", line)
    if m:
        val = m.group(1).strip()
print(val)
PY
}

TEAM_ID="${DEVELOPMENT_TEAM:-}"
if [[ -z "${TEAM_ID}" ]]; then
  TEAM_ID="$(read_local_xcconfig_key DEVELOPMENT_TEAM)"
fi
if [[ ! "${TEAM_ID}" =~ ^[A-Z0-9]{10}$ ]]; then
  echo "error: DEVELOPMENT_TEAM must be a 10-character alphanumeric Apple Team ID (set via env or mobile/ios/Config/Local.xcconfig)." >&2
  exit 1
fi

KEY_ID="${ASC_API_KEY_ID:-}"
ISSUER_ID="${ASC_API_ISSUER_ID:-}"
if [[ ! "${KEY_ID}" =~ ^[A-Z0-9]{8,16}$ ]]; then
  echo "error: ASC_API_KEY_ID is missing or malformed." >&2
  exit 1
fi
if [[ ! "${ISSUER_ID}" =~ ^[0-9a-fA-F-]{36}$ ]]; then
  echo "error: ASC_API_ISSUER_ID is missing or malformed (expected UUID)." >&2
  exit 1
fi

umask 077
WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/impromptu-asc.XXXXXX")"
cleanup() {
  rm -rf "${WORK_DIR}"
}
trap cleanup EXIT INT TERM

KEY_FILE="${WORK_DIR}/AuthKey_${KEY_ID}.p8"
if [[ -n "${ASC_API_KEY_PATH:-}" ]]; then
  if [[ ! -f "${ASC_API_KEY_PATH}" || ! -s "${ASC_API_KEY_PATH}" ]]; then
    echo "error: ASC_API_KEY_PATH does not point to a readable non-empty .p8 file." >&2
    exit 1
  fi
  cp "${ASC_API_KEY_PATH}" "${KEY_FILE}"
elif [[ -n "${ASC_API_KEY_P8_BASE64:-}" ]]; then
  python3 - "${KEY_FILE}" <<'PY'
import base64, os, pathlib, sys
raw = os.environ.get("ASC_API_KEY_P8_BASE64", "").strip()
data = base64.b64decode(raw, validate=False)
if not data:
    raise SystemExit("error: decoded ASC_API_KEY_P8_BASE64 is empty.")
pathlib.Path(sys.argv[1]).write_bytes(data)
PY
elif [[ -n "${ASC_API_KEY_P8:-}" ]]; then
  python3 - "${KEY_FILE}" <<'PY'
import os, pathlib, sys
raw = os.environ.get("ASC_API_KEY_P8", "")
if not raw.strip():
    raise SystemExit("error: ASC_API_KEY_P8 is empty.")
if not raw.endswith("\n"):
    raw += "\n"
pathlib.Path(sys.argv[1]).write_text(raw, encoding="utf-8")
PY
else
  echo "error: provide App Store Connect key via ASC_API_KEY_PATH, ASC_API_KEY_P8, or ASC_API_KEY_P8_BASE64." >&2
  exit 1
fi
chmod 0600 "${KEY_FILE}"

if ! grep -qE '^-----BEGIN [A-Z0-9 ]+-----' "${KEY_FILE}"; then
  echo "error: App Store Connect .p8 key does not appear to be PEM-encoded." >&2
  exit 1
fi

EXPORT_OPTIONS="${WORK_DIR}/ExportOptions.plist"
python3 - "${BASE_EXPORT_OPTIONS}" "${EXPORT_OPTIONS}" "${TEAM_ID}" "${DESTINATION}" <<'PY'
import pathlib, plistlib, sys
src, dst, team_id, destination = sys.argv[1:5]
data = plistlib.loads(pathlib.Path(src).read_bytes())
data["teamID"] = team_id
data["destination"] = destination
pathlib.Path(dst).write_bytes(plistlib.dumps(data, fmt=plistlib.FMT_XML))
PY

BUILD_SETTINGS=("DEVELOPMENT_TEAM=${TEAM_ID}")
if [[ -n "${IMP_BUNDLE_IDENTIFIER:-}" ]]; then
  BUILD_SETTINGS+=("IMP_BUNDLE_IDENTIFIER=${IMP_BUNDLE_IDENTIFIER}")
fi
if [[ -n "${IMP_APP_GROUP_IDENTIFIER:-}" ]]; then
  BUILD_SETTINGS+=("IMP_APP_GROUP_IDENTIFIER=${IMP_APP_GROUP_IDENTIFIER}")
fi
if [[ -n "${MARKETING_VERSION:-}" ]]; then
  if [[ ! "${MARKETING_VERSION}" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]]; then
    echo "error: MARKETING_VERSION must match X.Y or X.Y.Z." >&2
    exit 1
  fi
  BUILD_SETTINGS+=("MARKETING_VERSION=${MARKETING_VERSION}")
fi
if [[ -n "${CURRENT_PROJECT_VERSION:-}" ]]; then
  if [[ ! "${CURRENT_PROJECT_VERSION}" =~ ^[1-9][0-9]*$ ]]; then
    echo "error: CURRENT_PROJECT_VERSION must be a positive integer." >&2
    exit 1
  fi
  BUILD_SETTINGS+=("CURRENT_PROJECT_VERSION=${CURRENT_PROJECT_VERSION}")
fi

ARCHIVE_PATH="${OUTPUT_DIR}/Impromptu.xcarchive"
EXPORT_PATH="${OUTPUT_DIR}/export"

if [[ "${DRY_RUN}" == "1" ]]; then
  echo "[testflight] Dry-run validation passed (destination=${DESTINATION}, archive=${ARCHIVE_PATH})."
  exit 0
fi

if ! command -v xcodebuild >/dev/null 2>&1; then
  echo "error: xcodebuild is required (run on macOS with Xcode 26+)." >&2
  exit 1
fi
XCODE_VERSION_LINE="$(xcodebuild -version 2>/dev/null | head -n 1 || true)"
if [[ "${XCODE_VERSION_LINE}" =~ ^Xcode[[:space:]]+([0-9]+) ]]; then
  if (( 10#${BASH_REMATCH[1]} < 26 )); then
    echo "error: App Store Connect requires Xcode 26 or later (found: ${XCODE_VERSION_LINE})." >&2
    exit 1
  fi
fi

if [[ "${SKIP_WEB_SYNC}" != "1" ]]; then
  bash "${SCRIPT_DIR}/sync_web_phase.sh" --sync-only
fi

mkdir -p "${OUTPUT_DIR}"
rm -rf "${ARCHIVE_PATH}" "${EXPORT_PATH}"

echo "[testflight] Archiving Impromptu (Release, generic/platform=iOS)..."
xcodebuild archive \
  -project "${PROJECT_PATH}" \
  -scheme Impromptu \
  -configuration Release \
  -destination "generic/platform=iOS" \
  -archivePath "${ARCHIVE_PATH}" \
  -allowProvisioningUpdates \
  -authenticationKeyPath "${KEY_FILE}" \
  -authenticationKeyID "${KEY_ID}" \
  -authenticationKeyIssuerID "${ISSUER_ID}" \
  IMP_SKIP_WEB_SYNC=1 \
  "${BUILD_SETTINGS[@]}"

echo "[testflight] Exporting archive (destination=${DESTINATION})..."
xcodebuild -exportArchive \
  -archivePath "${ARCHIVE_PATH}" \
  -exportPath "${EXPORT_PATH}" \
  -exportOptionsPlist "${EXPORT_OPTIONS}" \
  -allowProvisioningUpdates \
  -authenticationKeyPath "${KEY_FILE}" \
  -authenticationKeyID "${KEY_ID}" \
  -authenticationKeyIssuerID "${ISSUER_ID}"

echo "[testflight] Completed (destination=${DESTINATION}, archive=${ARCHIVE_PATH})."
