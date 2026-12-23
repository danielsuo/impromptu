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
readonly DEFAULT_APP_GROUP="group.is.suo.impromptu"
readonly DEFAULT_VERSION="0.0.1"
readonly DEFAULT_APP_NAME="Impromptu"
readonly DEFAULT_APP_SKU="impromptu-ios"
readonly ASC_API_BASE="https://api.appstoreconnect.apple.com/v1"
readonly APPLE_PORTAL_APP_GROUPS_URL="https://developer.apple.com/account/resources/identifiers/list/applicationGroup"
readonly APPLE_PORTAL_BUNDLE_IDS_URL="https://developer.apple.com/account/resources/identifiers/list/bundleId"
readonly ASC_APPS_URL="https://appstoreconnect.apple.com/apps"
readonly ASC_API_KEYS_URL="https://appstoreconnect.apple.com/access/integrations/api"

TEAM_ID="${APPLE_DEVELOPMENT_TEAM:-${DEVELOPMENT_TEAM:-}}"
KEY_ID="${ASC_API_KEY_ID:-}"
ISSUER_ID="${ASC_API_ISSUER_ID:-}"
KEY_PATH="${ASC_API_KEY_PATH:-}"
REPO="${DEFAULT_REPO}"
BUNDLE_ID="${DEFAULT_BUNDLE_ID}"
APP_GROUP="${DEFAULT_APP_GROUP}"
VERSION="${DEFAULT_VERSION}"
DRY_RUN=0
SKIP_TRIGGER=0
NO_WAIT=0

