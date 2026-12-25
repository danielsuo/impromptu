#!/usr/bin/env bash
# Hermetic tests for mobile/ios/scripts/select_xcode.sh and the Xcode 27+ /
# iOS 27+ SDK gate in mobile/ios/scripts/archive_testflight.sh.
#
# Compatible with stock macOS Bash 3.2+ and Linux Bash. Never modifies the host
# Xcode selection, real GITHUB_ENV, or workspace files.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
SELECT_XCODE="${REPO_ROOT}/mobile/ios/scripts/select_xcode.sh"
ARCHIVE_SCRIPT="${REPO_ROOT}/mobile/ios/scripts/archive_testflight.sh"
BUILD_RUST_SCRIPT="${REPO_ROOT}/mobile/ios/scripts/build_rust_phase.sh"
SYNC_WEB_PHASE_SCRIPT="${REPO_ROOT}/mobile/ios/scripts/sync_web_phase.sh"
IOS_WORKFLOW="${REPO_ROOT}/.github/workflows/ios.yml"

TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
mkdir -p "${TMP_BASE}"
WORK_DIR="$(mktemp -d "${TMP_BASE}/imp-ios-toolchain-test.XXXXXX")"
# Resolve symlinks (e.g. macOS /var -> /private/var) to match physical paths.
WORK_DIR="$(cd -P -- "${WORK_DIR}" && pwd)"
cleanup() {
  rm -rf "${WORK_DIR}"
}
trap cleanup EXIT INT TERM

# Isolate from any ambient CI or host developer environment.
unset DEVELOPER_DIR GITHUB_ENV GITHUB_OUTPUT
unset DEVELOPMENT_TEAM ASC_API_KEY_ID ASC_API_ISSUER_ID
unset ASC_API_KEY_PATH ASC_API_KEY_P8 ASC_API_KEY_P8_BASE64
unset IMP_BUNDLE_IDENTIFIER MARKETING_VERSION CURRENT_PROJECT_VERSION OUTPUT_DIR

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
    *) fail "${label}" "missing '${needle}' in output: ${haystack}" ;;
  esac
}

assert_not_contains() {
  local label="$1" needle="$2" haystack="$3"
  case "${haystack}" in
    *"${needle}"*) fail "${label}" "unexpected '${needle}' in output: ${haystack}" ;;
    *) pass "${label}" ;;
  esac
}

# Build a minimal PATH without /usr/bin/xcodebuild so missing-xcodebuild and
# --dry-run tests stay hermetic on both Linux and macOS.
NO_XCODE_BIN="${WORK_DIR}/no_xcode_bin"
mkdir -p "${NO_XCODE_BIN}"
for tool in bash python3 grep sed head tail tr cut sort mktemp mkdir rm cp chmod cat dirname basename env id ls readlink; do
  tool_path="$(command -v "${tool}" 2>/dev/null || true)"
  if [[ -n "${tool_path}" ]]; then
    ln -sf "${tool_path}" "${NO_XCODE_BIN}/${tool}"
  fi
done

# Synthetic PEM-shaped fixture (not a real key; contains no private-key header).
FIXTURE_KEY="${WORK_DIR}/fixture.p8"
printf -- '-----BEGIN %s-----\nZml4dHVyZQ==\n-----END %s-----\n' 'TEST FIXTURE' 'TEST FIXTURE' > "${FIXTURE_KEY}"
chmod 0600 "${FIXTURE_KEY}"

# Create a stub bin directory whose xcodebuild reads either per-bundle metadata
# files (under $DEVELOPER_DIR) or STUB_* environment variables.
STUB_BIN="${WORK_DIR}/stub_bin"
mkdir -p "${STUB_BIN}"

cat > "${STUB_BIN}/xcodebuild" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${STUB_LOG:-}" ]]; then
  printf 'xcodebuild %s\n' "$*" >> "${STUB_LOG}"
fi

read_meta() {
  local key="$1" fallback="$2"
  if [[ -n "${DEVELOPER_DIR:-}" && -f "${DEVELOPER_DIR}/.stub_${key}" ]]; then
    cat "${DEVELOPER_DIR}/.stub_${key}"
  else
    printf '%s' "${fallback}"
  fi
}

if [[ "$*" == "-version" ]]; then
  rc="$(read_meta xcode_rc "${STUB_XCODE_RC:-0}")"
  err="$(read_meta xcode_err "${STUB_XCODE_ERR:-}")"
  out="$(read_meta xcode_ver "${STUB_XCODE_VER:-}")"
  if [[ -n "${err}" ]]; then
    printf '%s\n' "${err}" >&2
  fi
  if [[ -n "${out}" ]]; then
    printf '%s\n' "${out}"
  fi
  exit "${rc}"
fi

if [[ "$*" == "-sdk iphoneos -version SDKVersion" ]]; then
  rc="$(read_meta sdk_rc "${STUB_SDK_RC:-0}")"
  err="$(read_meta sdk_err "${STUB_SDK_ERR:-}")"
  out="$(read_meta sdk_ver "${STUB_SDK_VER:-}")"
  if [[ -n "${err}" ]]; then
    printf '%s\n' "${err}" >&2
  fi
  if [[ -n "${out}" ]]; then
    printf '%s\n' "${out}"
  fi
  exit "${rc}"
fi

if [[ "${1:-}" == "archive" ]]; then
  archive_path=""
  ota_url="https://impromptu.github.io/impromptu/ota/ui-bundle-manifest.json"
  ota_pub=""
  bundle_id="is.suo.impromptu"
  short_ver="0.0.1"
  build_ver="1"
  prev=""
  for arg in "$@"; do
    if [[ "${prev}" == "-archivePath" ]]; then
      archive_path="${arg}"
    elif [[ "${arg}" == IMP_UI_BUNDLE_MANIFEST_URL=* ]]; then
      raw="${arg#IMP_UI_BUNDLE_MANIFEST_URL=}"
      # Mirror Xcode xcconfig evaluation: truncate unescaped // comments, then expand $(IMP_URL_SCHEME_SEP).
      raw="${raw%%//*}"
      sep_tok='$(IMP_URL_SCHEME_SEP)'
      while [[ "${raw}" == *"${sep_tok}"* ]]; do
        raw="${raw%%"${sep_tok}"*}:/${raw#*"${sep_tok}"}"
      done
      ota_url="${raw}"
    elif [[ "${arg}" == IMP_UI_BUNDLE_PUBLIC_KEY_HEX=* ]]; then
      ota_pub="${arg#IMP_UI_BUNDLE_PUBLIC_KEY_HEX=}"
    elif [[ "${arg}" == IMP_BUNDLE_IDENTIFIER=* ]]; then
      bundle_id="${arg#IMP_BUNDLE_IDENTIFIER=}"
    elif [[ "${arg}" == MARKETING_VERSION=* ]]; then
      short_ver="${arg#MARKETING_VERSION=}"
    elif [[ "${arg}" == CURRENT_PROJECT_VERSION=* ]]; then
      build_ver="${arg#CURRENT_PROJECT_VERSION=}"
    fi
    prev="${arg}"
  done
  if [[ -n "${archive_path}" ]]; then
    app_dir="${archive_path}/Products/Applications/Impromptu.app"
    mkdir -p "${app_dir}/ui-bundle/ui/dist" "${app_dir}/www"
    printf '<!doctype html>' > "${app_dir}/ui-bundle/ui/index.html"
    printf '{}' > "${app_dir}/ui-bundle/ui/dist/asset_manifest.json"
    printf '{}' > "${app_dir}/ui-bundle/ui-bundle-manifest.json"
    if [[ "${STUB_OMIT_DEMO_SQLITE:-0}" != "1" ]]; then
      printf 'SQLite format 3' > "${app_dir}/demo.sqlite"
    fi
    printf '<!doctype html>' > "${app_dir}/www/index.html"
    live_act_xml=""
    if [[ "${STUB_OMIT_SUPPORTS_LIVE_ACTIVITIES:-0}" != "1" ]]; then
      live_act_xml=$'  <key>NSSupportsLiveActivities</key>\n  <true/>'
    fi
    cat > "${app_dir}/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>${bundle_id}</string>
  <key>CFBundleShortVersionString</key>
  <string>${short_ver}</string>
  <key>CFBundleVersion</key>
  <string>${build_ver}</string>
  <key>IMPUIBundleManifestURL</key>
  <string>${STUB_PLIST_MANIFEST_URL:-${ota_url}}</string>
  <key>IMPUIBundlePublicKeyHex</key>
  <string>${ota_pub}</string>
