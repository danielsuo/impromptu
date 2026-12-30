#!/usr/bin/env bash
# Build, install, and launch Impromptu directly on a connected USB or wireless
# iPhone (via `xcrun devicectl`) or an iOS Simulator (via `xcrun simctl`),
# skipping TestFlight and App Store Connect completely.
#
# Reuses warm `clients/mobile/ios/DerivedData` and `clients/mobile/rust/target` for fast
# incremental deploys (~15-45s; ~10-15s Swift-only with `--skip-rust --skip-web`).
# Compatible with stock macOS Bash 3.2+ and Linux Bash.
#
# Configuration (environment variables; never pass secrets in argv):
#   DEVELOPMENT_TEAM          10-char Apple Team ID for physical devices
#                             (or APPLE_DEVELOPMENT_TEAM / Config/Local.xcconfig)
#   IMP_BUNDLE_IDENTIFIER     Optional bundle ID override (default: is.suo.impromptu)
#   IMP_APP_GROUP_IDENTIFIER  Optional App Group ID override (default: group.<bundle_id>)
#   IMP_IOS_DERIVED_DATA      Optional DerivedData path (default: clients/mobile/ios/DerivedData)
#   CARGO_TARGET_DIR          Optional Rust target dir (default: clients/mobile/rust/target)
#   IMP_DEV_LIVE_URL          Optional Debug-only live host URL (same as --live-url)
set -euo pipefail
set +x

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../../.." && pwd)"

DEVICE_QUERY=""
USE_SIMULATOR=0
SKIP_RUST=0
SKIP_WEB=0
CONFIGURATION="Debug"
DERIVED_DATA_OVERRIDE=""
LIVE_URL_RAW=""
LIVE_URL_EXPLICIT=0
DRY_RUN=0

usage() {
  cat <<'EOF'
Usage: clients/mobile/ios/scripts/dev_run.sh [options]

Build and deploy Impromptu directly to a connected USB/wireless iPhone (via
xcodebuild + xcrun devicectl) or an iOS Simulator (via xcrun simctl), reusing
warm DerivedData and clients/mobile/rust/target.

Options:
  --device <NAME|UDID>   Select a specific device or simulator by name, UDID,
                         or CoreDevice identifier (default: auto-detect)
  --simulator            Build and launch unsigned on an iOS Simulator instead
                         of a physical iPhone
  --skip-rust            Reuse warm libimpromptu_mobile.a (skip cargo build)
  --skip-web             Reuse staged clients/mobile/www/ (skip web/Zone A sync)
  --live-url <URL>       Debug-only: launch straight into a live Impromptu host
                         (http:// LAN/loopback or https://, forwarded as
                         IMP_DEV_LIVE_URL; rejected with --release)
  --release              Build Release configuration instead of Debug
  --derived-data <DIR>   Override warm DerivedData directory
                         (default: clients/mobile/ios/DerivedData)
  --root <DIR>           Override repository root directory
  --dry-run              Validate inputs, resolve target when xcrun is present,
                         and print planned commands without building/installing
  -h, --help             Show this help text
EOF
}

require_value() {
  local flag="$1" count="$2" val="${3:-}"
  if [[ "${count}" -lt 2 || -z "${val}" ]]; then
    printf 'error: %s requires a non-empty value.\n' "${flag}" >&2
    exit 2
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --device)
      require_value "$1" "$#" "${2:-}"
      DEVICE_QUERY="$2"
      shift 2
      ;;
    --device=*)
      DEVICE_QUERY="${1#--device=}"
      if [[ -z "${DEVICE_QUERY}" ]]; then
        echo "error: --device requires a non-empty value." >&2
        exit 2
      fi
      shift
      ;;
    --simulator)
      USE_SIMULATOR=1
      shift
      ;;
    --skip-rust)
      SKIP_RUST=1
      shift
      ;;
    --skip-web)
      SKIP_WEB=1
      shift
      ;;
    --live-url)
      require_value "$1" "$#" "${2:-}"
      LIVE_URL_RAW="$2"
      LIVE_URL_EXPLICIT=1
      shift 2
      ;;
    --live-url=*)
      LIVE_URL_RAW="${1#--live-url=}"
      if [[ -z "${LIVE_URL_RAW}" ]]; then
        echo "error: --live-url requires a non-empty value." >&2
        exit 2
      fi
      LIVE_URL_EXPLICIT=1
      shift
      ;;
    --release)
      CONFIGURATION="Release"
      shift
      ;;
    --derived-data)
      require_value "$1" "$#" "${2:-}"
      DERIVED_DATA_OVERRIDE="$2"
      shift 2
      ;;
    --root)
      require_value "$1" "$#" "${2:-}"
      if [[ ! -d "$2" ]]; then
        printf 'error: --root directory does not exist: %s\n' "$2" >&2
        exit 2
      fi
      REPO_ROOT="$(cd "$2" && pwd)"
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
      printf 'error: unknown option: %s (pass --help for usage).\n' "$1" >&2
      exit 2
      ;;
  esac
