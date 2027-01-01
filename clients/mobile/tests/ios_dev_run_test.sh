#!/usr/bin/env bash
# Hermetic tests for clients/mobile/ios/scripts/dev_run.sh plus static #if DEBUG
# confinement and OTA cooldown/bridge parity checks for the iOS fast dev loop.
#
# Compatible with stock macOS Bash 3.2+ and Linux Bash. Stubs xcrun and
# xcodebuild in a temporary PATH and never mutates the repository.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
DEV_RUN="${REPO_ROOT}/clients/mobile/ios/scripts/dev_run.sh"

TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
mkdir -p "${TMP_BASE}"
WORK_DIR="$(mktemp -d "${TMP_BASE}/imp-ios-dev-run-test.XXXXXX")"
WORK_DIR="$(cd -P -- "${WORK_DIR}" && pwd)"
cleanup() {
  rm -rf "${WORK_DIR}"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Isolate from ambient host/CI environment variables.
unset DEVELOPER_DIR DEVELOPMENT_TEAM APPLE_DEVELOPMENT_TEAM
unset IMP_BUNDLE_IDENTIFIER IMP_APP_GROUP_IDENTIFIER
unset IMP_IOS_DERIVED_DATA CARGO_TARGET_DIR IMP_DEV_LIVE_URL
unset IMP_SKIP_RUST_BUILD IMP_SKIP_WEB_SYNC IMP_SKIP_BUNDLE_SYNC IMP_SYNC_DEMO_STORE
unset DEVICECTL_CHILD_IMP_DEV_LIVE_URL SIMCTL_CHILD_IMP_DEV_LIVE_URL

PASS_COUNT=0
FAIL_COUNT=0

pass() {
  PASS_COUNT=$((PASS_COUNT + 1))
  printf '  [PASS] %s\n' "$1"
}

fail() {
  FAIL_COUNT=$((FAIL_COUNT + 1))
  printf '  [FAIL] %s: %s\n' "$1" "$2" >&2
}

assert_eq() {
  local label="$1" expected="$2" actual="$3"
  if [[ "${actual}" == "${expected}" ]]; then
    pass "${label}"
  else
    fail "${label}" "expected '${expected}', got '${actual}'"
  fi
}

assert_contains() {
  local label="$1" needle="$2" haystack="$3"
  case "${haystack}" in
    *"${needle}"*) pass "${label}" ;;
    *) fail "${label}" "missing '${needle}' in: ${haystack}" ;;
  esac
}

assert_not_contains() {
  local label="$1" needle="$2" haystack="$3"
  case "${haystack}" in
    *"${needle}"*) fail "${label}" "unexpected '${needle}' in: ${haystack}" ;;
    *) pass "${label}" ;;
  esac
}

# Minimal PATH without real xcodebuild/xcrun so tests stay hermetic on macOS and Linux.
NO_XCODE_BIN="${WORK_DIR}/no_xcode_bin"
mkdir -p "${NO_XCODE_BIN}"
for tool in bash python3 grep sed head tail tr cut sort mktemp mkdir rm cp chmod cat dirname basename env uname touch sleep; do
  tool_path="$(command -v "${tool}" 2>/dev/null || true)"
  if [[ -n "${tool_path}" ]]; then
    ln -sf "${tool_path}" "${NO_XCODE_BIN}/${tool}"
  fi
done

STUB_BIN="${WORK_DIR}/stub_bin"
mkdir -p "${STUB_BIN}"

cat > "${STUB_BIN}/xcodebuild" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${STUB_LOG:-}" ]]; then
  printf 'xcodebuild [env:CARGO=%s RUST=%s WEB=%s BUNDLE=%s] %s\n' \
    "${CARGO_TARGET_DIR:-}" "${IMP_SKIP_RUST_BUILD:-}" "${IMP_SKIP_WEB_SYNC:-}" "${IMP_SKIP_BUNDLE_SYNC:-}" "$*" >> "${STUB_LOG}"
fi
if [[ "$*" == "-version" ]]; then
  printf '%s\n' "${STUB_XCODE_VER:-Xcode 27.0}"
  printf 'Build version 18A100\n'
  exit 0
fi
if [[ "$*" == "-sdk iphoneos -version SDKVersion" ]]; then
  printf '%s\n' "${STUB_SDK_VER:-27.0}"
  exit 0
fi
if [[ "${1:-}" == "build" ]]; then
  if [[ "${STUB_BUILD_RC:-0}" != "0" ]]; then
    echo "stub xcodebuild build failure" >&2
    exit "${STUB_BUILD_RC}"
  fi
  if [[ "${STUB_SKIP_APP_CREATE:-0}" != "1" ]]; then
    dd="" cfg="Debug" sdk="iphoneos" prev=""
    for arg in "$@"; do
      case "${prev}" in
        -derivedDataPath) dd="${arg}" ;;
        -configuration) cfg="${arg}" ;;
        -sdk) sdk="${arg}" ;;
      esac
      prev="${arg}"
    done
    mkdir -p "${dd}/Build/Products/${cfg}-${sdk}/Impromptu.app"
  fi
  exit 0
