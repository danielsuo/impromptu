#!/usr/bin/env bash
# One-command App Store Connect + GitHub Actions bootstrap for Impromptu iOS TestFlight.
#
# Runs on stock macOS (Bash 3.2+, LibreSSL) and Linux (OpenSSL) with zero
# third-party packages -- only: bash, curl, openssl, python3, and gh.
#
# Security guarantees:
#   - Private .p8 key material is read strictly from a file (never argv) and
#     never echoed or logged; xtrace is explicitly disabled.
#   - ES256 App Store Connect JWTs stay inside a 0600 curl config file in an
#     ephemeral 0700 temp directory removed on exit (never argv or stdout).
#   - All GitHub Actions secrets are piped into `gh secret set` via stdin.
set -euo pipefail
set +x

readonly DEFAULT_REPO="danielsuo/impromptu"
readonly DEFAULT_BUNDLE_ID="is.suo.impromptu"
readonly DEFAULT_APP_NAME="Impromptu"
readonly DEFAULT_LIVE_ACTIVITY_NAME="Impromptu Live Activity"
readonly LIVE_ACTIVITY_BUNDLE_SUFFIX=".LiveActivity"
readonly DEFAULT_NOTIFICATION_SERVICE_NAME="Impromptu Notification Service"
readonly NOTIFICATION_SERVICE_BUNDLE_SUFFIX=".NotificationService"
readonly DEFAULT_SHARE_NAME="Impromptu Share"
readonly SHARE_BUNDLE_SUFFIX=".share"
readonly DEFAULT_APP_SKU="impromptu-ios"
readonly ASC_API_BASE="https://api.appstoreconnect.apple.com/v1"
readonly ASC_PROFILES_QUERY="fields%5Bprofiles%5D=name,profileState,profileType,profileContent&limit=200"
readonly APPLE_PORTAL_APP_GROUPS_URL="https://developer.apple.com/account/resources/identifiers/list/applicationGroup"
readonly APPLE_PORTAL_BUNDLE_ID_EDIT_URL="https://developer.apple.com/account/resources/identifiers/bundleId/edit"
readonly APPLE_PORTAL_BUNDLE_ID_LIST_URL="https://developer.apple.com/account/resources/identifiers/list/bundleId"
readonly ASC_APPS_URL="https://appstoreconnect.apple.com/apps"
readonly ASC_API_KEYS_URL="https://appstoreconnect.apple.com/access/integrations/api"

TEAM_ID="${APPLE_DEVELOPMENT_TEAM:-${DEVELOPMENT_TEAM:-}}"
KEY_ID="${ASC_API_KEY_ID:-}"
ISSUER_ID="${ASC_API_ISSUER_ID:-}"
KEY_PATH="${ASC_API_KEY_PATH:-}"
REPO="${DEFAULT_REPO}"
BUNDLE_ID="${DEFAULT_BUNDLE_ID}"
VERSION=""
DRY_RUN=0
SKIP_TRIGGER=0
NO_WAIT=0