done

if ! command -v python3 >/dev/null 2>&1; then
  echo "error: python3 is required to parse xcconfig and devicectl/simctl JSON." >&2
  exit 1
fi

IOS_DIR="${REPO_ROOT}/clients/mobile/ios"
PROJECT_PATH="${IOS_DIR}/Impromptu.xcodeproj"
LOCAL_XCCONFIG="${IOS_DIR}/Config/Local.xcconfig"
SIGNING_XCCONFIG="${IOS_DIR}/Config/Signing.xcconfig"
DERIVED_DATA="${DERIVED_DATA_OVERRIDE:-${IMP_IOS_DERIVED_DATA:-${IOS_DIR}/DerivedData}}"
CARGO_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/clients/mobile/rust/target}"
WWW_INDEX="${REPO_ROOT}/clients/mobile/www/index.html"
BUNDLE_DIR="${REPO_ROOT}/clients/mobile/bundle"
BUNDLE_DB="${BUNDLE_DIR}/demo.sqlite"
BUNDLE_MANIFEST="${BUNDLE_DIR}/ui-bundle/ui-bundle-manifest.json"

SELECT_XCODE="${IOS_DIR}/scripts/select_xcode.sh"
if [[ ! -f "${SELECT_XCODE}" ]]; then
  SELECT_XCODE="${SCRIPT_DIR}/select_xcode.sh"
fi
SYNC_WEB_PHASE="${IOS_DIR}/scripts/sync_web_phase.sh"
if [[ ! -f "${SYNC_WEB_PHASE}" ]]; then
  SYNC_WEB_PHASE="${SCRIPT_DIR}/sync_web_phase.sh"
fi

if [[ "${LIVE_URL_EXPLICIT}" == "0" && -n "${IMP_DEV_LIVE_URL:-}" ]]; then
  LIVE_URL_RAW="${IMP_DEV_LIVE_URL}"
fi

if [[ -n "${LIVE_URL_RAW}" && "${CONFIGURATION}" != "Debug" ]]; then
  echo "error: --live-url / IMP_DEV_LIVE_URL is strictly Debug-only and cannot be used with --release." >&2
  exit 2
fi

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