fi
echo "unexpected xcodebuild args: $*" >&2
exit 99
EOF
chmod +x "${STUB_BIN}/xcodebuild"

cat > "${STUB_BIN}/xcrun" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${STUB_LOG:-}" ]]; then
  printf 'xcrun [env:DEV_LIVE=%s SIM_LIVE=%s] %s\n' \
    "${DEVICECTL_CHILD_IMP_DEV_LIVE_URL:-}" "${SIMCTL_CHILD_IMP_DEV_LIVE_URL:-}" "$*" >> "${STUB_LOG}"
fi
if [[ "${1:-}" == "devicectl" && "${2:-}" == "list" && "${3:-}" == "devices" ]]; then
  if [[ "${STUB_LIST_RC:-0}" != "0" ]]; then
    echo "stub devicectl list failure" >&2
    exit "${STUB_LIST_RC}"
  fi
  out="" prev=""
  for arg in "$@"; do
    if [[ "${prev}" == "--json-output" ]]; then
      out="${arg}"
    fi
    prev="${arg}"
  done
  cp "${STUB_DEVICES_JSON}" "${out}"
  exit 0
fi
if [[ "${1:-}" == "devicectl" && "${2:-}" == "device" && "${3:-}" == "install" && "${4:-}" == "app" ]]; then
  if [[ "${STUB_INSTALL_RC:-0}" != "0" ]]; then
    echo "stub devicectl install failure" >&2
    exit "${STUB_INSTALL_RC}"
  fi
  exit 0
fi
if [[ "${1:-}" == "devicectl" && "${2:-}" == "device" && "${3:-}" == "process" && "${4:-}" == "launch" ]]; then
  if [[ "${STUB_LAUNCH_RC:-0}" != "0" ]]; then
    echo "stub devicectl launch failure" >&2
    exit "${STUB_LAUNCH_RC}"
  fi
  exit 0
fi
if [[ "${1:-}" == "simctl" && "${2:-}" == "list" && "${3:-}" == "devices" ]]; then
  cat "${STUB_SIMS_JSON}"
  exit 0
fi
if [[ "${1:-}" == "simctl" && ( "${2:-}" == "boot" || "${2:-}" == "install" || "${2:-}" == "launch" ) ]]; then
  exit 0
fi
echo "unexpected xcrun args: $*" >&2
exit 98
EOF
chmod +x "${STUB_BIN}/xcrun"

# Create a fresh fake repo root with stubbed sync_web_phase.sh.
make_fake_root() {
  local name="$1"
  local root="${WORK_DIR}/repo_${name}"
  mkdir -p "${root}/clients/mobile/ios/Impromptu.xcodeproj" \
    "${root}/clients/mobile/ios/Config" \
    "${root}/clients/mobile/ios/scripts"
  cat > "${root}/clients/mobile/ios/Config/Signing.xcconfig" <<'EOF'
IMP_BUNDLE_IDENTIFIER = is.suo.impromptu
DEVELOPMENT_TEAM =
EOF
  cat > "${root}/clients/mobile/ios/scripts/sync_web_phase.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${STUB_LOG:-}" ]]; then
  printf 'sync_web_phase [env:DEMO=%s CARGO=%s] %s\n' \
    "${IMP_SYNC_DEMO_STORE:-0}" "${CARGO_TARGET_DIR:-}" "$*" >> "${STUB_LOG}"
fi
root="" prev=""
for arg in "$@"; do
  if [[ "${prev}" == "--root" ]]; then
    root="${arg}"
  fi
  prev="${arg}"
done
mkdir -p "${root}/clients/mobile/www" "${root}/clients/mobile/bundle/ui-bundle"
printf '<!doctype html>\n' > "${root}/clients/mobile/www/index.html"
printf '{"schema_version":1}\n' > "${root}/clients/mobile/bundle/ui-bundle/ui-bundle-manifest.json"
if [[ "${IMP_SYNC_DEMO_STORE:-0}" == "1" ]]; then
  printf 'sqlite-stub\n' > "${root}/clients/mobile/bundle/demo.sqlite"
fi
EOF
  chmod +x "${root}/clients/mobile/ios/scripts/sync_web_phase.sh"
  printf '%s' "${root}"
}