usage() {
  cat <<EOF
Usage: clients/mobile/ios/scripts/bootstrap_testflight.sh \\
  --team <TEAM_ID> \\
  --key-id <KEY_ID> \\
  --issuer-id <ISSUER_UUID> \\
  --key-path <PATH_TO_AUTHKEY_P8> \\
  [options]

Idempotently bootstrap Impromptu iOS TestFlight delivery:
  1. Sign a short-lived ES256 App Store Connect JWT locally (zero pip deps).
  2. Verify or register the iOS Bundle IDs, enable APP_GROUPS on App-Group-entitled
     targets, and inspect profiles via the App Store Connect REST API (printing
     direct Apple Developer Portal links when App Group container binding is needed).
  3. Upload APPLE_DEVELOPMENT_TEAM, ASC_API_KEY_ID, ASC_API_ISSUER_ID, and
     ASC_API_KEY_P8_BASE64 to GitHub Actions secrets via stdin (plus
     IMP_IOS_BUNDLE_IDENTIFIER repo variable when a non-default bundle ID is used).
  4. Verify the App Store Connect app record (pausing with exact New App steps
     if not yet created, unless --no-wait is passed).
  5. Trigger \`.github/workflows/ios.yml\` with upload_testflight=true.

Required (flags or environment fallbacks DEVELOPMENT_TEAM / APPLE_DEVELOPMENT_TEAM,
ASC_API_KEY_ID, ASC_API_ISSUER_ID, ASC_API_KEY_PATH):
  --team <ID>          10-character Apple Developer Team ID
  --key-id <ID>        App Store Connect API Key ID (from ${ASC_API_KEYS_URL})
  --issuer-id <UUID>   App Store Connect API Issuer UUID
  --key-path <FILE>    Path to downloaded AuthKey_<KEY_ID>.p8 file (never paste key in argv)

Options:
  --repo <OWNER/REPO>  GitHub repository (default: ${DEFAULT_REPO})
  --bundle-id <ID>     iOS Bundle ID (default: ${DEFAULT_BUNDLE_ID})
  --version <X.Y[.Z]>  Optional marketing version override (default: repo lockstep MARKETING_VERSION)
  --dry-run            Validate inputs, key, and local ES256 JWT signing; print planned steps without network calls
  --skip-trigger       Complete Apple + GitHub setup without triggering ios.yml
  --no-wait            Do not block waiting for interactive App Store Connect app creation
  -h, --help           Show this help text
EOF
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

require_value() {
  local flag="$1"
  local count="$2"
  local val="${3:-}"
  if [[ "${count}" -lt 2 || -z "${val}" ]]; then
    printf 'error: %s requires a non-empty value\n' "${flag}" >&2
    exit 2
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --team)
      require_value "$1" "$#" "${2:-}"
      TEAM_ID="$2"
      shift 2
      ;;
    --team=*)
      TEAM_ID="${1#*=}"
      [[ -n "${TEAM_ID}" ]] || die "--team requires a non-empty value"
      shift
      ;;
    --key-id)
      require_value "$1" "$#" "${2:-}"
      KEY_ID="$2"
      shift 2
      ;;
    --key-id=*)
      KEY_ID="${1#*=}"
      [[ -n "${KEY_ID}" ]] || die "--key-id requires a non-empty value"
      shift
      ;;
    --issuer-id)
      require_value "$1" "$#" "${2:-}"
      ISSUER_ID="$2"
      shift 2
      ;;
    --issuer-id=*)
      ISSUER_ID="${1#*=}"
      [[ -n "${ISSUER_ID}" ]] || die "--issuer-id requires a non-empty value"
      shift
      ;;
    --key-path)
      require_value "$1" "$#" "${2:-}"
      KEY_PATH="$2"
      shift 2
      ;;
    --key-path=*)
      KEY_PATH="${1#*=}"
      [[ -n "${KEY_PATH}" ]] || die "--key-path requires a non-empty value"
      shift
      ;;
    --repo)
      require_value "$1" "$#" "${2:-}"
      REPO="$2"
      shift 2
      ;;
    --repo=*)
      REPO="${1#*=}"
      [[ -n "${REPO}" ]] || die "--repo requires a non-empty value"
      shift
      ;;
    --bundle-id)
      require_value "$1" "$#" "${2:-}"
      BUNDLE_ID="$2"
      shift 2
      ;;
    --bundle-id=*)
      BUNDLE_ID="${1#*=}"
      [[ -n "${BUNDLE_ID}" ]] || die "--bundle-id requires a non-empty value"
      shift
      ;;
    --version)
      require_value "$1" "$#" "${2:-}"
      VERSION="$2"
      shift 2
      ;;
    --version=*)
      VERSION="${1#*=}"
      [[ -n "${VERSION}" ]] || die "--version requires a non-empty value"
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --skip-trigger)
      SKIP_TRIGGER=1
      shift
      ;;
    --no-wait)
      NO_WAIT=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      printf 'error: unknown option: %s (pass --help for usage)\n' "$1" >&2
      exit 2
      ;;
  esac
done

# Expand leading ~/ when passed inside quotes.
if [[ "${KEY_PATH}" == "~/"* ]]; then
  KEY_PATH="${HOME}/${KEY_PATH:2}"
fi

# Validate required CLI tools (all stock on macOS + Linux except gh).
for bin in curl openssl python3 gh; do
  if ! command -v "${bin}" >/dev/null 2>&1; then
    if [[ "${bin}" == "gh" ]]; then
      die "missing required tool 'gh' (install via 'brew install gh' or https://cli.github.com, then run 'gh auth login')."
    fi
    die "missing required tool '${bin}'."
  fi
done

# Validate inputs at the CLI boundary.
if [[ ! "${TEAM_ID}" =~ ^[A-Z0-9]{10}$ ]]; then
  die "--team must be a 10-character uppercase alphanumeric Apple Developer Team ID (find it at https://developer.apple.com/account -> Membership details)."
fi
if [[ ! "${KEY_ID}" =~ ^[A-Z0-9]{8,16}$ ]]; then
  die "--key-id is missing or malformed (expected 8-16 uppercase alphanumeric characters from ${ASC_API_KEYS_URL})."
fi
if [[ ! "${ISSUER_ID}" =~ ^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$ ]]; then
  die "--issuer-id is missing or malformed (expected UUID from ${ASC_API_KEYS_URL})."
fi
if [[ -z "${KEY_PATH}" ]]; then
  die "--key-path is required (path to your downloaded AuthKey_${KEY_ID}.p8 file)."
fi
if [[ ! -f "${KEY_PATH}" || ! -r "${KEY_PATH}" || ! -s "${KEY_PATH}" ]]; then
  die "--key-path does not point to a readable non-empty .p8 file: ${KEY_PATH}"
fi
if [[ ! "${REPO}" =~ ^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$ ]]; then
  die "--repo must match OWNER/REPO (got: ${REPO})."
fi
if [[ ! "${BUNDLE_ID}" =~ ^[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$ ]]; then
  die "--bundle-id must be a valid reverse-DNS bundle identifier (got: ${BUNDLE_ID})."
fi
if [[ -n "${VERSION}" && ! "${VERSION}" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]]; then
  die "--version must match X.Y or X.Y.Z (got: ${VERSION})."
fi

# Isolate key copy, short-lived JWT curl header config, and API payloads in an
# ephemeral 0700 directory cleaned up on exit.
umask 077
WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/impromptu-asc-bootstrap.XXXXXX")"
cleanup() {
  rm -rf "${WORK_DIR}"
}
trap cleanup EXIT INT TERM

KEY_FILE="${WORK_DIR}/asc_key.p8"
AUTH_CONFIG="${WORK_DIR}/asc_auth.curl"
RESP_BODY="${WORK_DIR}/asc_resp.json"
REQ_BODY="${WORK_DIR}/asc_req.json"
JWT_ISSUED_AT=0

cp "${KEY_PATH}" "${KEY_FILE}"
chmod 0600 "${KEY_FILE}"

if ! grep -qE '^-----BEGIN [A-Z0-9 ]+-----' "${KEY_FILE}"; then
  die "--key-path does not appear to be a PEM-encoded App Store Connect .p8 key."
fi

# Verify key is an unencrypted EC P-256 (prime256v1) key used by App Store Connect ES256.
PUB_FILE="${WORK_DIR}/asc_pub.pem"
if ! openssl pkey -in "${KEY_FILE}" -pubout -out "${PUB_FILE}" >/dev/null 2>&1; then
  die "failed to parse --key-path as an unencrypted private key via openssl."
fi
python3 - "${PUB_FILE}" <<'PY'
import base64, pathlib, sys

# ASN.1 AlgorithmIdentifier for id-ecPublicKey with namedCurve prime256v1 (secp256r1).
P256_ALG_ID = bytes.fromhex("301306072a8648ce3d020106082a8648ce3d030107")
lines = [
    ln.strip()
    for ln in pathlib.Path(sys.argv[1]).read_text(encoding="ascii").splitlines()
    if ln.strip() and not ln.startswith("-----")
]
der = base64.b64decode("".join(lines))
if (
    len(der) not in (59, 91)
    or der[0] != 0x30
    or der[2 : 2 + len(P256_ALG_ID)] != P256_ALG_ID
):
    raise SystemExit(
        "error: --key-path is not an EC P-256 (prime256v1) key required for App Store Connect ES256 JWTs."
    )
PY

# Sign a fresh 15-minute ES256 App Store Connect JWT (DER -> raw 64-byte P1363
# r||s in stdlib python3; compatible with stock macOS LibreSSL and Linux OpenSSL)
# and write it directly into a 0600 curl --config file so neither key nor token
# ever touches argv, shell variables, or stdout/stderr.
refresh_asc_jwt() {
  local now
  now="$(python3 -c 'import time; print(int(time.time()))')"
  if (( JWT_ISSUED_AT > 0 && now - JWT_ISSUED_AT < 600 )); then
    return 0
  fi
  python3 - "${KEY_FILE}" "${KEY_ID}" "${ISSUER_ID}" "${AUTH_CONFIG}" "${now}" <<'PY'
import base64, json, os, pathlib, re, subprocess, sys

key_file, key_id, issuer_id, auth_config, now_s = sys.argv[1:6]
now = int(now_s)


def b64url(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def read_der_len(buf, idx):
    if idx >= len(buf):
        raise ValueError("truncated DER length")
    first = buf[idx]
    idx += 1
    if first < 0x80:
        return first, idx
    nbytes = first & 0x7F
    if nbytes == 0 or nbytes > 2 or idx + nbytes > len(buf):
        raise ValueError("invalid DER length encoding")
    length = int.from_bytes(buf[idx : idx + nbytes], "big")
    return length, idx + nbytes


def read_der_uint256(buf, idx):
    if idx >= len(buf) or buf[idx] != 0x02:
        raise ValueError("expected DER INTEGER tag")
    length, idx = read_der_len(buf, idx + 1)
    if length == 0 or idx + length > len(buf):
        raise ValueError("invalid DER INTEGER length")
    raw = buf[idx : idx + length]
    if raw[0] & 0x80:
        raise ValueError("negative ECDSA signature component")
    val = int.from_bytes(raw, "big")
    if val <= 0 or val >= (1 << 256):
        raise ValueError("ECDSA signature component out of P-256 range")
    return val.to_bytes(32, "big"), idx + length


def der_ecdsa_to_p1363(der):
    if not der or der[0] != 0x30:
        raise ValueError("expected DER SEQUENCE tag")
    seq_len, idx = read_der_len(der, 1)
    if idx + seq_len != len(der):
        raise ValueError("DER SEQUENCE length mismatch")
    r_bytes, idx = read_der_uint256(der, idx)
    s_bytes, idx = read_der_uint256(der, idx)
    if idx != len(der):
        raise ValueError("trailing bytes in DER ECDSA signature")
    return r_bytes + s_bytes


header = {"alg": "ES256", "kid": key_id, "typ": "JWT"}
payload = {
    "iss": issuer_id,
    "iat": now,
    "exp": now + 900,  # 15 min (Apple maximum is 20 min)
    "aud": "appstoreconnect-v1",
}
signing_input = (
    f"{b64url(json.dumps(header, separators=(',', ':')).encode('ascii'))}."
    f"{b64url(json.dumps(payload, separators=(',', ':')).encode('ascii'))}"
)

proc = subprocess.run(
    ["openssl", "dgst", "-sha256", "-sign", key_file],
    input=signing_input.encode("ascii"),
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    check=False,
)
if proc.returncode != 0 or not proc.stdout:
    raise SystemExit("error: openssl failed to sign App Store Connect ES256 JWT.")

raw_sig = der_ecdsa_to_p1363(proc.stdout)
token = f"{signing_input}.{b64url(raw_sig)}"
if not re.fullmatch(r"[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+", token):
    raise SystemExit("error: generated JWT contained unexpected characters.")

out_path = pathlib.Path(auth_config)
fd = os.open(str(out_path), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
with os.fdopen(fd, "w", encoding="ascii") as fh:
    fh.write(f'header = "Authorization: Bearer {token}"\n')
PY
  chmod 0600 "${AUTH_CONFIG}"
  JWT_ISSUED_AT="${now}"
}

urlencode() {
  python3 - "$1" <<'PY'
import sys, urllib.parse
print(urllib.parse.quote(sys.argv[1], safe=""))
PY
}

# Perform an authenticated App Store Connect API request, writing the response
# body to ${RESP_BODY} and setting ASC_HTTP_STATUS.
ASC_HTTP_STATUS=""
asc_request() {
  local method="$1"
  local path="$2"
  local body_file="${3:-}"
  refresh_asc_jwt
  : > "${RESP_BODY}"

  local curl_args=(
    -sS
    --connect-timeout 15
    --max-time 60
    -X "${method}"
    -K "${AUTH_CONFIG}"
    -H "Accept: application/json"
    -o "${RESP_BODY}"
    -w "%{http_code}"
  )
  if [[ -n "${body_file}" ]]; then
    curl_args+=(-H "Content-Type: application/json" --data-binary "@${body_file}")
  fi
  if ! ASC_HTTP_STATUS="$(curl "${curl_args[@]}" "${ASC_API_BASE}${path}")"; then
    die "network request failed: ${method} ${ASC_API_BASE}${path}"
  fi
}

asc_error_summary() {
  python3 - "${RESP_BODY}" <<'PY'
import json, pathlib, sys
raw = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8", errors="replace").strip()
if not raw:
    print("(empty response body)")
    raise SystemExit(0)
try:
    doc = json.loads(raw)
except json.JSONDecodeError:
    print(raw[:300])
    raise SystemExit(0)
parts = []
for err in doc.get("errors") or []:
    code = err.get("code") or ""
    title = err.get("title") or ""
    detail = err.get("detail") or ""
    msg = ": ".join(x for x in (title, detail) if x)
    parts.append(f"[{code}] {msg}" if code else msg)
print("; ".join(parts) if parts else raw[:300])
PY
}

asc_fail_with_hint() {
  local action="$1"
  local summary
  summary="$(asc_error_summary)"
  printf 'error: %s (HTTP %s): %s\n' "${action}" "${ASC_HTTP_STATUS}" "${summary}" >&2
  case "${ASC_HTTP_STATUS}" in
    401)
      printf 'hint: verify --key-id, --issuer-id, and --key-path match an active key at %s (and system clock is synced).\n' "${ASC_API_KEYS_URL}" >&2
      ;;
    403)
      printf 'hint: ensure your App Store Connect API key has Admin or App Manager access at %s and all agreements are accepted at https://developer.apple.com/account.\n' "${ASC_API_KEYS_URL}" >&2
      ;;
  esac
  exit 1
}

print_new_app_instructions() {
  cat <<EOF

[action required] No App Store Connect app record found for '${BUNDLE_ID}'.
  (Apple's REST API does not expose POST /v1/apps; create the shell record once in your browser.)
  1. Open ${ASC_APPS_URL} -> '+' -> New App:
       - Platforms: iOS
       - Name:      ${DEFAULT_APP_NAME}
       - Bundle ID: ${BUNDLE_ID}
       - SKU:       ${DEFAULT_APP_SKU}
EOF
}

version_label() {
  if [[ -n "${VERSION}" ]]; then
    printf '%s' "${VERSION}"
  else
    printf 'lockstep (from Config/Signing.xcconfig on main)'
  fi
}

print_manual_trigger_cmd() {
  if [[ -n "${VERSION}" ]]; then
    printf '  gh workflow run ios.yml --repo %s -f upload_testflight=true -f marketing_version=%s\n' "${REPO}" "${VERSION}"
  else
    printf '  gh workflow run ios.yml --repo %s -f upload_testflight=true\n' "${REPO}"
  fi
}

# Always validate local ES256 JWT generation (even in --dry-run, zero network).
refresh_asc_jwt

APP_GROUP_ID="group.${BUNDLE_ID}"

if [[ "${DRY_RUN}" == "1" ]]; then
  cat <<EOF
[bootstrap] Dry-run validation passed (zero network calls made, zero secrets printed).
  repo:        ${REPO}
  team:        ${TEAM_ID}
  key-id:      ${KEY_ID}
  bundle-id:   ${BUNDLE_ID}
  app-group:   ${APP_GROUP_ID}
  version:     $(version_label)
  asc-jwt:     ES256 P-256 signature generated & staged in 0600 temp config

Planned steps:
  1. GET/POST ${ASC_API_BASE}/bundleIds (identifier=${BUNDLE_ID} + ${BUNDLE_ID}${LIVE_ACTIVITY_BUNDLE_SUFFIX} + ${BUNDLE_ID}${NOTIFICATION_SERVICE_BUNDLE_SUFFIX} + ${BUNDLE_ID}${SHARE_BUNDLE_SUFFIX}, platform=IOS)
     + GET /bundleIds/<id>/bundleIdCapabilities + POST ${ASC_API_BASE}/bundleIdCapabilities (APP_GROUPS) & GET /bundleIds/<id>/profiles (${APP_GROUP_ID}) for ${BUNDLE_ID}, ${BUNDLE_ID}${NOTIFICATION_SERVICE_BUNDLE_SUFFIX}, ${BUNDLE_ID}${SHARE_BUNDLE_SUFFIX}
  2. gh secret set --repo ${REPO} (via stdin): APPLE_DEVELOPMENT_TEAM, ASC_API_KEY_ID, ASC_API_ISSUER_ID, ASC_API_KEY_P8_BASE64
EOF
  if [[ "${BUNDLE_ID}" != "${DEFAULT_BUNDLE_ID}" ]]; then
    printf '     + gh variable set IMP_IOS_BUNDLE_IDENTIFIER --repo %s --body %s\n' "${REPO}" "${BUNDLE_ID}"
  fi
  printf '  3. GET %s/apps?filter[bundleId]=%s (wait=%s)\n' "${ASC_API_BASE}" "${BUNDLE_ID}" "$([[ "${NO_WAIT}" == "1" ]] && echo no || echo interactive)"
  if [[ "${SKIP_TRIGGER}" == "1" ]]; then
    printf '  4. [skip] --skip-trigger set (would skip gh workflow run ios.yml)\n'
  elif [[ -n "${VERSION}" ]]; then
    printf '  4. gh workflow run ios.yml --repo %s -f upload_testflight=true -f marketing_version=%s\n' "${REPO}" "${VERSION}"
  else
    printf '  4. gh workflow run ios.yml --repo %s -f upload_testflight=true\n' "${REPO}"
  fi
  exit 0
fi

# Verify gh authentication before making remote mutations.
if ! gh auth status >/dev/null 2>&1; then
  die "GitHub CLI is not authenticated; run 'gh auth login' and re-run this script."
fi

find_exact_bundle_id() {
  local target_id="$1"
  local encoded_id
  encoded_id="$(urlencode "${target_id}")"
  asc_request GET "/bundleIds?filter%5Bidentifier%5D=${encoded_id}&limit=200"
  [[ "${ASC_HTTP_STATUS}" == "200" ]] || asc_fail_with_hint "failed to query Bundle IDs"
  python3 - "${RESP_BODY}" "${target_id}" <<'PY'
import json, pathlib, sys
doc = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
target = sys.argv[2]
for item in doc.get("data") or []:
    attrs = item.get("attributes") or {}
    if attrs.get("identifier") == target and attrs.get("platform") in ("IOS", "UNIVERSAL", None):
        print(item.get("id") or "")
        break
PY
}

print_app_group_portal_note() {
  local resource_id="$1"
  local app_group_id="$2"
  local reason="$3"
  local url="${APPLE_PORTAL_BUNDLE_ID_LIST_URL}"
  if [[ "${resource_id}" =~ ^[A-Za-z0-9_-]{1,128}$ ]]; then
    url="${APPLE_PORTAL_BUNDLE_ID_EDIT_URL}/${resource_id}"
  fi
  printf "  [note] %s. Apple's App Store Connect REST API cannot create or attach an App Group container identifier with an API key; ensure '%s' exists at %s, then open %s (App Groups -> Configure -> check '%s' -> Continue -> Save -> Confirm).\n" \
    "${reason}" "${app_group_id}" "${APPLE_PORTAL_APP_GROUPS_URL}" "${url}" "${app_group_id}"
}

parse_app_groups_capability_resp() {
  local out_file="$1"
  python3 - "${RESP_BODY}" > "${out_file}" <<'PY'
import json, pathlib, sys

def sanitize(raw, default="enabled"):
    if not isinstance(raw, str):
        return default
    cleaned = "".join(ch if ch.isprintable() else " " for ch in raw).strip()
    return cleaned[:128] if cleaned else default

try:
    doc = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8", errors="replace"))
except json.JSONDecodeError:
    print("malformed")
    raise SystemExit(0)
data = doc.get("data") if isinstance(doc, dict) else None
if not isinstance(data, list):
    print("malformed")
    raise SystemExit(0)
for item in data:
    if not isinstance(item, dict):
        continue
    attrs = item.get("attributes")
    if isinstance(attrs, dict) and attrs.get("capabilityType") == "APP_GROUPS":
        print(f"present\t{sanitize(item.get('id'))}")
        raise SystemExit(0)
print("absent")
PY
}

ensure_app_groups_capability() {
  local target_id="$1"
  local resource_id="$2"
  local app_group_id="$3"
  local newly_created="$4"
  if [[ ! "${resource_id}" =~ ^[A-Za-z0-9_-]{1,128}$ ]]; then
    printf '  [warn] Unexpected Bundle ID resource identifier for %s; skipping APP_GROUPS API check.\n' "${target_id}" >&2
    print_app_group_portal_note "" "${app_group_id}" "could not verify App Group '${app_group_id}' for ${target_id}"
    return 0
  fi

  local tab_char=$'\t'
  local cap_out="${WORK_DIR}/asc_cap_status.txt"
  local cap_state=""
  local cap_id=""
  local cap_newly_enabled=0

  asc_request GET "/bundleIds/${resource_id}/bundleIdCapabilities?limit=200"
  if [[ "${ASC_HTTP_STATUS}" != "200" ]]; then
    printf '  [warn] Could not query capabilities for %s (HTTP %s: %s).\n' \
      "${target_id}" "${ASC_HTTP_STATUS}" "$(asc_error_summary)" >&2
    print_app_group_portal_note "${resource_id}" "${app_group_id}" "could not verify APP_GROUPS capability for ${target_id}"
    return 0
  fi
  parse_app_groups_capability_resp "${cap_out}"
  cap_state="$(cat "${cap_out}")"
  if [[ "${cap_state}" == "malformed" ]]; then
    printf '  [warn] Could not query capabilities for %s (malformed response).\n' "${target_id}" >&2
    print_app_group_portal_note "${resource_id}" "${app_group_id}" "could not verify APP_GROUPS capability for ${target_id}"
    return 0
  elif [[ "${cap_state}" == "present${tab_char}"* ]]; then
    cap_id="${cap_state#*"${tab_char}"}"
    printf '  [ok] APP_GROUPS capability already enabled on %s (id=%s)\n' "${target_id}" "${cap_id}"
  else
    python3 - "${REQ_BODY}" "${resource_id}" <<'PY'
import json, pathlib, sys
out, bundle_res_id = sys.argv[1:3]
payload = {
    "data": {
        "type": "bundleIdCapabilities",
        "attributes": {"capabilityType": "APP_GROUPS"},
        "relationships": {
            "bundleId": {"data": {"type": "bundleIds", "id": bundle_res_id}}
        },
    }
}
pathlib.Path(out).write_text(json.dumps(payload), encoding="utf-8")
PY
    asc_request POST "/bundleIdCapabilities" "${REQ_BODY}"
    if [[ "${ASC_HTTP_STATUS}" == "200" || "${ASC_HTTP_STATUS}" == "201" ]]; then
      python3 - "${RESP_BODY}" > "${cap_out}" <<'PY'
import json, pathlib, sys
try:
    doc = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8", errors="replace"))
except json.JSONDecodeError:
    doc = {}
data = doc.get("data") if isinstance(doc, dict) else None
raw = data.get("id") if isinstance(data, dict) else None
cleaned = "".join(ch if ch.isprintable() else " " for ch in raw).strip()[:128] if isinstance(raw, str) else ""
print(cleaned or "enabled")
PY
      cap_id="$(cat "${cap_out}")"
      cap_newly_enabled=1
      printf '  [ok] Enabled APP_GROUPS capability on %s (id=%s)\n' "${target_id}" "${cap_id}"
    elif [[ "${ASC_HTTP_STATUS}" == "409" ]]; then
      local post_err
      post_err="$(asc_error_summary)"
      asc_request GET "/bundleIds/${resource_id}/bundleIdCapabilities?limit=200"
      cap_state=""
      if [[ "${ASC_HTTP_STATUS}" == "200" ]]; then
        parse_app_groups_capability_resp "${cap_out}"
        cap_state="$(cat "${cap_out}")"
      fi
      if [[ "${cap_state}" == "present${tab_char}"* ]]; then
        cap_id="${cap_state#*"${tab_char}"}"
        printf '  [ok] APP_GROUPS capability already enabled on %s (id=%s)\n' "${target_id}" "${cap_id}"
      else
        printf '  [warn] Could not enable APP_GROUPS capability on %s (HTTP 409: %s).\n' "${target_id}" "${post_err}" >&2
        print_app_group_portal_note "${resource_id}" "${app_group_id}" "APP_GROUPS capability is not confirmed on ${target_id}"
        return 0
      fi
    else
      printf '  [warn] Could not enable APP_GROUPS capability on %s (HTTP %s: %s).\n' \
        "${target_id}" "${ASC_HTTP_STATUS}" "$(asc_error_summary)" >&2
      print_app_group_portal_note "${resource_id}" "${app_group_id}" "APP_GROUPS capability is not confirmed on ${target_id}"
      return 0
    fi
  fi

  asc_request GET "/bundleIds/${resource_id}/profiles?${ASC_PROFILES_QUERY}"
  if [[ "${ASC_HTTP_STATUS}" != "200" ]]; then
    printf '  [warn] Could not inspect provisioning profiles for %s (HTTP %s: %s).\n' \
      "${target_id}" "${ASC_HTTP_STATUS}" "$(asc_error_summary)" >&2
    print_app_group_portal_note "${resource_id}" "${app_group_id}" "could not verify App Group '${app_group_id}' in profiles for ${target_id}"
    return 0
  fi

  local prof_out="${WORK_DIR}/asc_profile_status.txt"
  python3 - "${RESP_BODY}" "${app_group_id}" "${newly_created}" "${cap_newly_enabled}" > "${prof_out}" <<'PY'
import base64, binascii, json, pathlib, plistlib, sys

resp_path, app_group_id, newly_created, cap_newly_enabled = sys.argv[1:5]
ios_types = frozenset({"IOS_APP_DEVELOPMENT", "IOS_APP_STORE"})

def sanitize(raw, default="unknown"):
    if not isinstance(raw, str):
        return default
    cleaned = "".join(ch if ch.isprintable() else " " for ch in raw).strip()
    return cleaned[:128] if cleaned else default

def extract_groups(raw_b64):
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
        plist = plistlib.loads(der[start : end + len(b"</plist>")], fmt=plistlib.FMT_XML)
    except Exception:
        return None
    ents = plist.get("Entitlements") if isinstance(plist, dict) else None
    if not isinstance(ents, dict):
        return None
    groups = ents.get("com.apple.security.application-groups")
    if groups is None:
        return []
    if not isinstance(groups, list) or not all(isinstance(g, str) for g in groups):
        return None
    return groups

try:
    doc = json.loads(pathlib.Path(resp_path).read_text(encoding="utf-8", errors="replace"))
except json.JSONDecodeError:
    print("malformed")
    raise SystemExit(0)
data = doc.get("data") if isinstance(doc, dict) else None
if not isinstance(data, list):
    print("malformed")
    raise SystemExit(0)

active_with = []
active_missing = []
observed = []
for item in data:
    if not isinstance(item, dict):
        continue
    attrs = item.get("attributes")
    if not isinstance(attrs, dict) or attrs.get("profileType") not in ios_types:
        continue
    name = sanitize(attrs.get("name"), "unnamed")
    state = sanitize(attrs.get("profileState"), "UNKNOWN")
    groups = extract_groups(attrs.get("profileContent"))
    if groups is None:
        observed.append(f"{name} [{state}]=<unreadable>")
        if state == "ACTIVE":
            active_missing.append(name)
        continue
    observed.append(f"{name} [{state}]={[sanitize(g, '') for g in groups]}")
    if state == "ACTIVE":
        if app_group_id in groups:
            active_with.append(name)
        else:
            active_missing.append(name)

if active_with and not active_missing and newly_created != "1" and cap_newly_enabled != "1":
    print(f"verified\t{active_with[0]}")
else:
    detail = f"observed: {', '.join(observed[:5])}" if observed else "no iOS provisioning profiles found yet"
    if len(observed) > 5:
        detail += f" (+{len(observed) - 5} more)"
    print(f"missing\t{detail}")
PY
  local prof_state
  prof_state="$(cat "${prof_out}")"
  if [[ "${prof_state}" == "verified${tab_char}"* ]]; then
    printf "  [ok] App Group '%s' verified in ACTIVE provisioning profile for %s (%s)\n" \
      "${app_group_id}" "${target_id}" "${prof_state#*"${tab_char}"}"
  elif [[ "${prof_state}" == "malformed" ]]; then
    printf '  [warn] Could not inspect provisioning profiles for %s (malformed response).\n' "${target_id}" >&2
    print_app_group_portal_note "${resource_id}" "${app_group_id}" "could not verify App Group '${app_group_id}' in profiles for ${target_id}"
  else
    print_app_group_portal_note "${resource_id}" "${app_group_id}" \
      "App Group '${app_group_id}' is not yet verified in all ACTIVE iOS provisioning profiles for ${target_id} (${prof_state#*"${tab_char}"})"
  fi
}

ensure_bundle_id() {
  local target_id="$1"
  local display_name="$2"
  local app_group_id="${3:-}"
  local resource_id
  local newly_created=0
  resource_id="$(find_exact_bundle_id "${target_id}")"
  if [[ -n "${resource_id}" ]]; then
    printf '  [ok] Bundle ID already registered: %s (id=%s)\n' "${target_id}" "${resource_id}"
  else
    python3 - "${REQ_BODY}" "${target_id}" "${display_name}" <<'PY'
import json, pathlib, sys
out, identifier, name = sys.argv[1:4]
payload = {
    "data": {
        "type": "bundleIds",
        "attributes": {
            "identifier": identifier,
            "name": name,
            "platform": "IOS",
        },
    }
}
pathlib.Path(out).write_text(json.dumps(payload), encoding="utf-8")
PY
    asc_request POST "/bundleIds" "${REQ_BODY}"
    if [[ "${ASC_HTTP_STATUS}" == "200" || "${ASC_HTTP_STATUS}" == "201" ]]; then
      BUNDLE_ID_FILE="${WORK_DIR}/bundle_resource_id.txt"
      python3 - "${RESP_BODY}" > "${BUNDLE_ID_FILE}" <<'PY'
import json, pathlib, sys
doc = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
print((doc.get("data") or {}).get("id") or "")
PY
      resource_id="$(cat "${BUNDLE_ID_FILE}")"
      [[ -n "${resource_id}" ]] || die "Bundle ID creation succeeded for '${target_id}' but returned no resource ID."
      newly_created=1
      printf '  [ok] Registered Bundle ID: %s (id=%s)\n' "${target_id}" "${resource_id}"
    elif [[ "${ASC_HTTP_STATUS}" == "409" ]]; then
      CREATE_ERR="$(asc_error_summary)"
      resource_id="$(find_exact_bundle_id "${target_id}")"
      if [[ -n "${resource_id}" ]]; then
        printf '  [ok] Bundle ID already registered: %s (id=%s)\n' "${target_id}" "${resource_id}"
      else
        die "Bundle ID '${target_id}' is unavailable (HTTP 409): ${CREATE_ERR}. Pass --bundle-id <your.reverse.dns> if another team owns it."
      fi
    else
      asc_fail_with_hint "failed to register Bundle ID '${target_id}'"
    fi
  fi
  if [[ -n "${app_group_id}" ]]; then
    ensure_app_groups_capability "${target_id}" "${resource_id}" "${app_group_id}" "${newly_created}"
  fi
}

LIVE_ACTIVITY_BUNDLE_ID="${BUNDLE_ID}${LIVE_ACTIVITY_BUNDLE_SUFFIX}"
NOTIFICATION_SERVICE_BUNDLE_ID="${BUNDLE_ID}${NOTIFICATION_SERVICE_BUNDLE_SUFFIX}"
SHARE_BUNDLE_ID="${BUNDLE_ID}${SHARE_BUNDLE_SUFFIX}"
printf '[1/4] Checking Bundle IDs %s, %s, %s, and %s in App Store Connect...\n' \
  "${BUNDLE_ID}" "${LIVE_ACTIVITY_BUNDLE_ID}" "${NOTIFICATION_SERVICE_BUNDLE_ID}" "${SHARE_BUNDLE_ID}"
ensure_bundle_id "${BUNDLE_ID}" "${DEFAULT_APP_NAME}" "${APP_GROUP_ID}"
ensure_bundle_id "${LIVE_ACTIVITY_BUNDLE_ID}" "${DEFAULT_LIVE_ACTIVITY_NAME}" ""
ensure_bundle_id "${NOTIFICATION_SERVICE_BUNDLE_ID}" "${DEFAULT_NOTIFICATION_SERVICE_NAME}" "${APP_GROUP_ID}"
ensure_bundle_id "${SHARE_BUNDLE_ID}" "${DEFAULT_SHARE_NAME}" "${APP_GROUP_ID}"

printf '[2/4] Uploading 4 GitHub Actions signing secrets to %s (via stdin)...\n' "${REPO}"
printf '%s' "${TEAM_ID}" | gh secret set APPLE_DEVELOPMENT_TEAM --repo "${REPO}"
printf '%s' "${KEY_ID}" | gh secret set ASC_API_KEY_ID --repo "${REPO}"
printf '%s' "${ISSUER_ID}" | gh secret set ASC_API_ISSUER_ID --repo "${REPO}"
python3 - "${KEY_FILE}" <<'PY' | gh secret set ASC_API_KEY_P8_BASE64 --repo "${REPO}"
import base64, pathlib, sys
data = pathlib.Path(sys.argv[1]).read_bytes()
sys.stdout.write(base64.b64encode(data).decode("ascii"))
PY
printf '  [ok] Uploaded APPLE_DEVELOPMENT_TEAM, ASC_API_KEY_ID, ASC_API_ISSUER_ID, ASC_API_KEY_P8_BASE64\n'

if [[ "${BUNDLE_ID}" != "${DEFAULT_BUNDLE_ID}" ]]; then
  gh variable set IMP_IOS_BUNDLE_IDENTIFIER --repo "${REPO}" --body "${BUNDLE_ID}"
  printf '  [ok] Set repo variable IMP_IOS_BUNDLE_IDENTIFIER=%s\n' "${BUNDLE_ID}"
fi

find_asc_app() {
  local encoded_id
  encoded_id="$(urlencode "${BUNDLE_ID}")"
  asc_request GET "/apps?filter%5BbundleId%5D=${encoded_id}&limit=20"
  [[ "${ASC_HTTP_STATUS}" == "200" ]] || asc_fail_with_hint "failed to query App Store Connect apps"
  python3 - "${RESP_BODY}" "${BUNDLE_ID}" <<'PY'
import json, pathlib, sys
doc = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
target = sys.argv[2]
for item in doc.get("data") or []:
    attrs = item.get("attributes") or {}
    if attrs.get("bundleId") == target:
        app_id = item.get("id") or ""
        name = attrs.get("name") or target
        print(f"{app_id}\t{name}")
        break
PY
}

printf '[3/4] Checking App Store Connect app record for %s...\n' "${BUNDLE_ID}"
APP_INFO="$(find_asc_app)"
if [[ -z "${APP_INFO}" ]]; then
  print_new_app_instructions
  if [[ "${NO_WAIT}" == "1" || ! -t 0 ]]; then
    printf '\n[paused] Create the app record above, then trigger TestFlight upload (or re-run this script):\n'
    print_manual_trigger_cmd
    exit 0
  fi
  while [[ -z "${APP_INFO}" ]]; do
    printf "\nPress Enter after clicking 'New App' to re-check (or 'q' to finish later): "
    REPLY_LINE=""
    if ! IFS= read -r REPLY_LINE; then
      printf '\n[paused] Input closed. Trigger TestFlight upload once the app record exists:\n'
      print_manual_trigger_cmd
      exit 0
    fi
    case "${REPLY_LINE}" in
      q|Q|quit|QUIT)
        printf '[paused] Stopped before workflow trigger. Once the app record exists, run:\n'
        print_manual_trigger_cmd
        exit 0
        ;;
    esac
    APP_INFO="$(find_asc_app)"
    if [[ -z "${APP_INFO}" ]]; then
      printf '  [wait] App record for %s not visible yet in %s.\n' "${BUNDLE_ID}" "${ASC_APPS_URL}"
    fi
  done
fi
TAB_CHAR=$'\t'
APP_ID="${APP_INFO%%"${TAB_CHAR}"*}"
APP_NAME="${APP_INFO#*"${TAB_CHAR}"}"
printf '  [ok] App Store Connect app ready: %s (id=%s, bundleId=%s)\n' "${APP_NAME}" "${APP_ID}" "${BUNDLE_ID}"

if [[ "${SKIP_TRIGGER}" == "1" ]]; then
  printf '[4/4] Skipping workflow trigger (--skip-trigger). Run manually when ready:\n'
  print_manual_trigger_cmd
  exit 0
fi

printf '[4/4] Triggering TestFlight build & upload on %s (ios.yml, version=%s)...\n' "${REPO}" "$(version_label)"
DISPATCH_ARGS=(workflow run ios.yml --repo "${REPO}" -f upload_testflight=true)
DISPATCH_SUMMARY="upload_testflight=true"
if [[ -n "${VERSION}" ]]; then
  DISPATCH_ARGS+=(-f "marketing_version=${VERSION}")
  DISPATCH_SUMMARY="${DISPATCH_SUMMARY}, marketing_version=${VERSION}"
fi
gh "${DISPATCH_ARGS[@]}"

cat <<EOF
  [ok] Dispatched ios.yml (${DISPATCH_SUMMARY}).
  Track progress:
    https://github.com/${REPO}/actions/workflows/ios.yml
    gh run list --repo ${REPO} --workflow ios.yml --limit 3
  Once processing finishes in App Store Connect -> ${APP_NAME} -> TestFlight,
  add yourself to an Internal Testing group and install from TestFlight on iPhone.
EOF