${live_act_xml}
</dict>
</plist>
PLIST
    if [[ "${STUB_OMIT_LIVE_ACTIVITY_APPEX:-0}" != "1" ]]; then
      appex_dir="${app_dir}/PlugIns/ImpromptuLiveActivityExtension.appex"
      mkdir -p "${appex_dir}"
      printf '<plist version="1.0"><dict/></plist>' > "${appex_dir}/PrivacyInfo.xcprivacy"
      ext_bid="${STUB_EXT_BUNDLE_ID:-${bundle_id}.LiveActivity}"
      ext_short="${STUB_EXT_SHORT_VER:-${short_ver}}"
      ext_build="${STUB_EXT_BUILD_VER:-${build_ver}}"
      cat > "${appex_dir}/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>${ext_bid}</string>
  <key>CFBundleShortVersionString</key>
  <string>${ext_short}</string>
  <key>CFBundleVersion</key>
  <string>${ext_build}</string>
  <key>NSExtension</key>
  <dict>
    <key>NSExtensionPointIdentifier</key>
    <string>com.apple.widgetkit-extension</string>
  </dict>
</dict>
</plist>
PLIST
    fi
  fi
  exit 0
fi

if [[ "${1:-}" == "-exportArchive" ]]; then
  exit 0
fi

printf 'unexpected xcodebuild invocation: %s\n' "$*" >&2
exit 99
EOF

cat > "${STUB_BIN}/xcode-select" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == "-p" ]]; then
  # Mirror macOS xcode-select -p, which honors DEVELOPER_DIR when set.
  if [[ -n "${DEVELOPER_DIR:-}" ]]; then
    printf '%s\n' "${DEVELOPER_DIR}"
  elif [[ -n "${STUB_CURRENT_DEV_DIR:-}" ]]; then
    printf '%s\n' "${STUB_CURRENT_DEV_DIR}"
  fi
  exit 0
fi
if [[ -n "${STUB_LOG:-}" ]]; then
  printf 'xcode-select %s\n' "$*" >> "${STUB_LOG}"
fi
exit 0
EOF

cat > "${STUB_BIN}/sudo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${STUB_LOG:-}" ]]; then
  printf 'sudo %s\n' "$*" >> "${STUB_LOG}"
fi
exit 0
EOF

chmod +x "${STUB_BIN}/xcodebuild" "${STUB_BIN}/xcode-select" "${STUB_BIN}/sudo"
STUB_PATH="${STUB_BIN}:${NO_XCODE_BIN}"

make_xcode_app() {
  local apps_dir="$1" name="$2" xcode_ver="$3" sdk_ver="$4" license_type="${5:-}"
  local dev_dir="${apps_dir}/${name}/Contents/Developer"
  mkdir -p "${dev_dir}"
  printf '%s\n' "${xcode_ver}" > "${dev_dir}/.stub_xcode_ver"
  printf '%s\n' "${sdk_ver}" > "${dev_dir}/.stub_sdk_ver"
  if [[ -n "${license_type}" ]]; then
    mkdir -p "${apps_dir}/${name}/Contents/Resources"
    cat > "${apps_dir}/${name}/Contents/Resources/LicenseInfo.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>licenseType</key>
  <string>${license_type}</string>
</dict>
</plist>
PLIST
  fi
}

run_archive() {
  local path_val="$1" out_dir="$2"
  shift 2
  env \
    PATH="${path_val}" \
    TMPDIR="${WORK_DIR}" \
    DEVELOPMENT_TEAM="ABCDE12345" \
    ASC_API_KEY_ID="KEYID12345" \
    ASC_API_ISSUER_ID="00000000-0000-4000-8000-000000000000" \
    IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT="1" \
    ASC_API_KEY_PATH="${FIXTURE_KEY}" \
    bash "${ARCHIVE_SCRIPT}" --skip-web-sync --output-dir "${out_dir}" ${1+"$@"} 2>&1
}

echo "=== [ios_toolchain_test] archive_testflight.sh ==="

# 1. --dry-run passes without xcodebuild in PATH (upload and --export-only).
rc=0
out="$(run_archive "${NO_XCODE_BIN}" "${WORK_DIR}/out_dry_upload" --dry-run)" || rc=$?
assert_eq "archive --dry-run without xcodebuild exits 0" "0" "${rc}"
assert_contains "archive --dry-run prints upload destination" "destination=upload" "${out}"

rc=0
out="$(run_archive "${NO_XCODE_BIN}" "${WORK_DIR}/out_dry_export" --dry-run --export-only)" || rc=$?
assert_eq "archive --dry-run --export-only exits 0" "0" "${rc}"
assert_contains "archive --dry-run prints export destination" "destination=export" "${out}"

# 2. Missing xcodebuild fails closed mentioning Xcode 27+ and iOS 27+ SDK.
rc=0
out="$(run_archive "${NO_XCODE_BIN}" "${WORK_DIR}/out_missing")" || rc=$?
assert_eq "archive missing xcodebuild exits 1" "1" "${rc}"
assert_contains "archive missing xcodebuild mentions Xcode 27" "Xcode 27" "${out}"
assert_contains "archive missing xcodebuild mentions iOS 27" "iOS 27" "${out}"

# 3. Negative: Xcode 26.6 / iOS 26.5 SDK rejected before archive or mkdir.
log="${WORK_DIR}/log_26_6"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 26.6\nBuild version 17F113' STUB_SDK_VER="26.5" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_26_6")" || rc=$?
assert_eq "archive rejects Xcode 26.6 / SDK 26.5" "1" "${rc}"
assert_contains "archive 26.6 mentions App Store Connect" "App Store Connect" "${out}"
assert_contains "archive 26.6 mentions iOS 27 SDK" "iOS 27 SDK" "${out}"
assert_contains "archive 26.6 mentions ITMS-90725" "ITMS-90725" "${out}"
assert_contains "archive 26.6 prints Xcode 26.6" "Xcode 26.6" "${out}"
assert_contains "archive 26.6 prints SDK 26.5" "26.5" "${out}"
assert_not_contains "archive 26.6 never invokes archive" "xcodebuild archive" "$(cat "${log}")"
if [[ ! -e "${WORK_DIR}/out_26_6" ]]; then
  pass "archive 26.6 does not create output dir"