# Mirrors Swift `NormalizedServerURL.parse(..., requireExplicitScheme: true)` and
# iOS ATS (`NSAllowsLocalNetworking = true`) so invalid live URLs fail immediately
# on the host instead of being silently ignored on device.
validate_live_url() {
  python3 - "$1" <<'PY'
import ipaddress, re, sys, urllib.parse

TAILSCALE_V6 = ipaddress.ip_network("fd7a:115c:a1e0::/48")
LABEL_RE = re.compile(r"^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$")
HEX_RE = re.compile(r"^0x[0-9a-f]*$")

def fail(msg: str) -> None:
    print(f"error: {msg}", file=sys.stderr)
    sys.exit(2)

def is_local_ip(addr) -> bool:
    if isinstance(addr, ipaddress.IPv6Address) and addr.ipv4_mapped is not None:
        addr = addr.ipv4_mapped
    if isinstance(addr, ipaddress.IPv4Address):
        b = addr.packed
        return (
            b[0] in (10, 127)
            or (b[0] == 169 and b[1] == 254)
            or (b[0] == 172 and 16 <= b[1] <= 31)
            or (b[0] == 192 and b[1] == 168)
        )
    if addr in TAILSCALE_V6:
        return False
    b = addr.packed
    return addr.is_loopback or (b[0] & 0xFE) == 0xFC or (b[0] == 0xFE and (b[1] & 0xC0) == 0x80)

def is_valid_dns(host: str) -> bool:
    dns = host[:-1] if host.endswith(".") else host
    if not (1 <= len(dns) <= 253):
        return False
    labels = dns.split(".")
    if any(not LABEL_RE.match(lbl) for lbl in labels):
        return False
    last = labels[-1]
    if last.isdigit() or HEX_RE.match(last):
        return False
    return True

def is_local_host(host: str) -> bool:
    try:
        return is_local_ip(ipaddress.ip_address(host))
    except ValueError:
        pass
    dns = host[:-1] if host.endswith(".") else host
    if dns == "localhost" or dns.endswith(".localhost"):
        return True
    if dns.endswith(".ts.net") or dns.endswith(".beta.tailscale.net"):
        return False
    return dns.endswith(".local") or "." not in dns

raw = sys.argv[1].strip()
if not raw or len(raw.encode("utf-8")) > 2048:
    fail("--live-url must be 1..2048 bytes.")
if any(ch.isspace() or ord(ch) <= 0x20 or ord(ch) == 0x7F for ch in raw):
    fail("--live-url must not contain whitespace or control characters.")
if any(ch in raw for ch in ("?", "#", "\\")):
    fail("--live-url must not contain a query string, fragment, or backslash.")
if "://" not in raw:
    fail("--live-url must include an explicit http:// or https:// scheme.")
try:
    parsed = urllib.parse.urlsplit(raw)
except ValueError:
    fail("--live-url is malformed.")
scheme = parsed.scheme.lower()
if scheme not in ("http", "https"):
    fail(f"--live-url scheme '{scheme or '<empty>'}' is unsupported; use http:// or https://.")
if "@" in parsed.netloc or parsed.username is not None or parsed.password is not None:
    fail("--live-url must not contain embedded credentials (user:pass@).")
try:
    port = parsed.port
except ValueError:
    fail("--live-url has an invalid port (expected 1..65535).")
if port is not None and not (1 <= port <= 65535):
    fail("--live-url port must be between 1 and 65535.")
host = (parsed.hostname or "").lower()
if not host:
    fail("--live-url must include a valid host.")
try:
    ipaddress.ip_address(host)
except ValueError:
    if not is_valid_dns(host):
        fail(f"--live-url has an invalid host '{host}'.")
path = parsed.path or ""
lower_path = path.lower()
if any(tok in lower_path for tok in ("%2e", "%2f", "%5c")) or "//" in path:
    fail("--live-url path must not contain '//' or encoded traversal segments.")
if any(seg in (".", "..") for seg in path.split("/") if seg):
    fail("--live-url path must not contain '.' or '..' traversal segments.")
if scheme == "http" and not is_local_host(host):
    fail(
        "--live-url requires https:// for public and Tailscale hosts "
        "(cleartext http:// is allowed only on loopback or local LAN)."
    )
default_port = 443 if scheme == "https" else 80
fmt_host = f"[{host}]" if ":" in host else host
netloc = f"{fmt_host}:{port}" if port is not None and port != default_port else fmt_host
norm_path = path.rstrip("/")
print(urllib.parse.urlunsplit((scheme, netloc, norm_path, "", "")))
PY
}