DEVICES_MIXED="${WORK_DIR}/devices_mixed.json"
cat > "${DEVICES_MIXED}" <<'EOF'
{
  "result": {
    "devices": [
      {
        "identifier": "WATCH-CORE-1",
        "hardwareProperties": { "udid": "00008301-WATCH", "platform": "watchOS", "deviceType": "appleWatch", "reality": "physical" },
        "deviceProperties": { "name": "My Watch" },
        "connectionProperties": { "pairingState": "paired", "tunnelState": "connected", "transportType": "wired" }
      },
      {
        "identifier": "IPAD-CORE-1",
        "hardwareProperties": { "udid": "00008112-IPAD", "platform": "iOS", "deviceType": "iPad", "reality": "physical" },
        "deviceProperties": { "name": "Desk iPad" },
        "connectionProperties": { "pairingState": "paired", "tunnelState": "connected", "transportType": "wired" }
      },
      {
        "identifier": "WIFI-CORE-1",
        "hardwareProperties": { "udid": "00008130-WIFI", "platform": "iOS", "deviceType": "iPhone", "reality": "physical" },
        "deviceProperties": { "name": "Alex's Wireless iPhone" },
        "connectionProperties": { "pairingState": "paired", "tunnelState": "connected", "transportType": "localNetwork" }
      },
      {
        "identifier": "USB-CORE-1",
        "hardwareProperties": { "udid": "00008140-USB", "platform": "iOS", "deviceType": "iPhone", "reality": "physical" },
        "deviceProperties": { "name": "Alex's USB iPhone" },
        "connectionProperties": { "pairingState": "paired", "tunnelState": "connected", "transportType": "wired" }
      },
      {
        "identifier": "OFFLINE-CORE-1",
        "hardwareProperties": { "udid": "00008120-OFF", "platform": "iOS", "deviceType": "iPhone", "reality": "physical" },
        "deviceProperties": { "name": "Sleeping iPhone" },
        "connectionProperties": { "pairingState": "paired", "tunnelState": "disconnected", "transportType": "localNetwork" }
      }
    ]
  }
}
EOF

DEVICES_NONE="${WORK_DIR}/devices_none.json"
cat > "${DEVICES_NONE}" <<'EOF'
{
  "result": {
    "devices": [
      {
        "identifier": "OFFLINE-CORE-1",
        "hardwareProperties": { "udid": "00008120-OFF", "platform": "iOS", "deviceType": "iPhone", "reality": "physical" },
        "deviceProperties": { "name": "Sleeping iPhone" },
        "connectionProperties": { "pairingState": "paired", "tunnelState": "disconnected", "transportType": "localNetwork" }
      }
    ]
  }
}
EOF

DEVICES_DUP="${WORK_DIR}/devices_dup.json"
cat > "${DEVICES_DUP}" <<'EOF'
{
  "result": {
    "devices": [
      {
        "identifier": "DUP-1",
        "hardwareProperties": { "udid": "00008140-A", "platform": "iOS", "deviceType": "iPhone", "reality": "physical" },
        "deviceProperties": { "name": "Test iPhone" },
        "connectionProperties": { "pairingState": "paired", "tunnelState": "connected", "transportType": "wired" }
      },
      {
        "identifier": "DUP-2",
        "hardwareProperties": { "udid": "00008140-B", "platform": "iOS", "deviceType": "iPhone", "reality": "physical" },
        "deviceProperties": { "name": "Test iPhone" },
        "connectionProperties": { "pairingState": "paired", "tunnelState": "available", "transportType": "localNetwork" }
      }
    ]
  }
}
EOF

SIMS_JSON="${WORK_DIR}/sims.json"
cat > "${SIMS_JSON}" <<'EOF'
{
  "devices": {
    "com.apple.CoreSimulator.SimRuntime.watchOS-13-0": [
      { "udid": "SIM-WATCH", "name": "Apple Watch", "state": "Booted", "isAvailable": true }
    ],
    "com.apple.CoreSimulator.SimRuntime.iOS-26-0": [
      { "udid": "SIM-OLD-BOOTED", "name": "iPhone 17", "state": "Booted", "isAvailable": true }
    ],
    "com.apple.CoreSimulator.SimRuntime.iOS-27-0": [
      { "udid": "SIM-NEW-SHUTDOWN", "name": "iPhone 18 Pro", "state": "Shutdown", "isAvailable": true }
    ]
  }
}
EOF

LAST_RC=0
LAST_OUT=""
LAST_LOG=""
run_case() {
  local path_val="$1"
  shift
  local log_file="${WORK_DIR}/stub.log"
  local out_file="${WORK_DIR}/cmd.out"
  : > "${log_file}"
  : > "${out_file}"
  LAST_RC=0
  PATH="${path_val}" STUB_LOG="${log_file}" \
    STUB_DEVICES_JSON="${STUB_DEVICES_JSON:-${DEVICES_MIXED}}" \
    STUB_SIMS_JSON="${STUB_SIMS_JSON:-${SIMS_JSON}}" \
    "$@" >"${out_file}" 2>&1 || LAST_RC=$?
  LAST_OUT="$(cat "${out_file}")"
  LAST_LOG="$(cat "${log_file}")"
}

STUB_PATH="${STUB_BIN}:${NO_XCODE_BIN}"