else
  fail "archive 26.6 does not create output dir" "${WORK_DIR}/out_26_6 exists"
fi

# 4. Negative: Xcode 27.0 with stale iOS 26.5 SDK rejected fail-closed.
log="${WORK_DIR}/log_27_sdk26"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.0\nBuild version 27A266a' STUB_SDK_VER="26.5" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_27_sdk26")" || rc=$?
assert_eq "archive rejects Xcode 27.0 / SDK 26.5" "1" "${rc}"
assert_contains "archive 27/26.5 prints Xcode 27.0" "Xcode 27.0" "${out}"
assert_contains "archive 27/26.5 prints SDK 26.5" "26.5" "${out}"
assert_not_contains "archive 27/26.5 never invokes archive" "xcodebuild archive" "$(cat "${log}")"

# 5. Negative: Xcode 26.6 with iOS 27.0 SDK rejected fail-closed.
log="${WORK_DIR}/log_26_sdk27"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 26.6\nBuild version 17F113' STUB_SDK_VER="27.0" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_26_sdk27")" || rc=$?
assert_eq "archive rejects Xcode 26.6 / SDK 27.0" "1" "${rc}"
assert_not_contains "archive 26/27.0 never invokes archive" "xcodebuild archive" "$(cat "${log}")"

# 6. Negative: unparseable/failing xcodebuild -version or SDKVersion rejected fail-closed.
log="${WORK_DIR}/log_clt"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_RC="1" STUB_XCODE_VER="" \
  STUB_XCODE_ERR="xcode-select: error: tool 'xcodebuild' requires Xcode" \
  STUB_SDK_RC="1" STUB_SDK_VER="" STUB_SDK_ERR="SDK not found" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_clt")" || rc=$?
assert_eq "archive rejects failing xcodebuild -version" "1" "${rc}"
assert_contains "archive CLT surfaces stderr diagnostic" "requires Xcode" "${out}"
assert_not_contains "archive CLT never invokes archive" "xcodebuild archive" "$(cat "${log}")"

log="${WORK_DIR}/log_bad_sdk"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="iphoneos26.5" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_bad_sdk")" || rc=$?
assert_eq "archive rejects unparseable SDKVersion" "1" "${rc}"
assert_not_contains "archive bad SDK never invokes archive" "xcodebuild archive" "$(cat "${log}")"

# 7. Positive: Xcode 27.0 / 27.0, 27.2 / 27.2 (with harmless stderr warning), and 28.0 / 28.0.
for case_spec in "27.0:27A266a:27.0" "27.2:27B52:27.2" "28.0:28A100:28.0"; do
  xc_v="${case_spec%%:*}"
  rest="${case_spec#*:}"
  xc_b="${rest%%:*}"
  sdk_v="${rest#*:}"
  log="${WORK_DIR}/log_ok_${xc_v}"
  : > "${log}"
  rc=0
  out="$(STUB_LOG="${log}" \
    STUB_XCODE_VER="Xcode ${xc_v}"$'\n'"Build version ${xc_b}" \
    STUB_XCODE_ERR="note: benign stderr line" \
    STUB_SDK_VER="${sdk_v}" \
    IMP_BUNDLE_IDENTIFIER="org.example.fork" \
    MARKETING_VERSION="0.0.2" \
    CURRENT_PROJECT_VERSION="11" \
    run_archive "${STUB_PATH}" "${WORK_DIR}/out_ok_${xc_v}" --export-only)" || rc=$?
  assert_eq "archive accepts Xcode ${xc_v} / SDK ${sdk_v}" "0" "${rc}"
  log_txt="$(cat "${log}")"
  assert_contains "archive ${xc_v} invokes archive" "xcodebuild archive" "${log_txt}"
  assert_contains "archive ${xc_v} preserves bundle override" "IMP_BUNDLE_IDENTIFIER=org.example.fork" "${log_txt}"
  assert_contains "archive ${xc_v} invokes exportArchive" "xcodebuild -exportArchive" "${log_txt}"
done

# 7b. Post-archive bundled asset + Info.plist gate and OTA release feed fail-closed validation.
log="${WORK_DIR}/log_missing_sqlite"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  STUB_OMIT_DEMO_SQLITE="1" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_missing_sqlite" --export-only)" || rc=$?
assert_eq "archive rejects missing demo.sqlite before exportArchive" "1" "${rc}"
assert_contains "archive missing sqlite diagnostic" "demo.sqlite" "${out}"
assert_not_contains "archive missing sqlite never exports IPA" "xcodebuild -exportArchive" "$(cat "${log}")"

log="${WORK_DIR}/log_truncated_plist"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  STUB_PLIST_MANIFEST_URL="https:" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_truncated_plist" --export-only)" || rc=$?
assert_eq "archive rejects xcconfig //-truncated Info.plist IMPUIBundleManifestURL" "1" "${rc}"
assert_not_contains "archive truncated plist never exports IPA" "xcodebuild -exportArchive" "$(cat "${log}")"

log="${WORK_DIR}/log_ota_http"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  IMP_UI_BUNDLE_MANIFEST_URL="http://impromptu.github.io/impromptu/ota/manifest.json" \
  IMP_UI_BUNDLE_PUBLIC_KEY_HEX="d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_ota_http" --export-only)" || rc=$?
assert_eq "archive rejects cleartext http IMP_UI_BUNDLE_MANIFEST_URL" "1" "${rc}"
assert_not_contains "archive http url never invokes archive" "xcodebuild archive" "$(cat "${log}")"

log="${WORK_DIR}/log_ota_unpinned"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  IMP_UI_BUNDLE_MANIFEST_URL="https://impromptu.github.io/impromptu/ota/ui-bundle-manifest.json" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_ota_unpinned" --export-only)" || rc=$?
assert_eq "archive rejects IMP_UI_BUNDLE_MANIFEST_URL without IMP_UI_BUNDLE_PUBLIC_KEY_HEX" "1" "${rc}"
assert_not_contains "archive unpinned url never invokes archive" "xcodebuild archive" "$(cat "${log}")"

log="${WORK_DIR}/log_ota_badkey"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  IMP_UI_BUNDLE_MANIFEST_URL="https://impromptu.github.io/impromptu/ota/ui-bundle-manifest.json" \
  IMP_UI_BUNDLE_PUBLIC_KEY_HEX="not-hex" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_ota_badkey" --export-only)" || rc=$?
assert_eq "archive rejects malformed IMP_UI_BUNDLE_PUBLIC_KEY_HEX" "1" "${rc}"

log="${WORK_DIR}/log_ota_ok"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  IMP_UI_BUNDLE_MANIFEST_URL="https://example.github.io/impromptu/ota/ui-bundle-manifest.json" \
  IMP_UI_BUNDLE_PUBLIC_KEY_HEX="D75A980182B10AB7D54BFED3C964073A0EE172F3DAA62325AF021A68F707511A" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_ota_ok" --export-only)" || rc=$?
assert_eq "archive accepts pinned https OTA release feed and expands xcconfig URL intact" "0" "${rc}"
log_txt="$(cat "${log}")"
assert_contains "archive passes xcconfig slash-safe OTA manifest URL" \
  'IMP_UI_BUNDLE_MANIFEST_URL=https$(IMP_URL_SCHEME_SEP)/example.github.io/impromptu/ota/ui-bundle-manifest.json' "${log_txt}"
