#!/usr/bin/env bash
# Build, archive, and export/upload the Impromptu iOS companion app to TestFlight.
# Requires macOS with Xcode 27+ and the iOS 27+ SDK (App Store Connect ITMS-90725).
#
# Configuration (environment variables; never pass private key material in argv):
#   DEVELOPMENT_TEAM          10-char Apple Developer Team ID (or set in Config/Local.xcconfig)
#   ASC_API_KEY_ID            App Store Connect API Key ID
#   ASC_API_ISSUER_ID         App Store Connect API Issuer UUID
#   ASC_API_KEY_PATH          Path to existing AuthKey_<ID>.p8 file, OR
#   ASC_API_KEY_P8            Raw PEM contents of the .p8 key (written to 0600 temp file), OR
#   ASC_API_KEY_P8_BASE64     Base64-encoded .p8 key (decoded to 0600 temp file)
#   IMP_BUNDLE_IDENTIFIER     Optional bundle ID override (default: is.suo.impromptu)
#   IMP_APP_GROUP_IDENTIFIER  Optional App Group ID override (default: group.<bundle_id>)
#   IMP_PUSH_RELAY_URL        Optional https:// stateless E2EE push relay base URL
#   IMP_UI_BUNDLE_MANIFEST_URL    Optional single-origin https:// OTA ui-bundle-manifest.json URL
#   IMP_UI_BUNDLE_PUBLIC_KEY_HEX  Optional 64-hex Ed25519 verifying key pinned in Info.plist
#   MARKETING_VERSION         Optional CFBundleShortVersionString override (e.g. 0.1.0)
#   CURRENT_PROJECT_VERSION   Optional CFBundleVersion override (e.g. 42)
#   OUTPUT_DIR                Optional output directory (default: mobile/ios/build)
set -euo pipefail
set +x

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
IOS_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
PROJECT_PATH="${IOS_DIR}/Impromptu.xcodeproj"
LOCAL_XCCONFIG="${IOS_DIR}/Config/Local.xcconfig"
SIGNING_XCCONFIG="${IOS_DIR}/Config/Signing.xcconfig"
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
      sed -n '2,19p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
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