echo "=== [ios_dev_run_test] CLI, --dry-run & device selection ==="

run_case "${NO_XCODE_BIN}" bash "${DEV_RUN}" --help
assert_eq "--help exits 0" "0" "${LAST_RC}"
assert_contains "--help mentions --live-url" "--live-url" "${LAST_OUT}"

R1="$(make_fake_root basic)"

# --dry-run works without xcrun/xcodebuild on Linux.
run_case "${NO_XCODE_BIN}" env DEVELOPMENT_TEAM=ABCDE12345 bash "${DEV_RUN}" \
  --root "${R1}" --dry-run --skip-rust --skip-web --live-url "http://MacBook.local:7700/"
assert_eq "--dry-run without xcrun exits 0" "0" "${LAST_RC}"
assert_contains "--dry-run normalizes live URL and uses DEVICECTL_CHILD" \
  "DEVICECTL_CHILD_IMP_DEV_LIVE_URL=http://macbook.local:7700" "${LAST_OUT}"
assert_contains "--dry-run passes IMP_SKIP_RUST_BUILD=1" "IMP_SKIP_RUST_BUILD=1" "${LAST_OUT}"
assert_contains "--dry-run passes IMP_SKIP_WEB_SYNC=1" "IMP_SKIP_WEB_SYNC=1" "${LAST_OUT}"
assert_eq "--dry-run without xcrun executes nothing" "" "${LAST_LOG}"

# --dry-run with stubbed xcrun resolves target device but never builds/installs/launches.
run_case "${STUB_PATH}" env DEVELOPMENT_TEAM=ABCDE12345 bash "${DEV_RUN}" \
  --root "${R1}" --dry-run
assert_eq "--dry-run with stubbed xcrun exits 0" "0" "${LAST_RC}"
assert_contains "--dry-run auto-selects wired connected iPhone" "00008140-USB" "${LAST_OUT}"
assert_contains "--dry-run lists devices" "devicectl list devices --json-output" "${LAST_LOG}"
assert_not_contains "--dry-run does not run xcodebuild" "xcodebuild " "${LAST_LOG}"
assert_not_contains "--dry-run does not run sync_web_phase" "sync_web_phase" "${LAST_LOG}"
assert_not_contains "--dry-run does not install" "device install app" "${LAST_LOG}"
assert_not_contains "--dry-run does not launch" "device process launch" "${LAST_LOG}"

# Full physical device deploy: auto-selects wired iPhone over watchOS/iPad/wireless/offline,
# syncs web + ui-bundle (without retired demo.sqlite), passes warm DerivedData + CARGO_TARGET_DIR, installs & launches.
run_case "${STUB_PATH}" env DEVELOPMENT_TEAM=ABCDE12345 bash "${DEV_RUN}" --root "${R1}"
assert_eq "full device deploy exits 0" "0" "${LAST_RC}"
assert_contains "first sync skips retired demo.sqlite" "sync_web_phase [env:DEMO=0 CARGO=${R1}/clients/mobile/rust/target]" "${LAST_LOG}"
assert_contains "xcodebuild uses hardware UDID" "-destination platform=iOS,id=00008140-USB" "${LAST_LOG}"
assert_contains "xcodebuild uses warm DerivedData" "-derivedDataPath ${R1}/clients/mobile/ios/DerivedData" "${LAST_LOG}"
assert_contains "xcodebuild receives CARGO_TARGET_DIR setting" "CARGO_TARGET_DIR=${R1}/clients/mobile/rust/target" "${LAST_LOG}"
assert_contains "xcodebuild receives IMP_SKIP_WEB_SYNC=1 setting" "IMP_SKIP_WEB_SYNC=1" "${LAST_LOG}"
assert_contains "xcodebuild receives IMP_SKIP_BUNDLE_SYNC=1 after sync" "IMP_SKIP_BUNDLE_SYNC=1" "${LAST_LOG}"
assert_not_contains "full deploy does not skip rust" "IMP_SKIP_RUST_BUILD=1" "${LAST_LOG}"
assert_contains "devicectl installs with CoreDevice ID" \
  "devicectl device install app --device USB-CORE-1 ${R1}/clients/mobile/ios/DerivedData/Build/Products/Debug-iphoneos/Impromptu.app" "${LAST_LOG}"
assert_contains "devicectl launches bundle ID with empty live env" \
  "xcrun [env:DEV_LIVE= SIM_LIVE=] devicectl device process launch --terminate-existing --device USB-CORE-1 is.suo.impromptu" "${LAST_LOG}"

# Second deploy without --skip-web reuses existing demo.sqlite (DEMO=0) and selects wireless by name.
run_case "${STUB_PATH}" env DEVELOPMENT_TEAM=ABCDE12345 bash "${DEV_RUN}" \
  --root "${R1}" --device "alex's wireless iphone" --live-url "https://dev.example.ts.net:443/sub/"