assert_contains "archive normalizes lowercase Ed25519 pubkey hex" \
  'IMP_UI_BUNDLE_PUBLIC_KEY_HEX=d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a' "${log_txt}"
assert_contains "archive pinned OTA proceeds to exportArchive" "xcodebuild -exportArchive" "${log_txt}"

# 7c. Xcode PhaseScriptExecution contract: IMP_SKIP_BUNDLE_SYNC=1 passed as a
# build setting (not only caller env), simulator ARCHS=arm64, and SDKROOT unset
# when invoking cargo / sync_bundle.sh from build_rust_phase.sh.
fake_repo="${WORK_DIR}/fake_repo"
mkdir -p "${fake_repo}/mobile/ios/scripts" "${fake_repo}/mobile/scripts" "${fake_repo}/mobile/rust"
cp "${ARCHIVE_SCRIPT}" "${fake_repo}/mobile/ios/scripts/archive_testflight.sh"
cp "${SELECT_XCODE}" "${fake_repo}/mobile/ios/scripts/select_xcode.sh"
cp "${REPO_ROOT}/mobile/ios/ExportOptions.plist" "${fake_repo}/mobile/ios/ExportOptions.plist"
: > "${fake_repo}/mobile/rust/Cargo.toml"

log="${WORK_DIR}/log_no_bundle"
: > "${log}"
rc=0
out="$(ARCHIVE_SCRIPT="${fake_repo}/mobile/ios/scripts/archive_testflight.sh" \
  STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_no_bundle" --export-only)" || rc=$?
assert_eq "archive without pre-staged bundle exits 0" "0" "${rc}"
assert_not_contains "archive without pre-staged bundle omits IMP_SKIP_BUNDLE_SYNC=1" \
  "IMP_SKIP_BUNDLE_SYNC=1" "$(cat "${log}")"

mkdir -p "${fake_repo}/mobile/bundle/ui-bundle"
printf 'sqlite-fixture\n' > "${fake_repo}/mobile/bundle/demo.sqlite"
printf '{"signature":"signed-fixture"}\n' > "${fake_repo}/mobile/bundle/ui-bundle/ui-bundle-manifest.json"

log="${WORK_DIR}/log_with_bundle"
: > "${log}"
rc=0
out="$(ARCHIVE_SCRIPT="${fake_repo}/mobile/ios/scripts/archive_testflight.sh" \
  STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_with_bundle" --export-only)" || rc=$?
assert_eq "archive with pre-staged bundle exits 0" "0" "${rc}"
archive_line="$(grep '^xcodebuild archive ' "${log}" || true)"
assert_contains "archive passes IMP_SKIP_BUNDLE_SYNC=1 as xcodebuild build setting" \
  " IMP_SKIP_BUNDLE_SYNC=1" "${archive_line}"

sim_cmd_file="${WORK_DIR}/sim_cmd.txt"
python3 - "${IOS_WORKFLOW}" > "${sim_cmd_file}" <<'PY'
import pathlib, sys
lines = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8").splitlines()
out = []
capturing = False
for raw in lines:
    stripped = raw.strip()
    if not capturing and "xcodebuild build" in stripped:
        capturing = True
    if capturing:
        cont = stripped.endswith("\\")
        out.append(stripped[:-1].strip() if cont else stripped)
        if not cont:
            break
print(" ".join(out))
PY
sim_cmd="$(cat "${sim_cmd_file}")"
sim_prefix="${sim_cmd%%xcodebuild build*}"
sim_args="${sim_cmd#*xcodebuild build}"
assert_not_contains "ios.yml does not pass IMP_SKIP_BUNDLE_SYNC as env prefix" \
  "IMP_SKIP_BUNDLE_SYNC" "${sim_prefix}"
assert_contains "ios.yml simulator build passes IMP_SKIP_BUNDLE_SYNC=1 build setting" \
  " IMP_SKIP_BUNDLE_SYNC=1 " " ${sim_args} "
assert_contains "ios.yml simulator build pins ARCHS=arm64" \
  " ARCHS=arm64 " " ${sim_args} "

RUST_STUB_BIN="${WORK_DIR}/rust_stub_bin"
mkdir -p "${RUST_STUB_BIN}" "${WORK_DIR}/empty_home"
cat > "${RUST_STUB_BIN}/rustup" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == "target" && "${2:-}" == "list" ]]; then
  printf 'aarch64-apple-ios-sim\n'
  exit 0
fi
printf 'rustup %s\n' "$*" >> "${STUB_RUST_LOG}"
EOF
cat > "${RUST_STUB_BIN}/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'cargo SDKROOT_SET=%s DEPLOY=%s ARGS=%s\n' \
  "${SDKROOT+yes}" "${IPHONEOS_DEPLOYMENT_TARGET:-}" "$*" >> "${STUB_RUST_LOG}"
target=""
target_dir=""
profile="debug"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --target) target="$2"; shift 2 ;;
    --target-dir) target_dir="$2"; shift 2 ;;
    --release) profile="release"; shift ;;
    *) shift ;;
  esac
done
mkdir -p "${target_dir}/${target}/${profile}"
printf 'fake-staticlib\n' > "${target_dir}/${target}/${profile}/libimpromptu_mobile.a"
EOF
cat > "${fake_repo}/mobile/scripts/sync_bundle.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'sync_bundle SDKROOT_SET=%s\n' "${SDKROOT+yes}" >> "${STUB_RUST_LOG}"
EOF
chmod 0755 "${RUST_STUB_BIN}/rustup" "${RUST_STUB_BIN}/cargo" "${fake_repo}/mobile/scripts/sync_bundle.sh"
# Keep /opt/homebrew/bin and /usr/local/bin trailing so build_rust_phase.sh does
# not prepend them ahead of RUST_STUB_BIN on macOS or Linux.
RUST_STUB_PATH="${RUST_STUB_BIN}:${NO_XCODE_BIN}:/opt/homebrew/bin:/usr/local/bin"

rust_log="${WORK_DIR}/rust_skip.log"
: > "${rust_log}"
rc=0
out="$(env -u CARGO_TARGET_DIR \
  HOME="${WORK_DIR}/empty_home" \
  PATH="${RUST_STUB_PATH}" \
  STUB_RUST_LOG="${rust_log}" \
  SDKROOT="/fake/iPhoneSimulator27.2.sdk" \
  PLATFORM_NAME="iphonesimulator" \
  ARCHS="arm64" \
  CONFIGURATION="Debug" \
  IMP_SKIP_BUNDLE_SYNC="1" \
  bash "${BUILD_RUST_SCRIPT}" --root "${fake_repo}" --out "${WORK_DIR}/rust_out" 2>&1)" || rc=$?
assert_eq "build_rust_phase arm64 sim exits 0" "0" "${rc}"
rust_log_txt="$(cat "${rust_log}")"
assert_contains "build_rust_phase unsets SDKROOT and keeps deployment target for cargo" \
  "cargo SDKROOT_SET= DEPLOY=17.5 " "${rust_log_txt}"
assert_contains "build_rust_phase builds aarch64-apple-ios-sim" \
  "--target aarch64-apple-ios-sim" "${rust_log_txt}"
assert_not_contains "build_rust_phase skips x86_64-apple-ios when ARCHS=arm64" \
  "x86_64-apple-ios" "${rust_log_txt}"