read_xcconfig_key() {
  local cfg_path="$1"
  local key="$2"
  [[ -f "${cfg_path}" ]] || return 0
  python3 - "${cfg_path}" "${key}" <<'PY'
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

read_local_xcconfig_key() {
  read_xcconfig_key "${LOCAL_XCCONFIG}" "$1"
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
EFFECTIVE_BUNDLE_ID="${IMP_BUNDLE_IDENTIFIER:-}"
if [[ -n "${EFFECTIVE_BUNDLE_ID}" ]]; then
  if [[ ! "${EFFECTIVE_BUNDLE_ID}" =~ ^[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$ ]]; then
    echo "error: IMP_BUNDLE_IDENTIFIER must be a valid reverse-DNS bundle identifier." >&2
    exit 1
  fi
  BUILD_SETTINGS+=("IMP_BUNDLE_IDENTIFIER=${EFFECTIVE_BUNDLE_ID}")
else
  EFFECTIVE_BUNDLE_ID="$(read_xcconfig_key "${LOCAL_XCCONFIG}" IMP_BUNDLE_IDENTIFIER)"
  if [[ -z "${EFFECTIVE_BUNDLE_ID}" ]]; then
    EFFECTIVE_BUNDLE_ID="$(read_xcconfig_key "${SIGNING_XCCONFIG}" IMP_BUNDLE_IDENTIFIER)"
  fi
  EFFECTIVE_BUNDLE_ID="${EFFECTIVE_BUNDLE_ID:-is.suo.impromptu}"
  if [[ ! "${EFFECTIVE_BUNDLE_ID}" =~ ^[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$ ]]; then
    echo "error: resolved IMP_BUNDLE_IDENTIFIER must be a valid reverse-DNS bundle identifier." >&2
    exit 1
  fi
fi
LIVE_ACTIVITY_BUNDLE_ID="${EFFECTIVE_BUNDLE_ID}.LiveActivity"
NSE_BUNDLE_ID="${EFFECTIVE_BUNDLE_ID}.NotificationService"

EFFECTIVE_APP_GROUP_ID="${IMP_APP_GROUP_IDENTIFIER:-}"
if [[ -n "${EFFECTIVE_APP_GROUP_ID}" ]]; then
  if [[ ! "${EFFECTIVE_APP_GROUP_ID}" =~ ^group\.[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$ ]]; then
    echo "error: IMP_APP_GROUP_IDENTIFIER must be a valid 'group.<reverse-dns>' identifier." >&2
    exit 1
  fi
  BUILD_SETTINGS+=("IMP_APP_GROUP_IDENTIFIER=${EFFECTIVE_APP_GROUP_ID}")
else
  EFFECTIVE_APP_GROUP_ID="$(read_xcconfig_key "${LOCAL_XCCONFIG}" IMP_APP_GROUP_IDENTIFIER)"
  if [[ -z "${EFFECTIVE_APP_GROUP_ID}" ]]; then
    EFFECTIVE_APP_GROUP_ID="$(read_xcconfig_key "${SIGNING_XCCONFIG}" IMP_APP_GROUP_IDENTIFIER)"
  fi
  if [[ -z "${EFFECTIVE_APP_GROUP_ID}" || "${EFFECTIVE_APP_GROUP_ID}" == 'group.$(IMP_BUNDLE_IDENTIFIER)' ]]; then
    EFFECTIVE_APP_GROUP_ID="group.${EFFECTIVE_BUNDLE_ID}"
  fi
  if [[ ! "${EFFECTIVE_APP_GROUP_ID}" =~ ^group\.[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$ ]]; then
    echo "error: resolved IMP_APP_GROUP_IDENTIFIER must be a valid 'group.<reverse-dns>' identifier." >&2
    exit 1
  fi
fi

validate_push_relay_url() {
  python3 - "$1" <<'PY'
import ipaddress, sys, urllib.parse

def is_disallowed_public_host(host: str) -> bool:
    trimmed = host[:-1] if host.endswith(".") else host
    if (
        trimmed in ("localhost", "metadata")
        or trimmed.endswith((".localhost", ".local", ".internal"))
    ):
        return True
    try:
        addr = ipaddress.ip_address(trimmed)
    except ValueError:
        return "." not in trimmed
    if isinstance(addr, ipaddress.IPv6Address) and addr.ipv4_mapped is not None:
        addr = addr.ipv4_mapped
    if isinstance(addr, ipaddress.IPv4Address):
        b = addr.packed
        return (
            b[0] in (0, 10, 127)
            or (b[0] == 100 and (b[1] & 0xC0) == 64)
            or (b[0] == 169 and b[1] == 254)
            or (b[0] == 172 and 16 <= b[1] <= 31)
            or (b[0] == 192 and b[1] == 168)
            or b[0] >= 224
        )
    b = addr.packed
    return (
        addr.is_unspecified
        or addr.is_loopback
        or (b[0] & 0xFE) == 0xFC
        or (b[0] == 0xFE and (b[1] & 0xC0) == 0x80)
        or b[0] == 0xFF
    )

raw = sys.argv[1].strip()
if (
    not raw
    or len(raw.encode("utf-8")) > 1024
    or any(ch.isspace() or ord(ch) <= 0x20 or ord(ch) == 0x7f for ch in raw)
):
    raise SystemExit("error: IMP_PUSH_RELAY_URL must be 1..1024 bytes without whitespace/control bytes.")
if any(ch in raw for ch in ("?", "#", "\\")):
    raise SystemExit("error: IMP_PUSH_RELAY_URL must not contain query, fragment, or backslash.")
parsed = urllib.parse.urlsplit(raw)
try:
    port = parsed.port
except ValueError:
    raise SystemExit("error: IMP_PUSH_RELAY_URL has an invalid port.")
if (
    parsed.scheme != "https"
    or not parsed.hostname
    or "@" in parsed.netloc
    or parsed.username is not None
    or parsed.password is not None
    or parsed.query
    or parsed.fragment
    or (port is not None and not (1 <= port <= 65535))
    or "//" in parsed.path
    or any(seg in (".", "..") for seg in parsed.path.split("/") if seg)
):
    raise SystemExit(
        "error: IMP_PUSH_RELAY_URL must be an https:// base URL without credentials, query, fragment, '//', or dot segments."
    )
host = parsed.hostname.lower()
if is_disallowed_public_host(host):
    raise SystemExit("error: IMP_PUSH_RELAY_URL must not target a private, loopback, or metadata host.")
fmt_host = f"[{host}]" if ":" in host else host
netloc = f"{fmt_host}:{port}" if port is not None and port != 443 else fmt_host
path = parsed.path.rstrip("/")
print(urllib.parse.urlunsplit(("https", netloc, path, "", "")))
PY
}

PUSH_RELAY_URL=""
if [[ -n "${IMP_PUSH_RELAY_URL+x}" && -n "${IMP_PUSH_RELAY_URL}" ]]; then
  PUSH_RELAY_FILE="${WORK_DIR}/push_relay_url.txt"
  validate_push_relay_url "${IMP_PUSH_RELAY_URL}" > "${PUSH_RELAY_FILE}"
  PUSH_RELAY_URL="$(cat "${PUSH_RELAY_FILE}")"
  PUSH_RELAY_URL_XCCONFIG="${PUSH_RELAY_URL%%://*}"'$(IMP_URL_SCHEME_SEP)/'"${PUSH_RELAY_URL#*://}"
  BUILD_SETTINGS+=("IMP_PUSH_RELAY_URL=${PUSH_RELAY_URL_XCCONFIG}")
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

OTA_MANIFEST_URL=""
if [[ -n "${IMP_UI_BUNDLE_MANIFEST_URL+x}" && -n "${IMP_UI_BUNDLE_MANIFEST_URL}" ]]; then
  OTA_URL_FILE="${WORK_DIR}/ota_manifest_url.txt"
  python3 - "${IMP_UI_BUNDLE_MANIFEST_URL}" > "${OTA_URL_FILE}" <<'PY'
import sys, urllib.parse
raw = sys.argv[1].strip()
if not raw or any(ch.isspace() for ch in raw):
    raise SystemExit("error: IMP_UI_BUNDLE_MANIFEST_URL must not be empty or contain whitespace.")
parsed = urllib.parse.urlsplit(raw)
if (
    parsed.scheme != "https"
    or not parsed.hostname
    or parsed.username is not None
    or parsed.password is not None
    or parsed.fragment
    or not parsed.path.endswith(".json")
):
    raise SystemExit(
        "error: IMP_UI_BUNDLE_MANIFEST_URL must be an https:// URL ending in .json without credentials or fragment."
    )
print(raw)
PY
  OTA_MANIFEST_URL="$(cat "${OTA_URL_FILE}")"
  # Avoid `\/` in `${var/pat/rep}`: macOS Bash 3.2 preserves the literal backslash.
  OTA_MANIFEST_URL_XCCONFIG="${OTA_MANIFEST_URL%%://*}"'$(IMP_URL_SCHEME_SEP)/'"${OTA_MANIFEST_URL#*://}"
  BUILD_SETTINGS+=("IMP_UI_BUNDLE_MANIFEST_URL=${OTA_MANIFEST_URL_XCCONFIG}")
fi

OTA_PUBLIC_KEY_HEX=""
if [[ -n "${IMP_UI_BUNDLE_PUBLIC_KEY_HEX+x}" && -n "${IMP_UI_BUNDLE_PUBLIC_KEY_HEX}" ]]; then
  OTA_PUBLIC_KEY_HEX="${IMP_UI_BUNDLE_PUBLIC_KEY_HEX#"${IMP_UI_BUNDLE_PUBLIC_KEY_HEX%%[![:space:]]*}"}"
  OTA_PUBLIC_KEY_HEX="${OTA_PUBLIC_KEY_HEX%"${OTA_PUBLIC_KEY_HEX##*[![:space:]]}"}"
  OTA_PUBLIC_KEY_HEX="$(printf '%s' "${OTA_PUBLIC_KEY_HEX}" | tr '[:upper:]' '[:lower:]')"
  if [[ ! "${OTA_PUBLIC_KEY_HEX}" =~ ^[0-9a-f]{64}$ ]]; then
    echo "error: IMP_UI_BUNDLE_PUBLIC_KEY_HEX must be exactly 64 hex characters (32-byte Ed25519 public key)." >&2
    exit 1
  fi
  BUILD_SETTINGS+=("IMP_UI_BUNDLE_PUBLIC_KEY_HEX=${OTA_PUBLIC_KEY_HEX}")
fi

if [[ -n "${OTA_MANIFEST_URL}" && -z "${OTA_PUBLIC_KEY_HEX}" ]]; then
  echo "error: IMP_UI_BUNDLE_MANIFEST_URL requires IMP_UI_BUNDLE_PUBLIC_KEY_HEX so release-feed OTA verification is Ed25519-pinned." >&2
  exit 1
fi

ARCHIVE_PATH="${OUTPUT_DIR}/Impromptu.xcarchive"
EXPORT_PATH="${OUTPUT_DIR}/export"

if [[ "${DRY_RUN}" == "1" ]]; then
  echo "[testflight] Dry-run validation passed (destination=${DESTINATION}, archive=${ARCHIVE_PATH})."
  exit 0
fi

bash "${SCRIPT_DIR}/select_xcode.sh" --check-only

if [[ "${SKIP_WEB_SYNC}" != "1" ]]; then
  IMP_SYNC_DEMO_STORE=1 bash "${SCRIPT_DIR}/sync_web_phase.sh" --sync-only
fi

REPO_ROOT="$(cd "${IOS_DIR}/../.." && pwd)"
if [[ -s "${REPO_ROOT}/mobile/bundle/demo.sqlite" && -s "${REPO_ROOT}/mobile/bundle/ui-bundle/ui-bundle-manifest.json" ]]; then
  export IMP_SKIP_BUNDLE_SYNC=1
  # Pass as a build setting too: Xcode's build service does not forward
  # arbitrary caller env vars into PhaseScriptExecution run scripts.
  BUILD_SETTINGS+=("IMP_SKIP_BUNDLE_SYNC=1")
fi

# Idempotently verify or register an embedded extension child Bundle ID in App Store Connect
# before `xcodebuild archive` so headless automatic signing (`-allowProvisioningUpdates`) can
# mint its distribution provisioning profile on the first TestFlight upload.
# Zero secrets or tokens touch argv or logs.
ensure_extension_bundle_id() {
  local ext_bundle_id="$1"
  local ext_name="$2"
  local ext_label="$3"
  local cap_hint="$4"
  [[ "${IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT:-0}" != "1" ]] || return 0
  command -v openssl >/dev/null 2>&1 || return 0
  grep -qE '^-----BEGIN (EC )?PRIVATE KEY-----' "${KEY_FILE}" || return 0
  python3 - "${KEY_FILE}" "${KEY_ID}" "${ISSUER_ID}" "${ext_bundle_id}" "${ext_name}" "${ext_label}" "${cap_hint}" <<'PY'
import base64, json, subprocess, sys, time, urllib.error, urllib.parse, urllib.request

key_file, key_id, issuer_id, ext_bundle_id, EXT_NAME, EXT_LABEL, CAP_HINT = sys.argv[1:8]
API_BASE = "https://api.appstoreconnect.apple.com/v1"


def b64url(raw):
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode("ascii")


def read_der_len(buf, idx):
    if idx >= len(buf):
        raise ValueError("truncated DER length")
    first = buf[idx]
    idx += 1
    if first < 0x80:
        return first, idx
    nbytes = first & 0x7F
    if nbytes == 0 or nbytes > 2 or idx + nbytes > len(buf):
        raise ValueError("invalid DER length")
    return int.from_bytes(buf[idx : idx + nbytes], "big"), idx + nbytes


def read_der_uint256(buf, idx):
    if idx >= len(buf) or buf[idx] != 0x02:
        raise ValueError("expected DER INTEGER")
    length, idx = read_der_len(buf, idx + 1)
    if length == 0 or idx + length > len(buf):
        raise ValueError("invalid DER INTEGER length")
    raw = buf[idx : idx + length]
    val = int.from_bytes(raw, "big")
    if (raw[0] & 0x80) or val <= 0 or val >= (1 << 256):
        raise ValueError("ECDSA component out of P-256 range")
    return val.to_bytes(32, "big"), idx + length


def sign_asc_jwt():
    now = int(time.time())
    hdr = b64url(json.dumps({"alg": "ES256", "kid": key_id, "typ": "JWT"}, separators=(",", ":")).encode("ascii"))
    pay = b64url(
        json.dumps(
            {"iss": issuer_id, "iat": now, "exp": now + 600, "aud": "appstoreconnect-v1"},
            separators=(",", ":"),
        ).encode("ascii")
    )
    msg = f"{hdr}.{pay}"
    proc = subprocess.run(
        ["openssl", "dgst", "-sha256", "-sign", key_file],
        input=msg.encode("ascii"),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )
    if proc.returncode != 0 or not proc.stdout or proc.stdout[0] != 0x30:
        raise RuntimeError("openssl ES256 sign failed")
    seq_len, idx = read_der_len(proc.stdout, 1)
    if idx + seq_len != len(proc.stdout):
        raise ValueError("DER SEQUENCE length mismatch")
    r_bytes, idx = read_der_uint256(proc.stdout, idx)
    s_bytes, idx = read_der_uint256(proc.stdout, idx)
    if idx != len(proc.stdout):
        raise ValueError("trailing DER signature bytes")
    return f"{msg}.{b64url(r_bytes + s_bytes)}"


def asc_call(token, method, path, body=None):
    data = json.dumps(body).encode("utf-8") if body is not None else None
    headers = {"Authorization": f"Bearer {token}", "Accept": "application/json"}
    if data is not None:
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(f"{API_BASE}{path}", data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            return resp.status, (json.loads(raw) if raw.strip() else {})
    except urllib.error.HTTPError as err:
        raw = err.read().decode("utf-8", errors="replace")
        try:
            parsed = json.loads(raw) if raw.strip() else {}
        except json.JSONDecodeError:
            parsed = {}
        return err.code, parsed


def lookup_id(token):
    quoted = urllib.parse.quote(ext_bundle_id, safe="")
    status, doc = asc_call(token, "GET", f"/bundleIds?filter%5Bidentifier%5D={quoted}&limit=200")
    if status != 200:
        return status, "", doc
    for item in doc.get("data") or []:
        attrs = item.get("attributes") or {}
        if attrs.get("identifier") == ext_bundle_id and attrs.get("platform") in ("IOS", "UNIVERSAL", None):
            return 200, str(item.get("id") or ""), doc
    return 200, "", doc


def err_summary(doc):
    parts = []
    for err in doc.get("errors") or []:
        title = str(err.get("title") or "").strip()
        detail = str(err.get("detail") or "").strip()
        text = ": ".join(x for x in (title, detail) if x)
        if text:
            parts.append(text)
    return "; ".join(parts) or "no error detail"


try:
    jwt_token = sign_asc_jwt()
    status, existing_id, doc = lookup_id(jwt_token)
    if status == 200 and existing_id:
        print(f"[testflight] Verified {EXT_LABEL} Bundle ID: {ext_bundle_id} (id={existing_id})")
        raise SystemExit(0)
    if status == 200:
        create_status, create_doc = asc_call(
            jwt_token,
            "POST",
            "/bundleIds",
            {
                "data": {
                    "type": "bundleIds",
                    "attributes": {"identifier": ext_bundle_id, "name": EXT_NAME, "platform": "IOS"},
                }
            },
        )
        if create_status in (200, 201):
            created_id = str((create_doc.get("data") or {}).get("id") or "")
            print(f"[testflight] Registered {EXT_LABEL} Bundle ID: {ext_bundle_id} (id={created_id})")
            raise SystemExit(0)
        if create_status == 409:
            _, raced_id, _ = lookup_id(jwt_token)
            if raced_id:
                print(f"[testflight] Verified {EXT_LABEL} Bundle ID: {ext_bundle_id} (id={raced_id})")
                raise SystemExit(0)
        status, doc = create_status, create_doc
    print(
        f"[testflight] warning: could not pre-register {ext_bundle_id} via App Store Connect API "
        f"(HTTP {status}: {err_summary(doc)}); proceeding with xcodebuild -allowProvisioningUpdates. "
        f"If extension signing fails, register iOS App ID '{ext_bundle_id}' once at "
        f"https://developer.apple.com/account/resources/identifiers/list ({CAP_HINT}).",
        file=sys.stderr,
    )
except Exception as exc:  # Non-fatal: let xcodebuild -allowProvisioningUpdates remain authoritative.
    print(
        f"[testflight] warning: {EXT_LABEL} Bundle ID preflight skipped ({exc.__class__.__name__}); "
        "proceeding with xcodebuild -allowProvisioningUpdates.",
        file=sys.stderr,
    )
PY
}

ensure_extension_bundle_id "${LIVE_ACTIVITY_BUNDLE_ID}" "Impromptu Live Activity" "Live Activity" "zero extra capabilities needed"
ensure_extension_bundle_id "${NSE_BUNDLE_ID}" "Impromptu Notification Service" "Notification Service" "enable App Groups with ${EFFECTIVE_APP_GROUP_ID}"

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

ARCHIVED_APP="${ARCHIVE_PATH}/Products/Applications/Impromptu.app"
ARCHIVED_LIVE_ACTIVITY="${ARCHIVED_APP}/PlugIns/ImpromptuLiveActivityExtension.appex"
ARCHIVED_NSE="${ARCHIVED_APP}/PlugIns/ImpromptuNotificationService.appex"
if [[ -L "${ARCHIVED_LIVE_ACTIVITY}" || ! -d "${ARCHIVED_LIVE_ACTIVITY}" ]]; then
  echo "error: archived app missing embedded Live Activity extension 'PlugIns/ImpromptuLiveActivityExtension.appex'." >&2
  exit 1
fi
if [[ -L "${ARCHIVED_NSE}" || ! -d "${ARCHIVED_NSE}" ]]; then
  echo "error: archived app missing embedded Notification Service extension 'PlugIns/ImpromptuNotificationService.appex'." >&2
  exit 1
fi
for required_rel in \
  "www/index.html" \
  "ui-bundle/ui-bundle-manifest.json" \
  "ui-bundle/ui/dist/asset_manifest.json" \
  "demo.sqlite" \
  "PlugIns/ImpromptuLiveActivityExtension.appex/Info.plist" \
  "PlugIns/ImpromptuLiveActivityExtension.appex/PrivacyInfo.xcprivacy" \
  "PlugIns/ImpromptuNotificationService.appex/Info.plist" \
  "PlugIns/ImpromptuNotificationService.appex/PrivacyInfo.xcprivacy"; do
  if [[ ! -s "${ARCHIVED_APP}/${required_rel}" || -L "${ARCHIVED_APP}/${required_rel}" ]]; then
    echo "error: archived app missing required bundled resource '${required_rel}'." >&2
    exit 1
  fi
done
python3 - \
  "${ARCHIVED_APP}/Info.plist" \
  "${ARCHIVED_LIVE_ACTIVITY}/Info.plist" \
  "${ARCHIVED_NSE}/Info.plist" \
  "${OTA_MANIFEST_URL}" \
  "${OTA_PUBLIC_KEY_HEX}" \
  "${EFFECTIVE_BUNDLE_ID}" \
  "${LIVE_ACTIVITY_BUNDLE_ID}" \
  "${NSE_BUNDLE_ID}" \
  "${EFFECTIVE_APP_GROUP_ID}" \
  "${PUSH_RELAY_URL}" > "${WORK_DIR}/archived_push_relay_url.txt" <<'PY'
import pathlib, plistlib, sys, urllib.parse
(
    plist_path,
    ext_plist_path,
    nse_plist_path,
    expected_url,
    expected_pub,
    expected_bundle_id,
    expected_ext_id,
    expected_nse_id,
    expected_app_group,
    expected_relay_url,
) = sys.argv[1:11]
info = plistlib.loads(pathlib.Path(plist_path).read_bytes())
actual_url = str(info.get("IMPUIBundleManifestURL", "")).strip()
parsed = urllib.parse.urlsplit(actual_url)
if parsed.scheme != "https" or not parsed.hostname or "$(" in actual_url:
    raise SystemExit(f"error: archived Info.plist has invalid IMPUIBundleManifestURL: {actual_url!r}")
if expected_url and actual_url != expected_url:
    raise SystemExit(
        f"error: archived Info.plist IMPUIBundleManifestURL mismatch: expected {expected_url!r}, got {actual_url!r}"
    )
actual_pub = str(info.get("IMPUIBundlePublicKeyHex", "")).strip()
if "$(" in actual_pub:
    raise SystemExit(f"error: archived Info.plist has unexpanded IMPUIBundlePublicKeyHex: {actual_pub!r}")
if expected_pub and actual_pub != expected_pub:
    raise SystemExit("error: archived Info.plist IMPUIBundlePublicKeyHex does not match pinned key.")
if info.get("NSSupportsLiveActivities") is not True:
    raise SystemExit("error: archived Info.plist must set NSSupportsLiveActivities = true.")

actual_group = str(info.get("IMPAppGroupIdentifier", "")).strip()
if actual_group != expected_app_group or "$(" in actual_group:
    raise SystemExit(
        f"error: archived Info.plist IMPAppGroupIdentifier mismatch: expected {expected_app_group!r}, got {actual_group!r}"
    )
actual_relay = str(info.get("IMPPushRelayURL", "")).strip()
if "$(" in actual_relay:
    raise SystemExit(f"error: archived Info.plist has invalid IMPPushRelayURL: {actual_relay!r}")
if expected_relay_url and actual_relay.rstrip("/") != expected_relay_url.rstrip("/"):
    raise SystemExit(
        f"error: archived Info.plist IMPPushRelayURL mismatch: expected {expected_relay_url!r}, got {actual_relay!r}"
    )
bg_modes = info.get("UIBackgroundModes")
required_bg_modes = {"remote-notification", "fetch", "processing"}
if not isinstance(bg_modes, list) or not required_bg_modes.issubset(set(bg_modes)):
    raise SystemExit(
        f"error: archived Info.plist UIBackgroundModes must include {sorted(required_bg_modes)}, got {bg_modes!r}"
    )
bg_ids = info.get("BGTaskSchedulerPermittedIdentifiers")
required_bg_ids = {f"{expected_bundle_id}.refresh", f"{expected_bundle_id}.bundle-stage"}
if not isinstance(bg_ids, list) or not required_bg_ids.issubset(set(bg_ids)):
    raise SystemExit(
        f"error: archived Info.plist BGTaskSchedulerPermittedIdentifiers must include {sorted(required_bg_ids)}, got {bg_ids!r}"
    )

def verify_extension(label, path, expected_id, expected_point):
    ext_info = plistlib.loads(pathlib.Path(path).read_bytes())
    actual_id = str(ext_info.get("CFBundleIdentifier", "")).strip()
    if actual_id != expected_id or "$(" in actual_id:
        raise SystemExit(
            f"error: {label} extension CFBundleIdentifier mismatch: expected {expected_id!r}, got {actual_id!r}"
        )
    ns_ext = ext_info.get("NSExtension")
    ext_point = ns_ext.get("NSExtensionPointIdentifier") if isinstance(ns_ext, dict) else None
    if ext_point != expected_point:
        raise SystemExit(
            f"error: {label} extension NSExtensionPointIdentifier must be {expected_point!r}, got {ext_point!r}"
        )
    for ver_key in ("CFBundleShortVersionString", "CFBundleVersion"):
        app_ver = str(info.get(ver_key, "")).strip()
        ext_ver = str(ext_info.get(ver_key, "")).strip()
        if not ext_ver or "$(" in ext_ver or (app_ver and ext_ver != app_ver):
            raise SystemExit(
                f"error: {label} extension {ver_key} ({ext_ver!r}) must match host app ({app_ver!r})."
            )
    return ext_info

verify_extension("Live Activity", ext_plist_path, expected_ext_id, "com.apple.widgetkit-extension")
nse_info = verify_extension(
    "Notification Service", nse_plist_path, expected_nse_id, "com.apple.usernotifications.service"
)
nse_group = str(nse_info.get("IMPAppGroupIdentifier", "")).strip()
if nse_group != expected_app_group or "$(" in nse_group:
    raise SystemExit(
        f"error: Notification Service extension IMPAppGroupIdentifier mismatch: expected {expected_app_group!r}, got {nse_group!r}"
    )
print(actual_relay)
PY
validate_push_relay_url "$(cat "${WORK_DIR}/archived_push_relay_url.txt")" > /dev/null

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