assert_eq "select wireless iPhone by name exits 0" "0" "${LAST_RC}"
assert_contains "second sync skips demo.sqlite rebuild" "sync_web_phase [env:DEMO=0" "${LAST_LOG}"
assert_contains "xcodebuild targets wireless UDID" "-destination platform=iOS,id=00008130-WIFI" "${LAST_LOG}"
assert_contains "devicectl forwards normalized --live-url via DEVICECTL_CHILD" \
  "xcrun [env:DEV_LIVE=https://dev.example.ts.net/sub SIM_LIVE=] devicectl device process launch --terminate-existing --device WIFI-CORE-1 is.suo.impromptu" "${LAST_LOG}"

# Select by UDID and CoreDevice identifier, plus Config/Local.xcconfig team/bundle ID & IMP_DEV_LIVE_URL env.
cat > "${R1}/clients/mobile/ios/Config/Local.xcconfig" <<'EOF'
DEVELOPMENT_TEAM = ZYXWV98765 // local team
IMP_BUNDLE_IDENTIFIER = com.example.impromptu.dev
EOF
run_case "${STUB_PATH}" env IMP_DEV_LIVE_URL="http://192.168.1.42:7700" bash "${DEV_RUN}" \
  --root "${R1}" --device=00008130-WIFI --skip-web
assert_eq "Local.xcconfig + UDID + --skip-web exits 0" "0" "${LAST_RC}"
assert_not_contains "--skip-web skips sync_web_phase" "sync_web_phase" "${LAST_LOG}"
assert_contains "reads DEVELOPMENT_TEAM from Local.xcconfig" "DEVELOPMENT_TEAM=ZYXWV98765" "${LAST_LOG}"
assert_contains "forwards IMP_DEV_LIVE_URL env and Local.xcconfig bundle ID" \
  "xcrun [env:DEV_LIVE=http://192.168.1.42:7700 SIM_LIVE=] devicectl device process launch --terminate-existing --device WIFI-CORE-1 com.example.impromptu.dev" "${LAST_LOG}"

echo "=== [ios_dev_run_test] --skip-rust & --skip-web warm artifacts ==="

# --skip-rust fails closed when no warm staticlib exists.
run_case "${STUB_PATH}" bash "${DEV_RUN}" --root "${R1}" --skip-rust --skip-web
assert_eq "--skip-rust without warm lib exits 1" "1" "${LAST_RC}"
assert_contains "--skip-rust error explains missing lib" "no warm libimpromptu_mobile.a" "${LAST_OUT}"

# Stage warm lib in clients/mobile/rust/target; --skip-rust copies it into BUILT_PRODUCTS_DIR.
WARM_DIR="${R1}/clients/mobile/rust/target/aarch64-apple-ios/debug"
BUILT_LIB="${R1}/clients/mobile/ios/DerivedData/Build/Products/Debug-iphoneos/libimpromptu_mobile.a"
mkdir -p "${WARM_DIR}"
printf 'rust-lib-v1' > "${WARM_DIR}/libimpromptu_mobile.a"
run_case "${STUB_PATH}" bash "${DEV_RUN}" --root "${R1}" --skip-rust --skip-web --device WIFI-CORE-1
assert_eq "--skip-rust with warm cargo lib exits 0" "0" "${LAST_RC}"
assert_eq "--skip-rust copies warm lib to BUILT_PRODUCTS_DIR" "rust-lib-v1" "$(cat "${BUILT_LIB}")"
assert_contains "--skip-rust sets env and build setting" "RUST=1 WEB=1 BUNDLE=1" "${LAST_LOG}"
assert_contains "--skip-rust passes IMP_SKIP_RUST_BUILD=1 arg" "IMP_SKIP_RUST_BUILD=1" "${LAST_LOG}"

# --skip-rust refreshes BUILT_LIB when cargo's warm lib is newer.
touch -d "2020-01-01T00:00:00Z" "${BUILT_LIB}" 2>/dev/null || touch -t 202001010000 "${BUILT_LIB}"
printf 'rust-lib-v2' > "${WARM_DIR}/libimpromptu_mobile.a"
run_case "${STUB_PATH}" bash "${DEV_RUN}" --root "${R1}" --skip-rust --skip-web
assert_eq "--skip-rust refresh exits 0" "0" "${LAST_RC}"
assert_eq "--skip-rust refreshes newer cargo lib" "rust-lib-v2" "$(cat "${BUILT_LIB}")"

# --skip-web fails closed when clients/mobile/www/index.html is missing.
R_EMPTY="$(make_fake_root empty)"
run_case "${STUB_PATH}" env DEVELOPMENT_TEAM=ABCDE12345 bash "${DEV_RUN}" --root "${R_EMPTY}" --skip-web
assert_eq "--skip-web without index.html exits 1" "1" "${LAST_RC}"
assert_contains "--skip-web error names index.html" "index.html is missing or empty" "${LAST_OUT}"