assert_not_contains "build_rust_phase skips sync_bundle when IMP_SKIP_BUNDLE_SYNC=1" \
  "sync_bundle " "${rust_log_txt}"
if [[ -s "${WORK_DIR}/rust_out/libimpromptu_mobile.a" ]]; then
  pass "build_rust_phase stages libimpromptu_mobile.a"
else
  fail "build_rust_phase stages libimpromptu_mobile.a" "missing output archive"
fi

rust_log_sync="${WORK_DIR}/rust_sync.log"
: > "${rust_log_sync}"
rc=0
out="$(env -u CARGO_TARGET_DIR -u IMP_SKIP_BUNDLE_SYNC \
  HOME="${WORK_DIR}/empty_home" \
  PATH="${RUST_STUB_PATH}" \
  STUB_RUST_LOG="${rust_log_sync}" \
  SDKROOT="/fake/iPhoneOS27.2.sdk" \
  PLATFORM_NAME="iphoneos" \
  ARCHS="arm64" \
  CONFIGURATION="Release" \
  IMP_SKIP_RUST_BUILD="1" \
  bash "${BUILD_RUST_SCRIPT}" --root "${fake_repo}" --out "${WORK_DIR}/rust_out_sync" 2>&1)" || rc=$?
assert_eq "build_rust_phase sync fallback exits 0" "0" "${rc}"
assert_eq "build_rust_phase unsets SDKROOT for sync_bundle fallback" \
  "sync_bundle SDKROOT_SET=" "$(cat "${rust_log_sync}")"

echo "=== [ios_toolchain_test] select_xcode.sh ==="

if [[ ! -f "${SELECT_XCODE}" ]]; then
  fail "select_xcode.sh exists" "missing ${SELECT_XCODE}"
else
  # 8. Exact GitHub Actions xcode-27-arm64 layout (27.3 & 27.3.0 symlink to RC!).
  apps="${WORK_DIR}/apps_gha"
  mkdir -p "${apps}"
  make_xcode_app "${apps}" "Xcode_27.app" $'Xcode 27.0\nBuild version 27A266a' "27.0" "GM"
  make_xcode_app "${apps}" "Xcode_27.1.app" $'Xcode 27.1\nBuild version 27A9275' "27.1" "GM"
  make_xcode_app "${apps}" "Xcode_27.2.app" $'Xcode 27.2\nBuild version 27B52' "27.2" "GM"
  make_xcode_app "${apps}" "Xcode_27.3_Release_Candidate.app" $'Xcode 27.3\nBuild version 27C47' "27.3" "GM"
  ln -s "${apps}/Xcode_27.app" "${apps}/Xcode_27.0.app"
  ln -s "${apps}/Xcode_27.app" "${apps}/Xcode_27.0.0.app"
  ln -s "${apps}/Xcode_27.1.app" "${apps}/Xcode_27.1.0.app"
  ln -s "${apps}/Xcode_27.1.app" "${apps}/Xcode.app"
  ln -s "${apps}/Xcode_27.2.app" "${apps}/Xcode_27.2.0.app"
  ln -s "${apps}/Xcode_27.3_Release_Candidate.app" "${apps}/Xcode_27.3.app"
  ln -s "${apps}/Xcode_27.3_Release_Candidate.app" "${apps}/Xcode_27.3.0.app"
  # Also include a dangling symlink and an incomplete bundle without Contents/Developer.
  ln -s "${apps}/Xcode_27.9_missing.app" "${apps}/Xcode_27.9.app"
  mkdir -p "${apps}/Xcode_27.8.app"

  gh_env="${WORK_DIR}/gh_env_gha"
  log="${WORK_DIR}/log_gha"
  : > "${gh_env}"
  : > "${log}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" STUB_LOG="${log}" \
    STUB_CURRENT_DEV_DIR="${apps}/Xcode_27.1.app/Contents/Developer" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --xcode-select --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode GHA layout exits 0" "0" "${rc}"
  assert_eq "select_xcode skips symlinked 27.3 RC and picks 27.2" \
    "DEVELOPER_DIR=${apps}/Xcode_27.2.app/Contents/Developer" "$(cat "${gh_env}")"
  assert_contains "select_xcode switches xcode-select to 27.2" \
    "xcode-select -s ${apps}/Xcode_27.2.app/Contents/Developer" "$(cat "${log}")"
  assert_contains "select_xcode prints verified SDK 27.2" "27.2" "${out}"

  # 9. Version sorting: 27.10 > 27.2.1 > 27.2, and symlinked beta + beta-licensed bundle skipped.
  apps="${WORK_DIR}/apps_sort"
  mkdir -p "${apps}"
  make_xcode_app "${apps}" "Xcode_26.6.app" $'Xcode 26.6\nBuild version 17F113' "26.5" "GM"
  make_xcode_app "${apps}" "Xcode_27.2.app" $'Xcode 27.2\nBuild version 27B52' "27.2" "GM"
  make_xcode_app "${apps}" "Xcode_27.2.1.app" $'Xcode 27.2.1\nBuild version 27B60' "27.2" "GM"
  make_xcode_app "${apps}" "Xcode_27.10.app" $'Xcode 27.10\nBuild version 27J10' "27.10" "GM"
  make_xcode_app "${apps}" "Xcode_27.11_beta_2.app" $'Xcode 27.11\nBuild version 27K1a' "27.11" "Beta"
  ln -s "${apps}/Xcode_27.11_beta_2.app" "${apps}/Xcode_27.11.app"
  make_xcode_app "${apps}" "Xcode_27.12.app" $'Xcode 27.12\nBuild version 27L1a' "27.12" "Beta"

  gh_env="${WORK_DIR}/gh_env_sort"
  : > "${gh_env}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode sort layout exits 0" "0" "${rc}"
  assert_eq "select_xcode picks 27.10 over 27.2.1, symlinked beta, and Beta license" \
    "DEVELOPER_DIR=${apps}/Xcode_27.10.app/Contents/Developer" "$(cat "${gh_env}")"

  # 10. Future major Xcode 28.0 is selected over 27.2; idempotent xcode-select skips sudo.
  make_xcode_app "${apps}" "Xcode_28.0.app" $'Xcode 28.0\nBuild version 28A100' "28.0" "GM"
  gh_env="${WORK_DIR}/gh_env_28"
  log="${WORK_DIR}/log_28"
  : > "${gh_env}"
  : > "${log}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" STUB_LOG="${log}" \
    STUB_CURRENT_DEV_DIR="${apps}/Xcode_28.0.app/Contents/Developer" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --xcode-select --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode picks 28.0 exits 0" "0" "${rc}"
  assert_eq "select_xcode picks 28.0 over 27.10" \
    "DEVELOPER_DIR=${apps}/Xcode_28.0.app/Contents/Developer" "$(cat "${gh_env}")"
  assert_not_contains "select_xcode skips sudo when already selected" "sudo " "$(cat "${log}")"

  # 11. Prerelease fallback when no stable 27+ exists: prefers RC over beta, newer RC over older.
  apps="${WORK_DIR}/apps_pre"
  mkdir -p "${apps}"
  make_xcode_app "${apps}" "Xcode_26.6.app" $'Xcode 26.6\nBuild version 17F113' "26.5" "GM"
  make_xcode_app "${apps}" "Xcode_27.0_beta_2.app" $'Xcode 27.0\nBuild version 27A1b' "27.0" "Beta"
  make_xcode_app "${apps}" "Xcode_27.1_beta.app" $'Xcode 27.1\nBuild version 27B1a' "27.1" "Beta"
  make_xcode_app "${apps}" "Xcode_27.0_Release_Candidate.app" $'Xcode 27.0\nBuild version 27A10' "27.0" "GM"
  make_xcode_app "${apps}" "Xcode_27.0_Release_Candidate_2.app" $'Xcode 27.0\nBuild version 27A11' "27.0" "GM"

  gh_env="${WORK_DIR}/gh_env_pre"
  : > "${gh_env}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode prerelease fallback exits 0" "0" "${rc}"
  assert_eq "select_xcode prefers RC 2 over RC 1 and beta" \
    "DEVELOPER_DIR=${apps}/Xcode_27.0_Release_Candidate_2.app/Contents/Developer" "$(cat "${gh_env}")"
  assert_contains "select_xcode warns on prerelease fallback" "warning:" "${out}"

  # 12. Unversioned local /Applications/Xcode.app (27.2) beats Xcode_27.3_beta.app.
  apps="${WORK_DIR}/apps_local"
  mkdir -p "${apps}"
  make_xcode_app "${apps}" "Xcode.app" $'Xcode 27.2\nBuild version 27B52' "27.2" "GM"
  make_xcode_app "${apps}" "Xcode_27.3_beta.app" $'Xcode 27.3\nBuild version 27C1a' "27.3" "Beta"
  gh_env="${WORK_DIR}/gh_env_local"
  : > "${gh_env}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode local Xcode.app exits 0" "0" "${rc}"
  assert_eq "select_xcode prefers stable Xcode.app over beta" \
    "DEVELOPER_DIR=${apps}/Xcode.app/Contents/Developer" "$(cat "${gh_env}")"

  # 13. macOS 26-only layout fails fast, prints active Xcode + SDK, leaves GITHUB_ENV empty.
  apps="${WORK_DIR}/apps_26"
  mkdir -p "${apps}"
  make_xcode_app "${apps}" "Xcode_26.6.app" $'Xcode 26.6\nBuild version 17F113' "26.5" "GM"
  ln -s "${apps}/Xcode_26.6.app" "${apps}/Xcode.app"
  gh_env="${WORK_DIR}/gh_env_26"
  log="${WORK_DIR}/log_26"
  : > "${gh_env}"
  : > "${log}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" STUB_LOG="${log}" \
    STUB_XCODE_VER=$'Xcode 26.6\nBuild version 17F113' STUB_SDK_VER="26.5" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --xcode-select --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode rejects 26-only runner" "1" "${rc}"
  assert_contains "select_xcode 26-only prints Xcode 26.6" "Xcode 26.6" "${out}"
  assert_contains "select_xcode 26-only prints SDK 26.5" "26.5" "${out}"
  assert_contains "select_xcode 26-only lists installed bundle" "Xcode_26.6.app" "${out}"
  assert_eq "select_xcode 26-only leaves GITHUB_ENV empty" "" "$(cat "${gh_env}")"
  assert_not_contains "select_xcode 26-only never calls xcode-select -s" "xcode-select -s" "$(cat "${log}")"

  # 14. Candidate named Xcode_27.0.app with iOS 26.5 SDK fails before xcode-select / GITHUB_ENV.
  apps="${WORK_DIR}/apps_stale_sdk"
  mkdir -p "${apps}"
  make_xcode_app "${apps}" "Xcode_27.0.app" $'Xcode 27.0\nBuild version 27A1' "26.5" "GM"
  gh_env="${WORK_DIR}/gh_env_stale"
  log="${WORK_DIR}/log_stale"
  : > "${gh_env}"
  : > "${log}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" STUB_LOG="${log}" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --xcode-select --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode rejects Xcode 27.0 with SDK 26.5" "1" "${rc}"
  assert_contains "select_xcode stale SDK prints Xcode 27.0" "Xcode 27.0" "${out}"
  assert_contains "select_xcode stale SDK prints SDK 26.5" "26.5" "${out}"
  assert_eq "select_xcode stale SDK leaves GITHUB_ENV empty" "" "$(cat "${gh_env}")"
  assert_not_contains "select_xcode stale SDK never calls xcode-select -s" "xcode-select -s" "$(cat "${log}")"

  # 15. Beta-only fallback sorts beta_10 above beta_2; conflicting flags fail with exit 2.
  apps="${WORK_DIR}/apps_beta"
  mkdir -p "${apps}"
  make_xcode_app "${apps}" "Xcode_27.0_beta_2.app" $'Xcode 27.0\nBuild version 27A1b' "27.0" "Beta"
  make_xcode_app "${apps}" "Xcode_27.0_beta_10.app" $'Xcode 27.0\nBuild version 27A9b' "27.0" "Beta"
  gh_env="${WORK_DIR}/gh_env_beta"
  : > "${gh_env}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode beta-only fallback exits 0" "0" "${rc}"
  assert_eq "select_xcode sorts beta_10 above beta_2" \
    "DEVELOPER_DIR=${apps}/Xcode_27.0_beta_10.app/Contents/Developer" "$(cat "${gh_env}")"
  assert_contains "select_xcode warns on beta fallback" "warning:" "${out}"

  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" \
    bash "${SELECT_XCODE}" --check-only --xcode-select 2>&1)" || rc=$?
  assert_eq "select_xcode rejects --check-only with --xcode-select" "2" "${rc}"