parse_physical_device() {
  local json_path="$1"
  local query="$2"
  local out_path="$3"
  python3 - "${json_path}" "${query}" "${out_path}" <<'PY'
import json, pathlib, sys

json_path, query, out_path = sys.argv[1:4]
try:
    doc = json.loads(pathlib.Path(json_path).read_text(encoding="utf-8"))
except Exception as exc:
    print(f"error: failed to parse devicectl device list JSON ({exc}).", file=sys.stderr)
    sys.exit(1)

raw_devices = doc.get("result", {}).get("devices") if isinstance(doc, dict) else None
if not isinstance(raw_devices, list):
    print("error: devicectl JSON output missing 'result.devices' list.", file=sys.stderr)
    sys.exit(1)

def clean(val: object) -> str:
    return " ".join(str(val or "").splitlines()).strip()

ios_devices = []
for entry in raw_devices:
    if not isinstance(entry, dict):
        continue
    hw = entry.get("hardwareProperties") if isinstance(entry.get("hardwareProperties"), dict) else {}
    dp = entry.get("deviceProperties") if isinstance(entry.get("deviceProperties"), dict) else {}
    cp = entry.get("connectionProperties") if isinstance(entry.get("connectionProperties"), dict) else {}
    platform = clean(hw.get("platform")).lower()
    reality = clean(hw.get("reality")).lower()
    if platform and platform not in ("ios", "ipados"):
        continue
    if reality == "virtual":
        continue
    identifier = clean(entry.get("identifier"))
    udid = clean(hw.get("udid")) or identifier
    devicectl_id = identifier or udid
    if not udid or not devicectl_id:
        continue
    name = clean(dp.get("name")) or udid
    device_type = clean(hw.get("deviceType")).lower()
    pairing = clean(cp.get("pairingState")).lower() or "unknown"
    tunnel = clean(cp.get("tunnelState")).lower()
    transport = clean(cp.get("transportType")).lower() or "unknown"
    ios_devices.append({
        "udid": udid,
        "devicectl_id": devicectl_id,
        "name": name,
        "device_type": device_type,
        "pairing": pairing,
        "tunnel": tunnel,
        "transport": transport,
    })

def is_ready(d: dict) -> bool:
    return d["pairing"] == "paired" and d["tunnel"] in ("connected", "available")

def rank(d: dict) -> tuple:
    tunnel_rank = 0 if d["tunnel"] == "connected" else 1
    transport_rank = 0 if d["transport"] == "wired" else (1 if d["transport"] == "localnetwork" else 2)
    type_rank = 0 if d["device_type"] == "iphone" else 1
    return (tunnel_rank, transport_rank, type_rank, d["name"].lower(), d["udid"].lower())

def fmt(d: dict) -> str:
    return f"{d['name']} (udid={d['udid']}, pairing={d['pairing']}, tunnel={d['tunnel'] or 'unknown'}, transport={d['transport']})"

selected = None
if query:
    q = query.strip().lower()
    id_matches = [
        d for d in ios_devices
        if d["udid"].lower() == q or d["devicectl_id"].lower() == q
    ]
    matches = id_matches if id_matches else [d for d in ios_devices if d["name"].lower() == q]
    if not matches:
        print(f"error: no physical iOS device matched --device '{query}'.", file=sys.stderr)
        if ios_devices:
            print("  known iOS devices:", file=sys.stderr)
            for d in ios_devices:
                print(f"    - {fmt(d)}", file=sys.stderr)
        else:
            print("  no physical iOS devices reported (pass --simulator for an iOS Simulator).", file=sys.stderr)
        sys.exit(1)
    if len(matches) > 1:
        print(f"error: --device '{query}' matched multiple iOS devices; pass an exact UDID:", file=sys.stderr)
        for d in matches:
            print(f"    - {fmt(d)}", file=sys.stderr)
        sys.exit(1)
    selected = matches[0]
    if not is_ready(selected):
        print(
            f"error: selected device is not paired and connected/available: {fmt(selected)}. "
            "Unlock/connect the device over USB or Wi-Fi (or pass --simulator).",
            file=sys.stderr,
        )
        sys.exit(1)
else:
    ready = sorted((d for d in ios_devices if is_ready(d)), key=rank)
    if not ready:
        print("error: no connected or available paired iOS device found.", file=sys.stderr)
        if ios_devices:
            print("  paired/known but unavailable devices:", file=sys.stderr)
            for d in ios_devices:
                print(f"    - {fmt(d)}", file=sys.stderr)
        print("  hint: connect/unlock an iPhone (USB or Wi-Fi), pass --device <name|udid>, or use --simulator.", file=sys.stderr)
        sys.exit(1)
    selected = ready[0]

pathlib.Path(out_path).write_text(
    "\n".join([selected["udid"], selected["devicectl_id"], selected["name"], selected["transport"]]) + "\n",
    encoding="utf-8",
)
PY
}