echo "=== [ios_dev_run_test] --simulator fallback ==="

# Auto-selects booted iOS simulator (ignoring watchOS), no DEVELOPMENT_TEAM needed, no redundant boot.
run_case "${STUB_PATH}" bash "${DEV_RUN}" --root "${R_EMPTY}" --simulator --live-url "http://127.0.0.1:7700"
assert_eq "--simulator booted deploy exits 0" "0" "${LAST_RC}"
assert_contains "--simulator uses iphonesimulator SDK" "-sdk iphonesimulator" "${LAST_LOG}"
assert_contains "--simulator disables code signing" "CODE_SIGNING_ALLOWED=NO" "${LAST_LOG}"
assert_not_contains "--simulator omits -allowProvisioningUpdates" "-allowProvisioningUpdates" "${LAST_LOG}"
assert_not_contains "--simulator skips boot when already Booted" "simctl boot" "${LAST_LOG}"
assert_contains "--simulator installs app" "simctl install SIM-OLD-BOOTED" "${LAST_LOG}"
assert_contains "--simulator forwards SIMCTL_CHILD_IMP_DEV_LIVE_URL" \
  "xcrun [env:DEV_LIVE= SIM_LIVE=http://127.0.0.1:7700] simctl launch --terminate-running-process SIM-OLD-BOOTED is.suo.impromptu" "${LAST_LOG}"

# Selecting a Shutdown simulator boots it before installing.
run_case "${STUB_PATH}" bash "${DEV_RUN}" --root "${R_EMPTY}" --simulator --device "iPhone 18 Pro" --skip-web
assert_eq "--simulator shutdown deploy exits 0" "0" "${LAST_RC}"
assert_contains "--simulator boots shutdown device" "simctl boot SIM-NEW-SHUTDOWN" "${LAST_LOG}"
assert_contains "--simulator launches selected device" "simctl launch --terminate-running-process SIM-NEW-SHUTDOWN is.suo.impromptu" "${LAST_LOG}"

echo "=== [ios_dev_run_test] error handling & --live-url validation ==="

run_case "${NO_XCODE_BIN}" bash "${DEV_RUN}" --bogus
assert_eq "unknown flag exits 2" "2" "${LAST_RC}"

run_case "${NO_XCODE_BIN}" bash "${DEV_RUN}" --device
assert_eq "missing --device value exits 2" "2" "${LAST_RC}"

run_case "${NO_XCODE_BIN}" bash "${DEV_RUN}" --live-url=
assert_eq "empty --live-url= exits 2" "2" "${LAST_RC}"

run_case "${NO_XCODE_BIN}" bash "${DEV_RUN}" --root "${R_EMPTY}" --simulator --release --live-url "http://127.0.0.1:7700" --dry-run
assert_eq "--live-url with --release exits 2" "2" "${LAST_RC}"
assert_contains "--live-url with --release mentions Debug-only" "Debug-only" "${LAST_OUT}"

run_case "${NO_XCODE_BIN}" env IMP_DEV_LIVE_URL="http://127.0.0.1:7700" bash "${DEV_RUN}" --root "${R_EMPTY}" --simulator --release --dry-run
assert_eq "IMP_DEV_LIVE_URL env with --release exits 2" "2" "${LAST_RC}"

for bad_url in \
  "javascript:alert(1)" \
  "file:///etc/passwd" \
  "data:text/html,hi" \
  "impromptu://pair" \
  "macbook.local:7700" \
  "http://user:pass@127.0.0.1:7700" \
  "http://127.0.0.1:7700/?token=abc" \
  "http://127.0.0.1:7700/#frag" \
  "http://127.0.0.1:7700/../etc" \
  "http://127.0.0.1:7700/%2e%2e/etc" \
  "http://127.0.0.1:99999" \
  "http://example.com:7700" \
  "http://100.64.0.1:7700" \
  "http://[fd7a:115c:a1e0::1]:7700" \
  "http://dev.example.ts.net:7700"; do
  run_case "${NO_XCODE_BIN}" bash "${DEV_RUN}" --root "${R_EMPTY}" --simulator --dry-run --live-url "${bad_url}"
  assert_eq "rejects --live-url ${bad_url}" "2" "${LAST_RC}"
done

# Missing DEVELOPMENT_TEAM for physical device.
run_case "${STUB_PATH}" bash "${DEV_RUN}" --root "${R_EMPTY}" --dry-run
assert_eq "missing DEVELOPMENT_TEAM exits 1" "1" "${LAST_RC}"
assert_contains "missing DEVELOPMENT_TEAM hints --simulator" "--simulator" "${LAST_OUT}"

# Missing xcodebuild / xcrun on non-dry-run.
run_case "${NO_XCODE_BIN}" bash "${DEV_RUN}" --root "${R_EMPTY}" --simulator
assert_eq "missing xcodebuild exits 1" "1" "${LAST_RC}"
assert_contains "missing xcodebuild message" "xcodebuild is required" "${LAST_OUT}"