fi

echo "=== [ios_toolchain_test] macOS Bash 3.2 compatibility ==="

bash32_report="${WORK_DIR}/bash32_report.txt"
python3 - "${REPO_ROOT}" > "${bash32_report}" <<'PY'
import pathlib, re, sys

root = pathlib.Path(sys.argv[1])
dirs = [
    root / "mobile" / "scripts",
    root / "mobile" / "ios" / "scripts",
    root / "mobile" / "tests",
]
heredoc_re = re.compile(r"<<-?\s*(['\"]?)([A-Za-z_][A-Za-z0-9_]*)\1")
bash4_re = re.compile(
    r"(\$\{[A-Za-z_][A-Za-z0-9_]*[,\^]{1,2}\}"
    r"|\$\{[A-Za-z_][A-Za-z0-9_]*/[^}]*\\/"
    r"|\b(?:declare|local)\s+-[A-Za-z]*[Ang]\b"
    r"|\b(?:mapfile|readarray)\b"
    r"|\|&|&>>|\[\[\s+-v\s+)"
)
guard_re = re.compile(r"\|\|\s*(?:exit|return|rc=|true|die|fail)\b")
findings = []

for d in dirs:
    for path in sorted(d.glob("*.sh")):
        rel = path.relative_to(root).as_posix()
        lines = path.read_text(encoding="utf-8").splitlines()
        in_heredoc = None
        pending_cmdsub = False
        pending_start = 0
        in_prod = d.name != "tests"
        in_multiline_subshell = False
        subshell_start = 0
        for idx, raw in enumerate(lines, 1):
            if in_heredoc is not None:
                if raw.strip() == in_heredoc:
                    in_heredoc = None
                continue
            stripped = raw.strip()
            if not stripped or stripped.startswith("#"):
                continue
            # Detect heredocs (excluding <<< here-strings) inside $(...) command
            # substitutions, including backslash-continued invocations. Bash 3.2
            # scans $(...) without recognizing heredocs, so quotes/apostrophes
            # inside the heredoc body trigger parse errors.
            no_herestr = stripped.replace("<<<", "")
            hm = heredoc_re.search(no_herestr)
            if hm:
                prefix = no_herestr[: hm.start()]
                if pending_cmdsub or "$(" in prefix and prefix.count("(") > prefix.count(")"):
                    findings.append(
                        f"{rel}:{pending_start or idx}: heredoc inside $(...) breaks Bash 3.2"
                    )
                in_heredoc = hm.group(2)
                pending_cmdsub = False
                pending_start = 0
                continue
            if stripped.endswith("\\"):
                if not pending_cmdsub and "$(" in stripped and stripped.count("(") > stripped.count(")"):
                    pending_cmdsub = True
                    pending_start = idx
            else:
                pending_cmdsub = False
                pending_start = 0
            if bash4_re.search(stripped):
                findings.append(f"{rel}:{idx}: Bash 4+ construct incompatible with Bash 3.2")
            # Bash 3.2 `set -e` does not exit on failed subshell compound commands.
            if in_prod:
                if stripped == "(":
                    in_multiline_subshell = True
                    subshell_start = idx
                elif in_multiline_subshell and stripped.startswith(")"):
                    if not guard_re.search(stripped):
                        findings.append(
                            f"{rel}:{subshell_start}: unguarded subshell (add '|| exit $?')"
                        )
                    in_multiline_subshell = False
                elif stripped.startswith("(") and not stripped.startswith("((") and stripped.endswith(")"):
                    if not guard_re.search(stripped):
                        findings.append(f"{rel}:{idx}: unguarded subshell (add '|| exit $?')")