parse_simulator_device() {
  local json_path="$1"
  local query="$2"
  local out_path="$3"
  python3 - "${json_path}" "${query}" "${out_path}" <<'PY'
import json, pathlib, re, sys

json_path, query, out_path = sys.argv[1:4]
try:
    doc = json.loads(pathlib.Path(json_path).read_text(encoding="utf-8"))
except Exception as exc:
    print(f"error: failed to parse simctl device list JSON ({exc}).", file=sys.stderr)
    sys.exit(1)

by_runtime = doc.get("devices") if isinstance(doc, dict) else None
if not isinstance(by_runtime, dict):
    print("error: simctl JSON output missing 'devices' map.", file=sys.stderr)
    sys.exit(1)

def clean(val: object) -> str:
    return " ".join(str(val or "").splitlines()).strip()

def parse_ios_version(runtime: str):
    m = re.search(r"iOS[- ](\d+)(?:[-.](\d+))?(?:[-.](\d+))?", runtime)
    if not m:
        return None
    return tuple(int(g or 0) for g in m.groups())

sims = []
for runtime, entries in by_runtime.items():
    ver = parse_ios_version(str(runtime))
    if ver is None or not isinstance(entries, list):
        continue
    for entry in entries:
        if not isinstance(entry, dict) or entry.get("isAvailable") is False:
            continue
        udid = clean(entry.get("udid"))
        name = clean(entry.get("name")) or udid
        state = clean(entry.get("state")) or "Shutdown"
        if not udid:
            continue
        sims.append({
            "udid": udid,
            "name": name,
            "state": state,
            "runtime": f"iOS {ver[0]}.{ver[1]}",
            "ver": ver,
        })

def rank(s: dict) -> tuple:
    booted = 0 if s["state"] == "Booted" else 1
    iphone = 0 if "iphone" in s["name"].lower() else 1
    neg_ver = (-s["ver"][0], -s["ver"][1], -s["ver"][2])
    return (booted, iphone, neg_ver, s["name"].lower(), s["udid"].lower())

if query:
    q = query.strip().lower()
    id_matches = [s for s in sims if s["udid"].lower() == q]
    matches = id_matches if id_matches else [s for s in sims if s["name"].lower() == q]
    if not matches:
        print(f"error: no available iOS Simulator matched --device '{query}'.", file=sys.stderr)
        for s in sorted(sims, key=rank)[:10]:
            print(f"    - {s['name']} ({s['runtime']}, {s['state']}, udid={s['udid']})", file=sys.stderr)
        sys.exit(1)
    selected = sorted(matches, key=rank)[0]
else:
    if not sims:
        print("error: no available iOS Simulator found (install an iOS runtime in Xcode).", file=sys.stderr)
        sys.exit(1)
    selected = sorted(sims, key=rank)[0]

pathlib.Path(out_path).write_text(
    "\n".join([selected["udid"], selected["state"], selected["name"], selected["runtime"]]) + "\n",
    encoding="utf-8",
)
PY
}

print_cmd() {
  local prefix="$1"
  shift
  printf '%s' "${prefix}"
  local arg
  for arg in "$@"; do
    printf ' %q' "${arg}"
  done
  printf '\n'
}

LIVE_URL=""
if [[ -n "${LIVE_URL_RAW}" ]]; then
  LIVE_URL="$(validate_live_url "${LIVE_URL_RAW}")"
fi

BUILD_SETTINGS=("ONLY_ACTIVE_ARCH=YES" "CARGO_TARGET_DIR=${CARGO_DIR}")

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