ONLY_XCB_BIN="${WORK_DIR}/only_xcb_bin"
mkdir -p "${ONLY_XCB_BIN}"
ln -sf "${STUB_BIN}/xcodebuild" "${ONLY_XCB_BIN}/xcodebuild"
run_case "${ONLY_XCB_BIN}:${NO_XCODE_BIN}" bash "${DEV_RUN}" --root "${R_EMPTY}" --simulator
assert_eq "missing xcrun exits 1" "1" "${LAST_RC}"
assert_contains "missing xcrun message" "xcrun is required" "${LAST_OUT}"

# Outdated Xcode rejected by select_xcode.sh --check-only.
run_case "${STUB_PATH}" env STUB_XCODE_VER="Xcode 26.2" STUB_SDK_VER="26.2" bash "${DEV_RUN}" --root "${R_EMPTY}" --simulator
assert_eq "Xcode 26 rejected exits 1" "1" "${LAST_RC}"

# Device resolution failures: no ready, unknown, disconnected, ambiguous, devicectl list failure.
run_case "${STUB_PATH}" env STUB_DEVICES_JSON="${DEVICES_NONE}" bash "${DEV_RUN}" --root "${R1}" --skip-web
assert_eq "no ready device exits 1" "1" "${LAST_RC}"
assert_contains "no ready device lists sleeping device" "Sleeping iPhone" "${LAST_OUT}"

run_case "${STUB_PATH}" bash "${DEV_RUN}" --root "${R1}" --device "Nonexistent" --skip-web
assert_eq "unknown --device exits 1" "1" "${LAST_RC}"

run_case "${STUB_PATH}" bash "${DEV_RUN}" --root "${R1}" --device "Sleeping iPhone" --skip-web
assert_eq "disconnected --device exits 1" "1" "${LAST_RC}"

run_case "${STUB_PATH}" env STUB_DEVICES_JSON="${DEVICES_DUP}" bash "${DEV_RUN}" --root "${R1}" --device "Test iPhone" --skip-web
assert_eq "ambiguous --device exits 1" "1" "${LAST_RC}"
assert_contains "ambiguous --device lists UDIDs" "00008140-B" "${LAST_OUT}"

run_case "${STUB_PATH}" env STUB_LIST_RC=3 bash "${DEV_RUN}" --root "${R1}" --skip-web
assert_eq "devicectl list failure exits 1" "1" "${LAST_RC}"

# Build / missing .app / install / launch failure propagation.
run_case "${STUB_PATH}" env STUB_BUILD_RC=65 bash "${DEV_RUN}" --root "${R1}" --skip-web
assert_eq "xcodebuild failure propagates exit 65" "65" "${LAST_RC}"

rm -rf "${R1}/clients/mobile/ios/DerivedData/Build/Products/Debug-iphoneos/Impromptu.app"
run_case "${STUB_PATH}" env STUB_SKIP_APP_CREATE=1 bash "${DEV_RUN}" --root "${R1}" --skip-web
assert_eq "missing built Impromptu.app exits 1" "1" "${LAST_RC}"

run_case "${STUB_PATH}" env STUB_INSTALL_RC=7 bash "${DEV_RUN}" --root "${R1}" --skip-web
assert_eq "devicectl install failure propagates exit 7" "7" "${LAST_RC}"

run_case "${STUB_PATH}" env STUB_LAUNCH_RC=9 bash "${DEV_RUN}" --root "${R1}" --skip-web
assert_eq "devicectl launch failure propagates exit 9" "9" "${LAST_RC}"

echo "=== [ios_dev_run_test] #if DEBUG confinement & OTA parity ==="

AUDIT_OUT="${WORK_DIR}/debug_audit.txt"
AUDIT_RC=0
python3 - "${REPO_ROOT}" >"${AUDIT_OUT}" 2>&1 <<'PY' || AUDIT_RC=$?
import pathlib, re, sys

root = pathlib.Path(sys.argv[1])
ios_dir = root / "clients" / "mobile" / "ios"
tokens = re.compile(
    r"IMP_DEV_LIVE_URL|DebugLiveHostConfig|debugLiveServerURL|"
    r"openDebugLiveHost|reloadDebugLiveHost|presentDebugLiveHostEscapeSheet|--live-url"
)
errors = []