usage() {
  cat <<EOF
Usage: mobile/ios/scripts/bootstrap_testflight.sh \\
  --team <TEAM_ID> \\
  --key-id <KEY_ID> \\
  --issuer-id <ISSUER_UUID> \\
  --key-path <PATH_TO_AUTHKEY_P8> \\
  [options]

Idempotently bootstrap Impromptu iOS TestFlight delivery:
  1. Sign a short-lived ES256 App Store Connect JWT locally (zero pip deps).
  2. Verify or register the iOS Bundle ID and enable APP_GROUPS via the
     App Store Connect REST API (with direct Apple Developer Portal links if
     manual App Group container registration is needed).
  3. Upload APPLE_DEVELOPMENT_TEAM, ASC_API_KEY_ID, ASC_API_ISSUER_ID, and
     ASC_API_KEY_P8_BASE64 to GitHub Actions secrets via stdin (plus
     IMP_IOS_BUNDLE_IDENTIFIER / IMP_IOS_APP_GROUP_IDENTIFIER repo variables
     when non-default identifiers are used).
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
  --app-group <ID>     iOS App Group ID (default: ${DEFAULT_APP_GROUP})
  --version <X.Y[.Z]>  Marketing version for TestFlight upload (default: ${DEFAULT_VERSION})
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
    --app-group)
      require_value "$1" "$#" "${2:-}"
      APP_GROUP="$2"
      shift 2
      ;;
    --app-group=*)
      APP_GROUP="${1#*=}"
      [[ -n "${APP_GROUP}" ]] || die "--app-group requires a non-empty value"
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
if [[ ! "${APP_GROUP}" =~ ^group\.[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$ ]]; then
  die "--app-group must start with 'group.' followed by a reverse-DNS identifier (got: ${APP_GROUP})."
fi
if [[ ! "${VERSION}" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]]; then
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

print_app_group_portal_note() {
  cat <<EOF
  note: Ensure App Group container '${APP_GROUP}' is registered and attached to '${BUNDLE_ID}'
        (Apple's REST API does not expose direct App Group container creation):
          1. ${APPLE_PORTAL_APP_GROUPS_URL} -> '+' -> App Groups -> Identifier: ${APP_GROUP}
          2. ${APPLE_PORTAL_BUNDLE_IDS_URL} -> ${BUNDLE_ID} -> App Groups -> Configure -> check ${APP_GROUP}
EOF
}

print_new_app_instructions() {
  cat <<EOF

[action required] No App Store Connect app record found for '${BUNDLE_ID}'.
  (Apple's REST API does not expose POST /v1/apps; create the shell record once in your browser.)
  1. Confirm App Group '${APP_GROUP}' is created and checked on '${BUNDLE_ID}':
       - ${APPLE_PORTAL_APP_GROUPS_URL}
       - ${APPLE_PORTAL_BUNDLE_IDS_URL}
  2. Open ${ASC_APPS_URL} -> '+' -> New App:
       - Platforms: iOS
       - Name:      ${DEFAULT_APP_NAME}
       - Bundle ID: ${BUNDLE_ID}
       - SKU:       ${DEFAULT_APP_SKU}
EOF
}

print_manual_trigger_cmd() {
  printf '  gh workflow run ios.yml --repo %s -f upload_testflight=true -f marketing_version=%s\n' "${REPO}" "${VERSION}"
}

# Always validate local ES256 JWT generation (even in --dry-run, zero network).
refresh_asc_jwt

if [[ "${DRY_RUN}" == "1" ]]; then
  cat <<EOF
[bootstrap] Dry-run validation passed (zero network calls made, zero secrets printed).
  repo:        ${REPO}
  team:        ${TEAM_ID}
  key-id:      ${KEY_ID}
  bundle-id:   ${BUNDLE_ID}
  app-group:   ${APP_GROUP}
  version:     ${VERSION}
  asc-jwt:     ES256 P-256 signature generated & staged in 0600 temp config

Planned steps:
  1. GET/POST ${ASC_API_BASE}/bundleIds (identifier=${BUNDLE_ID}, platform=IOS)
  2. GET ${ASC_API_BASE}/bundleIds/<id>/bundleIdCapabilities + POST ${ASC_API_BASE}/bundleIdCapabilities (APP_GROUPS)
     + verify/guide App Group '${APP_GROUP}' (${APPLE_PORTAL_APP_GROUPS_URL})
  3. gh secret set --repo ${REPO} (via stdin): APPLE_DEVELOPMENT_TEAM, ASC_API_KEY_ID, ASC_API_ISSUER_ID, ASC_API_KEY_P8_BASE64
EOF
  if [[ "${BUNDLE_ID}" != "${DEFAULT_BUNDLE_ID}" ]]; then
    printf '     + gh variable set IMP_IOS_BUNDLE_IDENTIFIER --repo %s --body %s\n' "${REPO}" "${BUNDLE_ID}"
  fi
  if [[ "${APP_GROUP}" != "${DEFAULT_APP_GROUP}" ]]; then
    printf '     + gh variable set IMP_IOS_APP_GROUP_IDENTIFIER --repo %s --body %s\n' "${REPO}" "${APP_GROUP}"
  fi
  printf '  4. GET %s/apps?filter[bundleId]=%s (wait=%s)\n' "${ASC_API_BASE}" "${BUNDLE_ID}" "$([[ "${NO_WAIT}" == "1" ]] && echo no || echo interactive)"
  if [[ "${SKIP_TRIGGER}" == "1" ]]; then
    printf '  5. [skip] --skip-trigger set (would skip gh workflow run ios.yml)\n'
  else
    printf '  5. gh workflow run ios.yml --repo %s -f upload_testflight=true -f marketing_version=%s\n' "${REPO}" "${VERSION}"
  fi
  exit 0
fi

# Verify gh authentication before making remote mutations.
if ! gh auth status >/dev/null 2>&1; then
  die "GitHub CLI is not authenticated; run 'gh auth login' and re-run this script."
fi

find_exact_bundle_id() {
  local encoded_id
  encoded_id="$(urlencode "${BUNDLE_ID}")"
  asc_request GET "/bundleIds?filter%5Bidentifier%5D=${encoded_id}&limit=200"
  [[ "${ASC_HTTP_STATUS}" == "200" ]] || asc_fail_with_hint "failed to query Bundle IDs"
  python3 - "${RESP_BODY}" "${BUNDLE_ID}" <<'PY'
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

printf '[1/5] Checking Bundle ID %s in App Store Connect...\n' "${BUNDLE_ID}"
BUNDLE_RESOURCE_ID="$(find_exact_bundle_id)"
if [[ -n "${BUNDLE_RESOURCE_ID}" ]]; then
  printf '  [ok] Bundle ID already registered: %s (id=%s)\n' "${BUNDLE_ID}" "${BUNDLE_RESOURCE_ID}"
else
  python3 - "${REQ_BODY}" "${BUNDLE_ID}" "${DEFAULT_APP_NAME}" <<'PY'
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
    BUNDLE_RESOURCE_ID="$(python3 - "${RESP_BODY}" <<'PY'
import json, pathlib, sys
doc = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
print((doc.get("data") or {}).get("id") or "")
PY
)"
    [[ -n "${BUNDLE_RESOURCE_ID}" ]] || die "Bundle ID creation succeeded but returned no resource ID."
    printf '  [ok] Registered Bundle ID: %s (id=%s)\n' "${BUNDLE_ID}" "${BUNDLE_RESOURCE_ID}"
  elif [[ "${ASC_HTTP_STATUS}" == "409" ]]; then
    CREATE_ERR="$(asc_error_summary)"
    BUNDLE_RESOURCE_ID="$(find_exact_bundle_id)"
    if [[ -n "${BUNDLE_RESOURCE_ID}" ]]; then
      printf '  [ok] Bundle ID already registered: %s (id=%s)\n' "${BUNDLE_ID}" "${BUNDLE_RESOURCE_ID}"
    else
      die "Bundle ID '${BUNDLE_ID}' is unavailable (HTTP 409): ${CREATE_ERR}. Pass --bundle-id <your.reverse.dns> if another team owns it."
    fi
  else
    asc_fail_with_hint "failed to register Bundle ID '${BUNDLE_ID}'"
  fi
fi

printf '[2/5] Ensuring APP_GROUPS capability on %s (App Group: %s)...\n' "${BUNDLE_ID}" "${APP_GROUP}"
if [[ ! "${BUNDLE_RESOURCE_ID}" =~ ^[A-Za-z0-9_-]+$ ]]; then
  die "unexpected Bundle ID resource identifier from App Store Connect: ${BUNDLE_RESOURCE_ID}"
fi
asc_request GET "/bundleIds/${BUNDLE_RESOURCE_ID}/bundleIdCapabilities"
EXISTING_CAP_ID=""
if [[ "${ASC_HTTP_STATUS}" == "200" ]]; then
  EXISTING_CAP_ID="$(python3 - "${RESP_BODY}" <<'PY'
import json, pathlib, sys
doc = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
for item in doc.get("data") or []:
    attrs = item.get("attributes") or {}
    if attrs.get("capabilityType") == "APP_GROUPS":
        print(item.get("id") or "enabled")
        break
PY
)"
fi

if [[ -n "${EXISTING_CAP_ID}" ]]; then
  printf '  [ok] APP_GROUPS capability already enabled on %s (id=%s)\n' "${BUNDLE_ID}" "${EXISTING_CAP_ID}"
else
  python3 - "${REQ_BODY}" "${BUNDLE_RESOURCE_ID}" <<'PY'
import json, pathlib, sys
out, bundle_res_id = sys.argv[1:3]
payload = {
    "data": {
        "type": "bundleIdCapabilities",
        "attributes": {
            "capabilityType": "APP_GROUPS",
        },
        "relationships": {
            "bundleId": {
                "data": {
                    "type": "bundleIds",
                    "id": bundle_res_id,
                }
            }
        },
    }
}
pathlib.Path(out).write_text(json.dumps(payload), encoding="utf-8")
PY
  asc_request POST "/bundleIdCapabilities" "${REQ_BODY}"
  if [[ "${ASC_HTTP_STATUS}" == "200" || "${ASC_HTTP_STATUS}" == "201" ]]; then
    printf '  [ok] Enabled APP_GROUPS capability on %s\n' "${BUNDLE_ID}"
  elif [[ "${ASC_HTTP_STATUS}" == "409" ]]; then
    printf '  [ok] APP_GROUPS capability already enabled on %s\n' "${BUNDLE_ID}"
  else
    printf '  [warn] Could not enable APP_GROUPS via API (HTTP %s: %s); complete in Apple Developer Portal below.\n' \
      "${ASC_HTTP_STATUS}" "$(asc_error_summary)" >&2
  fi
fi
print_app_group_portal_note

printf '[3/5] Uploading 4 GitHub Actions signing secrets to %s (via stdin)...\n' "${REPO}"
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
if [[ "${APP_GROUP}" != "${DEFAULT_APP_GROUP}" ]]; then
  gh variable set IMP_IOS_APP_GROUP_IDENTIFIER --repo "${REPO}" --body "${APP_GROUP}"
  printf '  [ok] Set repo variable IMP_IOS_APP_GROUP_IDENTIFIER=%s\n' "${APP_GROUP}"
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

printf '[4/5] Checking App Store Connect app record for %s...\n' "${BUNDLE_ID}"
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
  printf '[5/5] Skipping workflow trigger (--skip-trigger). Run manually when ready:\n'
  print_manual_trigger_cmd
  exit 0
fi

printf '[5/5] Triggering TestFlight build & upload on %s (ios.yml, version=%s)...\n' "${REPO}" "${VERSION}"
gh workflow run ios.yml \
  --repo "${REPO}" \
  -f upload_testflight=true \
  -f "marketing_version=${VERSION}"

cat <<EOF
  [ok] Dispatched ios.yml (upload_testflight=true, marketing_version=${VERSION}).
  Track progress:
    https://github.com/${REPO}/actions/workflows/ios.yml
    gh run list --repo ${REPO} --workflow ios.yml --limit 3
  Once processing finishes in App Store Connect -> ${APP_NAME} -> TestFlight,
  add yourself to an Internal Testing group and install from TestFlight on iPhone.
EOF