for item in findings:
    print(item)
PY
assert_eq "mobile shell scripts avoid Bash 3.2 heredoc-in-\$(...), Bash 4+, and unguarded subshells" \
  "" "$(cat "${bash32_report}")"

# Verify sync_web_phase.sh propagates a non-zero sync_bundle.sh exit code (e.g. parse/sign error).
fail_repo="${WORK_DIR}/fail_sync_repo"
mkdir -p "${fail_repo}/mobile/scripts" "${fail_repo}/mobile/www"
printf '<!doctype html>\n' > "${fail_repo}/mobile/www/index.html"
cat > "${fail_repo}/mobile/scripts/sync_web.sh" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
cat > "${fail_repo}/mobile/scripts/sync_bundle.sh" <<'EOF'
#!/usr/bin/env bash
echo "simulated sync_bundle failure" >&2
exit 2
EOF
chmod 0755 "${fail_repo}/mobile/scripts/sync_web.sh" "${fail_repo}/mobile/scripts/sync_bundle.sh"
rc=0
out="$(IMP_SYNC_DEMO_STORE=1 bash "${SYNC_WEB_PHASE_SCRIPT}" --sync-only --root "${fail_repo}" 2>&1)" || rc=$?
assert_eq "sync_web_phase propagates sync_bundle.sh exit code 2" "2" "${rc}"
assert_not_contains "sync_web_phase does not report Verified after sync_bundle failure" \
  "[ios-sync] Verified" "${out}"

# 15b. Live Activity WidgetKit extension, Info.plist, pbxproj, and archive signing gates.
echo "=== [ios_toolchain_test] Live Activity WidgetKit target & signing gates ==="

live_act_check_file="${WORK_DIR}/live_act_check.txt"
python3 - "${REPO_ROOT}" > "${live_act_check_file}" <<'PY'
import pathlib, plistlib, re, sys

root = pathlib.Path(sys.argv[1])
ios = root / "mobile" / "ios"

app_plist = plistlib.loads((ios / "Info.plist").read_bytes())
assert app_plist.get("NSSupportsLiveActivities") is True, "host Info.plist missing NSSupportsLiveActivities=true"

ext_plist = plistlib.loads((ios / "LiveActivity" / "Info.plist").read_bytes())
assert ext_plist.get("CFBundleIdentifier") == "$(PRODUCT_BUNDLE_IDENTIFIER)"
assert ext_plist.get("CFBundlePackageType") == "$(PRODUCT_BUNDLE_PACKAGE_TYPE)"
assert ext_plist.get("CFBundleShortVersionString") == "$(MARKETING_VERSION)"
assert ext_plist.get("CFBundleVersion") == "$(CURRENT_PROJECT_VERSION)"
assert ext_plist.get("NSExtension") == {"NSExtensionPointIdentifier": "com.apple.widgetkit-extension"}

ext_ent = plistlib.loads((ios / "LiveActivity" / "ImpromptuLiveActivity.entitlements").read_bytes())
assert isinstance(ext_ent, dict)

# Parse and validate every structural reference in project.pbxproj.
pbx = (ios / "Impromptu.xcodeproj" / "project.pbxproj").read_text(encoding="utf-8")
assert pbx.count("{") == pbx.count("}"), "unbalanced braces in project.pbxproj"
assert pbx.count("(") == pbx.count(")"), "unbalanced parens in project.pbxproj"

defined_ids = re.findall(r"^\s{4}([A-F0-9]{24})\b(?:\s*/\*.*?\*/)?\s*=\s*\{", pbx, flags=re.M)
assert len(defined_ids) == len(set(defined_ids)), "duplicate PBX object UUID"
defined_set = set(defined_ids)
for ref_id in re.findall(r"\b([A-F0-9]{24})\b", pbx):
    assert ref_id in defined_set, f"dangling PBX UUID reference: {ref_id}"

for must_have in (
    'name = ImpromptuLiveActivityExtension;',
    'productType = "com.apple.product-type.app-extension";',
    'PRODUCT_BUNDLE_IDENTIFIER = "$(IMP_BUNDLE_IDENTIFIER).LiveActivity";',
    'INFOPLIST_FILE = LiveActivity/Info.plist;',
    'CODE_SIGN_ENTITLEMENTS = LiveActivity/ImpromptuLiveActivity.entitlements;',
    'APPLICATION_EXTENSION_API_ONLY = YES;',
    'dstSubfolderSpec = 13;',
    'LiveActivityModels.swift',
    'LiveActivityBridge.swift',
    'LiveActivityManager.swift',
    'ImpromptuLiveActivityBundle.swift',
    'ImpromptuLiveActivityViews.swift',
):
    assert must_have in pbx, f"project.pbxproj missing: {must_have}"

for rel in (
    "Sources/ImpromptuIOSCore/LiveActivityModels.swift",
    "Sources/ImpromptuIOSCore/LiveActivityBridge.swift",
    "App/LiveActivityManager.swift",
    "LiveActivity/ImpromptuLiveActivityBundle.swift",
    "LiveActivity/ImpromptuLiveActivityViews.swift",
    "LiveActivity/Info.plist",
    "LiveActivity/ImpromptuLiveActivity.entitlements",
    "Tests/ImpromptuIOSCoreTests/LiveActivityTests.swift",
):
    p = ios / rel
    assert p.is_file() and p.stat().st_size > 0, f"missing or empty {rel}"

wf = (root / ".github" / "workflows" / "ios.yml").read_text(encoding="utf-8")
assert "mobile/ios/LiveActivity/Info.plist" in wf, "ios.yml missing plutil lint for LiveActivity/Info.plist"
assert "PlugIns/ImpromptuLiveActivityExtension.appex" in wf, "ios.yml missing embedded appex assertion"
print("ok")
PY
assert_eq "Live Activity plists, entitlements, pbxproj UUIDs, and ios.yml pass structural audit" \
  "ok" "$(cat "${live_act_check_file}")"