for swift_path in sorted(ios_dir.rglob("*.swift")):
    rel = swift_path.relative_to(root).as_posix()
    stack = []  # True when current branch is strictly `#if DEBUG`
    for lineno, raw in enumerate(swift_path.read_text(encoding="utf-8").splitlines(), 1):
        s = raw.strip()
        if s.startswith("#if "):
            cond = s[4:].split("//", 1)[0].strip()
            stack.append(cond == "DEBUG")
            continue
        if s.startswith("#elseif ") or s.startswith("#else"):
            if stack:
                stack[-1] = False
            continue
        if s.startswith("#endif"):
            if stack:
                stack.pop()
            else:
                errors.append(f"{rel}:{lineno}: unmatched #endif")
            continue
        if tokens.search(raw) and not any(stack):
            errors.append(f"{rel}:{lineno}: Debug live-host token outside #if DEBUG: {s}")
    if stack:
        errors.append(f"{rel}: unclosed #if directive")

for cfg_rel in (
    "clients/mobile/ios/Info.plist",
    "clients/mobile/ios/Config/Signing.xcconfig",
    "clients/mobile/ios/ExportOptions.plist",
):
    text = (root / cfg_rel).read_text(encoding="utf-8")
    if tokens.search(text):
        errors.append(f"{cfg_rel}: must not reference Debug live-host tokens")
    if "NSAllowsArbitraryLoads" in text:
        errors.append(f"{cfg_rel}: must not enable NSAllowsArbitraryLoads")

# Verify 30s foreground OTA cooldown parity between Swift and TypeScript.
constants_swift = (ios_dir / "Sources/ImpromptuIOSCore/Constants.swift").read_text(encoding="utf-8")
ui_bundle_ts = (root / "clients/mobile/src/ui_bundle.ts").read_text(encoding="utf-8")
m_swift = re.search(r"uiBundleAutoCheckMinIntervalSeconds:\s*TimeInterval\s*=\s*([0-9]+(?:\.[0-9]+)?)", constants_swift)
m_ts = re.search(r"UI_BUNDLE_AUTO_CHECK_MIN_INTERVAL_MS\s*=\s*([0-9_]+)", ui_bundle_ts)
if not m_swift or not m_ts:
    errors.append("missing OTA cooldown constant in Constants.swift or ui_bundle.ts")
else:
    swift_ms = int(round(float(m_swift.group(1)) * 1000))
    ts_ms = int(m_ts.group(1).replace("_", ""))
    if swift_ms != 30_000 or ts_ms != 30_000:
        errors.append(f"OTA cooldown mismatch: Swift={swift_ms}ms, TS={ts_ms}ms (expected 30000ms)")

# Verify 4s (<= 4s) OTA boot-ready watchdog timeout parity across Swift, TypeScript, and Rust.
bundle_rs = (root / "clients/mobile/rust/src/bundle.rs").read_text(encoding="utf-8")
m_sw_boot = re.search(r"uiBundleBootTimeoutSeconds:\s*TimeInterval\s*=\s*([0-9]+(?:\.[0-9]+)?)", constants_swift)
m_ts_boot = re.search(r"UI_BUNDLE_BOOT_TIMEOUT_MS\s*=\s*([0-9_]+)", ui_bundle_ts)
m_rs_boot = re.search(r"UI_BUNDLE_BOOT_TIMEOUT_MS:\s*u64\s*=\s*([0-9_]+)", bundle_rs)
if not m_sw_boot or not m_ts_boot or not m_rs_boot:
    errors.append("missing OTA boot timeout constant in Constants.swift, ui_bundle.ts, or bundle.rs")
else:
    sw_boot_ms = int(round(float(m_sw_boot.group(1)) * 1000))
    ts_boot_ms = int(m_ts_boot.group(1).replace("_", ""))
    rs_boot_ms = int(m_rs_boot.group(1).replace("_", ""))
    if not (sw_boot_ms == ts_boot_ms == rs_boot_ms == 4_000):
        errors.append(
            f"OTA boot timeout mismatch: Swift={sw_boot_ms}ms, TS={ts_boot_ms}ms, Rust={rs_boot_ms}ms (expected 4000ms)"
        )

# Verify uiBundle.apply parity across Swift bridge/host and TS bridge/UI.
for rel, needle in (
    ("clients/mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift", 'case "uiBundle.apply":'),
    ("clients/mobile/ios/App/RootViewController.swift", "case .uiBundleApply:"),
    ("clients/mobile/src/host_bridge.ts", "'uiBundle.apply'"),
    ("clients/mobile/src/app.ts", "settings-ui-bundle-apply"),
):
    if needle not in (root / rel).read_text(encoding="utf-8"):
        errors.append(f"{rel}: missing expected '{needle}'")

if errors:
    print("\n".join(errors))
    sys.exit(1)
PY
if [[ "${AUDIT_RC}" -eq 0 ]]; then
  pass "all Debug live-host Swift tokens confined to #if DEBUG, ATS intact, 30s OTA & uiBundle.apply parity"
else
  fail "static #if DEBUG & OTA parity audit" "$(cat "${AUDIT_OUT}")"
fi

echo "=== [ios_dev_run_test] ${PASS_COUNT} passed, ${FAIL_COUNT} failed ==="
[[ "${FAIL_COUNT}" -eq 0 ]]
