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
#   OUTPUT_DIR                Optional output directory (default: clients/mobile/ios/build)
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
      echo "Usage: clients/mobile/ios/scripts/archive_testflight.sh [--export-only] [--skip-web-sync] [--output-dir <DIR>] [--dry-run]"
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
  echo "error: DEVELOPMENT_TEAM must be a 10-character alphanumeric Apple Team ID (set via env or clients/mobile/ios/Config/Local.xcconfig)." >&2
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
DEV_CERT_SNAPSHOT_FILE=""
CLEANUP_DONE=0
cleanup() {
  local exit_code=$?
  if [[ "${CLEANUP_DONE:-0}" == "1" ]]; then
    exit "${exit_code}"
  fi
  CLEANUP_DONE=1
  trap - EXIT INT TERM
  set +e
  if [[ -n "${DEV_CERT_SNAPSHOT_FILE:-}" && -s "${DEV_CERT_SNAPSHOT_FILE}" ]]; then
    if ! revoke_ephemeral_dev_certs; then
      echo "[testflight] warning: ephemeral Development certificate cleanup failed; continuing exit." >&2
    fi
  fi
  if [[ -n "${WORK_DIR:-}" ]]; then
    rm -rf "${WORK_DIR}"
  fi
  exit "${exit_code}"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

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
SHARE_BUNDLE_ID="${EFFECTIVE_BUNDLE_ID}.share"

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

REPO_ROOT="$(cd "${IOS_DIR}/../../.." && pwd)"
if [[ -s "${REPO_ROOT}/clients/mobile/bundle/demo.sqlite" && -s "${REPO_ROOT}/clients/mobile/bundle/ui-bundle/ui-bundle-manifest.json" ]]; then
  export IMP_SKIP_BUNDLE_SYNC=1
  # Pass as a build setting too: Xcode's build service does not forward
  # arbitrary caller env vars into PhaseScriptExecution run scripts.
  BUILD_SETTINGS+=("IMP_SKIP_BUNDLE_SYNC=1")
fi

# Shared App Store Connect API helper (ES256 JWT signed via openssl, zero pip deps).
# Used to pre-register host and embedded extension Bundle IDs, idempotently enable
# APP_GROUPS and inspect provisioning profiles for App-Group-entitled targets, and,
# on ephemeral GitHub Actions runners (GITHUB_ACTIONS=true), to snapshot existing
# Development certificates, sweep stale 'Created via API' DEVELOPMENT/IOS_DEVELOPMENT
# certificates before archiving, and revoke strictly the newly-minted local
# 'Apple Development: Created via API' certificate(s) on EXIT.
# Zero secrets or tokens touch argv or logs.
asc_api_ready() {
  [[ -n "${KEY_ID:-}" && -n "${ISSUER_ID:-}" && -s "${KEY_FILE:-}" ]] || return 1
  command -v openssl >/dev/null 2>&1 || return 1
  grep -qE '^-----BEGIN (EC )?PRIVATE KEY-----' "${KEY_FILE}" || return 1
}

should_manage_ephemeral_dev_certs() {
  [[ "${GITHUB_ACTIONS:-}" == "true" ]] || return 1
  command -v security >/dev/null 2>&1 || return 1
  asc_api_ready
}

run_asc_helper() {
  local mode="$1"
  shift
  python3 - "${mode}" "${KEY_FILE}" "${KEY_ID}" "${ISSUER_ID}" ${1+"$@"} <<'PY'
import base64, binascii, json, os, pathlib, plistlib, re, subprocess, sys, time, urllib.error, urllib.parse, urllib.request

mode, key_file, key_id, issuer_id = sys.argv[1:5]
mode_args = sys.argv[5:]
API_HOST = "api.appstoreconnect.apple.com"
API_BASE = f"https://{API_HOST}/v1"
PORTAL_BUNDLE_ID_EDIT_URL = "https://developer.apple.com/account/resources/identifiers/bundleId/edit"
PORTAL_BUNDLE_ID_LIST_URL = "https://developer.apple.com/account/resources/identifiers/list/bundleId"
APP_GROUPS_CAPABILITY = "APP_GROUPS"
APP_GROUPS_ENTITLEMENT = "com.apple.security.application-groups"
PROFILES_QUERY = "fields%5Bprofiles%5D=name,profileState,profileType,profileContent&limit=200"
IOS_PROFILE_TYPES = frozenset({"IOS_APP_DEVELOPMENT", "IOS_APP_STORE"})
DEV_CERTS_PATH = "/certificates?filter%5BcertificateType%5D=DEVELOPMENT,IOS_DEVELOPMENT&limit=200"
ALLOWED_DEV_CERT_TYPES = frozenset({"DEVELOPMENT", "IOS_DEVELOPMENT"})
MAX_CERT_PAGES = 20
ASC_ID_RE = re.compile(r"^[A-Za-z0-9_-]{1,128}$")
HEX_RE = re.compile(r"^[0-9a-f]+$")
PEM_CERT_RE = re.compile(r"-----BEGIN CERTIFICATE-----[\s\S]*?-----END CERTIFICATE-----")
SUBJECT_CN_SLASH_RE = re.compile(r"/CN\s*=\s*([^/]+)")
SUBJECT_CN_COMMA_RE = re.compile(r"(?:^|,\s*)CN\s*=\s*([^,]+)")
API_DEV_CERT_NAME_RE = re.compile(
    r"^(?:(?:Apple Development|iOS Development|iPhone Developer)(?::\s*|\s+))?"
    r"Created via API(?:\s+\([A-Za-z0-9]{1,20}\))?$"
)


class AscCertError(RuntimeError):
    """Sanitized, secret-free error safe to include in warning logs."""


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
        timeout=30,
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


def err_summary(doc):
    if not isinstance(doc, dict):
        return "no error detail"
    errors = doc.get("errors")
    if not isinstance(errors, list):
        return "no error detail"
    parts = []
    for err in errors:
        if not isinstance(err, dict):
            continue
        title = str(err.get("title") or "").strip()
        detail = str(err.get("detail") or "").strip()
        text = ": ".join(x for x in (title, detail) if x)
        if text:
            parts.append(text)
    return "; ".join(parts) or "no error detail"


def extract_profile_app_groups(raw_b64):
    """Extract com.apple.security.application-groups from a base64 CMS-wrapped .mobileprovision."""
    if not isinstance(raw_b64, str):
        return None
    compact = "".join(raw_b64.split())
    if not compact:
        return None
    try:
        der = base64.b64decode(compact.encode("ascii"), validate=True)
    except (UnicodeEncodeError, binascii.Error, ValueError):
        return None
    start = der.find(b"<?xml")
    if start < 0:
        start = der.find(b"<plist")
    if start < 0:
        return None
    end = der.find(b"</plist>", start)
    if end < 0:
        return None
    try:
        doc = plistlib.loads(der[start : end + len(b"</plist>")], fmt=plistlib.FMT_XML)
    except Exception:
        return None
    if not isinstance(doc, dict):
        return None
    ents = doc.get("Entitlements")
    if not isinstance(ents, dict):
        return None
    groups = ents.get(APP_GROUPS_ENTITLEMENT)
    if groups is None:
        return []
    if not isinstance(groups, list) or not all(isinstance(g, str) for g in groups):
        return None
    return groups


def print_app_group_portal_note(resource_id, app_group_id, reason):
    if resource_id and ASC_ID_RE.fullmatch(resource_id):
        url = f"{PORTAL_BUNDLE_ID_EDIT_URL}/{urllib.parse.quote(resource_id, safe='')}"
    else:
        url = PORTAL_BUNDLE_ID_LIST_URL
    print(
        f"[testflight] note: {reason}. "
        "Apple's App Store Connect REST API cannot attach an App Group container identifier with an API key; "
        f"if provisioning fails, open {url} "
        f"(App Groups -> Configure -> check '{app_group_id}' -> Continue -> Save -> Confirm)."
    )


def lookup_app_groups_capability(token, quoted_id):
    status, doc = asc_call(token, "GET", f"/bundleIds/{quoted_id}/bundleIdCapabilities?limit=200")
    if status != 200 or not isinstance(doc, dict) or not isinstance(doc.get("data"), list):
        return False, "", status, doc
    for item in doc["data"]:
        if not isinstance(item, dict):
            continue
        attrs = item.get("attributes")
        if isinstance(attrs, dict) and attrs.get("capabilityType") == APP_GROUPS_CAPABILITY:
            return True, sanitize_log_field(item.get("id"), "enabled"), 200, doc
    return True, "", 200, doc


def ensure_app_groups(token, bundle_id, resource_id, app_group_id, newly_created):
    quoted_id = urllib.parse.quote(resource_id, safe="")
    ok, cap_id, status, doc = lookup_app_groups_capability(token, quoted_id)
    if not ok:
        detail = "malformed response" if status == 200 else f"HTTP {status}: {err_summary(doc)}"
        print(
            f"[testflight] warning: could not query capabilities for {bundle_id} ({detail}); "
            "proceeding with xcodebuild -allowProvisioningUpdates.",
            file=sys.stderr,
        )
        print_app_group_portal_note(
            resource_id, app_group_id, f"could not verify APP_GROUPS capability for {bundle_id}"
        )
        return

    cap_newly_enabled = False
    if cap_id:
        print(f"[testflight] Verified APP_GROUPS capability on {bundle_id} (id={cap_id})")
    else:
        post_status, post_doc = asc_call(
            token,
            "POST",
            "/bundleIdCapabilities",
            {
                "data": {
                    "type": "bundleIdCapabilities",
                    "attributes": {"capabilityType": APP_GROUPS_CAPABILITY},
                    "relationships": {
                        "bundleId": {"data": {"type": "bundleIds", "id": resource_id}}
                    },
                }
            },
        )
        if post_status in (200, 201):
            data = post_doc.get("data") if isinstance(post_doc, dict) else None
            created_cap = sanitize_log_field(data.get("id") if isinstance(data, dict) else None, "enabled")
            print(f"[testflight] Enabled APP_GROUPS capability on {bundle_id} (id={created_cap})")
            cap_newly_enabled = True
        elif post_status == 409:
            r_ok, r_cap_id, _, _ = lookup_app_groups_capability(token, quoted_id)
            if r_ok and r_cap_id:
                print(f"[testflight] Verified APP_GROUPS capability on {bundle_id} (id={r_cap_id})")
            else:
                print(
                    f"[testflight] warning: could not enable APP_GROUPS capability on {bundle_id} "
                    f"(HTTP 409: {err_summary(post_doc)}); proceeding with xcodebuild -allowProvisioningUpdates.",
                    file=sys.stderr,
                )
                print_app_group_portal_note(
                    resource_id, app_group_id, f"APP_GROUPS capability is not confirmed on {bundle_id}"
                )
                return
        else:
            print(
                f"[testflight] warning: could not enable APP_GROUPS capability on {bundle_id} "
                f"(HTTP {post_status}: {err_summary(post_doc)}); proceeding with xcodebuild -allowProvisioningUpdates.",
                file=sys.stderr,
            )
            print_app_group_portal_note(
                resource_id, app_group_id, f"APP_GROUPS capability is not confirmed on {bundle_id}"
            )
            return

    # Non-blocking check: a freshly saved portal binding invalidates old profiles until
    # xcodebuild -allowProvisioningUpdates regenerates them.
    p_status, p_doc = asc_call(token, "GET", f"/bundleIds/{quoted_id}/profiles?{PROFILES_QUERY}")
    if p_status != 200 or not isinstance(p_doc, dict) or not isinstance(p_doc.get("data"), list):
        detail = "malformed response" if p_status == 200 else f"HTTP {p_status}: {err_summary(p_doc)}"
        print(
            f"[testflight] warning: could not inspect provisioning profiles for {bundle_id} ({detail}); "
            "proceeding with xcodebuild -allowProvisioningUpdates.",
            file=sys.stderr,
        )
        print_app_group_portal_note(
            resource_id, app_group_id, f"could not verify App Group '{app_group_id}' in profiles for {bundle_id}"
        )
        return

    active_with = []
    active_missing = []
    observed = []
    for item in p_doc["data"]:
        if not isinstance(item, dict):
            continue
        attrs = item.get("attributes")
        if not isinstance(attrs, dict) or attrs.get("profileType") not in IOS_PROFILE_TYPES:
            continue
        name = sanitize_log_field(attrs.get("name"), "unnamed")
        state = sanitize_log_field(attrs.get("profileState"), "UNKNOWN")
        groups = extract_profile_app_groups(attrs.get("profileContent"))
        if groups is None:
            observed.append(f"{name} [{state}]=<unreadable>")
            if state == "ACTIVE":
                active_missing.append(name)
            continue
        safe_groups = [sanitize_log_field(g, "") for g in groups]
        observed.append(f"{name} [{state}]={safe_groups}")
        if state == "ACTIVE":
            if app_group_id in groups:
                active_with.append(name)
            else:
                active_missing.append(name)

    if active_with and not active_missing and not newly_created and not cap_newly_enabled:
        print(
            f"[testflight] Verified App Group '{app_group_id}' in ACTIVE provisioning profile "
            f"for {bundle_id} ({active_with[0]})"
        )
        return

    detail = f"observed: {', '.join(observed[:5])}" if observed else "no iOS provisioning profiles found yet"
    if len(observed) > 5:
        detail += f" (+{len(observed) - 5} more)"
    print_app_group_portal_note(
        resource_id,
        app_group_id,
        f"App Group '{app_group_id}' is not yet verified in all ACTIVE iOS provisioning profiles for {bundle_id} ({detail})",
    )


def cmd_ensure_bundle_id(bundle_id, display_name, label, app_group_id, id_map_path):
    cap_hint = f"enable App Groups with {app_group_id}" if app_group_id else "zero extra capabilities needed"

    def lookup_id(token):
        quoted = urllib.parse.quote(bundle_id, safe="")
        status, doc = asc_call(token, "GET", f"/bundleIds?filter%5Bidentifier%5D={quoted}&limit=200")
        if status != 200 or not isinstance(doc, dict) or not isinstance(doc.get("data"), list):
            return status, "", doc
        for item in doc["data"]:
            if not isinstance(item, dict):
                continue
            attrs = item.get("attributes") or {}
            if attrs.get("identifier") == bundle_id and attrs.get("platform") in ("IOS", "UNIVERSAL", None):
                return 200, str(item.get("id") or ""), doc
        return 200, "", doc

    try:
        jwt_token = sign_asc_jwt()
        status, existing_id, doc = lookup_id(jwt_token)
        resource_id = ""
        newly_created = False
        if status == 200 and existing_id:
            resource_id = existing_id
            print(f"[testflight] Verified {label} Bundle ID: {bundle_id} (id={sanitize_log_field(resource_id)})")
        elif status == 200 and isinstance(doc, dict) and isinstance(doc.get("data"), list):
            create_status, create_doc = asc_call(
                jwt_token,
                "POST",
                "/bundleIds",
                {
                    "data": {
                        "type": "bundleIds",
                        "attributes": {"identifier": bundle_id, "name": display_name, "platform": "IOS"},
                    }
                },
            )
            if create_status in (200, 201):
                data = create_doc.get("data") if isinstance(create_doc, dict) else None
                resource_id = str((data.get("id") if isinstance(data, dict) else "") or "")
                newly_created = True
                print(f"[testflight] Registered {label} Bundle ID: {bundle_id} (id={sanitize_log_field(resource_id)})")
            elif create_status == 409:
                _, raced_id, _ = lookup_id(jwt_token)
                if raced_id:
                    resource_id = raced_id
                    print(f"[testflight] Verified {label} Bundle ID: {bundle_id} (id={sanitize_log_field(resource_id)})")
                else:
                    status, doc = create_status, create_doc
            else:
                status, doc = create_status, create_doc

        if resource_id or newly_created:
            if app_group_id:
                if not ASC_ID_RE.fullmatch(resource_id):
                    print(
                        f"[testflight] warning: unexpected Bundle ID resource identifier for {bundle_id}; "
                        "skipping APP_GROUPS API check.",
                        file=sys.stderr,
                    )
                    print_app_group_portal_note(
                        "", app_group_id, f"could not verify App Group '{app_group_id}' for {bundle_id}"
                    )
                    return
                if id_map_path:
                    with open(id_map_path, "a", encoding="utf-8") as fh:
                        fh.write(f"{bundle_id}\t{resource_id}\n")
                ensure_app_groups(jwt_token, bundle_id, resource_id, app_group_id, newly_created)
            return

        print(
            f"[testflight] warning: could not pre-register {bundle_id} via App Store Connect API "
            f"(HTTP {status}: {err_summary(doc)}); proceeding with xcodebuild -allowProvisioningUpdates. "
            f"If signing fails, register iOS App ID '{bundle_id}' once at "
            f"https://developer.apple.com/account/resources/identifiers/list ({cap_hint}).",
            file=sys.stderr,
        )
    except Exception as exc:  # Non-fatal: let xcodebuild -allowProvisioningUpdates remain authoritative.
        print(
            f"[testflight] warning: {label} Bundle ID preflight skipped ({exc.__class__.__name__}); "
            "proceeding with xcodebuild -allowProvisioningUpdates.",
            file=sys.stderr,
        )


def normalize_serial(raw):
    if not isinstance(raw, str):
        return None
    cleaned = raw.strip().lower()
    if not HEX_RE.fullmatch(cleaned):
        return None
    # Reject empty/all-zero serials so malformed values can never collide.
    return cleaned.lstrip("0") or None


def is_api_dev_subject(subject_line):
    if not isinstance(subject_line, str):
        return False
    text = subject_line.strip()
    if text.startswith("subject="):
        text = text[len("subject="):].strip()
    # LibreSSL prints slash-delimited subjects ('/UID=.../CN=...'); OpenSSL prints comma-delimited.
    cn_re = SUBJECT_CN_SLASH_RE if text.startswith("/") else SUBJECT_CN_COMMA_RE
    cns = [m.group(1).strip() for m in cn_re.finditer(text)]
    return bool(cns) and all(
        (cn.startswith("Apple Development:") or cn.startswith("Apple Development "))
        and "Created via API" in cn
        for cn in cns
    )


def parse_openssl_serial_subject(output):
    serial = None
    subject = None
    for line in output.splitlines():
        stripped = line.strip()
        if stripped.startswith("serial="):
            serial = normalize_serial(stripped[len("serial="):])
        elif stripped.startswith("subject="):
            subject = stripped
    return serial, subject


def read_local_api_dev_serials():
    proc = subprocess.run(
        ["security", "find-certificate", "-a", "-Z", "-p"],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
        timeout=30,
    )
    if proc.returncode != 0:
        raise AscCertError(f"security find-certificate exited {proc.returncode}")
    text = proc.stdout.decode("utf-8", errors="replace")
    serials = set()
    for pem in PEM_CERT_RE.findall(text):
        x509 = subprocess.run(
            ["openssl", "x509", "-noout", "-serial", "-subject"],
            input=pem.encode("ascii", errors="ignore") + b"\n",
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
            timeout=15,
        )
        if x509.returncode != 0:
            continue
        serial, subject = parse_openssl_serial_subject(
            x509.stdout.decode("utf-8", errors="replace")
        )
        if serial and is_api_dev_subject(subject):
            serials.add(serial)
    return serials


def next_cert_page_path(doc):
    links = doc.get("links")
    if links is None:
        return None
    if not isinstance(links, dict):
        raise AscCertError("malformed certificates links object")
    next_url = links.get("next")
    if not next_url:
        return None
    if not isinstance(next_url, str) or not next_url.startswith(f"{API_BASE}/certificates?"):
        raise AscCertError("unexpected certificates pagination link")
    parsed = urllib.parse.urlsplit(next_url)
    if (
        parsed.scheme != "https"
        or parsed.netloc != API_HOST
        or parsed.path != "/v1/certificates"
        or parsed.fragment
        or not parsed.query
    ):
        raise AscCertError("unexpected certificates pagination link")
    return f"/certificates?{parsed.query}"


def list_dev_certs(token):
    certs = []
    path = DEV_CERTS_PATH
    seen_paths = set()
    for _ in range(MAX_CERT_PAGES):
        if path in seen_paths:
            raise AscCertError("cyclic certificates pagination link")
        seen_paths.add(path)
        status, doc = asc_call(token, "GET", path)
        if status != 200 or not isinstance(doc, dict):
            raise AscCertError(f"HTTP {status}: {err_summary(doc)}")
        data = doc.get("data")
        if not isinstance(data, list):
            raise AscCertError("malformed certificates response: missing data list")
        for item in data:
            if not isinstance(item, dict):
                raise AscCertError("malformed certificate entry")
            certs.append(item)
        path = next_cert_page_path(doc)
        if path is None:
            return certs
    raise AscCertError("certificates pagination exceeded page limit")


def select_ephemeral_certs_to_revoke(pre_ids, local_serials, certs, pre_local_serials=()):
    pre_id_set = {cid for cid in pre_ids if isinstance(cid, str) and cid}
    pre_serial_set = {s for s in (normalize_serial(x) for x in pre_local_serials) if s}
    candidate_serials = {
        s for s in (normalize_serial(x) for x in local_serials) if s
    } - pre_serial_set
    if not candidate_serials:
        return []
    selected = []
    seen_ids = set()
    for item in certs:
        if not isinstance(item, dict):
            continue
        item_type = item.get("type")
        if item_type is not None and item_type != "certificates":
            continue
        cert_id = item.get("id")
        if not isinstance(cert_id, str) or not ASC_ID_RE.fullmatch(cert_id):
            continue
        if cert_id in pre_id_set or cert_id in seen_ids:
            continue
        attrs = item.get("attributes")
        if not isinstance(attrs, dict):
            continue
        cert_type = attrs.get("certificateType")
        if cert_type not in ALLOWED_DEV_CERT_TYPES:
            continue
        serial = normalize_serial(attrs.get("serialNumber"))
        if not serial or serial not in candidate_serials:
            continue
        seen_ids.add(cert_id)
        selected.append((cert_id, serial, cert_type))
    return selected


def sanitize_log_field(raw, default="unknown"):
    if not isinstance(raw, str):
        return default
    cleaned = "".join(ch if ch.isprintable() else " " for ch in raw).strip()
    return cleaned[:128] if cleaned else default


def is_api_created_dev_cert_attrs(attrs):
    if not isinstance(attrs, dict):
        return False
    cert_type = attrs.get("certificateType")
    if not isinstance(cert_type, str) or cert_type not in ALLOWED_DEV_CERT_TYPES:
        return False
    labels = []
    for field in ("name", "displayName"):
        val = attrs.get(field)
        if val is None:
            continue
        if not isinstance(val, str):
            return False
        stripped = val.strip()
        if stripped:
            labels.append(stripped)
    # Require at least one populated label and every populated label to match so a
    # certificate carrying a human name or Distribution prefix in either field is kept.
    return bool(labels) and all(API_DEV_CERT_NAME_RE.fullmatch(label) for label in labels)


def select_stale_api_dev_certs(certs, pre_local_serials=()):
    pre_serial_set = {s for s in (normalize_serial(x) for x in pre_local_serials) if s}
    selected = []
    seen_ids = set()
    for item in certs:
        if not isinstance(item, dict):
            continue
        item_type = item.get("type")
        if item_type is not None and item_type != "certificates":
            continue
        cert_id = item.get("id")
        if not isinstance(cert_id, str) or not ASC_ID_RE.fullmatch(cert_id):
            continue
        if cert_id in seen_ids:
            continue
        attrs = item.get("attributes")
        if not is_api_created_dev_cert_attrs(attrs):
            continue
        serial = normalize_serial(attrs.get("serialNumber"))
        if serial and serial in pre_serial_set:
            continue
        seen_ids.add(cert_id)
        raw_display = attrs.get("displayName")
        if not isinstance(raw_display, str) or not raw_display.strip():
            raw_display = attrs.get("name")
        selected.append(
            (
                cert_id,
                attrs["certificateType"],
                sanitize_log_field(raw_display),
                sanitize_log_field(attrs.get("expirationDate")),
            )
        )
    return selected


def sweep_stale_api_dev_certs(jwt_token, certs, pre_local_serials=()):
    targets = select_stale_api_dev_certs(certs, pre_local_serials)
    if not targets:
        print(
            "[testflight] No stale Created via API Development certificates to sweep "
            f"(inspected={len(certs)})."
        )
        return
    revoked = 0
    already_absent = 0
    failed = 0
    skipped = 0
    for idx, (cert_id, cert_type, display_name, expiration_date) in enumerate(targets):
        meta = f"id={cert_id}, displayName={display_name}, expirationDate={expiration_date}"
        quoted_id = urllib.parse.quote(cert_id, safe="")
        try:
            del_status, del_doc = asc_call(jwt_token, "DELETE", f"/certificates/{quoted_id}")
        except Exception as exc:
            failed += 1
            print(
                f"[testflight] warning: could not revoke stale {cert_type} certificate "
                f"({meta}, {exc.__class__.__name__}).",
                file=sys.stderr,
            )
            continue
        if del_status in (200, 204):
            revoked += 1
            print(f"[testflight] Revoked stale {cert_type} certificate ({meta}).")
        elif del_status == 404:
            already_absent += 1
            print(f"[testflight] Stale {cert_type} certificate already absent ({meta}).")
        elif del_status == 429:
            failed += 1
            skipped = len(targets) - idx - 1
            print(
                f"[testflight] warning: rate-limited revoking stale {cert_type} certificate "
                f"({meta}, HTTP 429: {err_summary(del_doc)}); "
                f"stopping sweep with {skipped} remaining.",
                file=sys.stderr,
            )
            break
        else:
            failed += 1
            print(
                f"[testflight] warning: could not revoke stale {cert_type} certificate "
                f"({meta}, HTTP {del_status}: {err_summary(del_doc)}).",
                file=sys.stderr,
            )
    print(
        "[testflight] Stale Development certificate sweep complete "
        f"(inspected={len(certs)}, eligible={len(targets)}, revoked={revoked}, "
        f"already_absent={already_absent}, failed={failed}, skipped={skipped})."
    )


def cmd_snapshot_dev_certs(snapshot_file):
    try:
        pre_local_serials = read_local_api_dev_serials()
        jwt_token = sign_asc_jwt()
        certs = list_dev_certs(jwt_token)
        pre_ids = set()
        for item in certs:
            cert_id = item.get("id")
            if not isinstance(cert_id, str) or not cert_id:
                raise AscCertError("malformed certificate entry: missing id")
            pre_ids.add(cert_id)
        snap_path = pathlib.Path(snapshot_file)
        tmp_path = snap_path.with_name(f"{snap_path.name}.tmp")
        payload = {
            "version": 1,
            "ids": sorted(pre_ids),
            "local_serials": sorted(pre_local_serials),
        }
        tmp_path.write_text(json.dumps(payload, separators=(",", ":")) + "\n", encoding="utf-8")
        os.replace(tmp_path, snap_path)
        print(
            f"[testflight] Snapshotted {len(pre_ids)} existing DEVELOPMENT certificate(s) "
            "for ephemeral CI cleanup."
        )
    except AscCertError as exc:
        print(
            f"[testflight] warning: could not snapshot DEVELOPMENT certificates ({exc}); "
            "skipping ephemeral certificate sweep and cleanup.",
            file=sys.stderr,
        )
        return
    except Exception as exc:
        print(
            f"[testflight] warning: could not snapshot DEVELOPMENT certificates "
            f"({exc.__class__.__name__}); skipping ephemeral certificate sweep and cleanup.",
            file=sys.stderr,
        )
        return
    # Persist the snapshot before sweeping so any transient sweep failure still leaves
    # the EXIT trap armed to revoke certificates minted during this archive run.
    try:
        sweep_stale_api_dev_certs(jwt_token, certs, pre_local_serials)
    except Exception as exc:
        print(
            "[testflight] warning: stale Development certificate sweep failed "
            f"({exc.__class__.__name__}); proceeding with archive.",
            file=sys.stderr,
        )


def cmd_revoke_ephemeral_dev_certs(snapshot_file):
    try:
        snap = json.loads(pathlib.Path(snapshot_file).read_text(encoding="utf-8"))
        if (
            not isinstance(snap, dict)
            or snap.get("version") != 1
            or not isinstance(snap.get("ids"), list)
            or not all(isinstance(x, str) and x for x in snap["ids"])
            or not isinstance(snap.get("local_serials"), list)
            or not all(isinstance(x, str) for x in snap["local_serials"])
        ):
            raise AscCertError("invalid pre-archive certificate snapshot")
        pre_ids = snap["ids"]
        pre_local_serials = {
            s for s in (normalize_serial(x) for x in snap["local_serials"]) if s
        }
        local_serials = read_local_api_dev_serials()
        if not (local_serials - pre_local_serials):
            print("[testflight] No newly minted ephemeral Development certificate to revoke.")
            return
        jwt_token = sign_asc_jwt()
        certs = list_dev_certs(jwt_token)
        targets = select_ephemeral_certs_to_revoke(
            pre_ids, local_serials, certs, pre_local_serials
        )
        if not targets:
            print("[testflight] No newly minted ephemeral Development certificate to revoke.")
            return
        for cert_id, serial, cert_type in targets:
            quoted_id = urllib.parse.quote(cert_id, safe="")
            try:
                del_status, del_doc = asc_call(jwt_token, "DELETE", f"/certificates/{quoted_id}")
            except Exception as exc:
                print(
                    f"[testflight] warning: could not revoke ephemeral {cert_type} certificate "
                    f"(id={cert_id}, serial={serial}, {exc.__class__.__name__}).",
                    file=sys.stderr,
                )
                continue
            if del_status in (200, 204):
                print(
                    f"[testflight] Revoked ephemeral {cert_type} certificate "
                    f"(id={cert_id}, serial={serial})."
                )
            elif del_status == 404:
                print(
                    f"[testflight] Ephemeral {cert_type} certificate already absent "
                    f"(id={cert_id}, serial={serial})."
                )
            else:
                print(
                    f"[testflight] warning: could not revoke ephemeral {cert_type} certificate "
                    f"(id={cert_id}, serial={serial}, HTTP {del_status}: {err_summary(del_doc)}).",
                    file=sys.stderr,
                )
    except AscCertError as exc:
        print(
            f"[testflight] warning: ephemeral Development certificate cleanup skipped ({exc}).",
            file=sys.stderr,
        )
    except Exception as exc:
        print(
            f"[testflight] warning: ephemeral Development certificate cleanup skipped "
            f"({exc.__class__.__name__}).",
            file=sys.stderr,
        )


if mode == "ensure-bundle-id":
    cmd_ensure_bundle_id(*mode_args[:5])
elif mode == "snapshot-dev-certs":
    cmd_snapshot_dev_certs(mode_args[0])
elif mode == "revoke-ephemeral-dev-certs":
    cmd_revoke_ephemeral_dev_certs(mode_args[0])
else:
    raise SystemExit(f"error: unknown ASC helper mode: {mode}")
PY
}

APP_GROUP_TARGETS_FILE="${WORK_DIR}/app_group_targets.tsv"
APP_GROUP_BUNDLE_IDS_FILE="${WORK_DIR}/app_group_bundle_ids.tsv"
: > "${APP_GROUP_TARGETS_FILE}"
: > "${APP_GROUP_BUNDLE_IDS_FILE}"

# Idempotently verify or register a host or extension Bundle ID in App Store Connect
# (and, when app_group_id is set, enable APP_GROUPS and inspect iOS profiles for it)
# before `xcodebuild archive -allowProvisioningUpdates`.
ensure_asc_bundle_id() {
  local bundle_id="$1"
  local display_name="$2"
  local label="$3"
  local target_name="$4"
  local app_group_id="${5:-}"
  if [[ -n "${app_group_id}" ]]; then
    printf '%s\t%s\t%s\n' "${bundle_id}" "${target_name}" "${app_group_id}" >> "${APP_GROUP_TARGETS_FILE}"
  fi
  [[ "${IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT:-0}" != "1" ]] || return 0
  asc_api_ready || return 0
  run_asc_helper ensure-bundle-id "${bundle_id}" "${display_name}" "${label}" "${app_group_id}" "${APP_GROUP_BUNDLE_IDS_FILE}"
}

print_app_group_failure_hint() {
  local log_path="$1"
  python3 - "${log_path}" "${APP_GROUP_TARGETS_FILE}" "${APP_GROUP_BUNDLE_IDS_FILE}" <<'PY'
import pathlib, re, sys, urllib.parse

log_path, targets_path, ids_path = (pathlib.Path(p) for p in sys.argv[1:4])
id_re = re.compile(r"^[A-Za-z0-9_-]{1,128}$")
ent_key = "com.apple.security.application-groups"
edit_base = "https://developer.apple.com/account/resources/identifiers/bundleId/edit"
list_url = "https://developer.apple.com/account/resources/identifiers/list/bundleId"

targets = []
if targets_path.is_file():
    for ln in targets_path.read_text(encoding="utf-8").splitlines():
        parts = ln.split("\t")
        if len(parts) == 3 and parts[0] and parts[2]:
            targets.append((parts[0], parts[1], parts[2]))
if not targets:
    raise SystemExit(0)

id_map = {}
if ids_path.is_file():
    for ln in ids_path.read_text(encoding="utf-8").splitlines():
        parts = ln.split("\t")
        if len(parts) == 2 and id_re.fullmatch(parts[1]):
            id_map[parts[0]] = parts[1]

# Restrict to error lines so ProcessProductPackaging entitlement dumps do not trigger
# a false-positive portal hint on an unrelated compile or link failure.
err_lines = [
    ln
    for ln in log_path.read_text(encoding="utf-8", errors="replace").splitlines()
    if ent_key in ln and "error:" in ln.lower()
]
if not err_lines:
    raise SystemExit(0)
matched = []
for bid, target_name, group_id in targets:
    bid_pat = re.compile(rf"(?<![A-Za-z0-9.-]){re.escape(bid)}(?![A-Za-z0-9-])(?!\.[A-Za-z0-9-])")
    if any(bid_pat.search(ln) or f"in target '{target_name}'" in ln for ln in err_lines):
        matched.append((bid, group_id))
if not matched:
    matched = [(bid, group_id) for bid, _, group_id in targets]

seen = set()
for bid, group_id in matched:
    if bid in seen:
        continue
    seen.add(bid)
    res_id = id_map.get(bid, "")
    if res_id:
        id_suffix = f" (id={res_id})"
        open_line = f"{edit_base}/{urllib.parse.quote(res_id, safe='')}"
    else:
        id_suffix = ""
        open_line = f"{list_url} (select '{bid}')"
    print(
        f"[testflight] [action required] Provisioning failed on {ent_key} for {bid}{id_suffix}.\n"
        "[testflight]   Apple's App Store Connect REST API (and xcodebuild -allowProvisioningUpdates with an API key)\n"
        "[testflight]   can enable APP_GROUPS, but cannot attach a specific App Group container identifier to a Bundle ID.\n"
        f"[testflight]   1. Open {open_line}\n"
        f"[testflight]   2. Check App Groups -> Configure -> check '{group_id}' -> Continue\n"
        "[testflight]   3. Click Save (top-right) -> Confirm on the popup, then re-run this archive.",
        file=sys.stderr,
    )
PY
}

snapshot_ephemeral_dev_certs() {
  should_manage_ephemeral_dev_certs || return 0
  local snap_path="${WORK_DIR}/pre_dev_certs.json"
  if ! run_asc_helper snapshot-dev-certs "${snap_path}"; then
    echo "[testflight] warning: DEVELOPMENT certificate snapshot/sweep failed; proceeding with archive." >&2
  fi
  if [[ -s "${snap_path}" ]]; then
    DEV_CERT_SNAPSHOT_FILE="${snap_path}"
  fi
}

revoke_ephemeral_dev_certs() {
  [[ -n "${DEV_CERT_SNAPSHOT_FILE:-}" && -s "${DEV_CERT_SNAPSHOT_FILE}" ]] || return 0
  should_manage_ephemeral_dev_certs || return 0
  run_asc_helper revoke-ephemeral-dev-certs "${DEV_CERT_SNAPSHOT_FILE}"
}

ensure_asc_bundle_id "${EFFECTIVE_BUNDLE_ID}" "Impromptu" "Host App" "Impromptu" "${EFFECTIVE_APP_GROUP_ID}"
ensure_asc_bundle_id "${LIVE_ACTIVITY_BUNDLE_ID}" "Impromptu Live Activity" "Live Activity" "ImpromptuLiveActivityExtension" ""
ensure_asc_bundle_id "${NSE_BUNDLE_ID}" "Impromptu Notification Service" "Notification Service" "ImpromptuNotificationService" "${EFFECTIVE_APP_GROUP_ID}"
ensure_asc_bundle_id "${SHARE_BUNDLE_ID}" "Impromptu Share" "Share" "ImpromptuShare" "${EFFECTIVE_APP_GROUP_ID}"
snapshot_ephemeral_dev_certs

mkdir -p "${OUTPUT_DIR}"
rm -rf "${ARCHIVE_PATH}" "${EXPORT_PATH}"

ARCHIVE_LOG="${WORK_DIR}/xcodebuild_archive.log"
echo "[testflight] Archiving Impromptu (Release, generic/platform=iOS)..."
set +e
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
  "${BUILD_SETTINGS[@]}" 2>&1 | tee "${ARCHIVE_LOG}"
archive_status=("${PIPESTATUS[@]}")
set -e
archive_rc="${archive_status[0]}"
if [[ "${archive_rc}" -eq 0 && "${archive_status[1]:-0}" -ne 0 ]]; then
  archive_rc="${archive_status[1]}"
fi
if [[ "${archive_rc}" -ne 0 ]]; then
  if [[ -s "${ARCHIVE_LOG}" ]] && grep -qF 'com.apple.security.application-groups' "${ARCHIVE_LOG}"; then
    print_app_group_failure_hint "${ARCHIVE_LOG}" || true
  fi
  exit "${archive_rc}"
fi

ARCHIVED_APP="${ARCHIVE_PATH}/Products/Applications/Impromptu.app"
ARCHIVED_LIVE_ACTIVITY="${ARCHIVED_APP}/PlugIns/ImpromptuLiveActivityExtension.appex"
ARCHIVED_NSE="${ARCHIVED_APP}/PlugIns/ImpromptuNotificationService.appex"
ARCHIVED_SHARE="${ARCHIVED_APP}/PlugIns/ImpromptuShare.appex"
if [[ -L "${ARCHIVED_LIVE_ACTIVITY}" || ! -d "${ARCHIVED_LIVE_ACTIVITY}" ]]; then
  echo "error: archived app missing embedded Live Activity extension 'PlugIns/ImpromptuLiveActivityExtension.appex'." >&2
  exit 1
fi
if [[ -L "${ARCHIVED_NSE}" || ! -d "${ARCHIVED_NSE}" ]]; then
  echo "error: archived app missing embedded Notification Service extension 'PlugIns/ImpromptuNotificationService.appex'." >&2
  exit 1
fi
if [[ -L "${ARCHIVED_SHARE}" || ! -d "${ARCHIVED_SHARE}" ]]; then
  echo "error: archived app missing embedded Share extension 'PlugIns/ImpromptuShare.appex'." >&2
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
  "PlugIns/ImpromptuNotificationService.appex/PrivacyInfo.xcprivacy" \
  "PlugIns/ImpromptuShare.appex/Info.plist" \
  "PlugIns/ImpromptuShare.appex/PrivacyInfo.xcprivacy"; do
  if [[ ! -s "${ARCHIVED_APP}/${required_rel}" || -L "${ARCHIVED_APP}/${required_rel}" ]]; then
    echo "error: archived app missing required bundled resource '${required_rel}'." >&2
    exit 1
  fi
done
python3 - \
  "${ARCHIVED_APP}/Info.plist" \
  "${ARCHIVED_LIVE_ACTIVITY}/Info.plist" \
  "${ARCHIVED_NSE}/Info.plist" \
  "${ARCHIVED_SHARE}/Info.plist" \
  "${OTA_MANIFEST_URL}" \
  "${OTA_PUBLIC_KEY_HEX}" \
  "${EFFECTIVE_BUNDLE_ID}" \
  "${LIVE_ACTIVITY_BUNDLE_ID}" \
  "${NSE_BUNDLE_ID}" \
  "${SHARE_BUNDLE_ID}" \
  "${EFFECTIVE_APP_GROUP_ID}" \
  "${PUSH_RELAY_URL}" > "${WORK_DIR}/archived_push_relay_url.txt" <<'PY'
import pathlib, plistlib, sys, urllib.parse
(
    plist_path,
    ext_plist_path,
    nse_plist_path,
    share_plist_path,
    expected_url,
    expected_pub,
    expected_bundle_id,
    expected_ext_id,
    expected_nse_id,
    expected_share_id,
    expected_app_group,
    expected_relay_url,
) = sys.argv[1:13]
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
share_info = verify_extension(
    "Share", share_plist_path, expected_share_id, "com.apple.share-services"
)
share_group = str(share_info.get("IMPAppGroupIdentifier", "")).strip()
if share_group != expected_app_group or "$(" in share_group:
    raise SystemExit(
        f"error: Share extension IMPAppGroupIdentifier mismatch: expected {expected_app_group!r}, got {share_group!r}"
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