# Negative & positive archive_testflight.sh checks for embedded Live Activity extension.
log="${WORK_DIR}/log_la_missing"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  STUB_OMIT_LIVE_ACTIVITY_APPEX=1 \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_la_missing" --export-only)" || rc=$?
assert_eq "archive rejects missing ImpromptuLiveActivityExtension.appex" "1" "${rc}"
assert_contains "archive reports missing Live Activity appex" "ImpromptuLiveActivityExtension.appex" "${out}"
assert_not_contains "archive halts before exportArchive when appex missing" "xcodebuild -exportArchive" "$(cat "${log}")"

rc=0
out="$(STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  STUB_OMIT_SUPPORTS_LIVE_ACTIVITIES=1 \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_la_no_key" --export-only)" || rc=$?
assert_eq "archive rejects missing NSSupportsLiveActivities=true" "1" "${rc}"
assert_contains "archive reports missing NSSupportsLiveActivities" "NSSupportsLiveActivities" "${out}"

rc=0
out="$(STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  STUB_EXT_BUNDLE_ID="is.suo.wrong.LiveActivity" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_la_bad_bid" --export-only)" || rc=$?
assert_eq "archive rejects mismatched Live Activity CFBundleIdentifier" "1" "${rc}"
assert_contains "archive reports extension CFBundleIdentifier mismatch" "CFBundleIdentifier mismatch" "${out}"

rc=0
out="$(STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  STUB_EXT_SHORT_VER="9.9.9" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_la_bad_ver" --export-only)" || rc=$?
assert_eq "archive rejects mismatched Live Activity CFBundleShortVersionString" "1" "${rc}"
assert_contains "archive reports extension version mismatch" "CFBundleShortVersionString" "${out}"

rc=0
out="$(IMP_BUNDLE_IDENTIFIER="com.example.impromptu" MARKETING_VERSION="1.2.3" CURRENT_PROJECT_VERSION="42" \
  STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_la_custom_bid" --export-only)" || rc=$?
assert_eq "archive accepts custom IMP_BUNDLE_IDENTIFIER with matching .LiveActivity extension" "0" "${rc}"

if command -v openssl >/dev/null 2>&1; then
  ec_key="${WORK_DIR}/bootstrap_ec.p8"
  openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:prime256v1 -out "${ec_key}" >/dev/null 2>&1
  chmod 0600 "${ec_key}"
  rc=0
  out="$(bash "${REPO_ROOT}/mobile/ios/scripts/bootstrap_testflight.sh" \
    --team A1B2C3D4E5 \
    --key-id ABC1234567 \
    --issuer-id 00000000-0000-0000-0000-000000000000 \
    --key-path "${ec_key}" \
    --bundle-id is.suo.impromptu \
    --dry-run 2>&1)" || rc=$?
  assert_eq "bootstrap_testflight.sh --dry-run exits 0" "0" "${rc}"
  assert_contains "bootstrap_testflight.sh plans Live Activity child Bundle ID" \
    "is.suo.impromptu.LiveActivity" "${out}"
fi

# 15b. End-to-end host wiring contract for live_activity.v1, LiveActivityManager, and deep links.
live_act_wiring_file="${WORK_DIR}/live_activity_wiring.txt"
python3 - "${REPO_ROOT}" > "${live_act_wiring_file}" <<'PY'
import pathlib, re, sys

root = pathlib.Path(sys.argv[1])
constants = (root / "mobile/ios/Sources/ImpromptuIOSCore/Constants.swift").read_text(encoding="utf-8")
for list_name in ("impHostCapabilities", "impHostDemoCapabilities"):
    m = re.search(rf"{list_name}:\s*\[String\]\s*=\s*\[([\s\S]*?)\]", constants)
    assert m and '"live_activity.v1"' in m.group(1), f"{list_name} missing live_activity.v1"

bridge = (root / "mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift").read_text(encoding="utf-8")
for needle in (
    "case liveActivity(LiveActivityBridgeRequest)",
    "LiveActivityBridgeContract.decodeRequest(",
    "LiveActivityBridgeContract.makeHostPropertySnippet(",
    "forwardChromeSummary",
    "sid === 'default'",
    "call('liveActivity.sync'",
    "applyNeedsYouInboxRoute",
):
    assert needle in bridge, f"BridgeEnvelope.swift missing {needle}"

root_vc = (root / "mobile/ios/App/RootViewController.swift").read_text(encoding="utf-8")
for needle in (
    "liveActivityManager.reconcileOnLaunch()",
    "liveActivityManager.beginBackgroundFlush",
    "endForDisconnect(instanceId:",
    "IncomingImpromptuURL.classify(",
    "liveActivityManager.resolveDeepLink(url)",
    "LiveActivityDeepLinkRouter.resolve(",
    "makeDemoPreviewSheet(",
):
    assert needle in root_vc, f"RootViewController.swift missing {needle}"
assert "routeOpenDeepLink(" not in root_vc, "impromptu://open must fail closed without routeOpenDeepLink fallback"

inst_mgr = (root / "mobile/ios/App/InstanceViewManager.swift").read_text(encoding="utf-8")
for needle in (
    "case let .liveActivity(liveRequest):",
    "handleBridgeRequest(",
    "endForDisconnect(instanceId:",
    "isDemoContext: false",
    ".ssoRequired",
):
    assert needle in inst_mgr, f"InstanceViewManager.swift missing {needle}"

demo_srv = (root / "mobile/ios/App/EmbeddedDemoServer.swift").read_text(encoding="utf-8")
for needle in (
    "case let .liveActivity(liveRequest):",
    "startDemoSimulation(",
    "liveActivityManager.handleDemoExit()",
    "isDemoContext: true",
    "deliverDeepLink(",
):
    assert needle in demo_srv, f"EmbeddedDemoServer.swift missing {needle}"
assert demo_srv.index("let active = session\n        session = nil") < demo_srv.index(
    "await liveActivityManager.handleDemoExit()"
), "EmbeddedDemoServer.close() must tear down WebView and detach session before awaiting handleDemoExit()"

app_del = (root / "mobile/ios/App/AppDelegate.swift").read_text(encoding="utf-8")
for needle in (
    "open url: URL",
    "openURLContexts",
    "routeIncomingURL(",
    "sceneDidEnterBackground",
    "sceneDidBecomeActive",
):
    assert needle in app_del, f"AppDelegate.swift missing {needle}"

print("ok")
PY
assert_eq "Live Activity host wiring connects Constants, BridgeEnvelope, App controllers, and deep links" \
  "ok" "$(cat "${live_act_wiring_file}")"

# 16. Ensure archive_testflight.sh and select_xcode.sh left no stray temp directories behind.
stray="$(ls -d "${WORK_DIR}"/impromptu-asc.* "${WORK_DIR}"/impromptu-xcode.* 2>/dev/null || true)"
assert_eq "scripts leave no stray temp directories" "" "${stray}"

echo "=== [ios_toolchain_test] ${PASS_COUNT} passed, ${FAIL_COUNT} failed ==="
if (( FAIL_COUNT > 0 )); then
  exit 1
fi