if [[ -n "${IMP_APP_GROUP_IDENTIFIER:-}" ]]; then
  if [[ ! "${IMP_APP_GROUP_IDENTIFIER}" =~ ^group\.[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$ ]]; then
    echo "error: IMP_APP_GROUP_IDENTIFIER must be a valid 'group.<reverse-dns>' identifier." >&2
    exit 1
  fi
  BUILD_SETTINGS+=("IMP_APP_GROUP_IDENTIFIER=${IMP_APP_GROUP_IDENTIFIER}")
fi

TEAM_ID=""
if [[ "${USE_SIMULATOR}" == "0" ]]; then
  TEAM_ID="${DEVELOPMENT_TEAM:-${APPLE_DEVELOPMENT_TEAM:-}}"
  if [[ -z "${TEAM_ID}" ]]; then
    TEAM_ID="$(read_xcconfig_key "${LOCAL_XCCONFIG}" DEVELOPMENT_TEAM)"
  fi
  if [[ ! "${TEAM_ID}" =~ ^[A-Z0-9]{10}$ ]]; then
    echo "error: DEVELOPMENT_TEAM must be a 10-character alphanumeric Apple Team ID for physical device builds (set via env or clients/mobile/ios/Config/Local.xcconfig, or pass --simulator)." >&2
    exit 1
  fi
  BUILD_SETTINGS+=("DEVELOPMENT_TEAM=${TEAM_ID}")
else
  BUILD_SETTINGS+=("CODE_SIGNING_ALLOWED=NO")
fi

if [[ "${DRY_RUN}" == "0" ]]; then
  if ! command -v xcodebuild >/dev/null 2>&1; then
    echo "error: xcodebuild is required (run on macOS with Xcode 27+ and the iOS 27+ SDK)." >&2
    exit 1
  fi
  if ! command -v xcrun >/dev/null 2>&1; then
    echo "error: xcrun is required (run on macOS with Xcode 27+)." >&2
    exit 1
  fi
  if [[ ! -d "${PROJECT_PATH}" ]]; then
    printf 'error: Xcode project not found: %s\n' "${PROJECT_PATH}" >&2
    exit 1
  fi
  bash "${SELECT_XCODE}" --check-only
fi

TMP_BASE="${TMPDIR:-/tmp}"
TMP_BASE="${TMP_BASE%/}"
if [[ -z "${TMP_BASE}" ]]; then
  TMP_BASE="/tmp"
fi
WORK_DIR="$(mktemp -d "${TMP_BASE}/impromptu-dev-run.XXXXXX")"
cleanup() {
  rm -rf "${WORK_DIR}"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

TARGET_UDID=""
TARGET_DEVICECTL_ID=""
TARGET_NAME=""
TARGET_DETAIL=""
SIM_STATE="Shutdown"

if command -v xcrun >/dev/null 2>&1; then
  LIST_JSON="${WORK_DIR}/devices.json"
  LIST_OUT="${WORK_DIR}/devices.out"
  PARSED_OUT="${WORK_DIR}/selected.txt"
  if [[ "${USE_SIMULATOR}" == "1" ]]; then
    if ! xcrun simctl list devices available -j >"${LIST_JSON}" 2>"${LIST_OUT}"; then
      echo "error: 'xcrun simctl list devices available -j' failed." >&2
      [[ -s "${LIST_OUT}" ]] && head -n 20 "${LIST_OUT}" >&2
      exit 1
    fi
    parse_simulator_device "${LIST_JSON}" "${DEVICE_QUERY}" "${PARSED_OUT}"
    TARGET_UDID="$(sed -n '1p' "${PARSED_OUT}")"
    SIM_STATE="$(sed -n '2p' "${PARSED_OUT}")"
    TARGET_NAME="$(sed -n '3p' "${PARSED_OUT}")"
    TARGET_DETAIL="$(sed -n '4p' "${PARSED_OUT}")"
  else
    if ! xcrun devicectl list devices --json-output "${LIST_JSON}" >"${LIST_OUT}" 2>&1; then
      echo "error: 'xcrun devicectl list devices' failed." >&2
      [[ -s "${LIST_OUT}" ]] && head -n 20 "${LIST_OUT}" >&2
      exit 1
    fi
    parse_physical_device "${LIST_JSON}" "${DEVICE_QUERY}" "${PARSED_OUT}"
    TARGET_UDID="$(sed -n '1p' "${PARSED_OUT}")"
    TARGET_DEVICECTL_ID="$(sed -n '2p' "${PARSED_OUT}")"
    TARGET_NAME="$(sed -n '3p' "${PARSED_OUT}")"
    TARGET_DETAIL="$(sed -n '4p' "${PARSED_OUT}")"
  fi
else
  # Reachable strictly under --dry-run when xcrun is absent (e.g. Linux).
  if [[ "${USE_SIMULATOR}" == "1" ]]; then
    TARGET_UDID="${DEVICE_QUERY:-<auto-simulator-udid>}"
    TARGET_NAME="${DEVICE_QUERY:-<auto-simulator>}"
    TARGET_DETAIL="dry-run"
  else
    TARGET_UDID="${DEVICE_QUERY:-<auto-device-udid>}"
    TARGET_DEVICECTL_ID="${TARGET_UDID}"
    TARGET_NAME="${DEVICE_QUERY:-<auto-device>}"
    TARGET_DETAIL="dry-run"
  fi
fi

if [[ "${USE_SIMULATOR}" == "1" ]]; then
  SDK="iphonesimulator"
  HOST_ARCH="$(uname -m)"
  if [[ "${HOST_ARCH}" == "arm64" || "${HOST_ARCH}" == "aarch64" ]]; then
    RUST_TRIPLE="aarch64-apple-ios-sim"
  else
    RUST_TRIPLE="x86_64-apple-ios"
  fi
  DESTINATION="platform=iOS Simulator,id=${TARGET_UDID}"
  printf '[dev-run] Target simulator: %s (%s, %s, udid=%s)\n' \
    "${TARGET_NAME}" "${TARGET_DETAIL}" "${SIM_STATE}" "${TARGET_UDID}"
else
  SDK="iphoneos"
  RUST_TRIPLE="aarch64-apple-ios"
  DESTINATION="platform=iOS,id=${TARGET_UDID}"
  printf '[dev-run] Target device: %s (%s, udid=%s)\n' \
    "${TARGET_NAME}" "${TARGET_DETAIL}" "${TARGET_UDID}"
fi

if [[ "${CONFIGURATION}" == "Debug" ]]; then
  RUST_PROFILE="debug"
else
  RUST_PROFILE="release"
fi

BUILT_PRODUCTS_DIR="${DERIVED_DATA}/Build/Products/${CONFIGURATION}-${SDK}"
APP_PATH="${BUILT_PRODUCTS_DIR}/Impromptu.app"

# Sync web assets once up front (unless --skip-web), then pass IMP_SKIP_WEB_SYNC=1
# into xcodebuild so the Xcode Run Script phase only copies staged assets instead
# of running sync_web.sh a second time.
if [[ "${SKIP_WEB}" == "1" ]]; then
  if [[ "${DRY_RUN}" == "0" && ! -s "${WWW_INDEX}" ]]; then
    printf 'error: --skip-web set, but %s is missing or empty. Run once without --skip-web.\n' "${WWW_INDEX}" >&2
    exit 1
  fi
  echo "[dev-run] Skipping web sync (--skip-web); reusing ${REPO_ROOT}/clients/mobile/www"
else
  SYNC_CMD=(bash "${SYNC_WEB_PHASE}" --sync-only --root "${REPO_ROOT}")
  if [[ ! -s "${BUNDLE_DB}" ]]; then
    SYNC_CMD=(env "CARGO_TARGET_DIR=${CARGO_DIR}" IMP_SYNC_DEMO_STORE=1 "${SYNC_CMD[@]}")
  else
    SYNC_CMD=(env "CARGO_TARGET_DIR=${CARGO_DIR}" "${SYNC_CMD[@]}")
  fi
  if [[ "${DRY_RUN}" == "1" ]]; then
    print_cmd "[dev-run] [dry-run]" "${SYNC_CMD[@]}"
  else
    echo "[dev-run] Syncing Zone A & bundled Web UI assets..."
    "${SYNC_CMD[@]}"
  fi
fi

# Pass skip flags as both env vars and xcodebuild build settings: Xcode's build
# service does not forward arbitrary caller env vars into PhaseScriptExecution.
export CARGO_TARGET_DIR="${CARGO_DIR}"
export IMP_SKIP_WEB_SYNC=1
BUILD_SETTINGS+=("IMP_SKIP_WEB_SYNC=1")

if [[ "${SKIP_RUST}" == "1" ]]; then
  BUILT_LIB="${BUILT_PRODUCTS_DIR}/libimpromptu_mobile.a"
  WARM_LIB="${CARGO_DIR}/${RUST_TRIPLE}/${RUST_PROFILE}/libimpromptu_mobile.a"
  if [[ "${DRY_RUN}" == "0" ]]; then
    if [[ -s "${WARM_LIB}" && ( ! -s "${BUILT_LIB}" || "${WARM_LIB}" -nt "${BUILT_LIB}" ) ]]; then
      mkdir -p "${BUILT_PRODUCTS_DIR}"
      cp -f "${WARM_LIB}" "${BUILT_LIB}"
      printf '[dev-run] Staged warm %s -> %s\n' "${WARM_LIB}" "${BUILT_LIB}"
    elif [[ ! -s "${BUILT_LIB}" ]]; then
      printf 'error: --skip-rust set, but no warm libimpromptu_mobile.a found at %s or %s. Run once without --skip-rust.\n' \
        "${BUILT_LIB}" "${WARM_LIB}" >&2
      exit 1
    else
      printf '[dev-run] Reusing warm %s (--skip-rust)\n' "${BUILT_LIB}"
    fi
  else
    printf '[dev-run] Skipping Rust build (--skip-rust); expecting warm %s\n' "${WARM_LIB}"
  fi
  export IMP_SKIP_RUST_BUILD=1
  BUILD_SETTINGS+=("IMP_SKIP_RUST_BUILD=1")
fi

if [[ -s "${BUNDLE_DB}" && -s "${BUNDLE_MANIFEST}" ]]; then
  export IMP_SKIP_BUNDLE_SYNC=1
  BUILD_SETTINGS+=("IMP_SKIP_BUNDLE_SYNC=1")
fi

XCODEBUILD_CMD=(
  xcodebuild build
  -project "${PROJECT_PATH}"
  -scheme Impromptu
  -configuration "${CONFIGURATION}"
  -sdk "${SDK}"
  -destination "${DESTINATION}"
  -derivedDataPath "${DERIVED_DATA}"
)
if [[ "${USE_SIMULATOR}" == "0" ]]; then
  XCODEBUILD_CMD+=(-allowProvisioningUpdates)
fi
XCODEBUILD_CMD+=("${BUILD_SETTINGS[@]}")

if [[ "${USE_SIMULATOR}" == "1" ]]; then
  BOOT_CMD=(xcrun simctl boot "${TARGET_UDID}")
  INSTALL_CMD=(xcrun simctl install "${TARGET_UDID}" "${APP_PATH}")
  LAUNCH_CMD=(xcrun simctl launch --terminate-running-process "${TARGET_UDID}" "${EFFECTIVE_BUNDLE_ID}")
  if [[ -n "${LIVE_URL}" ]]; then
    LAUNCH_CMD=(env "SIMCTL_CHILD_IMP_DEV_LIVE_URL=${LIVE_URL}" "${LAUNCH_CMD[@]}")
  else
    LAUNCH_CMD=(env -u SIMCTL_CHILD_IMP_DEV_LIVE_URL "${LAUNCH_CMD[@]}")
  fi
else
  INSTALL_CMD=(xcrun devicectl device install app --device "${TARGET_DEVICECTL_ID}" "${APP_PATH}")
  LAUNCH_CMD=(xcrun devicectl device process launch --terminate-existing --device "${TARGET_DEVICECTL_ID}" "${EFFECTIVE_BUNDLE_ID}")
  if [[ -n "${LIVE_URL}" ]]; then
    LAUNCH_CMD=(env "DEVICECTL_CHILD_IMP_DEV_LIVE_URL=${LIVE_URL}" "${LAUNCH_CMD[@]}")
  else
    LAUNCH_CMD=(env -u DEVICECTL_CHILD_IMP_DEV_LIVE_URL "${LAUNCH_CMD[@]}")
  fi
fi

if [[ "${DRY_RUN}" == "1" ]]; then
  print_cmd "[dev-run] [dry-run]" "${XCODEBUILD_CMD[@]}"
  if [[ "${USE_SIMULATOR}" == "1" && "${SIM_STATE}" != "Booted" ]]; then
    print_cmd "[dev-run] [dry-run]" "${BOOT_CMD[@]}"
  fi
  print_cmd "[dev-run] [dry-run]" "${INSTALL_CMD[@]}"
  print_cmd "[dev-run] [dry-run]" "${LAUNCH_CMD[@]}"
  exit 0
fi

printf '[dev-run] Building Impromptu (%s, %s, DerivedData=%s)...\n' \
  "${CONFIGURATION}" "${SDK}" "${DERIVED_DATA}"
"${XCODEBUILD_CMD[@]}"

if [[ ! -d "${APP_PATH}" ]]; then
  printf 'error: expected built app bundle missing: %s\n' "${APP_PATH}" >&2
  exit 1
fi

if [[ "${USE_SIMULATOR}" == "1" && "${SIM_STATE}" != "Booted" ]]; then
  printf '[dev-run] Booting simulator %s...\n' "${TARGET_NAME}"
  "${BOOT_CMD[@]}"
fi

printf '[dev-run] Installing %s onto %s...\n' "${APP_PATH}" "${TARGET_NAME}"
"${INSTALL_CMD[@]}"

if [[ -n "${LIVE_URL}" ]]; then
  printf '[dev-run] Launching %s with Debug live host %s...\n' "${EFFECTIVE_BUNDLE_ID}" "${LIVE_URL}"
else
  printf '[dev-run] Launching %s...\n' "${EFFECTIVE_BUNDLE_ID}"
fi
"${LAUNCH_CMD[@]}"

printf '[dev-run] Done in %ds.\n' "${SECONDS}"
