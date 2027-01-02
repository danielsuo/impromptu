#!/usr/bin/env bash
# Hermetic tests for clients/mobile/ios/scripts/select_xcode.sh and the Xcode 27+ /
# iOS 27+ SDK gate in clients/mobile/ios/scripts/archive_testflight.sh.
#
# Compatible with stock macOS Bash 3.2+ and Linux Bash. Never modifies the host
# Xcode selection, real GITHUB_ENV, or workspace files.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
SELECT_XCODE="${REPO_ROOT}/clients/mobile/ios/scripts/select_xcode.sh"
ARCHIVE_SCRIPT="${REPO_ROOT}/clients/mobile/ios/scripts/archive_testflight.sh"
BUILD_RUST_SCRIPT="${REPO_ROOT}/clients/mobile/ios/scripts/build_rust_phase.sh"
SYNC_WEB_PHASE_SCRIPT="${REPO_ROOT}/clients/mobile/ios/scripts/sync_web_phase.sh"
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
unset DEVELOPER_DIR GITHUB_ENV GITHUB_OUTPUT GITHUB_ACTIONS CI
unset DEVELOPMENT_TEAM ASC_API_KEY_ID ASC_API_ISSUER_ID
unset ASC_API_KEY_PATH ASC_API_KEY_P8 ASC_API_KEY_P8_BASE64
unset IMP_BUNDLE_IDENTIFIER IMP_APP_GROUP_IDENTIFIER IMP_PUSH_RELAY_URL MARKETING_VERSION CURRENT_PROJECT_VERSION OUTPUT_DIR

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
for tool in bash python3 grep sed head tail tr cut sort mktemp mkdir rm cp chmod cat dirname basename env id ls readlink tee; do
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
  app_group_id=""
  push_relay_url="https://push.impromptu.suo.is"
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
    elif [[ "${arg}" == IMP_APP_GROUP_IDENTIFIER=* ]]; then
      app_group_id="${arg#IMP_APP_GROUP_IDENTIFIER=}"
    elif [[ "${arg}" == IMP_PUSH_RELAY_URL=* ]]; then
      raw="${arg#IMP_PUSH_RELAY_URL=}"
      raw="${raw%%//*}"
      sep_tok='$(IMP_URL_SCHEME_SEP)'
      while [[ "${raw}" == *"${sep_tok}"* ]]; do
        raw="${raw%%"${sep_tok}"*}:/${raw#*"${sep_tok}"}"
      done
      push_relay_url="${raw}"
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
    if [[ "${STUB_OMIT_UI_BUNDLE_MANIFEST:-0}" != "1" ]]; then
      printf '{}' > "${app_dir}/ui-bundle/ui-bundle-manifest.json"
    fi
    printf '<!doctype html>' > "${app_dir}/www/index.html"
    live_act_xml=""
    if [[ "${STUB_OMIT_SUPPORTS_LIVE_ACTIVITIES:-0}" != "1" ]]; then
      live_act_xml=$'  <key>NSSupportsLiveActivities</key>\n  <true/>'
    fi
    eff_app_group="${app_group_id:-group.${bundle_id}}"
    bg_modes_xml=""
    if [[ "${STUB_OMIT_BG_MODES:-0}" != "1" ]]; then
      bg_modes_xml=$'  <key>UIBackgroundModes</key>\n  <array>\n    <string>remote-notification</string>\n    <string>fetch</string>\n    <string>processing</string>\n  </array>'
    fi
    cat > "${app_dir}/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>BGTaskSchedulerPermittedIdentifiers</key>
  <array>
    <string>${bundle_id}.refresh</string>
    <string>${bundle_id}.bundle-stage</string>
  </array>
  <key>CFBundleIdentifier</key>
  <string>${bundle_id}</string>
  <key>CFBundleShortVersionString</key>
  <string>${short_ver}</string>
  <key>CFBundleVersion</key>
  <string>${build_ver}</string>
  <key>IMPAppGroupIdentifier</key>
  <string>${eff_app_group}</string>
  <key>IMPPushRelayURL</key>
  <string>${STUB_PLIST_PUSH_RELAY_URL:-${push_relay_url}}</string>
  <key>IMPUIBundleManifestURL</key>
  <string>${STUB_PLIST_MANIFEST_URL:-${ota_url}}</string>
  <key>IMPUIBundlePublicKeyHex</key>
  <string>${ota_pub}</string>
${live_act_xml}
${bg_modes_xml}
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
    if [[ "${STUB_OMIT_NSE_APPEX:-0}" != "1" ]]; then
      nse_dir="${app_dir}/PlugIns/ImpromptuNotificationService.appex"
      mkdir -p "${nse_dir}"
      printf '<plist version="1.0"><dict/></plist>' > "${nse_dir}/PrivacyInfo.xcprivacy"
      nse_bid="${STUB_NSE_BUNDLE_ID:-${bundle_id}.NotificationService}"
      nse_short="${STUB_NSE_SHORT_VER:-${short_ver}}"
      nse_build="${STUB_NSE_BUILD_VER:-${build_ver}}"
      nse_group="${STUB_NSE_APP_GROUP:-${eff_app_group}}"
      cat > "${nse_dir}/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>${nse_bid}</string>
  <key>CFBundleShortVersionString</key>
  <string>${nse_short}</string>
  <key>CFBundleVersion</key>
  <string>${nse_build}</string>
  <key>IMPAppGroupIdentifier</key>
  <string>${nse_group}</string>
  <key>NSExtension</key>
  <dict>
    <key>NSExtensionPointIdentifier</key>
    <string>com.apple.usernotifications.service</string>
    <key>NSExtensionPrincipalClass</key>
    <string>ImpromptuNotificationService.NotificationService</string>
  </dict>
</dict>
</plist>
PLIST
    fi
    if [[ "${STUB_OMIT_SHARE_APPEX:-0}" != "1" ]]; then
      share_dir="${app_dir}/PlugIns/ImpromptuShare.appex"
      mkdir -p "${share_dir}"
      printf '<plist version="1.0"><dict/></plist>' > "${share_dir}/PrivacyInfo.xcprivacy"
      share_bid="${STUB_SHARE_BUNDLE_ID:-${bundle_id}.share}"
      share_short="${STUB_SHARE_SHORT_VER:-${short_ver}}"
      share_build="${STUB_SHARE_BUILD_VER:-${build_ver}}"
      share_group="${STUB_SHARE_APP_GROUP:-${eff_app_group}}"
      cat > "${share_dir}/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>${share_bid}</string>
  <key>CFBundleShortVersionString</key>
  <string>${share_short}</string>
  <key>CFBundleVersion</key>
  <string>${share_build}</string>
  <key>IMPAppGroupIdentifier</key>
  <string>${share_group}</string>
  <key>NSExtension</key>
  <dict>
    <key>NSExtensionPointIdentifier</key>
    <string>com.apple.share-services</string>
    <key>NSExtensionPrincipalClass</key>
    <string>ImpromptuShare.ShareViewController</string>
  </dict>
</dict>
</plist>
PLIST
    fi
  fi
  if [[ -n "${STUB_ARCHIVE_HOOK:-}" ]]; then
    bash "${STUB_ARCHIVE_HOOK}"
  fi
  if [[ -n "${STUB_ARCHIVE_SIGNAL_PARENT:-}" ]]; then
    kill "-${STUB_ARCHIVE_SIGNAL_PARENT}" "${PPID}"
  fi
  exit "${STUB_ARCHIVE_RC:-0}"
fi

if [[ "${1:-}" == "-exportArchive" ]]; then
  exit "${STUB_EXPORT_RC:-0}"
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
log="${WORK_DIR}/log_missing_manifest"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  STUB_OMIT_UI_BUNDLE_MANIFEST="1" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_missing_manifest" --export-only)" || rc=$?
assert_eq "archive rejects missing ui-bundle-manifest.json before exportArchive" "1" "${rc}"
assert_contains "archive missing manifest diagnostic" "ui-bundle/ui-bundle-manifest.json" "${out}"
assert_not_contains "archive missing manifest never exports IPA" "xcodebuild -exportArchive" "$(cat "${log}")"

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
mkdir -p "${fake_repo}/clients/mobile/ios/scripts" "${fake_repo}/clients/mobile/scripts" "${fake_repo}/clients/mobile/rust"
cp "${ARCHIVE_SCRIPT}" "${fake_repo}/clients/mobile/ios/scripts/archive_testflight.sh"
cp "${SELECT_XCODE}" "${fake_repo}/clients/mobile/ios/scripts/select_xcode.sh"
cp "${REPO_ROOT}/clients/mobile/ios/ExportOptions.plist" "${fake_repo}/clients/mobile/ios/ExportOptions.plist"
: > "${fake_repo}/clients/mobile/rust/Cargo.toml"

log="${WORK_DIR}/log_no_bundle"
: > "${log}"
rc=0
out="$(ARCHIVE_SCRIPT="${fake_repo}/clients/mobile/ios/scripts/archive_testflight.sh" \
  STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_no_bundle" --export-only)" || rc=$?
assert_eq "archive without pre-staged bundle exits 0" "0" "${rc}"
assert_not_contains "archive without pre-staged bundle omits IMP_SKIP_BUNDLE_SYNC=1" \
  "IMP_SKIP_BUNDLE_SYNC=1" "$(cat "${log}")"

mkdir -p "${fake_repo}/clients/mobile/bundle/ui-bundle"
printf '{"signature":"signed-fixture"}\n' > "${fake_repo}/clients/mobile/bundle/ui-bundle/ui-bundle-manifest.json"

log="${WORK_DIR}/log_with_bundle"
: > "${log}"
rc=0
out="$(ARCHIVE_SCRIPT="${fake_repo}/clients/mobile/ios/scripts/archive_testflight.sh" \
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
cat > "${fake_repo}/clients/mobile/scripts/sync_bundle.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'sync_bundle SDKROOT_SET=%s\n' "${SDKROOT+yes}" >> "${STUB_RUST_LOG}"
EOF
chmod 0755 "${RUST_STUB_BIN}/rustup" "${RUST_STUB_BIN}/cargo" "${fake_repo}/clients/mobile/scripts/sync_bundle.sh"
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
    root / "clients" / "mobile" / "scripts",
    root / "clients" / "mobile" / "ios" / "scripts",
    root / "clients" / "mobile" / "tests",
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
mkdir -p "${fail_repo}/clients/mobile/scripts" "${fail_repo}/clients/mobile/www"
printf '<!doctype html>\n' > "${fail_repo}/clients/mobile/www/index.html"
cat > "${fail_repo}/clients/mobile/scripts/sync_web.sh" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
cat > "${fail_repo}/clients/mobile/scripts/sync_bundle.sh" <<'EOF'
#!/usr/bin/env bash
echo "simulated sync_bundle failure" >&2
exit 2
EOF
chmod 0755 "${fail_repo}/clients/mobile/scripts/sync_web.sh" "${fail_repo}/clients/mobile/scripts/sync_bundle.sh"
rc=0
out="$(bash "${SYNC_WEB_PHASE_SCRIPT}" --sync-only --root "${fail_repo}" 2>&1)" || rc=$?
assert_eq "sync_web_phase propagates sync_bundle.sh exit code 2" "2" "${rc}"
assert_not_contains "sync_web_phase does not report Verified after sync_bundle failure" \
  "[ios-sync] Verified" "${out}"

# 15b. Live Activity WidgetKit extension, Info.plist, pbxproj, and archive signing gates.
echo "=== [ios_toolchain_test] Live Activity WidgetKit target & signing gates ==="

live_act_check_file="${WORK_DIR}/live_act_check.txt"
python3 - "${REPO_ROOT}" > "${live_act_check_file}" <<'PY'
import pathlib, plistlib, re, sys

root = pathlib.Path(sys.argv[1])
ios = root / "clients" / "mobile" / "ios"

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
assert "clients/mobile/ios/LiveActivity/Info.plist" in wf, "ios.yml missing plutil lint for LiveActivity/Info.plist"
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
  out="$(bash "${REPO_ROOT}/clients/mobile/ios/scripts/bootstrap_testflight.sh" \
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
constants = (root / "clients/mobile/ios/Sources/ImpromptuIOSCore/Constants.swift").read_text(encoding="utf-8")
for list_name in ("impHostCapabilities", "impHostDemoCapabilities"):
    m = re.search(rf"{list_name}:\s*\[String\]\s*=\s*\[([\s\S]*?)\]", constants)
    assert m and '"live_activity.v1"' in m.group(1), f"{list_name} missing live_activity.v1"

bridge = (root / "clients/mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift").read_text(encoding="utf-8")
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

root_vc = (root / "clients/mobile/ios/App/RootViewController.swift").read_text(encoding="utf-8")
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

inst_mgr = (root / "clients/mobile/ios/App/InstanceViewManager.swift").read_text(encoding="utf-8")
for needle in (
    "case let .liveActivity(liveRequest):",
    "handleBridgeRequest(",
    "endForDisconnect(instanceId:",
    "isDemoContext: false",
    ".ssoRequired",
):
    assert needle in inst_mgr, f"InstanceViewManager.swift missing {needle}"

assert not (root / "clients/mobile/ios/App/EmbeddedDemoServer.swift").exists(), (
    "EmbeddedDemoServer.swift must stay deleted (retired Try Demo surface)"
)
for needle in (
    "func openDebugLiveHost(",
    "func closeDebugLiveHost()",
    "await manager.handleDemoExit()",
    "isDemoContext: true",
):
    assert needle in inst_mgr, f"InstanceViewManager.swift missing debug live-host hook {needle}"
assert inst_mgr.index("debugLiveSlot = nil\n        nativeIntakeController?.revokeSurface(.demo)\n        slot.teardown()") < inst_mgr.index(
    "await manager.handleDemoExit()"
), "InstanceViewManager.closeDebugLiveHost() must tear down WebView and detach slot before awaiting handleDemoExit()"

app_del = (root / "clients/mobile/ios/App/AppDelegate.swift").read_text(encoding="utf-8")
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

# 15c. Background engine, APNs/App Group entitlements, NSE target, and archive gates.
bg_check_file="${WORK_DIR}/background_engine_check.txt"
python3 - "${REPO_ROOT}" > "${bg_check_file}" <<'PY'
import pathlib, plistlib, re, sys

root = pathlib.Path(sys.argv[1])
ios = root / "clients" / "mobile" / "ios"

xcconfig = (ios / "Config" / "Signing.xcconfig").read_text(encoding="utf-8")
for needle in (
    "IMP_APP_GROUP_IDENTIFIER = group.$(IMP_BUNDLE_IDENTIFIER)",
    "IMP_PUSH_KEYCHAIN_SERVICE = $(IMP_BUNDLE_IDENTIFIER).push.v1",
    "IMP_APS_ENVIRONMENT = development",
    "IMP_PUSH_RELAY_URL = https$(IMP_URL_SCHEME_SEP)/push.impromptu.suo.is",
):
    assert needle in xcconfig, f"Signing.xcconfig missing: {needle}"

app_ent = plistlib.loads((ios / "Impromptu.entitlements").read_bytes())
assert app_ent.get("aps-environment") == "$(IMP_APS_ENVIRONMENT)", f"bad aps-environment: {app_ent}"
assert app_ent.get("com.apple.security.application-groups") == ["$(IMP_APP_GROUP_IDENTIFIER)"], f"bad app groups: {app_ent}"

nse_ent = plistlib.loads((ios / "NotificationService" / "ImpromptuNotificationService.entitlements").read_bytes())
assert nse_ent.get("com.apple.security.application-groups") == ["$(IMP_APP_GROUP_IDENTIFIER)"], f"bad NSE app groups: {nse_ent}"
assert "aps-environment" not in nse_ent, "NSE must not declare aps-environment"

app_plist = plistlib.loads((ios / "Info.plist").read_bytes())
assert set(app_plist.get("UIBackgroundModes") or []) == {"remote-notification", "fetch", "processing"}, "bad UIBackgroundModes"
assert app_plist.get("BGTaskSchedulerPermittedIdentifiers") == [
    "$(IMP_BUNDLE_IDENTIFIER).refresh",
    "$(IMP_BUNDLE_IDENTIFIER).bundle-stage",
], "bad BGTaskSchedulerPermittedIdentifiers"
assert app_plist.get("IMPAppGroupIdentifier") == "$(IMP_APP_GROUP_IDENTIFIER)"
assert app_plist.get("IMPPushKeychainService") == "$(IMP_PUSH_KEYCHAIN_SERVICE)"
assert app_plist.get("IMPPushRelayURL") == "$(IMP_PUSH_RELAY_URL)"

nse_plist = plistlib.loads((ios / "NotificationService" / "Info.plist").read_bytes())
ns_ext = nse_plist.get("NSExtension") or {}
assert ns_ext.get("NSExtensionPointIdentifier") == "com.apple.usernotifications.service"
assert ns_ext.get("NSExtensionPrincipalClass") == "$(PRODUCT_MODULE_NAME).NotificationService"
assert nse_plist.get("IMPAppGroupIdentifier") == "$(IMP_APP_GROUP_IDENTIFIER)"
assert nse_plist.get("IMPKeychainService") == "$(IMP_KEYCHAIN_SERVICE)"
assert nse_plist.get("IMPPushKeychainService") == "$(IMP_PUSH_KEYCHAIN_SERVICE)"

privacy = plistlib.loads((ios / "PrivacyInfo.xcprivacy").read_bytes())
api_map = {
    entry["NSPrivacyAccessedAPIType"]: set(entry.get("NSPrivacyAccessedAPITypeReasons") or [])
    for entry in privacy.get("NSPrivacyAccessedAPITypes") or []
}
assert api_map.get("NSPrivacyAccessedAPICategoryUserDefaults") == {"CA92.1"}, "unexpected UserDefaults privacy reasons"
assert "C617.1" in api_map.get("NSPrivacyAccessedAPICategoryFileTimestamp", set()), "missing FileTimestamp reason C617.1"

pbx = (ios / "Impromptu.xcodeproj" / "project.pbxproj").read_text(encoding="utf-8")
for must_have in (
    "name = ImpromptuNotificationService;",
    "ImpromptuNotificationService.appex in Embed Foundation Extensions",
    'PRODUCT_BUNDLE_IDENTIFIER = "$(IMP_BUNDLE_IDENTIFIER).NotificationService";',
    "INFOPLIST_FILE = NotificationService/Info.plist;",
    "CODE_SIGN_ENTITLEMENTS = NotificationService/ImpromptuNotificationService.entitlements;",
    "NotificationService.swift",
    "BackgroundEngineController.swift",
    "PushCrypto.swift",
    "AppGroupDeltaCache.swift",
    "PushEngine.swift",
    "BackgroundOutbox.swift",
    "DirectStoreTransport.swift",
    "DirectStoreAppCoordinator.swift",
):
    assert must_have in pbx, f"project.pbxproj missing: {must_have}"

# Ensure every Swift source under Sources/ImpromptuIOSCore and App is listed in project.pbxproj.
for sub in ("Sources/ImpromptuIOSCore", "App", "NotificationService", "Share"):
    for sf in sorted((ios / sub).glob("*.swift")):
        assert f"path = {sf.name};" in pbx, f"project.pbxproj missing fileRef for {sub}/{sf.name}"

# Ensure NSE does not link the heavy embedded Rust demo staticlib (24 MB memory cap).
nse_cfgs = re.findall(r"PRODUCT_MODULE_NAME = ImpromptuNotificationService;[^}]*", pbx)
assert len(nse_cfgs) == 2, f"expected 2 NSE build configs, got {len(nse_cfgs)}"
assert pbx.count("-limpromptu_mobile") == 2, "only host app Debug/Release may link -limpromptu_mobile"

constants = (ios / "Sources/ImpromptuIOSCore/Constants.swift").read_text(encoding="utf-8")
assert 'defaultAppGroupIdentifier = "group.is.suo.impromptu"' in constants
demo_block = re.search(r"impHostDemoCapabilities:\s*\[String\]\s*=\s*\[(.*?)\]", constants, re.S).group(1)
live_block = re.search(r"impHostCapabilities:\s*\[String\]\s*=\s*\[(.*?)\]", constants, re.S).group(1)
for cap in ("push.v1", "push.relay_e2ee_v1", "push.relay_wake_v1", "background.delta_v1", "background.outbox_v1"):
    assert f'"{cap}"' in live_block, f"impHostCapabilities missing {cap}"
    assert f'"{cap}"' not in demo_block, f"impHostDemoCapabilities leaked {cap}"

app_del = (ios / "App/AppDelegate.swift").read_text(encoding="utf-8")
for needle in (
    "didRegisterForRemoteNotificationsWithDeviceToken",
    "didReceiveRemoteNotification",
    "handleEventsForBackgroundURLSession",
    "registerBackgroundTasks",
):
    assert needle in app_del, f"AppDelegate.swift missing {needle}"
assert "try? PushRelayURL.normalize" not in app_del, "AppDelegate must not silently fall back on invalid IMPPushRelayURL"

bg_ctrl = (ios / "App/BackgroundEngineController.swift").read_text(encoding="utf-8")
assert "willPerformHTTPRedirection" not in bg_ctrl, "background URLSession never invokes willPerformHTTPRedirection"
assert "didReceive response: URLResponse" not in bg_ctrl, "background URLSession upload tasks never invoke dataTask:didReceiveResponse:"
assert "ResponseDisposition" not in bg_ctrl, "unused URLSession.ResponseDisposition handler must be removed"
for needle in (
    "didBecomeInvalidWithError",
    "isPairingConfirmedAbsent",
    "isSameUploadTarget",
    "matchesServerTrustOrigin",
    "reattachIfNeeded",
    "cancelGenerations",
    "fileExists(atPath: request.fileURL.path)",
    "requireProfileInstanceId: instanceId",
    "didReceive response: UNNotificationResponse",
):
    assert needle in bg_ctrl, f"BackgroundEngineController.swift missing {needle}"

lam = (ios / "App/LiveActivityManager.swift").read_text(encoding="utf-8")
for needle in ("pushToStartTokenUpdates", "pushTokenUpdates", "activityStateUpdates", "contentUpdates"):
    assert needle in lam, f"LiveActivityManager.swift missing {needle}"

for needle in ("isPairingForegroundActive", "setActiveForegroundPairingId", "maxReplyBytes"):
    assert needle in bg_ctrl, f"BackgroundEngineController.swift missing {needle}"

ivm_src = (ios / "App/InstanceViewManager.swift").read_text(encoding="utf-8")
for needle in ("setActiveForegroundPairingId", "maxReplyBytes: request.maxReplyBytes", "withoutStagedSync"):
    assert needle in ivm_src, f"InstanceViewManager.swift missing {needle}"

push_eng = (ios / "Sources/ImpromptuIOSCore/PushEngine.swift").read_text(encoding="utf-8")
for needle in ("maxStagedSyncBytes", '"events_page"', '"incoming_trees"', "allowStagedSync"):
    assert needle in push_eng, f"PushEngine.swift missing {needle}"

delta_cache = (ios / "Sources/ImpromptuIOSCore/AppGroupDeltaCache.swift").read_text(encoding="utf-8")
for needle in ("stagedSyncJson", "withoutStagedSync", "allowStagedSync", "clearGeneration"):
    assert needle in delta_cache, f"AppGroupDeltaCache.swift missing {needle}"

nse_src = (ios / "NotificationService/NotificationService.swift").read_text(encoding="utf-8")
for forbidden in ("events_page", "incoming_trees", "stagedSyncJson", "maxStagedSyncBytes"):
    assert forbidden not in nse_src, f"NotificationService.swift must stay strictly on 64 KiB /api/push/delta (found {forbidden})"

wf = (root / ".github" / "workflows" / "ios.yml").read_text(encoding="utf-8")
assert "clients/mobile/ios/NotificationService/Info.plist" in wf, "ios.yml missing plutil lint for NotificationService/Info.plist"
assert "clients/mobile/ios/NotificationService/ImpromptuNotificationService.entitlements" in wf, "ios.yml missing plutil lint for NotificationService entitlements"
assert "PlugIns/ImpromptuNotificationService.appex" in wf, "ios.yml missing embedded NSE appex assertion"

print("ok")
PY
assert_eq "Background engine plists, entitlements, PrivacyInfo, NSE target, and pbxproj pass structural audit" \
  "ok" "$(cat "${bg_check_file}")"

# 15d. Multi-user iOS route.store, strict ApnsImpEnvelope, and per-space delta/notification wipe wiring.
m61b_check_file="${WORK_DIR}/multi_user_ios_check.txt"
python3 - "${REPO_ROOT}" > "${m61b_check_file}" <<'PY'
import pathlib, re, sys

root = pathlib.Path(sys.argv[1])
ios = root / "clients" / "mobile" / "ios"

server_url = (ios / "Sources/ImpromptuIOSCore/ServerURL.swift").read_text(encoding="utf-8")
for needle in (
    "public static func isValidSpaceId(_ value: String) -> Bool",
    "public let store: String?",
    'URLQueryItem(name: "store", value: store)',
    'params["store"].flatMap { $0.isEmpty ? nil : $0 }',
    'return URL(string: "\\(baseURLString)/shell.html?v=\\(warmedUIVersion)")',
    'lower == "/imp-frame.html"',
    'lower == "/frame"',
    'lower.hasPrefix("/frame/")',
):
    assert needle in server_url, f"ServerURL.swift missing {needle}"

bridge_env = (ios / "Sources/ImpromptuIOSCore/BridgeEnvelope.swift").read_text(encoding="utf-8")
for needle in (
    "lowerRel === '/imp-frame.html'",
    "lowerRel === '/frame'",
    "lowerRel.startsWith('/frame/')",
    r"/^\\/stores\\/[a-z0-9][a-z0-9_-]{0,31}\\/api\\/v1\\/events$/.test(rel)",
):
    assert needle in bridge_env, f"BridgeEnvelope.swift missing {needle}"

direct_store = (ios / "Sources/ImpromptuIOSCore/DirectStoreTransport.swift").read_text(encoding="utf-8")
assert 'case defaultStore = "default_store"' in direct_store, "DirectStoreTransport.swift missing default_store support"

retired_prefixes = (
    "/api/artifacts",
    "/api/friction",
    "/api/onboarding",
    "/api/tags",
    "/api/reactions",
    "/api/usage",
    "/api/inspect",
    "/api/skills",
    "/api/presence",
    "/api/attachments",
)
for sub in ("App", "Sources", "NotificationService", "LiveActivity", "Share"):
    for sf in sorted((ios / sub).rglob("*.swift")):
        for lineno, line in enumerate(sf.read_text(encoding="utf-8").splitlines(), 1):
            stripped = line.lstrip()
            if stripped.startswith("//"):
                continue
            for retired in retired_prefixes:
                assert retired not in line, f"{sf.relative_to(root)}:{lineno} references retired route {retired}"

la_bridge = (ios / "Sources/ImpromptuIOSCore/LiveActivityBridge.swift").read_text(encoding="utf-8")
for needle in (
    'URLQueryItem(name: "store", value: store)',
    "serverURL.allowsImpHost(for: url)",
):
    assert needle in la_bridge, f"LiveActivityBridge.swift missing {needle}"

push_crypto = (ios / "Sources/ImpromptuIOSCore/PushCrypto.swift").read_text(encoding="utf-8")
for needle in (
    'allowedKeys: Set<String> = ["pairing_id", "store", "view", "channel", "thread"]',
    "Identifiers.isValidSpaceId",
):
    assert needle in push_crypto, f"PushCrypto.swift missing {needle}"

push_eng = (ios / "Sources/ImpromptuIOSCore/PushEngine.swift").read_text(encoding="utf-8")
for needle in (
    'allowedE2EEKeys: Set<String> = ["v", "mode", "rid", "mid", "enc", "ct"]',
    'allowedZeroContentKeys: Set<String> = ["v", "mode", "rid", "mid"]',
    "keys == allowedE2EEKeys",
    "keys == allowedZeroContentKeys",
):
    assert needle in push_eng, f"PushEngine.swift missing {needle}"

delta_cache = (ios / "Sources/ImpromptuIOSCore/AppGroupDeltaCache.swift").read_text(encoding="utf-8")
for needle in (
    "storeId: String? = nil",
    "Identifiers.isValidSpaceId(storeId)",
    "record.storeId.lowercased() != storeId",
    "cur.storeId.lowercased() == storeId",
):
    assert needle in delta_cache, f"AppGroupDeltaCache.swift missing {needle}"

bg_ctrl = (ios / "App/BackgroundEngineController.swift").read_text(encoding="utf-8")
for needle in (
    "func clearStagedDeltas(pairingId: String, storeId: String? = nil) async",
    "try? cache.clearStagedDeltas(forPairingId: pairingId, resetCursor: false)",
    "Identifiers.isValidSpaceId(storeId)",
    "Identifiers.parsePairingId(pairingId)?.canonical",
    "try? cache.clearStagedDeltas(forPairingId: canonical, storeId: storeId, resetCursor: true)",
    "pendingDeepLinks.removeAll { $0.pairingId == canonical && $0.route.store == storeId }",
    "removeDeliveredNotifications(forPairingId: canonical, storeId: storeId)",
    'if storeId != "default" && storeId != "personal"',
    "await outbox.wipe(pairingId: canonical, storeId: storeId)",
    "private func removeDeliveredNotifications(forPairingId pairingId: String, storeId: String? = nil)",
    "storeId == nil || link.route.store == storeId",
):
    assert needle in bg_ctrl, f"BackgroundEngineController.swift missing {needle}"

clear_match = re.search(
    r"func clearStagedDeltas\(pairingId: String, storeId: String\? = nil\) async \{([\s\S]*?)\n    \}",
    bg_ctrl,
)
assert clear_match, "could not locate BackgroundEngineController.clearStagedDeltas body"
clear_body = clear_match.group(1)
clear_positions = [
    clear_body.index("try? cache.clearStagedDeltas(forPairingId: pairingId, resetCursor: false)"),
    clear_body.index("try? cache.clearStagedDeltas(forPairingId: canonical, storeId: storeId, resetCursor: true)"),
    clear_body.index("pendingDeepLinks.removeAll { $0.pairingId == canonical && $0.route.store == storeId }"),
    clear_body.index("removeDeliveredNotifications(forPairingId: canonical, storeId: storeId)"),
    clear_body.index('if storeId != "default" && storeId != "personal"'),
    clear_body.index("await outbox.wipe(pairingId: canonical, storeId: storeId)"),
]
assert clear_positions == sorted(clear_positions), (
    "clearStagedDeltas must run sync cache/deep-link/notification purge before guarded await outbox.wipe"
)
assert clear_body.count("outbox.wipe") == 1, "clearStagedDeltas must only wipe outbox for a validated shared storeId"
assert "await " not in clear_body[:clear_positions[5]], (
    "clearStagedDeltas must not suspend before completing sync cache/deep-link/notification purge"
)

outbox_src = (ios / "Sources/ImpromptuIOSCore/BackgroundOutbox.swift").read_text(encoding="utf-8")
for needle in (
    "var settledOpStores: [String: String]?",
    "public func wipe(pairingId: String, storeId: String) async",
    "Identifiers.isValidSpaceId(storeId)",
    'storeId != "default"',
    'storeId != "personal"',
    "hasPersistedInFlightSession(pairingId: canonical)",
    "setBackgroundSessionActive(false, forPairingId: canonical)",
):
    assert needle in outbox_src, f"BackgroundOutbox.swift missing {needle}"

ivm_src = (ios / "App/InstanceViewManager.swift").read_text(encoding="utf-8")
for needle in (
    "case let .backgroundClearStagedDeltas(storeId):",
    "await backgroundEngine?.clearStagedDeltas(pairingId: slot.pairingId, storeId: storeId)",
):
    assert needle in ivm_src, f"InstanceViewManager.swift missing {needle}"

rvc_src = (ios / "App/RootViewController.swift").read_text(encoding="utf-8")
for needle in (
    "case let .instanceWipeSpacePartition(pairingId, storeId):",
    "await backgroundEngine.clearStagedDeltas(pairingId: pairingId, storeId: storeId)",
    'return .object(["wiped": .bool(true)])',
):
    assert needle in rvc_src, f"RootViewController.swift missing {needle}"

bridge = (ios / "Sources/ImpromptuIOSCore/BridgeEnvelope.swift").read_text(encoding="utf-8")
for needle in (
    "case instanceWipeSpacePartition(pairingId: String, storeId: String)",
    'case "instance.wipeSpacePartition":',
    "case backgroundClearStagedDeltas(storeId: String? = nil)",
    "Identifiers.isValidSpaceId(storeId)",
    "clearStagedDeltas: (storeId) =>",
    "storeId === undefined || storeId === null ? {} : { storeId }",
    "let pendingNeedsYouStore = null;",
    "function applyNeedsYouInboxRoute(store)",
    "applyNeedsYouInboxRoute(store);",
    "applyNeedsYouInboxRoute(rawStore);",
):
    assert needle in bridge, f"BridgeEnvelope.swift missing {needle}"

fn_match = re.search(r"function applyNeedsYouInboxRoute\(store\)\s*\{([\s\S]*?)\n          \}", bridge)
assert fn_match, "could not locate applyNeedsYouInboxRoute(store) body"
fn_body = fn_match.group(1)
positions = [
    fn_body.index("next.set('store', store)"),
    fn_body.index("next.set('view', 'tasks')"),
    fn_body.index("next.set('tab', 'global')"),
    fn_body.index("next.set('filter', 'needs_you')"),
]
assert positions == sorted(positions), "applyNeedsYouInboxRoute must prepend store before view/tab/filter"
assert bridge.count("pendingNeedsYouStore = null;") >= 5, (
    "pendingNeedsYouStore must be initialized and cleared on failed, flush, ready needs_you, and non-needs_you"
)

print("ok")
PY
assert_eq "Multi-user iOS route.store, strict ApnsImpEnvelope, and per-space wipe wiring pass audit" \
  "ok" "$(cat "${m61b_check_file}")"

rc=0
out="$(STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  STUB_OMIT_NSE_APPEX=1 \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_nse_missing" --export-only)" || rc=$?
assert_eq "archive rejects missing ImpromptuNotificationService.appex" "1" "${rc}"
assert_contains "archive reports missing NSE appex" "ImpromptuNotificationService.appex" "${out}"

rc=0
out="$(STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  STUB_NSE_BUNDLE_ID="is.suo.wrong.NotificationService" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_nse_bad_bid" --export-only)" || rc=$?
assert_eq "archive rejects mismatched NSE CFBundleIdentifier" "1" "${rc}"

rc=0
out="$(STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  STUB_OMIT_BG_MODES=1 \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_no_bg_modes" --export-only)" || rc=$?
assert_eq "archive rejects missing UIBackgroundModes" "1" "${rc}"

rc=0
out="$(STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  STUB_NSE_APP_GROUP="group.is.suo.wrong" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_nse_bad_group" --export-only)" || rc=$?
assert_eq "archive rejects mismatched NSE IMPAppGroupIdentifier" "1" "${rc}"

rc=0
out="$(IMP_APP_GROUP_IDENTIFIER="group.com.example.impromptu" IMP_PUSH_RELAY_URL="https://relay.example.com/" \
  STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_bg_custom" --export-only)" || rc=$?
assert_eq "archive accepts custom IMP_APP_GROUP_IDENTIFIER and IMP_PUSH_RELAY_URL" "0" "${rc}"

for bad_relay in "https://relay.example.internal" "https://10.0.0.5" "https://127.0.0.1" "https://relay.example.com/a/../b"; do
  rc=0
  out="$(IMP_PUSH_RELAY_URL="${bad_relay}" \
    STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
    run_archive "${STUB_PATH}" "${WORK_DIR}/out_bg_bad_relay" --export-only)" || rc=$?
  assert_eq "archive rejects disallowed IMP_PUSH_RELAY_URL (${bad_relay})" "1" "${rc}"
done

rc=0
out="$(STUB_PLIST_PUSH_RELAY_URL="https://10.0.0.5" \
  STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_bg_bad_plist_relay" --export-only)" || rc=$?
assert_eq "archive rejects disallowed archived Info.plist IMPPushRelayURL" "1" "${rc}"

if command -v openssl >/dev/null 2>&1; then
  ec_key="${WORK_DIR}/bootstrap_nse_ec.p8"
  openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:prime256v1 -out "${ec_key}" >/dev/null 2>&1
  chmod 0600 "${ec_key}"
  out="$(bash "${REPO_ROOT}/clients/mobile/ios/scripts/bootstrap_testflight.sh" \
    --team A1B2C3D4E5 \
    --key-id ABC1234567 \
    --issuer-id 00000000-0000-0000-0000-000000000000 \
    --key-path "${ec_key}" \
    --bundle-id is.suo.impromptu \
    --dry-run 2>&1)"
  assert_contains "bootstrap_testflight.sh plans NotificationService child Bundle ID" \
    "is.suo.impromptu.NotificationService" "${out}"
  assert_contains "bootstrap_testflight.sh plans Share child Bundle ID" \
    "is.suo.impromptu.share" "${out}"
  assert_contains "bootstrap_testflight.sh plans APP_GROUPS capability check" \
    "bundleIdCapabilities (APP_GROUPS" "${out}"
  assert_contains "bootstrap_testflight.sh plans default App Group identifier" \
    "group.is.suo.impromptu" "${out}"
fi

# 15d-2. Share Extension (ImpromptuShare), Quick Actions, ImpNativeIntake wiring, and archive gates.
share_check_file="${WORK_DIR}/share_extension_check.txt"
python3 - "${REPO_ROOT}" > "${share_check_file}" <<'PY'
import pathlib, plistlib, re, sys

root = pathlib.Path(sys.argv[1])
ios = root / "clients" / "mobile" / "ios"

app_plist = plistlib.loads((ios / "Info.plist").read_bytes())
shortcuts = app_plist.get("UIApplicationShortcutItems")
assert shortcuts == [
    {
        "UIApplicationShortcutItemIconSymbolName": "mic.fill",
        "UIApplicationShortcutItemTitle": "Start Recording",
        "UIApplicationShortcutItemType": "$(IMP_BUNDLE_IDENTIFIER).shortcut.record",
    },
    {
        "UIApplicationShortcutItemIconSymbolName": "square.and.pencil",
        "UIApplicationShortcutItemTitle": "Quick Capture",
        "UIApplicationShortcutItemType": "$(IMP_BUNDLE_IDENTIFIER).shortcut.capture",
    },
    {
        "UIApplicationShortcutItemIconSymbolName": "magnifyingglass",
        "UIApplicationShortcutItemTitle": "Search",
        "UIApplicationShortcutItemType": "$(IMP_BUNDLE_IDENTIFIER).shortcut.search",
    },
], f"unexpected UIApplicationShortcutItems: {shortcuts!r}"
mic_desc = str(app_plist.get("NSMicrophoneUsageDescription", "")).strip()
assert "recording" in mic_desc.lower() and len(mic_desc) >= 20, f"bad NSMicrophoneUsageDescription: {mic_desc!r}"

share_ent = plistlib.loads((ios / "Share" / "ImpromptuShare.entitlements").read_bytes())
assert share_ent == {"com.apple.security.application-groups": ["$(IMP_APP_GROUP_IDENTIFIER)"]}, (
    f"unexpected Share entitlements: {share_ent!r}"
)

share_plist = plistlib.loads((ios / "Share" / "Info.plist").read_bytes())
assert share_plist.get("CFBundleIdentifier") == "$(PRODUCT_BUNDLE_IDENTIFIER)"
assert share_plist.get("CFBundleShortVersionString") == "$(MARKETING_VERSION)"
assert share_plist.get("CFBundleVersion") == "$(CURRENT_PROJECT_VERSION)"
assert share_plist.get("IMPAppGroupIdentifier") == "$(IMP_APP_GROUP_IDENTIFIER)"
ns_ext = share_plist.get("NSExtension") or {}
assert ns_ext.get("NSExtensionPointIdentifier") == "com.apple.share-services"
assert ns_ext.get("NSExtensionPrincipalClass") == "$(PRODUCT_MODULE_NAME).ShareViewController"
rule = (ns_ext.get("NSExtensionAttributes") or {}).get("NSExtensionActivationRule")
assert isinstance(rule, str) and "TRUEPREDICATE" not in rule, f"bad activation rule: {rule!r}"
for uti in ("public.url", "public.text", "public.image", "public.audio", "com.adobe.pdf", "public.file-url", "public.data"):
    assert f'"{uti}"' in rule, f"activation rule missing {uti}"
assert "attachments.@count > 10" in rule and "extensionItems.@count <= 10" in rule, "activation rule missing <= 10 cap"

pbx = (ios / "Impromptu.xcodeproj" / "project.pbxproj").read_text(encoding="utf-8")
for must_have in (
    "name = ImpromptuShare;",
    "ImpromptuShare.appex in Embed Foundation Extensions",
    'PRODUCT_BUNDLE_IDENTIFIER = "$(IMP_BUNDLE_IDENTIFIER).share";',
    "INFOPLIST_FILE = Share/Info.plist;",
    "CODE_SIGN_ENTITLEMENTS = Share/ImpromptuShare.entitlements;",
    "ShareViewController.swift",
    "NativeIntake.swift",
    "NativeIntakeController.swift",
):
    assert must_have in pbx, f"project.pbxproj missing: {must_have}"
share_cfgs = re.findall(r"PRODUCT_MODULE_NAME = ImpromptuShare;[^}]*", pbx)
assert len(share_cfgs) == 2, f"expected 2 ImpromptuShare build configs, got {len(share_cfgs)}"
assert pbx.count("-limpromptu_mobile") == 2, "ImpromptuShare must not link -limpromptu_mobile"

share_src = (ios / "Share" / "ShareViewController.swift").read_text(encoding="utf-8")
assert "loadFileRepresentation" in share_src, "ShareViewController must stream via loadFileRepresentation"
assert "loadDataRepresentation" not in share_src, "ShareViewController must not call loadDataRepresentation"
assert "UIApplication.shared" not in share_src, "ShareViewController must not reference UIApplication.shared"
assert "sel_registerName" not in share_src, "ShareViewController must not use private/selector openURL:"
assert "application.open(url, options: [:])" in share_src, "ShareViewController must use open(_:options:completionHandler:)"

wf = (root / ".github" / "workflows" / "ios.yml").read_text(encoding="utf-8")
for needle in (
    "clients/mobile/ios/Share/Info.plist",
    "clients/mobile/ios/Share/ImpromptuShare.entitlements",
    "PlugIns/ImpromptuShare.appex/Info.plist",
    "PlugIns/ImpromptuShare.appex/PrivacyInfo.xcprivacy",
):
    assert needle in wf, f"ios.yml missing {needle}"

print("ok")
PY
assert_eq "Share Extension, Quick Actions, entitlements, pbxproj, and ios.yml pass structural audit" \
  "ok" "$(cat "${share_check_file}")"

rc=0
out="$(STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  STUB_OMIT_SHARE_APPEX=1 \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_share_missing" --export-only)" || rc=$?
assert_eq "archive rejects missing ImpromptuShare.appex" "1" "${rc}"
assert_contains "archive reports missing Share appex" "ImpromptuShare.appex" "${out}"

rc=0
out="$(STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  STUB_SHARE_BUNDLE_ID="is.suo.wrong.share" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_share_bad_bid" --export-only)" || rc=$?
assert_eq "archive rejects mismatched Share CFBundleIdentifier" "1" "${rc}"

rc=0
out="$(STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="27.2" \
  STUB_SHARE_APP_GROUP="group.is.suo.wrong" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_share_bad_group" --export-only)" || rc=$?
assert_eq "archive rejects mismatched Share IMPAppGroupIdentifier" "1" "${rc}"

# 15e. Ephemeral CI Apple Development certificate snapshot & EXIT-trap revocation.
echo "=== [ios_toolchain_test] ephemeral CI Development cert cleanup ==="

REAL_PYTHON3="$(command -v python3)"
REAL_OPENSSL="$(command -v openssl 2>/dev/null || true)"
ASC_TEST_DIR="${WORK_DIR}/asc_cert_tests"
ASC_STUB_BIN="${ASC_TEST_DIR}/stub_bin"
ASC_FAKE_OSSL_BIN="${ASC_TEST_DIR}/fake_ossl_bin"
ASC_REAL_OSSL_BIN="${ASC_TEST_DIR}/real_ossl_bin"
mkdir -p "${ASC_STUB_BIN}" "${ASC_FAKE_OSSL_BIN}" "${ASC_REAL_OSSL_BIN}"

cat > "${ASC_STUB_BIN}/security" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${STUB_SECURITY_LOG:-}" ]]; then
  printf 'security %s\n' "$*" >> "${STUB_SECURITY_LOG}"
fi
if [[ "$*" != "find-certificate -a -Z -p" ]]; then
  printf 'unexpected security invocation: %s\n' "$*" >&2
  exit 98
fi
if [[ -n "${STUB_SECURITY_RC_FILE:-}" && -s "${STUB_SECURITY_RC_FILE}" ]]; then
  rc="$(cat "${STUB_SECURITY_RC_FILE}")"
  if [[ "${rc}" != "0" ]]; then
    exit "${rc}"
  fi
fi
if [[ -n "${STUB_KEYCHAIN_FILE:-}" && -f "${STUB_KEYCHAIN_FILE}" ]]; then
  cat "${STUB_KEYCHAIN_FILE}"
fi
EOF

ASC_PY_HARNESS="${ASC_TEST_DIR}/asc_py_harness.py"
cat > "${ASC_PY_HARNESS}" <<'PY'
import base64, io, json, os, pathlib, socket, subprocess, sys, tempfile, urllib.error, urllib.request

args = sys.argv[1:]
if (
    os.environ.get("STUB_ASC_CRASH_REVOKE") == "1"
    and len(args) >= 2
    and args[0] == "-"
    and args[1] == "revoke-ephemeral-dev-certs"
):
    print("simulated helper crash", file=sys.stderr)
    raise SystemExit(99)


def _block_network(*_args, **_kwargs):
    raise AssertionError("live network access blocked in hermetic test")


socket.socket.connect = _block_network
socket.socket.connect_ex = _block_network
socket.create_connection = _block_network


def _b64url_decode(seg):
    return base64.urlsafe_b64decode(seg + "=" * ((4 - len(seg) % 4) % 4))


def _der_int(raw):
    trimmed = raw.lstrip(b"\x00") or b"\x00"
    if trimmed[0] & 0x80:
        trimmed = b"\x00" + trimmed
    return bytes([0x02, len(trimmed)]) + trimmed


def _verify_jwt(auth_header):
    if not auth_header or not auth_header.startswith("Bearer "):
        return False, "missing bearer prefix"
    token = auth_header[len("Bearer "):]
    parts = token.split(".")
    if len(parts) != 3:
        return False, "expected 3 JWT segments"
    hdr = json.loads(_b64url_decode(parts[0]).decode("ascii"))
    pay = json.loads(_b64url_decode(parts[1]).decode("ascii"))
    sig = _b64url_decode(parts[2])
    if hdr != {"alg": "ES256", "kid": "KEYID12345", "typ": "JWT"}:
        return False, f"bad header: {hdr}"
    if (
        pay.get("iss") != "00000000-0000-4000-8000-000000000000"
        or pay.get("aud") != "appstoreconnect-v1"
        or pay.get("exp") != pay.get("iat", -1) + 600
    ):
        return False, f"bad payload: {pay}"
    if len(sig) != 64:
        return False, f"bad sig len: {len(sig)}"
    pubkey = os.environ.get("STUB_ASC_PUBKEY", "")
    real_ossl = os.environ.get("STUB_REAL_OPENSSL", "")
    if pubkey and real_ossl:
        body = _der_int(sig[:32]) + _der_int(sig[32:])
        der = bytes([0x30, len(body)]) + body
        with tempfile.NamedTemporaryFile(delete=False) as tf:
            tf.write(der)
            sig_path = tf.name
        try:
            proc = subprocess.run(
                [real_ossl, "dgst", "-sha256", "-verify", pubkey, "-signature", sig_path],
                input=f"{parts[0]}.{parts[1]}".encode("ascii"),
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )
            if proc.returncode != 0:
                return False, "ES256 signature verification failed"
        finally:
            os.unlink(sig_path)
    return True, "ok"


class FakeResponse:
    def __init__(self, status, raw):
        self.status = status
        self._raw = raw

    def read(self):
        return self._raw

    def __enter__(self):
        return self

    def __exit__(self, *_exc):
        return False


def _fake_urlopen(req, timeout=None):
    method = req.get_method()
    url = req.full_url
    jwt_ok, jwt_reason = _verify_jwt(req.get_header("Authorization"))
    entry = {"method": method, "url": url, "jwt_ok": jwt_ok, "jwt_reason": jwt_reason, "timeout": timeout}
    if req.data is not None:
        raw_req = req.data.decode("utf-8", errors="replace")
        try:
            entry["body"] = json.loads(raw_req)
        except json.JSONDecodeError:
            entry["body"] = raw_req
    req_log = os.environ.get("STUB_ASC_REQ_LOG", "")
    prior_calls = 0
    if req_log:
        log_path = pathlib.Path(req_log)
        if log_path.exists():
            for ln in log_path.read_text(encoding="utf-8").splitlines():
                if not ln.strip():
                    continue
                prev = json.loads(ln)
                if prev.get("method") == method and prev.get("url") == url:
                    prior_calls += 1
        with open(req_log, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(entry) + "\n")
    stub_log = os.environ.get("STUB_LOG", "")
    if stub_log:
        with open(stub_log, "a", encoding="utf-8") as fh:
            fh.write(f"ASC {method} {url}\n")
    if not url.startswith("https://api.appstoreconnect.apple.com/v1/"):
        raise AssertionError(f"unexpected ASC URL: {url}")
    state = json.loads(pathlib.Path(os.environ["STUB_ASC_STATE_FILE"]).read_text(encoding="utf-8"))
    key = f"{method} {url}"
    spec = state.get("routes", {}).get(key)
    if isinstance(spec, list):
        spec = spec[min(prior_calls, len(spec) - 1)]
    if spec is None and method == "DELETE":
        spec = state.get("default_delete", {"status": 204, "body": ""})
    if spec is None:
        raise AssertionError(f"unmapped stub ASC route: {key}")
    if spec.get("error") == "timeout":
        raise urllib.error.URLError("simulated timeout")
    status = int(spec["status"])
    body = spec.get("body", "")
    raw = body.encode("utf-8") if isinstance(body, str) else json.dumps(body).encode("utf-8")
    if status >= 400:
        raise urllib.error.HTTPError(url, status, f"HTTP {status}", {}, io.BytesIO(raw))
    return FakeResponse(status, raw)


urllib.request.urlopen = _fake_urlopen
sys.argv = args
code = sys.stdin.read()
exec(compile(code, "<stdin>", "exec"), {"__name__": "__main__"})
PY

cat > "${ASC_STUB_BIN}/python3" <<EOF
#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "-" ]]; then
  exec "${REAL_PYTHON3}" "${ASC_PY_HARNESS}" "\$@"
fi
exec "${REAL_PYTHON3}" "\$@"
EOF

ASC_FAKE_OSSL_PY="${ASC_TEST_DIR}/fake_openssl.py"
cat > "${ASC_FAKE_OSSL_PY}" <<'PY'
import json, os, pathlib, sys

argv = sys.argv[1:]
data = sys.stdin.buffer.read()
if argv[:3] == ["dgst", "-sha256", "-sign"]:
    # Deterministic valid DER ECDSA-Sig-Value (two positive 32-byte integers).
    r = b"\x11" * 32
    s = b"\x22" * 32
    sys.stdout.buffer.write(b"\x30\x44\x02\x20" + r + b"\x02\x20" + s)
    raise SystemExit(0)
if argv == ["x509", "-noout", "-serial", "-subject"]:
    lines = [ln.strip() for ln in data.decode("utf-8", errors="replace").splitlines() if ln.strip()]
    body = "".join(ln for ln in lines if not ln.startswith("-----"))
    mapping = json.loads(pathlib.Path(os.environ["STUB_X509_MAP_FILE"]).read_text(encoding="utf-8"))
    entry = mapping.get(body)
    if not entry or entry.get("rc", 0) != 0:
        raise SystemExit(1)
    print(f"serial={entry['serial']}")
    print(entry["subject"])
    raise SystemExit(0)
raise SystemExit(97)
PY

cat > "${ASC_FAKE_OSSL_BIN}/openssl" <<EOF
#!/usr/bin/env bash
set -euo pipefail
exec "${REAL_PYTHON3}" "${ASC_FAKE_OSSL_PY}" "\$@"
EOF

chmod +x "${ASC_STUB_BIN}/security" "${ASC_STUB_BIN}/python3" "${ASC_FAKE_OSSL_BIN}/openssl"
if [[ -n "${REAL_OPENSSL}" ]]; then
  ln -sf "${REAL_OPENSSL}" "${ASC_REAL_OSSL_BIN}/openssl"
fi

ASC_FAKE_KEY="${ASC_TEST_DIR}/fake_ec.p8"
printf -- '-----BEGIN %s-----\nZml4dHVyZQ==\n-----END %s-----\n' 'EC PRIVATE KEY' 'EC PRIVATE KEY' > "${ASC_FAKE_KEY}"
chmod 0600 "${ASC_FAKE_KEY}"

ASC_CERTS_URL="https://api.appstoreconnect.apple.com/v1/certificates?filter%5BcertificateType%5D=DEVELOPMENT,IOS_DEVELOPMENT&limit=200"
ASC_FAKE_PATH="${ASC_STUB_BIN}:${ASC_FAKE_OSSL_BIN}:${STUB_BIN}:${NO_XCODE_BIN}"
ASC_REAL_PATH="${ASC_STUB_BIN}:${ASC_REAL_OSSL_BIN}:${STUB_BIN}:${NO_XCODE_BIN}"

write_fake_pem() {
  local dest="$1" token="$2"
  printf 'SHA-256 hash: 0000000000000000000000000000000000000000000000000000000000000000\n' >> "${dest}"
  printf 'SHA-1 hash: 0000000000000000000000000000000000000000\n' >> "${dest}"
  printf -- '-----BEGIN CERTIFICATE-----\n%s\n-----END CERTIFICATE-----\n' "${token}" >> "${dest}"
}

ASC_X509_MAP="${ASC_TEST_DIR}/x509_map.json"
cat > "${ASC_X509_MAP}" <<'JSON'
{
  "TOK_LIBRESSL": {
    "serial": "0000000a1b",
    "subject": "subject= /UID=U1/CN=Apple Development: Created via API (L1)/OU=ABCDE12345/C=US"
  },
  "TOK_OSSL11": {
    "serial": "00DEADBEEF",
    "subject": "subject=UID = U2, CN = Apple Development: Created via API (O1), OU = ABCDE12345"
  },
  "TOK_ZERO": {
    "serial": "0000",
    "subject": "subject= /CN=Apple Development: Created via API (Z1)"
  },
  "TOK_SLASH_SPOOF": {
    "serial": "1234",
    "subject": "subject=O=Example/CN=Apple Development: Created via API (S1)"
  },
  "TOK_MIXED_CN": {
    "serial": "5678",
    "subject": "subject= /CN=Apple Development: Jane Doe (P1)/CN=Apple Development: Created via API (S2)"
  },
  "TOK_BAD_PEM": {
    "rc": 1
  },
  "TOK_THIRD": {
    "serial": "0000c0ffee",
    "subject": "subject=CN=Apple Development: Created via API (T3), OU=ABCDE12345"
  }
}
JSON

run_archive_asc() {
  local path_val="$1" key_path="$2" case_dir="$3"
  shift 3
  env \
    PATH="${path_val}" \
    TMPDIR="${WORK_DIR}" \
    DEVELOPMENT_TEAM="ABCDE12345" \
    ASC_API_KEY_ID="KEYID12345" \
    ASC_API_ISSUER_ID="00000000-0000-4000-8000-000000000000" \
    ASC_API_KEY_PATH="${key_path}" \
    STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' \
    STUB_SDK_VER="27.2" \
    STUB_ASC_STATE_FILE="${case_dir}/state.json" \
    STUB_ASC_REQ_LOG="${case_dir}/reqs.jsonl" \
    STUB_KEYCHAIN_FILE="${case_dir}/keychain.pem" \
    STUB_SECURITY_LOG="${case_dir}/security.log" \
    STUB_X509_MAP_FILE="${ASC_X509_MAP}" \
    bash "${ARCHIVE_SCRIPT}" --skip-web-sync --output-dir "${case_dir}/out" ${1+"$@"} 2>&1
}

summarize_asc_reqs() {
  local req_log="$1" mode="$2" out_file="$3"
  "${REAL_PYTHON3}" - "${req_log}" "${mode}" > "${out_file}" <<'PY'
import json, pathlib, sys
p = pathlib.Path(sys.argv[1])
mode = sys.argv[2]
rows = [json.loads(ln) for ln in p.read_text(encoding="utf-8").splitlines() if ln.strip()] if p.exists() else []
if mode == "deletes":
    print(",".join(r["url"].rsplit("/", 1)[-1] for r in rows if r["method"] == "DELETE"))
elif mode == "count":
    print(len(rows))
elif mode == "methods_urls":
    for r in rows:
        print(f"{r['method']} {r['url']}")
elif mode == "jwt_all_ok":
    bad = [r["jwt_reason"] for r in rows if not r.get("jwt_ok")]
    print("ok" if not bad else ";".join(bad))
PY
}

# 15e-1. LibreSSL & OpenSSL 1.1 subject formats, leading-zero/case/all-zero serials,
# spoofed/mixed CNs, unreadable PEM, and empty pre-archive snapshot (unconditional).
c1="${ASC_TEST_DIR}/c1_formats"
mkdir -p "${c1}"
: > "${c1}/keychain.pem"
: > "${c1}/reqs.jsonl"
: > "${c1}/security.log"
cat > "${c1}/state.json" <<JSON
{"routes": {"GET ${ASC_CERTS_URL}": {"status": 200, "body": {"data": []}}}}
JSON
cat > "${c1}/post_state.json" <<JSON
{
  "routes": {
    "GET ${ASC_CERTS_URL}": {
      "status": 200,
      "body": {
        "data": [
          {"type": "certificates", "id": "ID_LIBRESSL", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "A1B"}},
          {"type": "certificates", "id": "ID_OSSL11", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "0000deadbeef"}},
          {"type": "certificates", "id": "ID_ZERO_A", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "0"}},
          {"type": "certificates", "id": "ID_ZERO_B", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "0000"}},
          {"type": "certificates", "id": "ID_SLASH_SPOOF", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "1234"}},
          {"type": "certificates", "id": "ID_MIXED_CN", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "5678"}},
          {"type": "certificates", "id": "ID_CONCURRENT", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "CAFEBABE"}},
          {"type": "certificates", "id": "ID_DIST", "attributes": {"certificateType": "DISTRIBUTION", "serialNumber": "a1b"}}
        ]
      }
    }
  }
}
JSON
: > "${c1}/post_keychain.pem"
for tok in TOK_LIBRESSL TOK_OSSL11 TOK_ZERO TOK_SLASH_SPOOF TOK_MIXED_CN TOK_BAD_PEM; do
  write_fake_pem "${c1}/post_keychain.pem" "${tok}"
done
cat > "${c1}/hook.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
cp "${c1}/post_keychain.pem" "${c1}/keychain.pem"
cp "${c1}/post_state.json" "${c1}/state.json"
EOF
rc=0
out="$(GITHUB_ACTIONS=true CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 STUB_ARCHIVE_HOOK="${c1}/hook.sh" \
  run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${c1}")" || rc=$?
summarize_asc_reqs "${c1}/reqs.jsonl" deletes "${c1}/deletes.txt"
summarize_asc_reqs "${c1}/reqs.jsonl" jwt_all_ok "${c1}/jwt.txt"
assert_eq "cert cleanup (LibreSSL/OpenSSL 1.1 formats) exits 0" "0" "${rc}"
assert_eq "cert cleanup revokes only normalized LibreSSL/OpenSSL 1.1 API dev certs" \
  "ID_LIBRESSL,ID_OSSL11" "$(cat "${c1}/deletes.txt")"
assert_eq "cert cleanup sends valid ES256 JWT claims" "ok" "$(cat "${c1}/jwt.txt")"
assert_contains "cert cleanup logs revoked ID_LIBRESSL and normalized serial" \
  "Revoked ephemeral DEVELOPMENT certificate (id=ID_LIBRESSL, serial=a1b)." "${out}"
assert_contains "cert cleanup logs revoked ID_OSSL11 and normalized serial" \
  "Revoked ephemeral DEVELOPMENT certificate (id=ID_OSSL11, serial=deadbeef)." "${out}"

# 15e-2. Safe no-op when no local cert is minted during archive.
c2="${ASC_TEST_DIR}/c2_noop"
mkdir -p "${c2}"
: > "${c2}/keychain.pem"
: > "${c2}/reqs.jsonl"
: > "${c2}/security.log"
cat > "${c2}/state.json" <<JSON
{"routes": {"GET ${ASC_CERTS_URL}": {"status": 200, "body": {"data": [{"type": "certificates", "id": "ID_EXISTING", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "AA11"}} ]}}}}
JSON
rc=0
out="$(GITHUB_ACTIONS=true CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 \
  run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${c2}")" || rc=$?
summarize_asc_reqs "${c2}/reqs.jsonl" methods_urls "${c2}/reqs.txt"
assert_eq "cert cleanup no-op exits 0" "0" "${rc}"
assert_eq "cert cleanup no-op performs only pre-archive snapshot GET (0 DELETEs)" \
  "GET ${ASC_CERTS_URL}" "$(cat "${c2}/reqs.txt")"
assert_contains "cert cleanup no-op logs skip message" \
  "No newly minted ephemeral Development certificate to revoke." "${out}"

# 15e-3. Safe no-op outside GitHub Actions (unset, CI=true alone, GITHUB_ACTIONS=false) and on --dry-run.
for guard_case in "unset" "ci_only" "gha_false" "dry_run"; do
  cg="${ASC_TEST_DIR}/c3_${guard_case}"
  mkdir -p "${cg}"
  : > "${cg}/keychain.pem"
  : > "${cg}/reqs.jsonl"
  : > "${cg}/security.log"
  printf '{"routes": {}}\n' > "${cg}/state.json"
  rc=0
  case "${guard_case}" in
    unset)
      out="$(IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${cg}")" || rc=$?
      ;;
    ci_only)
      out="$(CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${cg}")" || rc=$?
      ;;
    gha_false)
      out="$(GITHUB_ACTIONS=false CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${cg}")" || rc=$?
      ;;
    dry_run)
      out="$(GITHUB_ACTIONS=true CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${cg}" --dry-run)" || rc=$?
      ;;
  esac
  summarize_asc_reqs "${cg}/reqs.jsonl" count "${cg}/count.txt"
  assert_eq "cert cleanup guard (${guard_case}) exits 0" "0" "${rc}"
  assert_eq "cert cleanup guard (${guard_case}) makes 0 ASC requests" "0" "$(cat "${cg}/count.txt")"
  assert_eq "cert cleanup guard (${guard_case}) makes 0 security calls" "" "$(cat "${cg}/security.log")"
done

# 15e-4. Fail-closed snapshot/sweep: HTTP 500, HTTP 404, cross-origin links.next, and missing cert id.
for snap_case in "http_500" "http_404" "bad_next" "missing_id"; do
  cs="${ASC_TEST_DIR}/c4_${snap_case}"
  mkdir -p "${cs}"
  : > "${cs}/keychain.pem"
  : > "${cs}/reqs.jsonl"
  : > "${cs}/security.log"
  case "${snap_case}" in
    http_500)
      cat > "${cs}/state.json" <<JSON
{"routes": {"GET ${ASC_CERTS_URL}": {"status": 500, "body": {"errors": [{"title": "Server Error"}]}}}}
JSON
      ;;
    http_404)
      cat > "${cs}/state.json" <<JSON
{"routes": {"GET ${ASC_CERTS_URL}": {"status": 404, "body": {"errors": [{"title": "Not Found"}]}}}}
JSON
      ;;
    bad_next)
      cat > "${cs}/state.json" <<JSON
{"routes": {"GET ${ASC_CERTS_URL}": {"status": 200, "body": {"data": [], "links": {"next": "https://evil.example.com/v1/certificates?cursor=2"}}}}}
JSON
      ;;
    missing_id)
      cat > "${cs}/state.json" <<JSON
{"routes": {"GET ${ASC_CERTS_URL}": {"status": 200, "body": {"data": [{"type": "certificates", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "11"}}]}}}}
JSON
      ;;
  esac
  cat > "${cs}/hook.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
cp "${c1}/post_keychain.pem" "${cs}/keychain.pem"
cp "${c1}/post_state.json" "${cs}/state.json"
EOF
  rc=0
  out="$(GITHUB_ACTIONS=true CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 STUB_ARCHIVE_HOOK="${cs}/hook.sh" \
    run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${cs}")" || rc=$?
  summarize_asc_reqs "${cs}/reqs.jsonl" methods_urls "${cs}/reqs.txt"
  assert_eq "snapshot failure (${snap_case}) preserves exit 0" "0" "${rc}"
  assert_eq "snapshot failure (${snap_case}) performs no follow-up GET or DELETE" \
    "GET ${ASC_CERTS_URL}" "$(cat "${cs}/reqs.txt")"
  assert_contains "snapshot failure (${snap_case}) logs warning" \
    "warning: could not snapshot DEVELOPMENT certificates" "${out}"
done

# 15e-5. Preserve green upload (exit 0) across DELETE 500/404/204, post-GET 503,
# security failure, and hard helper crash.
c5="${ASC_TEST_DIR}/c5_delete_mixed"
mkdir -p "${c5}"
: > "${c5}/keychain.pem"
: > "${c5}/reqs.jsonl"
: > "${c5}/security.log"
cat > "${c5}/state.json" <<JSON
{"routes": {"GET ${ASC_CERTS_URL}": {"status": 200, "body": {"data": []}}}}
JSON
cat > "${c5}/post_state.json" <<JSON
{
  "routes": {
    "GET ${ASC_CERTS_URL}": {
      "status": 200,
      "body": {
        "data": [
          {"type": "certificates", "id": "ID_FIRST", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "a1b"}},
          {"type": "certificates", "id": "ID_SECOND", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "deadbeef"}},
          {"type": "certificates", "id": "ID_THIRD", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "C0FFEE"}}
        ]
      }
    },
    "DELETE https://api.appstoreconnect.apple.com/v1/certificates/ID_FIRST": {
      "status": 500,
      "body": {"errors": [{"title": "Upstream Error", "detail": "retry later"}]}
    },
    "DELETE https://api.appstoreconnect.apple.com/v1/certificates/ID_SECOND": {"status": 404, "body": ""},
    "DELETE https://api.appstoreconnect.apple.com/v1/certificates/ID_THIRD": {"status": 204, "body": ""}
  }
}
JSON
: > "${c5}/post_keychain.pem"
for tok in TOK_LIBRESSL TOK_OSSL11 TOK_THIRD; do
  write_fake_pem "${c5}/post_keychain.pem" "${tok}"
done
cat > "${c5}/hook.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
cp "${c5}/post_keychain.pem" "${c5}/keychain.pem"
cp "${c5}/post_state.json" "${c5}/state.json"
EOF
rc=0
out="$(GITHUB_ACTIONS=true CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 STUB_ARCHIVE_HOOK="${c5}/hook.sh" \
  run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${c5}")" || rc=$?
summarize_asc_reqs "${c5}/reqs.jsonl" deletes "${c5}/deletes.txt"
assert_eq "DELETE 500/404/204 preserves exit 0" "0" "${rc}"
assert_eq "DELETE continues past 500 and 404 to revoke remaining cert" \
  "ID_FIRST,ID_SECOND,ID_THIRD" "$(cat "${c5}/deletes.txt")"
assert_contains "DELETE 500 logs warning" "warning: could not revoke ephemeral DEVELOPMENT certificate (id=ID_FIRST" "${out}"
assert_contains "DELETE 404 logs already absent" "already absent (id=ID_SECOND, serial=deadbeef)." "${out}"
assert_contains "DELETE 204 logs revoked" "Revoked ephemeral DEVELOPMENT certificate (id=ID_THIRD, serial=c0ffee)." "${out}"

for err_case in "post_get_503" "security_fail" "helper_crash"; do
  ce="${ASC_TEST_DIR}/c5_${err_case}"
  mkdir -p "${ce}"
  : > "${ce}/keychain.pem"
  : > "${ce}/reqs.jsonl"
  : > "${ce}/security.log"
  printf '0' > "${ce}/sec_rc"
  cat > "${ce}/state.json" <<JSON
{"routes": {"GET ${ASC_CERTS_URL}": {"status": 200, "body": {"data": []}}}}
JSON
  if [[ "${err_case}" == "post_get_503" ]]; then
    cat > "${ce}/post_state.json" <<JSON
{"routes": {"GET ${ASC_CERTS_URL}": {"status": 503, "body": {"errors": [{"title": "Unavailable"}]}}}}
JSON
  else
    cp "${c1}/post_state.json" "${ce}/post_state.json"
  fi
  cat > "${ce}/hook.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
cp "${c1}/post_keychain.pem" "${ce}/keychain.pem"
cp "${ce}/post_state.json" "${ce}/state.json"
if [[ "${err_case}" == "security_fail" ]]; then
  printf '44' > "${ce}/sec_rc"
fi
EOF
  crash_flag=0
  if [[ "${err_case}" == "helper_crash" ]]; then
    crash_flag=1
  fi
  rc=0
  out="$(GITHUB_ACTIONS=true CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 \
    STUB_ARCHIVE_HOOK="${ce}/hook.sh" STUB_SECURITY_RC_FILE="${ce}/sec_rc" \
    STUB_ASC_CRASH_REVOKE="${crash_flag}" \
    run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${ce}")" || rc=$?
  summarize_asc_reqs "${ce}/reqs.jsonl" deletes "${ce}/deletes.txt"
  assert_eq "cleanup error (${err_case}) preserves exit 0" "0" "${rc}"
  assert_eq "cleanup error (${err_case}) performs 0 DELETEs" "" "$(cat "${ce}/deletes.txt")"
  assert_contains "cleanup error (${err_case}) logs warning" "warning:" "${out}"
done

# 15e-6. Preserve non-zero exit codes: archive exit 65 (revoke ok & revoke 500) and SIGTERM (143).
for fail_case in "rc65_ok" "rc65_del500" "sigterm"; do
  cf="${ASC_TEST_DIR}/c6_${fail_case}"
  mkdir -p "${cf}"
  : > "${cf}/keychain.pem"
  : > "${cf}/reqs.jsonl"
  : > "${cf}/security.log"
  : > "${cf}/post_keychain.pem"
  write_fake_pem "${cf}/post_keychain.pem" "TOK_LIBRESSL"
  cat > "${cf}/state.json" <<JSON
{"routes": {"GET ${ASC_CERTS_URL}": {"status": 200, "body": {"data": []}}}}
JSON
  del_status=204
  if [[ "${fail_case}" == "rc65_del500" ]]; then
    del_status=500
  fi
  cat > "${cf}/post_state.json" <<JSON
{
  "default_delete": {"status": ${del_status}, "body": ""},
  "routes": {
    "GET ${ASC_CERTS_URL}": {
      "status": 200,
      "body": {"data": [{"type": "certificates", "id": "ID_FAIL_DEV", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "0A1B"}}]}
    }
  }
}
JSON
  cat > "${cf}/hook.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
cp "${cf}/post_keychain.pem" "${cf}/keychain.pem"
cp "${cf}/post_state.json" "${cf}/state.json"
EOF
  rc=0
  if [[ "${fail_case}" == "sigterm" ]]; then
    out="$(GITHUB_ACTIONS=true CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 \
      STUB_ARCHIVE_HOOK="${cf}/hook.sh" STUB_ARCHIVE_SIGNAL_PARENT="TERM" \
      run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${cf}")" || rc=$?
    assert_eq "SIGTERM exits 143" "143" "${rc}"
    assert_eq "SIGTERM revokes newly minted cert exactly once" "ID_FAIL_DEV" \
      "$(summarize_asc_reqs "${cf}/reqs.jsonl" deletes "${cf}/deletes.txt" && cat "${cf}/deletes.txt")"
  else
    out="$(GITHUB_ACTIONS=true CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 \
      STUB_ARCHIVE_HOOK="${cf}/hook.sh" STUB_ARCHIVE_RC="65" \
      run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${cf}")" || rc=$?
    summarize_asc_reqs "${cf}/reqs.jsonl" deletes "${cf}/deletes.txt"
    assert_eq "archive failure (${fail_case}) preserves exit 65" "65" "${rc}"
    assert_eq "archive failure (${fail_case}) attempts DELETE of newly minted cert" \
      "ID_FAIL_DEV" "$(cat "${cf}/deletes.txt")"
    if [[ "${fail_case}" == "rc65_del500" ]]; then
      assert_contains "archive failure (rc65_del500) logs revoke warning" "warning: could not revoke" "${out}"
    fi
  fi
done

# 15e-7. Real openssl end-to-end: real EC P-256 ES256 JWT verification, real X.509 certs,
# paginated pre-archive snapshot, pre-local/personal/Distribution/concurrent/traversal
# exclusions, deduplication, ordering, and ensure_asc_bundle_id regression.
if [[ -n "${REAL_OPENSSL}" ]]; then
  cr="${ASC_TEST_DIR}/c7_real_openssl"
  mkdir -p "${cr}"
  "${REAL_OPENSSL}" genpkey -algorithm EC -pkeyopt ec_paramgen_curve:prime256v1 -out "${cr}/key.p8" >/dev/null 2>&1
  chmod 0600 "${cr}/key.p8"
  "${REAL_OPENSSL}" pkey -in "${cr}/key.p8" -pubout -out "${cr}/pub.pem" >/dev/null 2>&1

  append_real_cert() {
    local dest="$1" serial_hex="$2" subj="$3"
    local tmp_pem="${cr}/one.pem"
    "${REAL_OPENSSL}" req -x509 -new -key "${cr}/key.p8" -sha256 -days 1 \
      -set_serial "${serial_hex}" -subj "${subj}" -out "${tmp_pem}" >/dev/null 2>&1
    printf 'SHA-256 hash: 1111111111111111111111111111111111111111111111111111111111111111\n' >> "${dest}"
    printf 'SHA-1 hash: 1111111111111111111111111111111111111111\n' >> "${dest}"
    cat "${tmp_pem}" >> "${dest}"
    rm -f "${tmp_pem}"
  }

  : > "${cr}/keychain.pem"
  append_real_cert "${cr}/keychain.pem" "0x00112233" "/CN=Apple Development: Created via API (PRELOC1)/OU=ABCDE12345/O=Example/C=US"

  cp "${cr}/keychain.pem" "${cr}/post_keychain.pem"
  append_real_cert "${cr}/post_keychain.pem" "0x00223344" "/CN=Apple Development: Created via API (PREASC1)/OU=ABCDE12345/O=Example/C=US"
  append_real_cert "${cr}/post_keychain.pem" "0x00334455" "/CN=Apple Development: Created via API (PREASC2)/OU=ABCDE12345/O=Example/C=US"
  append_real_cert "${cr}/post_keychain.pem" "0x000a1b2c3d" "/CN=Apple Development: Created via API (NEWDEV1)/OU=ABCDE12345/O=Example/C=US"
  append_real_cert "${cr}/post_keychain.pem" "0x0000f00d42" "/CN=Apple Development: Created via API (NEWIOS1)/OU=ABCDE12345/O=Example/C=US"
  append_real_cert "${cr}/post_keychain.pem" "0x00445566" "/CN=Apple Development: Jane Doe (PERS123)/OU=ABCDE12345/O=Example/C=US"
  append_real_cert "${cr}/post_keychain.pem" "0x00556677" "/CN=Apple Development: Jane Doe (PERS456)/OU=ABCDE12345/O=Created via API/C=US"
  append_real_cert "${cr}/post_keychain.pem" "0x00667788" "/CN=Apple Distribution: Created via API (DIST123)/OU=ABCDE12345/O=Example/C=US"

  p2_url="https://api.appstoreconnect.apple.com/v1/certificates?cursor=p2&filter%5BcertificateType%5D=DEVELOPMENT,IOS_DEVELOPMENT&limit=200"
  asc_v1="https://api.appstoreconnect.apple.com/v1"
  prof_qs="fields%5Bprofiles%5D=name,profileState,profileType,profileContent&limit=200"
  host_url="${asc_v1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu&limit=200"
  la_url="${asc_v1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.LiveActivity&limit=200"
  nse_url="${asc_v1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.NotificationService&limit=200"
  share_url="${asc_v1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.share&limit=200"
  # Sign a real DER CMS-wrapped .mobileprovision fixture with openssl smime.
  "${REAL_OPENSSL}" req -x509 -new -key "${cr}/key.p8" -sha256 -days 1 \
    -subj "/CN=Test Profile Signer" -out "${cr}/signer.pem" >/dev/null 2>&1
  "${REAL_PYTHON3}" - "${cr}/host_prof.plist" <<'PY'
import pathlib, plistlib, sys
data = {
    "Name": "iOS Team Provisioning Profile: is.suo.impromptu",
    "ProvisionedDevices": ["SECRET_UDID_SHOULD_NOT_LOG"],
    "Entitlements": {
        "application-identifier": "ABCDE12345.is.suo.impromptu",
        "com.apple.security.application-groups": ["group.is.suo.impromptu"],
    },
}
pathlib.Path(sys.argv[1]).write_bytes(plistlib.dumps(data, fmt=plistlib.FMT_XML))
PY
  "${REAL_OPENSSL}" smime -sign -nodetach -binary -md sha256 \
    -in "${cr}/host_prof.plist" -signer "${cr}/signer.pem" -inkey "${cr}/key.p8" \
    -outform DER -out "${cr}/host_prof.mobileprovision" >/dev/null
  "${REAL_PYTHON3}" - "${cr}/host_prof.mobileprovision" > "${cr}/host_prof.b64" <<'PY'
import base64, pathlib, sys
sys.stdout.write(base64.b64encode(pathlib.Path(sys.argv[1]).read_bytes()).decode("ascii"))
PY
  host_prof_b64="$(cat "${cr}/host_prof.b64")"
  cat > "${cr}/state.json" <<JSON
{
  "routes": {
    "GET ${host_url}": {
      "status": 200,
      "body": {"data": [{"id": "BID_HOST", "attributes": {"identifier": "is.suo.impromptu", "platform": "IOS"}}]}
    },
    "GET ${asc_v1}/bundleIds/BID_HOST/bundleIdCapabilities?limit=200": {
      "status": 200,
      "body": {"data": [{"id": "BID_HOST_APP_GROUPS", "attributes": {"capabilityType": "APP_GROUPS"}}]}
    },
    "GET ${asc_v1}/bundleIds/BID_HOST/profiles?${prof_qs}": {
      "status": 200,
      "body": {"data": [{"id": "PROF_HOST", "attributes": {"name": "iOS Team Provisioning Profile: is.suo.impromptu", "profileState": "ACTIVE", "profileType": "IOS_APP_DEVELOPMENT", "profileContent": "${host_prof_b64}"}}]}
    },
    "GET ${la_url}": {
      "status": 200,
      "body": {"data": [{"id": "BID_LA", "attributes": {"identifier": "is.suo.impromptu.LiveActivity", "platform": "IOS"}}]}
    },
    "GET ${nse_url}": {"status": 200, "body": {"data": []}},
    "GET ${asc_v1}/bundleIds/BID_NSE/bundleIdCapabilities?limit=200": {"status": 200, "body": {"data": []}},
    "GET ${asc_v1}/bundleIds/BID_NSE/profiles?${prof_qs}": {"status": 200, "body": {"data": []}},
    "GET ${share_url}": {
      "status": 200,
      "body": {"data": [{"id": "BID_SHARE", "attributes": {"identifier": "is.suo.impromptu.share", "platform": "IOS"}}]}
    },
    "GET ${asc_v1}/bundleIds/BID_SHARE/bundleIdCapabilities?limit=200": {"status": 200, "body": {"data": []}},
    "GET ${asc_v1}/bundleIds/BID_SHARE/profiles?${prof_qs}": {"status": 200, "body": {"data": []}},
    "POST ${asc_v1}/bundleIds": {"status": 201, "body": {"data": {"id": "BID_NSE"}}},
    "POST ${asc_v1}/bundleIdCapabilities": [
      {"status": 201, "body": {"data": {"id": "BID_NSE_APP_GROUPS"}}},
      {"status": 201, "body": {"data": {"id": "BID_SHARE_APP_GROUPS"}}}
    ],
    "GET ${ASC_CERTS_URL}": {
      "status": 200,
      "body": {
        "data": [{"type": "certificates", "id": "ID_PRE_P1", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "223344"}}],
        "links": {"next": "${p2_url}"}
      }
    },
    "GET ${p2_url}": {
      "status": 200,
      "body": {
        "data": [{"type": "certificates", "id": "ID_PRE_P2", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "334455"}}]
      }
    }
  }
}
JSON
  cat > "${cr}/post_state.json" <<JSON
{
  "routes": {
    "GET ${ASC_CERTS_URL}": {
      "status": 200,
      "body": {
        "data": [
          {"type": "certificates", "id": "ID_PRE_LOCAL", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "112233"}},
          {"type": "certificates", "id": "ID_PRE_P1", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "223344"}},
          {"type": "certificates", "id": "ID_PRE_P2", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "334455"}},
          {"type": "certificates", "id": "ID_NEW_DEV", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "00000a1B2c3D"}},
          {"type": "certificates", "id": "ID_NEW_DEV", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "A1B2C3D"}},
          {"type": "certificates", "id": "ID_NEW_IOS_DEV", "attributes": {"certificateType": "IOS_DEVELOPMENT", "serialNumber": "F00D42"}},
          {"type": "certificates", "id": "ID_PERSONAL", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "445566"}},
          {"type": "certificates", "id": "ID_ORG_SPOOF", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "556677"}},
          {"type": "certificates", "id": "ID_DIST_SUBJ", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "667788"}},
          {"type": "certificates", "id": "ID_CONCURRENT", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "99887766"}},
          {"type": "certificates", "id": "ID_DIST", "attributes": {"certificateType": "DISTRIBUTION", "serialNumber": "a1b2c3d"}},
          {"type": "certificates", "id": "ID_IOS_DIST", "attributes": {"certificateType": "IOS_DISTRIBUTION", "serialNumber": "a1b2c3d"}},
          {"type": "certificates", "id": "ID_MAC_DIST", "attributes": {"certificateType": "MAC_APP_DISTRIBUTION", "serialNumber": "a1b2c3d"}},
          {"type": "certificates", "id": "ID_DEV_ID", "attributes": {"certificateType": "DEVELOPER_ID_APPLICATION", "serialNumber": "a1b2c3d"}},
          {"type": "profiles", "id": "ID_WRONG_TYPE", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "a1b2c3d"}},
          {"type": "certificates", "id": "../bundleIds/EVIL", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "a1b2c3d"}},
          {"type": "certificates", "id": "ID_BAD_SERIAL", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "not-hex"}},
          {"type": "certificates", "id": "ID_ZERO_SERIAL", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "0000"}}
        ]
      }
    }
  }
}
JSON
  cat > "${cr}/hook.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
cp "${cr}/post_keychain.pem" "${cr}/keychain.pem"
cp "${cr}/post_state.json" "${cr}/state.json"
EOF
  : > "${cr}/reqs.jsonl"
  : > "${cr}/security.log"
  : > "${cr}/order.log"
  rc=0
  out="$(GITHUB_ACTIONS=true CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=0 \
    STUB_ARCHIVE_HOOK="${cr}/hook.sh" STUB_LOG="${cr}/order.log" \
    STUB_ASC_PUBKEY="${cr}/pub.pem" STUB_REAL_OPENSSL="${REAL_OPENSSL}" \
    run_archive_asc "${ASC_REAL_PATH}" "${cr}/key.p8" "${cr}")" || rc=$?
  summarize_asc_reqs "${cr}/reqs.jsonl" deletes "${cr}/deletes.txt"
  summarize_asc_reqs "${cr}/reqs.jsonl" jwt_all_ok "${cr}/jwt.txt"
  "${REAL_PYTHON3}" - "${cr}/order.log" "${ASC_CERTS_URL}" "${p2_url}" > "${cr}/order_check.txt" <<'PY'
import pathlib, sys
lines = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8").splitlines()
p1, p2 = sys.argv[2], sys.argv[3]
def first_idx(prefix):
    for i, ln in enumerate(lines):
        if ln.startswith(prefix):
            return i
    raise AssertionError(f"missing {prefix!r} in {lines}")
i_p1 = first_idx(f"ASC GET {p1}")
i_p2 = first_idx(f"ASC GET {p2}")
i_arch = first_idx("xcodebuild archive ")
i_exp = first_idx("xcodebuild -exportArchive ")
i_del1 = first_idx("ASC DELETE https://api.appstoreconnect.apple.com/v1/certificates/ID_NEW_DEV")
i_del2 = first_idx("ASC DELETE https://api.appstoreconnect.apple.com/v1/certificates/ID_NEW_IOS_DEV")
assert i_p1 < i_p2 < i_arch < i_exp < i_del1 < i_del2, (i_p1, i_p2, i_arch, i_exp, i_del1, i_del2)
print("ok")
PY
  assert_eq "real-openssl cert cleanup exits 0" "0" "${rc}"
  assert_eq "real-openssl ES256 JWT signatures verify cryptographically" "ok" "$(cat "${cr}/jwt.txt")"
  assert_eq "real-openssl revokes strictly newly minted local API dev certs (deduped)" \
    "ID_NEW_DEV,ID_NEW_IOS_DEV" "$(cat "${cr}/deletes.txt")"
  assert_eq "real-openssl snapshots before archive and revokes after exportArchive" \
    "ok" "$(cat "${cr}/order_check.txt")"
  assert_contains "real-openssl logs paginated snapshot count" \
    "Snapshotted 2 existing DEVELOPMENT certificate(s)" "${out}"
  assert_contains "real-openssl logs revoked DEVELOPMENT cert" \
    "Revoked ephemeral DEVELOPMENT certificate (id=ID_NEW_DEV, serial=a1b2c3d)." "${out}"
  assert_contains "real-openssl logs revoked IOS_DEVELOPMENT cert" \
    "Revoked ephemeral IOS_DEVELOPMENT certificate (id=ID_NEW_IOS_DEV, serial=f00d42)." "${out}"
  assert_contains "shared ASC helper still verifies existing Bundle ID" \
    "Verified Live Activity Bundle ID: is.suo.impromptu.LiveActivity (id=BID_LA)" "${out}"
  assert_contains "shared ASC helper still registers missing Bundle ID" \
    "Registered Notification Service Bundle ID: is.suo.impromptu.NotificationService (id=BID_NSE)" "${out}"
  assert_contains "shared ASC helper prints direct App Groups portal edit URL on new registration" \
    "https://developer.apple.com/account/resources/identifiers/bundleId/edit/BID_NSE" "${out}"
  assert_contains "shared ASC helper verifies Share Extension Bundle ID" \
    "Verified Share Bundle ID: is.suo.impromptu.share (id=BID_SHARE)" "${out}"
  assert_contains "shared ASC helper verifies real CMS-signed host App Group profile" \
    "Verified App Group 'group.is.suo.impromptu' in ACTIVE provisioning profile for is.suo.impromptu" "${out}"
  assert_not_contains "shared ASC helper omits portal URL when host ACTIVE profile has App Group" \
    "bundleId/edit/BID_HOST" "${out}"
  assert_contains "shared ASC helper enables APP_GROUPS on existing Share Bundle ID" \
    "Enabled APP_GROUPS capability on is.suo.impromptu.share (id=BID_SHARE_APP_GROUPS)" "${out}"
  assert_contains "shared ASC helper prints portal edit URL for existing unbound Share Bundle ID" \
    "https://developer.apple.com/account/resources/identifiers/bundleId/edit/BID_SHARE" "${out}"
  assert_not_contains "shared ASC helper hits zero unmapped routes in real-openssl preflight" \
    "preflight skipped" "${out}"
  assert_not_contains "shared ASC helper never logs raw profile UDIDs" \
    "SECRET_UDID_SHOULD_NOT_LOG" "${out}"
  assert_not_contains "cert cleanup never logs Bearer header" "Bearer " "${out}"
  assert_not_contains "cert cleanup never logs JWT token" "eyJ" "${out}"
fi

# 15e-8. Pre-archive stale 'Created via API' Development cert sweep: 3-page pagination,
# strict DEVELOPMENT/IOS_DEVELOPMENT + label filter, human/Distribution/spoofed/mixed/
# pre-local/traversal/type exclusions, dedup, ordering before archive, sanitized
# secret-free logging, and preserved EXIT-trap revocation of a newly minted cert.
c8="${ASC_TEST_DIR}/c8_sweep_filter_paginated"
mkdir -p "${c8}"
: > "${c8}/keychain.pem"
write_fake_pem "${c8}/keychain.pem" "TOK_OSSL11"
cp "${c8}/keychain.pem" "${c8}/post_keychain.pem"
write_fake_pem "${c8}/post_keychain.pem" "TOK_LIBRESSL"
: > "${c8}/reqs.jsonl"
: > "${c8}/security.log"
: > "${c8}/order.log"
c8_p2="https://api.appstoreconnect.apple.com/v1/certificates?cursor=sw2&filter%5BcertificateType%5D=DEVELOPMENT,IOS_DEVELOPMENT&limit=200"
c8_p3="https://api.appstoreconnect.apple.com/v1/certificates?cursor=sw3&filter%5BcertificateType%5D=DEVELOPMENT,IOS_DEVELOPMENT&limit=200"
cat > "${c8}/state.json" <<JSON
{
  "routes": {
    "GET ${ASC_CERTS_URL}": {
      "status": 200,
      "body": {
        "data": [
          {"type": "certificates", "id": "ID_STALE_DEV_1", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API", "displayName": "Created via API", "expirationDate": "2027-12-01T00:00:00.000+00:00", "serialNumber": "1001", "certificateContent": "CERT_BLOB_SENTINEL"}},
          {"type": "certificates", "id": "ID_STALE_DEV_SUFFIX", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API (ABCDE12345)", "displayName": "Created via API (ABCDE12345)", "expirationDate": "2027-12-02T00:00:00.000+00:00", "serialNumber": "1002"}},
          {"type": "certificates", "id": "ID_STALE_NAME_ONLY", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API", "displayName": null, "expirationDate": null, "serialNumber": null}},
          {"type": "certificates", "id": "ID_HUMAN_DANIEL", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Daniel Suo", "displayName": "Daniel Suo", "expirationDate": "2027-12-01T00:00:00.000+00:00", "serialNumber": "2001"}},
          {"type": "certificates", "id": "ID_HUMAN_JANE_IOS", "attributes": {"certificateType": "IOS_DEVELOPMENT", "name": "iPhone Developer: Jane Doe (PERS123)", "displayName": "Jane Doe", "serialNumber": "2002"}},
          {"type": "certificates", "id": "ID_HUMAN_SPOOF_SUBSTR", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Daniel Suo (Created via API)", "displayName": "Daniel Suo (Created via API)"}},
          {"type": "certificates", "id": "ID_HUMAN_SPOOF_PAREN", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API (Daniel Suo)", "displayName": "Created via API"}},
          {"type": "certificates", "id": "ID_MIXED_NAME_HUMAN", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Daniel Suo", "displayName": "Created via API"}},
          {"type": "certificates", "id": "ID_MIXED_DISP_HUMAN", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API", "displayName": "Daniel Suo"}},
          {"type": "certificates", "id": "ID_DIST_PREFIX_DEV", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Distribution: Created via API", "displayName": "Created via API"}},
          {"type": "certificates", "id": "ID_EMPTY_LABELS", "attributes": {"certificateType": "DEVELOPMENT", "name": "", "displayName": "   "}},
          {"type": "certificates", "id": "ID_NONSTR_NAME", "attributes": {"certificateType": "DEVELOPMENT", "name": 12345, "displayName": "Created via API"}}
        ],
        "links": {"next": "${c8_p2}"}
      }
    },
    "GET ${c8_p2}": {
      "status": 200,
      "body": {
        "data": [
          {"type": "certificates", "id": "ID_STALE_DEV_1", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API", "displayName": "Created via API", "expirationDate": "2027-12-01T00:00:00.000+00:00", "serialNumber": "1001"}},
          {"type": "certificates", "id": "ID_STALE_IOS_DEV", "attributes": {"certificateType": "IOS_DEVELOPMENT", "name": "iOS Development: Created via API", "displayName": "Created via API", "expirationDate": "2027-12-03T00:00:00.000+00:00"}},
          {"type": "certificates", "id": "ID_STALE_IPHONE_DEV", "attributes": {"certificateType": "IOS_DEVELOPMENT", "name": "iPhone Developer: Created via API", "displayName": "Created via API", "expirationDate": "2027-12-04T00:00:00.000+00:00"}},
          {"type": "certificates", "id": "ID_DIST_API", "attributes": {"certificateType": "DISTRIBUTION", "name": "Apple Development: Created via API", "displayName": "Created via API"}},
          {"type": "certificates", "id": "ID_IOS_DIST_API", "attributes": {"certificateType": "IOS_DISTRIBUTION", "name": "Apple Development: Created via API", "displayName": "Created via API"}},
          {"type": "certificates", "id": "ID_MAC_APP_DIST_API", "attributes": {"certificateType": "MAC_APP_DISTRIBUTION", "name": "Created via API", "displayName": "Created via API"}},
          {"type": "certificates", "id": "ID_MAC_INST_DIST_API", "attributes": {"certificateType": "MAC_INSTALLER_DISTRIBUTION", "name": "Created via API", "displayName": "Created via API"}},
          {"type": "certificates", "id": "ID_MAC_APP_DEV_API", "attributes": {"certificateType": "MAC_APP_DEVELOPMENT", "name": "Created via API", "displayName": "Created via API"}},
          {"type": "certificates", "id": "ID_DEV_ID_APP_API", "attributes": {"certificateType": "DEVELOPER_ID_APPLICATION", "name": "Created via API", "displayName": "Created via API"}},
          {"type": "certificates", "id": "ID_DEV_ID_KEXT_API", "attributes": {"certificateType": "DEVELOPER_ID_KEXT", "name": "Created via API", "displayName": "Created via API"}},
          {"type": "certificates", "id": "ID_PASS_TYPE_API", "attributes": {"certificateType": "PASS_TYPE_ID", "name": "Created via API", "displayName": "Created via API"}},
          {"type": "certificates", "id": "ID_LOWER_TYPE_API", "attributes": {"certificateType": "development", "name": "Created via API", "displayName": "Created via API"}},
          {"type": "certificates", "id": "ID_LIST_TYPE_API", "attributes": {"certificateType": ["DEVELOPMENT"], "name": "Created via API", "displayName": "Created via API"}},
          {"type": "certificates", "id": "ID_NULL_TYPE_API", "attributes": {"certificateType": null, "name": "Created via API", "displayName": "Created via API"}}
        ],
        "links": {"next": "${c8_p3}"}
      }
    },
    "GET ${c8_p3}": {
      "status": 200,
      "body": {
        "data": [
          {"type": "certificates", "id": "ID_STALE_DISP_ONLY", "attributes": {"certificateType": "IOS_DEVELOPMENT", "displayName": "Created via API", "expirationDate": "2027-12-05\nINJECTED"}},
          {"type": "certificates", "id": "ID_PRE_LOCAL_API", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API", "displayName": "Created via API", "serialNumber": "0000DEADBEEF"}},
          {"type": "profiles", "id": "ID_WRONG_RES_TYPE", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API", "displayName": "Created via API"}},
          {"type": "certificates", "id": "../bundleIds/EVIL_SWEEP", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API", "displayName": "Created via API"}}
        ]
      }
    }
  }
}
JSON
cat > "${c8}/post_state.json" <<JSON
{
  "routes": {
    "GET ${ASC_CERTS_URL}": {
      "status": 200,
      "body": {
        "data": [
          {"type": "certificates", "id": "ID_STALE_DEV_1", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API", "displayName": "Created via API", "serialNumber": "A1B"}},
          {"type": "certificates", "id": "ID_MINTED_AFTER_SWEEP", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API", "displayName": "Created via API", "serialNumber": "A1B"}}
        ]
      }
    }
  }
}
JSON
cat > "${c8}/hook.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
cp "${c8}/post_keychain.pem" "${c8}/keychain.pem"
cp "${c8}/post_state.json" "${c8}/state.json"
EOF
rc=0
out="$(GITHUB_ACTIONS=true CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 \
  STUB_ARCHIVE_HOOK="${c8}/hook.sh" STUB_LOG="${c8}/order.log" \
  run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${c8}")" || rc=$?
summarize_asc_reqs "${c8}/reqs.jsonl" deletes "${c8}/deletes.txt"
summarize_asc_reqs "${c8}/reqs.jsonl" jwt_all_ok "${c8}/jwt.txt"
"${REAL_PYTHON3}" - "${c8}/order.log" "${ASC_CERTS_URL}" "${c8_p2}" "${c8_p3}" > "${c8}/order_check.txt" <<'PY'
import pathlib, sys
lines = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8").splitlines()
p1, p2, p3 = sys.argv[2:5]
base = "ASC DELETE https://api.appstoreconnect.apple.com/v1/certificates/"
def first_idx(prefix):
    for i, ln in enumerate(lines):
        if ln.startswith(prefix):
            return i
    raise AssertionError(f"missing {prefix!r} in {lines}")
stale_ids = [
    "ID_STALE_DEV_1",
    "ID_STALE_DEV_SUFFIX",
    "ID_STALE_NAME_ONLY",
    "ID_STALE_IOS_DEV",
    "ID_STALE_IPHONE_DEV",
    "ID_STALE_DISP_ONLY",
]
seq = [first_idx(f"ASC GET {p1}"), first_idx(f"ASC GET {p2}"), first_idx(f"ASC GET {p3}")]
seq.extend(first_idx(base + cid) for cid in stale_ids)
seq.extend([
    first_idx("xcodebuild archive "),
    first_idx("xcodebuild -exportArchive "),
    first_idx(base + "ID_MINTED_AFTER_SWEEP"),
])
assert seq == sorted(seq) and len(set(seq)) == len(seq), seq
print("ok")
PY
assert_eq "stale sweep (3-page filter) exits 0" "0" "${rc}"
assert_eq "stale sweep sends valid ES256 JWT claims" "ok" "$(cat "${c8}/jwt.txt")"
assert_eq "stale sweep revokes strictly eligible API dev certs (deduped) + newly minted on EXIT" \
  "ID_STALE_DEV_1,ID_STALE_DEV_SUFFIX,ID_STALE_NAME_ONLY,ID_STALE_IOS_DEV,ID_STALE_IPHONE_DEV,ID_STALE_DISP_ONLY,ID_MINTED_AFTER_SWEEP" \
  "$(cat "${c8}/deletes.txt")"
assert_eq "stale sweep deletes all 3 pages before xcodebuild archive and EXIT trap runs after export" \
  "ok" "$(cat "${c8}/order_check.txt")"
assert_contains "stale sweep logs DEVELOPMENT metadata" \
  "Revoked stale DEVELOPMENT certificate (id=ID_STALE_DEV_1, displayName=Created via API, expirationDate=2027-12-01T00:00:00.000+00:00)." "${out}"
assert_contains "stale sweep logs name fallback and unknown expirationDate" \
  "Revoked stale DEVELOPMENT certificate (id=ID_STALE_NAME_ONLY, displayName=Apple Development: Created via API, expirationDate=unknown)." "${out}"
assert_contains "stale sweep logs IOS_DEVELOPMENT metadata" \
  "Revoked stale IOS_DEVELOPMENT certificate (id=ID_STALE_IOS_DEV, displayName=Created via API, expirationDate=2027-12-03T00:00:00.000+00:00)." "${out}"
assert_contains "stale sweep sanitizes control chars in expirationDate" \
  "Revoked stale IOS_DEVELOPMENT certificate (id=ID_STALE_DISP_ONLY, displayName=Created via API, expirationDate=2027-12-05 INJECTED)." "${out}"
assert_contains "stale sweep logs accurate summary counts" \
  "Stale Development certificate sweep complete (inspected=30, eligible=6, revoked=6, already_absent=0, failed=0, skipped=0)." "${out}"
assert_contains "stale sweep preserves EXIT-trap revocation of newly minted cert" \
  "Revoked ephemeral DEVELOPMENT certificate (id=ID_MINTED_AFTER_SWEEP, serial=a1b)." "${out}"
assert_not_contains "stale sweep never logs Bearer header" "Bearer " "${out}"
assert_not_contains "stale sweep never logs JWT token" "eyJ" "${out}"
assert_not_contains "stale sweep never logs private key marker" "PRIVATE KEY" "${out}"
assert_not_contains "stale sweep never logs private key body" "Zml4dHVyZQ==" "${out}"
assert_not_contains "stale sweep never logs certificateContent" "CERT_BLOB_SENTINEL" "${out}"
assert_not_contains "stale sweep never logs API key ID" "KEYID12345" "${out}"

# 15e-9. Pre-archive stale sweep handles empty certificate list idempotently (0 DELETEs).
c9="${ASC_TEST_DIR}/c9_sweep_empty"
mkdir -p "${c9}"
: > "${c9}/keychain.pem"
: > "${c9}/reqs.jsonl"
: > "${c9}/security.log"
cat > "${c9}/state.json" <<JSON
{"routes": {"GET ${ASC_CERTS_URL}": {"status": 200, "body": {"data": []}}}}
JSON
rc=0
out="$(GITHUB_ACTIONS=true CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 \
  run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${c9}")" || rc=$?
summarize_asc_reqs "${c9}/reqs.jsonl" methods_urls "${c9}/reqs.txt"
assert_eq "stale sweep empty list exits 0" "0" "${rc}"
assert_eq "stale sweep empty list performs single GET and 0 DELETEs" \
  "GET ${ASC_CERTS_URL}" "$(cat "${c9}/reqs.txt")"
assert_contains "stale sweep empty list logs inspected=0" \
  "No stale Created via API Development certificates to sweep (inspected=0)." "${out}"

# 15e-10. Pre-archive stale sweep handles DELETE 200/404/500/timeout/204 non-fatally
# and still runs EXIT-trap revocation for a newly minted cert.
c10="${ASC_TEST_DIR}/c10_sweep_mixed_errors"
mkdir -p "${c10}"
: > "${c10}/keychain.pem"
: > "${c10}/post_keychain.pem"
write_fake_pem "${c10}/post_keychain.pem" "TOK_THIRD"
: > "${c10}/reqs.jsonl"
: > "${c10}/security.log"
cat > "${c10}/state.json" <<JSON
{
  "routes": {
    "GET ${ASC_CERTS_URL}": {
      "status": 200,
      "body": {
        "data": [
          {"type": "certificates", "id": "ID_SW_200", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API", "displayName": "Created via API", "expirationDate": "2027-01-01T00:00:00.000+00:00"}},
          {"type": "certificates", "id": "ID_SW_404", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API", "displayName": "Created via API", "expirationDate": "2027-01-02T00:00:00.000+00:00"}},
          {"type": "certificates", "id": "ID_SW_500", "attributes": {"certificateType": "IOS_DEVELOPMENT", "name": "iOS Development: Created via API", "displayName": "Created via API", "expirationDate": "2027-01-03T00:00:00.000+00:00"}},
          {"type": "certificates", "id": "ID_SW_TIMEOUT", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API", "displayName": "Created via API", "expirationDate": "2027-01-04T00:00:00.000+00:00"}},
          {"type": "certificates", "id": "ID_SW_204", "attributes": {"certificateType": "DEVELOPMENT", "name": "Apple Development: Created via API", "displayName": "Created via API", "expirationDate": "2027-01-05T00:00:00.000+00:00"}}
        ]
      }
    },
    "DELETE https://api.appstoreconnect.apple.com/v1/certificates/ID_SW_200": {"status": 200, "body": ""},
    "DELETE https://api.appstoreconnect.apple.com/v1/certificates/ID_SW_404": {"status": 404, "body": {"errors": [{"title": "Not Found"}]}},
    "DELETE https://api.appstoreconnect.apple.com/v1/certificates/ID_SW_500": {"status": 500, "body": {"errors": [{"title": "Upstream Error", "detail": "retry later"}]}},
    "DELETE https://api.appstoreconnect.apple.com/v1/certificates/ID_SW_TIMEOUT": {"error": "timeout"},
    "DELETE https://api.appstoreconnect.apple.com/v1/certificates/ID_SW_204": {"status": 204, "body": ""}
  }
}
JSON
cat > "${c10}/post_state.json" <<JSON
{
  "routes": {
    "GET ${ASC_CERTS_URL}": {
      "status": 200,
      "body": {
        "data": [
          {"type": "certificates", "id": "ID_SW_500", "attributes": {"certificateType": "IOS_DEVELOPMENT", "serialNumber": "9999"}},
          {"type": "certificates", "id": "ID_SW_NEW", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "C0FFEE"}}
        ]
      }
    }
  }
}
JSON
cat > "${c10}/hook.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
cp "${c10}/post_keychain.pem" "${c10}/keychain.pem"
cp "${c10}/post_state.json" "${c10}/state.json"
EOF
rc=0
out="$(GITHUB_ACTIONS=true CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 STUB_ARCHIVE_HOOK="${c10}/hook.sh" \
  run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${c10}")" || rc=$?
summarize_asc_reqs "${c10}/reqs.jsonl" deletes "${c10}/deletes.txt"
assert_eq "stale sweep mixed 200/404/500/timeout/204 exits 0" "0" "${rc}"
assert_eq "stale sweep continues past 404/500/timeout and EXIT trap still revokes new cert" \
  "ID_SW_200,ID_SW_404,ID_SW_500,ID_SW_TIMEOUT,ID_SW_204,ID_SW_NEW" "$(cat "${c10}/deletes.txt")"
assert_contains "stale sweep DELETE 404 logs already absent" \
  "Stale DEVELOPMENT certificate already absent (id=ID_SW_404, displayName=Created via API, expirationDate=2027-01-02T00:00:00.000+00:00)." "${out}"
assert_contains "stale sweep DELETE 500 logs warning" \
  "warning: could not revoke stale IOS_DEVELOPMENT certificate (id=ID_SW_500" "${out}"
assert_contains "stale sweep DELETE timeout logs exception class only" \
  "warning: could not revoke stale DEVELOPMENT certificate (id=ID_SW_TIMEOUT, displayName=Created via API, expirationDate=2027-01-04T00:00:00.000+00:00, URLError)." "${out}"
assert_not_contains "stale sweep DELETE timeout omits raw exception text" "simulated timeout" "${out}"
assert_contains "stale sweep mixed summary counts match" \
  "Stale Development certificate sweep complete (inspected=5, eligible=5, revoked=2, already_absent=1, failed=2, skipped=0)." "${out}"
assert_contains "stale sweep mixed errors still run EXIT-trap revocation" \
  "Revoked ephemeral DEVELOPMENT certificate (id=ID_SW_NEW, serial=c0ffee)." "${out}"

# 15e-11. Pre-archive stale sweep stops cleanly on HTTP 429 and still runs EXIT trap.
c11="${ASC_TEST_DIR}/c11_sweep_rate_limit"
mkdir -p "${c11}"
: > "${c11}/keychain.pem"
: > "${c11}/post_keychain.pem"
write_fake_pem "${c11}/post_keychain.pem" "TOK_LIBRESSL"
: > "${c11}/reqs.jsonl"
: > "${c11}/security.log"
cat > "${c11}/state.json" <<JSON
{
  "routes": {
    "GET ${ASC_CERTS_URL}": {
      "status": 200,
      "body": {
        "data": [
          {"type": "certificates", "id": "ID_RL_OK", "attributes": {"certificateType": "DEVELOPMENT", "displayName": "Created via API", "expirationDate": "2027-02-01T00:00:00.000+00:00"}},
          {"type": "certificates", "id": "ID_RL_429", "attributes": {"certificateType": "DEVELOPMENT", "displayName": "Created via API", "expirationDate": "2027-02-02T00:00:00.000+00:00"}},
          {"type": "certificates", "id": "ID_RL_SKIP1", "attributes": {"certificateType": "DEVELOPMENT", "displayName": "Created via API", "expirationDate": "2027-02-03T00:00:00.000+00:00"}},
          {"type": "certificates", "id": "ID_RL_SKIP2", "attributes": {"certificateType": "IOS_DEVELOPMENT", "displayName": "Created via API", "expirationDate": "2027-02-04T00:00:00.000+00:00"}}
        ]
      }
    },
    "DELETE https://api.appstoreconnect.apple.com/v1/certificates/ID_RL_429": {"status": 429, "body": {"errors": [{"title": "Rate Limit Exceeded"}]}}
  }
}
JSON
cat > "${c11}/post_state.json" <<JSON
{
  "routes": {
    "GET ${ASC_CERTS_URL}": {
      "status": 200,
      "body": {
        "data": [
          {"type": "certificates", "id": "ID_RL_NEW", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "A1B"}}
        ]
      }
    }
  }
}
JSON
cat > "${c11}/hook.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
cp "${c11}/post_keychain.pem" "${c11}/keychain.pem"
cp "${c11}/post_state.json" "${c11}/state.json"
EOF
rc=0
out="$(GITHUB_ACTIONS=true CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 STUB_ARCHIVE_HOOK="${c11}/hook.sh" \
  run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${c11}")" || rc=$?
summarize_asc_reqs "${c11}/reqs.jsonl" deletes "${c11}/deletes.txt"
assert_eq "stale sweep HTTP 429 exits 0" "0" "${rc}"
assert_eq "stale sweep stops after HTTP 429 and EXIT trap still revokes new cert" \
  "ID_RL_OK,ID_RL_429,ID_RL_NEW" "$(cat "${c11}/deletes.txt")"
assert_contains "stale sweep HTTP 429 logs rate-limit warning and remaining count" \
  "stopping sweep with 2 remaining." "${out}"
assert_contains "stale sweep HTTP 429 summary counts match" \
  "Stale Development certificate sweep complete (inspected=4, eligible=4, revoked=1, already_absent=0, failed=1, skipped=2)." "${out}"
assert_contains "stale sweep HTTP 429 still runs EXIT-trap revocation" \
  "Revoked ephemeral DEVELOPMENT certificate (id=ID_RL_NEW, serial=a1b)." "${out}"

# 15e-12. APP_GROUPS capability, profile CMS plist inspection, archive-failure diagnostic,
# and dynamic project.pbxproj <-> *.entitlements <-> archive/bootstrap parity.
ASC_V1="https://api.appstoreconnect.apple.com/v1"
ASC_PROF_QS="fields%5Bprofiles%5D=name,profileState,profileType,profileContent&limit=200"
AG_DIR="${ASC_TEST_DIR}/c12_app_groups"
mkdir -p "${AG_DIR}"
AG_PARITY_PY="${AG_DIR}/ag_parity.py"
cat > "${AG_PARITY_PY}" <<'PY'
import base64, json, pathlib, plistlib, re, sys, urllib.parse

ASC_V1 = "https://api.appstoreconnect.apple.com/v1"
PROF_QS = "fields%5Bprofiles%5D=name,profileState,profileType,profileContent&limit=200"
APP_GROUP_KEY = "com.apple.security.application-groups"


def discover_targets(ios_dir, base_bundle_id="is.suo.impromptu"):
    pbx = (ios_dir / "Impromptu.xcodeproj" / "project.pbxproj").read_text(encoding="utf-8")
    on_disk = {
        p.relative_to(ios_dir).as_posix()
        for p in ios_dir.rglob("*.entitlements")
        if p.is_file()
    }
    assert on_disk, "expected at least one .entitlements file under clients/mobile/ios"
    by_bundle = {}
    referenced = set()
    for m in re.finditer(r"buildSettings\s*=\s*\{([^{}]*)\};", pbx):
        block = m.group(1)
        ent_m = re.search(r'CODE_SIGN_ENTITLEMENTS\s*=\s*"?([^";]+)"?\s*;', block)
        bid_m = re.search(r'PRODUCT_BUNDLE_IDENTIFIER\s*=\s*"?([^";]+)"?\s*;', block)
        if not ent_m and not bid_m:
            continue
        # Unsigned app-hosted XCTest bundles inherit their host and are never archived/signed.
        if not ent_m and "TEST_HOST =" in block and "CODE_SIGNING_ALLOWED = NO;" in block:
            continue
        assert ent_m and bid_m, f"buildSettings must pair CODE_SIGN_ENTITLEMENTS and PRODUCT_BUNDLE_IDENTIFIER: {block!r}"
        ent_rel = ent_m.group(1).strip()
        bid = bid_m.group(1).strip().replace("$(IMP_BUNDLE_IDENTIFIER)", base_bundle_id)
        assert "$(" not in bid, f"unexpanded PRODUCT_BUNDLE_IDENTIFIER: {bid!r}"
        assert ent_rel in on_disk, f"missing entitlements file referenced by project.pbxproj: {ent_rel}"
        prev = by_bundle.get(bid)
        assert prev in (None, ent_rel), f"conflicting entitlements for {bid}: {prev} vs {ent_rel}"
        by_bundle[bid] = ent_rel
        referenced.add(ent_rel)
    orphans = sorted(on_disk - referenced)
    assert not orphans, f"orphan .entitlements files not wired in project.pbxproj: {orphans}"
    with_ag = []
    without_ag = []
    for bid, ent_rel in sorted(by_bundle.items()):
        data = plistlib.loads((ios_dir / ent_rel).read_bytes())
        if APP_GROUP_KEY in data:
            assert data[APP_GROUP_KEY] == ["$(IMP_APP_GROUP_IDENTIFIER)"], (
                f"{ent_rel} must declare ['$(IMP_APP_GROUP_IDENTIFIER)'], got {data[APP_GROUP_KEY]!r}"
            )
            with_ag.append(bid)
        else:
            without_ag.append(bid)
    return with_ag, without_ag


def make_profile_b64(name, groups=None):
    ents = {"application-identifier": "ABCDE12345.example"}
    if groups is not None:
        ents[APP_GROUP_KEY] = groups
    xml = plistlib.dumps(
        {"Name": name, "ProvisionedDevices": ["UDID_FIXTURE_DO_NOT_LOG"], "Entitlements": ents},
        fmt=plistlib.FMT_XML,
    )
    # Wrap in synthetic non-XML DER-like prefix/suffix bytes to mimic a CMS envelope.
    return base64.b64encode(b"\x30\x82\x01\x00\x04\x82\x00\x00" + xml + b"\x31\x00\x02\x01\x01").decode("ascii")


def verify_reqs(ios_dir, req_log, id_map_json, expected_posts_csv):
    with_ag, without_ag = discover_targets(ios_dir)
    id_to_res = json.loads(pathlib.Path(id_map_json).read_text(encoding="utf-8"))
    res_to_id = {v: k for k, v in id_to_res.items()}
    rows = [
        json.loads(ln)
        for ln in pathlib.Path(req_log).read_text(encoding="utf-8").splitlines()
        if ln.strip()
    ]
    looked_up = set()
    cap_gets = set()
    prof_gets = set()
    cap_posts = []
    for r in rows:
        method, url = r["method"], r["url"]
        assert "/appGroups" not in url and "applicationGroup" not in url, f"unexpected non-ASC endpoint: {url}"
        if method == "GET" and url.startswith(f"{ASC_V1}/bundleIds?filter%5Bidentifier%5D="):
            qs = urllib.parse.parse_qs(urllib.parse.urlsplit(url).query)
            looked_up.update(qs.get("filter[identifier]", []))
        m_cap = re.fullmatch(rf"{re.escape(ASC_V1)}/bundleIds/([^/]+)/bundleIdCapabilities\?limit=200", url)
        if method == "GET" and m_cap:
            cap_gets.add(res_to_id[m_cap.group(1)])
        m_prof = re.fullmatch(rf"{re.escape(ASC_V1)}/bundleIds/([^/]+)/profiles\?{re.escape(PROF_QS)}", url)
        if method == "GET" and m_prof:
            prof_gets.add(res_to_id[m_prof.group(1)])
        if method == "POST" and url == f"{ASC_V1}/bundleIdCapabilities":
            body = r.get("body")
            res_id = (((body or {}).get("data") or {}).get("relationships") or {}).get("bundleId", {}).get("data", {}).get("id")
            assert body == {
                "data": {
                    "type": "bundleIdCapabilities",
                    "attributes": {"capabilityType": "APP_GROUPS"},
                    "relationships": {"bundleId": {"data": {"type": "bundleIds", "id": res_id}}},
                }
            }, f"unexpected POST /bundleIdCapabilities payload: {body!r}"
            cap_posts.append(res_to_id[res_id])
    assert looked_up == set(with_ag) | set(without_ag), f"bundleId lookups {sorted(looked_up)} != {sorted(set(with_ag) | set(without_ag))}"
    assert cap_gets == set(with_ag), f"bundleIdCapabilities GETs {sorted(cap_gets)} != entitled {with_ag}"
    assert prof_gets == set(with_ag), f"profiles GETs {sorted(prof_gets)} != entitled {with_ag}"
    assert not (cap_gets & set(without_ag)), f"non-entitled target queried for capabilities: {cap_gets & set(without_ag)}"
    expected_posts = [x for x in expected_posts_csv.split(",") if x]
    assert cap_posts == expected_posts, f"APP_GROUPS POSTs {cap_posts} != {expected_posts}"
    print("ok")


cmd = sys.argv[1]
if cmd == "fixtures":
    ios_dir = pathlib.Path(sys.argv[2])
    out_dir = pathlib.Path(sys.argv[3])
    with_ag, without_ag = discover_targets(ios_dir)
    assert "is.suo.impromptu.share" in with_ag, with_ag
    assert "is.suo.impromptu.LiveActivity" in without_ag, without_ag
    (out_dir / "id_map.json").write_text(json.dumps({
        "is.suo.impromptu": "BID_HOST",
        "is.suo.impromptu.LiveActivity": "BID_LA",
        "is.suo.impromptu.NotificationService": "BID_NSE",
        "is.suo.impromptu.share": "BID_SHARE",
    }), encoding="utf-8")
    (out_dir / "prof_ok.b64").write_text(make_profile_b64("ok", ["group.is.suo.impromptu"]), encoding="ascii")
    (out_dir / "prof_none.b64").write_text(make_profile_b64("none", None), encoding="ascii")
    (out_dir / "prof_other.b64").write_text(make_profile_b64("other", ["group.other.example"]), encoding="ascii")
    (out_dir / "prof_corrupt.b64").write_text(base64.b64encode(b"\x30\x00not-a-plist").decode("ascii"), encoding="ascii")
    print(f"with={','.join(with_ag)} without={','.join(without_ag)}")
elif cmd == "verify":
    verify_reqs(pathlib.Path(sys.argv[2]), sys.argv[3], sys.argv[4], sys.argv[5])
else:
    raise SystemExit(f"unknown cmd: {cmd}")
PY

"${REAL_PYTHON3}" "${AG_PARITY_PY}" fixtures "${REPO_ROOT}/clients/mobile/ios" "${AG_DIR}" > "${AG_DIR}/discovered.txt"
assert_eq "project.pbxproj and *.entitlements discover exact App Group target split" \
  "with=is.suo.impromptu,is.suo.impromptu.NotificationService,is.suo.impromptu.share without=is.suo.impromptu.LiveActivity" \
  "$(cat "${AG_DIR}/discovered.txt")"
AG_PROF_OK="$(cat "${AG_DIR}/prof_ok.b64")"
AG_PROF_NONE="$(cat "${AG_DIR}/prof_none.b64")"
AG_PROF_OTHER="$(cat "${AG_DIR}/prof_other.b64")"
AG_PROF_CORRUPT="$(cat "${AG_DIR}/prof_corrupt.b64")"

# 15e-12a. archive_testflight.sh: idempotent APP_GROUPS (existing, 409 race, 201 create),
# ACTIVE-vs-INVALID profile inspection, non-blocking on missing group (run 52651866402 shape),
# and exact parity with project.pbxproj + *.entitlements.
c12a="${AG_DIR}/c12a_archive_parity"
mkdir -p "${c12a}"
: > "${c12a}/keychain.pem"
: > "${c12a}/reqs.jsonl"
: > "${c12a}/security.log"
cat > "${c12a}/state.json" <<JSON
{
  "routes": {
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_HOST", "attributes": {"identifier": "is.suo.impromptu", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_HOST/bundleIdCapabilities?limit=200": {
      "status": 200, "body": {"data": [{"id": "CAP_HOST", "attributes": {"capabilityType": "APP_GROUPS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_HOST/profiles?${ASC_PROF_QS}": {
      "status": 200,
      "body": {"data": [
        {"id": "P_HOST_OLD", "attributes": {"name": "iOS Team Provisioning Profile: is.suo.impromptu", "profileState": "INVALID", "profileType": "IOS_APP_DEVELOPMENT", "profileContent": "${AG_PROF_NONE}"}},
        {"id": "P_HOST_STORE", "attributes": {"name": "iOS Team Store Provisioning Profile: is.suo.impromptu", "profileState": "ACTIVE", "profileType": "IOS_APP_STORE", "profileContent": "${AG_PROF_OK}"}}
      ]}
    },
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.LiveActivity&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_LA", "attributes": {"identifier": "is.suo.impromptu.LiveActivity", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.NotificationService&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_NSE", "attributes": {"identifier": "is.suo.impromptu.NotificationService", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_NSE/bundleIdCapabilities?limit=200": [
      {"status": 200, "body": {"data": []}},
      {"status": 200, "body": {"data": [{"id": "CAP_NSE", "attributes": {"capabilityType": "APP_GROUPS"}}]}}
    ],
    "GET ${ASC_V1}/bundleIds/BID_NSE/profiles?${ASC_PROF_QS}": {
      "status": 200,
      "body": {"data": [
        {"id": "P_NSE_DEV", "attributes": {"name": "iOS Team Provisioning Profile: is.suo.impromptu.NotificationService", "profileState": "ACTIVE", "profileType": "IOS_APP_DEVELOPMENT", "profileContent": "${AG_PROF_OK}"}}
      ]}
    },
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.share&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_SHARE", "attributes": {"identifier": "is.suo.impromptu.share", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_SHARE/bundleIdCapabilities?limit=200": {
      "status": 200, "body": {"data": []}
    },
    "GET ${ASC_V1}/bundleIds/BID_SHARE/profiles?${ASC_PROF_QS}": {
      "status": 200,
      "body": {"data": [
        {"id": "P_SHARE_INV", "attributes": {"name": "iOS Team Provisioning Profile: is.suo.impromptu.share", "profileState": "INVALID", "profileType": "IOS_APP_DEVELOPMENT", "profileContent": "${AG_PROF_NONE}"}}
      ]}
    },
    "POST ${ASC_V1}/bundleIdCapabilities": [
      {"status": 409, "body": {"errors": [{"title": "Conflict", "detail": "already enabled"}]}},
      {"status": 201, "body": {"data": {"id": "CAP_SHARE"}}}
    ]
  }
}
JSON
rc=0
out="$(IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=0 run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${c12a}")" || rc=$?
assert_eq "archive APP_GROUPS preflight stays non-blocking and exits 0" "0" "${rc}"
parity_out="$("${REAL_PYTHON3}" "${AG_PARITY_PY}" verify "${REPO_ROOT}/clients/mobile/ios" "${c12a}/reqs.jsonl" "${AG_DIR}/id_map.json" "is.suo.impromptu.NotificationService,is.suo.impromptu.share" 2>&1)" || true
assert_eq "archive_testflight.sh matches *.entitlements APP_GROUPS parity and POST payloads" "ok" "${parity_out}"
assert_contains "archive verifies existing host APP_GROUPS capability" \
  "Verified APP_GROUPS capability on is.suo.impromptu (id=CAP_HOST)" "${out}"
assert_contains "archive verifies host App Group from ACTIVE store profile" \
  "Verified App Group 'group.is.suo.impromptu' in ACTIVE provisioning profile for is.suo.impromptu" "${out}"
assert_not_contains "archive omits portal note for verified host profile despite stale INVALID profile" \
  "bundleId/edit/BID_HOST" "${out}"
assert_contains "archive treats 409 APP_GROUPS race as verified after re-query" \
  "Verified APP_GROUPS capability on is.suo.impromptu.NotificationService (id=CAP_NSE)" "${out}"
assert_not_contains "archive omits portal note for verified NSE profile" \
  "bundleId/edit/BID_NSE" "${out}"
assert_contains "archive enables missing APP_GROUPS on existing Share Bundle ID" \
  "Enabled APP_GROUPS capability on is.suo.impromptu.share (id=CAP_SHARE)" "${out}"
assert_contains "archive prints direct portal edit URL for existing Share Bundle ID lacking group" \
  "https://developer.apple.com/account/resources/identifiers/bundleId/edit/BID_SHARE" "${out}"
assert_contains "archive reports observed empty groups on INVALID Share profile" \
  "[INVALID]=[]" "${out}"
assert_contains "archive portal note gives Configure -> Continue -> Save -> Confirm steps" \
  "App Groups -> Configure -> check 'group.is.suo.impromptu' -> Continue -> Save -> Confirm" "${out}"
assert_not_contains "archive omits portal note for LiveActivity" "bundleId/edit/BID_LA" "${out}"
assert_not_contains "archive APP_GROUPS preflight hits zero unmapped routes" "preflight skipped" "${out}"
assert_not_contains "archive APP_GROUPS preflight never logs profile UDIDs" "UDID_FIXTURE_DO_NOT_LOG" "${out}"
assert_not_contains "archive APP_GROUPS preflight never logs JWTs" "eyJ" "${out}"

# Verify the drift oracle itself fails if a non-entitled target gains application-groups.
ag_drift="${AG_DIR}/drift_ios"
mkdir -p "${ag_drift}/Impromptu.xcodeproj" "${ag_drift}/LiveActivity" "${ag_drift}/NotificationService" "${ag_drift}/Share"
cp "${REPO_ROOT}/clients/mobile/ios/Impromptu.xcodeproj/project.pbxproj" "${ag_drift}/Impromptu.xcodeproj/project.pbxproj"
cp "${REPO_ROOT}/clients/mobile/ios/Impromptu.entitlements" "${ag_drift}/Impromptu.entitlements"
cp "${REPO_ROOT}/clients/mobile/ios/NotificationService/ImpromptuNotificationService.entitlements" "${ag_drift}/NotificationService/ImpromptuNotificationService.entitlements"
cp "${REPO_ROOT}/clients/mobile/ios/Share/ImpromptuShare.entitlements" "${ag_drift}/Share/ImpromptuShare.entitlements"
cp "${REPO_ROOT}/clients/mobile/ios/Share/ImpromptuShare.entitlements" "${ag_drift}/LiveActivity/ImpromptuLiveActivity.entitlements"
drift_rc=0
"${REAL_PYTHON3}" "${AG_PARITY_PY}" verify "${ag_drift}" "${c12a}/reqs.jsonl" "${AG_DIR}/id_map.json" "is.suo.impromptu.NotificationService,is.suo.impromptu.share" >/dev/null 2>&1 || drift_rc=$?
assert_eq "entitlements parity oracle rejects newly entitled uncovered target" "1" "${drift_rc}"

# 15e-12b. archive_testflight.sh: xcodebuild exit 65 with com.apple.security.application-groups
# emits [action required] for exact failing Bundle ID only (no prefix match on is.suo.impromptu),
# flags mixed ACTIVE/missing & corrupt profileContent, preserves exit 65, and revokes dev cert.
c12b="${AG_DIR}/c12b_archive_fail65"
mkdir -p "${c12b}"
: > "${c12b}/keychain.pem"
: > "${c12b}/post_keychain.pem"
: > "${c12b}/reqs.jsonl"
: > "${c12b}/security.log"
write_fake_pem "${c12b}/post_keychain.pem" "TOK_LIBRESSL"
cat > "${c12b}/state.json" <<JSON
{
  "routes": {
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_HOST", "attributes": {"identifier": "is.suo.impromptu", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_HOST/bundleIdCapabilities?limit=200": {
      "status": 200, "body": {"data": [{"id": "CAP_HOST", "attributes": {"capabilityType": "APP_GROUPS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_HOST/profiles?${ASC_PROF_QS}": {
      "status": 200, "body": {"data": [{"id": "P_H", "attributes": {"name": "Host", "profileState": "ACTIVE", "profileType": "IOS_APP_DEVELOPMENT", "profileContent": "${AG_PROF_OK}"}}]}
    },
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.LiveActivity&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_LA", "attributes": {"identifier": "is.suo.impromptu.LiveActivity", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.NotificationService&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_NSE", "attributes": {"identifier": "is.suo.impromptu.NotificationService", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_NSE/bundleIdCapabilities?limit=200": {
      "status": 200, "body": {"data": [{"id": "CAP_NSE", "attributes": {"capabilityType": "APP_GROUPS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_NSE/profiles?${ASC_PROF_QS}": {
      "status": 200, "body": {"data": [{"id": "P_N", "attributes": {"name": "NSE", "profileState": "ACTIVE", "profileType": "IOS_APP_DEVELOPMENT", "profileContent": "${AG_PROF_OK}"}}]}
    },
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.share&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_SHARE", "attributes": {"identifier": "is.suo.impromptu.share", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_SHARE/bundleIdCapabilities?limit=200": {
      "status": 200, "body": {"data": [{"id": "CAP_SHARE", "attributes": {"capabilityType": "APP_GROUPS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_SHARE/profiles?${ASC_PROF_QS}": {
      "status": 200,
      "body": {"data": [
        {"id": "P_S_STORE", "attributes": {"name": "Share Store", "profileState": "ACTIVE", "profileType": "IOS_APP_STORE", "profileContent": "${AG_PROF_OK}"}},
        {"id": "P_S_DEV", "attributes": {"name": "iOS Team Provisioning Profile: is.suo.impromptu.share", "profileState": "ACTIVE", "profileType": "IOS_APP_DEVELOPMENT", "profileContent": "${AG_PROF_OTHER}"}}
      ]}
    },
    "GET ${ASC_CERTS_URL}": {"status": 200, "body": {"data": []}}
  }
}
JSON
cat > "${c12b}/post_state.json" <<JSON
{
  "routes": {
    "GET ${ASC_CERTS_URL}": {
      "status": 200,
      "body": {"data": [{"type": "certificates", "id": "ID_AG_FAIL_DEV", "attributes": {"certificateType": "DEVELOPMENT", "serialNumber": "0A1B"}}]}
    }
  }
}
JSON
cat > "${c12b}/hook.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
cp "${c12b}/post_keychain.pem" "${c12b}/keychain.pem"
cp "${c12b}/post_state.json" "${c12b}/state.json"
printf '%s\n' "Impromptu.xcodeproj: error: Provisioning profile \"iOS Team Provisioning Profile: is.suo.impromptu.share\" doesn't match the entitlements file's value for the com.apple.security.application-groups entitlement. (in target 'ImpromptuShare' from project 'Impromptu')" >&2
EOF
rc=0
out="$(GITHUB_ACTIONS=true CI=true IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=0 \
  STUB_ARCHIVE_HOOK="${c12b}/hook.sh" STUB_ARCHIVE_RC="65" \
  run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${c12b}")" || rc=$?
summarize_asc_reqs "${c12b}/reqs.jsonl" deletes "${c12b}/deletes.txt"
assert_eq "archive application-groups failure preserves exit 65" "65" "${rc}"
assert_eq "archive application-groups failure still revokes ephemeral dev cert" \
  "ID_AG_FAIL_DEV" "$(cat "${c12b}/deletes.txt")"
parity_b="$("${REAL_PYTHON3}" "${AG_PARITY_PY}" verify "${REPO_ROOT}/clients/mobile/ios" "${c12b}/reqs.jsonl" "${AG_DIR}/id_map.json" "" 2>&1)" || true
assert_eq "archive sends 0 APP_GROUPS POSTs when all entitled targets already have it" "ok" "${parity_b}"
assert_contains "archive flags mixed ACTIVE Share profile carrying wrong App Group" \
  "group.other.example" "${out}"
assert_contains "archive emits [action required] for failing Share Bundle ID" \
  "[testflight] [action required] Provisioning failed on com.apple.security.application-groups for is.suo.impromptu.share (id=BID_SHARE)." "${out}"
assert_contains "archive [action required] includes direct Share portal edit URL" \
  "1. Open https://developer.apple.com/account/resources/identifiers/bundleId/edit/BID_SHARE" "${out}"
assert_contains "archive [action required] includes expected App Group and Configure step" \
  "Check App Groups -> Configure -> check 'group.is.suo.impromptu' -> Continue" "${out}"
assert_contains "archive [action required] includes Save and Confirm step" \
  "3. Click Save (top-right) -> Confirm on the popup" "${out}"
assert_not_contains "archive [action required] does not prefix-match host Bundle ID" \
  "bundleId/edit/BID_HOST" "${out}"
assert_not_contains "archive [action required] does not include passing NSE Bundle ID" \
  "bundleId/edit/BID_NSE" "${out}"

# Unrelated exit 65 after ProcessProductPackaging dumps entitlements must not emit [action required].
c12b_unrel="${AG_DIR}/c12b_unrelated_fail65"
mkdir -p "${c12b_unrel}"
: > "${c12b_unrel}/keychain.pem"
: > "${c12b_unrel}/reqs.jsonl"
: > "${c12b_unrel}/security.log"
printf '{"routes": {}}\n' > "${c12b_unrel}/state.json"
cat > "${c12b_unrel}/hook.sh" <<'EOF'
#!/usr/bin/env bash
printf '    "com.apple.security.application-groups" =     (\n        "group.is.suo.impromptu"\n    );\n'
printf 'App/Foo.swift:12:5: error: cannot find bar in scope\n' >&2
EOF
rc=0
out="$(IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=1 \
  STUB_ARCHIVE_HOOK="${c12b_unrel}/hook.sh" STUB_ARCHIVE_RC="65" \
  run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${c12b_unrel}")" || rc=$?
assert_eq "unrelated archive failure preserves exit 65" "65" "${rc}"
assert_not_contains "unrelated archive failure ignores ProcessProductPackaging entitlements dump" \
  "[action required]" "${out}"

# 15e-12c. archive_testflight.sh: traversal resource ID rejected, GET 500 does not blindly POST,
# POST 403 warns non-fatally, and corrupt ACTIVE profileContent is not treated as verified.
c12c="${AG_DIR}/c12c_archive_errors"
mkdir -p "${c12c}"
: > "${c12c}/keychain.pem"
: > "${c12c}/reqs.jsonl"
: > "${c12c}/security.log"
cat > "${c12c}/state.json" <<JSON
{
  "routes": {
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu&limit=200": {
      "status": 200, "body": {"data": [{"id": "../certificates/EVIL", "attributes": {"identifier": "is.suo.impromptu", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.LiveActivity&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_LA", "attributes": {"identifier": "is.suo.impromptu.LiveActivity", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.NotificationService&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_NSE", "attributes": {"identifier": "is.suo.impromptu.NotificationService", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_NSE/bundleIdCapabilities?limit=200": {
      "status": 500, "body": {"errors": [{"title": "Server Error"}]}
    },
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.share&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_SHARE", "attributes": {"identifier": "is.suo.impromptu.share", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_SHARE/bundleIdCapabilities?limit=200": {
      "status": 200, "body": {"data": []}
    },
    "POST ${ASC_V1}/bundleIdCapabilities": {
      "status": 403, "body": {"errors": [{"title": "Forbidden"}]}
    }
  }
}
JSON
rc=0
out="$(IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=0 run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${c12c}")" || rc=$?
assert_eq "archive ASC capability errors stay non-fatal (exit 0)" "0" "${rc}"
c12c_reqs="$(cat "${c12c}/reqs.jsonl")"
assert_not_contains "archive never sends ASC request for traversal Bundle ID" "EVIL" "${c12c_reqs}"
assert_not_contains "archive never emits portal edit URL for traversal Bundle ID" "bundleId/edit/.." "${out}"
assert_not_contains "archive never blindly POSTs APP_GROUPS after GET 500" '"id": "BID_NSE"' "${c12c_reqs}"
assert_contains "archive warns on GET 500 capabilities and prints NSE portal URL" \
  "bundleId/edit/BID_NSE" "${out}"
assert_contains "archive warns on POST 403 capabilities" "HTTP 403: Forbidden" "${out}"
assert_contains "archive prints Share portal URL after POST 403" "bundleId/edit/BID_SHARE" "${out}"

c12c_bad="${AG_DIR}/c12c_corrupt_profile"
mkdir -p "${c12c_bad}"
: > "${c12c_bad}/keychain.pem"
: > "${c12c_bad}/reqs.jsonl"
: > "${c12c_bad}/security.log"
cat > "${c12c_bad}/state.json" <<JSON
{
  "routes": {
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_HOST", "attributes": {"identifier": "is.suo.impromptu", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_HOST/bundleIdCapabilities?limit=200": {
      "status": 200, "body": {"data": [{"id": "CAP_HOST", "attributes": {"capabilityType": "APP_GROUPS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_HOST/profiles?${ASC_PROF_QS}": {
      "status": 200, "body": {"data": [{"id": "P_BAD", "attributes": {"name": "Bad", "profileState": "ACTIVE", "profileType": "IOS_APP_DEVELOPMENT", "profileContent": "${AG_PROF_CORRUPT}"}}]}
    },
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.LiveActivity&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_LA", "attributes": {"identifier": "is.suo.impromptu.LiveActivity", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.NotificationService&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_NSE", "attributes": {"identifier": "is.suo.impromptu.NotificationService", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_NSE/bundleIdCapabilities?limit=200": {
      "status": 200, "body": {"data": [{"id": "CAP_NSE", "attributes": {"capabilityType": "APP_GROUPS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_NSE/profiles?${ASC_PROF_QS}": {
      "status": 500, "body": {"errors": [{"title": "Profiles Down"}]}
    },
    "GET ${ASC_V1}/bundleIds?filter%5Bidentifier%5D=is.suo.impromptu.share&limit=200": {
      "status": 200, "body": {"data": [{"id": "BID_SHARE", "attributes": {"identifier": "is.suo.impromptu.share", "platform": "IOS"}}]}
    },
    "GET ${ASC_V1}/bundleIds/BID_SHARE/bundleIdCapabilities?limit=200": {
      "status": 200, "body": {"data": []}
    },
    "POST ${ASC_V1}/bundleIdCapabilities": {
      "status": 409, "body": {"errors": [{"title": "Entity Error", "detail": "rejected"}]}
    }
  }
}
JSON
rc=0
out="$(IMP_SKIP_ASC_BUNDLE_ID_PREFLIGHT=0 run_archive_asc "${ASC_FAKE_PATH}" "${ASC_FAKE_KEY}" "${c12c_bad}")" || rc=$?
assert_eq "archive corrupt profile / profiles 500 / unresolved 409 exits 0" "0" "${rc}"
assert_not_contains "archive does not verify corrupt ACTIVE profileContent" \
  "Verified App Group 'group.is.suo.impromptu' in ACTIVE provisioning profile for is.suo.impromptu" "${out}"
assert_contains "archive prints portal URL on corrupt ACTIVE profileContent" "bundleId/edit/BID_HOST" "${out}"
assert_contains "archive warns on profiles GET 500" "HTTP 500: Profiles Down" "${out}"
assert_contains "archive prints portal URL on profiles GET 500" "bundleId/edit/BID_NSE" "${out}"
assert_contains "archive warns when 409 re-query still lacks APP_GROUPS" "HTTP 409: Entity Error: rejected" "${out}"
assert_contains "archive prints portal URL on unresolved 409" "bundleId/edit/BID_SHARE" "${out}"

# 15e-12d. bootstrap_testflight.sh: hermetic end-to-end APP_GROUPS parity, idempotency,
# profile CMS plist check, traversal/error safety, and zero secret leaks in argv or logs.
if [[ -n "${REAL_OPENSSL}" ]]; then
  c12d="${AG_DIR}/c12d_bootstrap"
  mkdir -p "${c12d}/bin"
  "${REAL_OPENSSL}" genpkey -algorithm EC -pkeyopt ec_paramgen_curve:prime256v1 -out "${c12d}/key.p8" >/dev/null 2>&1
  chmod 0600 "${c12d}/key.p8"
  cat > "${c12d}/fake_curl.py" <<'PY'
import json, os, pathlib, sys

argv = sys.argv[1:]
for a in argv:
    assert "Bearer " not in a and "eyJ" not in a, "JWT leaked into curl argv"
method = "GET"
out_path = ""
body_path = ""
url = ""
i = 0
while i < len(argv):
    arg = argv[i]
    if arg == "-X":
        method = argv[i + 1]; i += 2
    elif arg == "-o":
        out_path = argv[i + 1]; i += 2
    elif arg == "--data-binary":
        body_path = argv[i + 1].lstrip("@"); i += 2
    elif arg in ("-K", "-H", "-w", "--connect-timeout", "--max-time"):
        i += 2
    elif arg.startswith("-"):
        i += 1
    else:
        url = arg; i += 1

entry = {"method": method, "url": url}
if body_path:
    entry["body"] = json.loads(pathlib.Path(body_path).read_text(encoding="utf-8"))
log_path = pathlib.Path(os.environ["STUB_BOOT_REQ_LOG"])
prior = 0
if log_path.exists():
    for ln in log_path.read_text(encoding="utf-8").splitlines():
        if ln.strip():
            prev = json.loads(ln)
            if prev.get("method") == method and prev.get("url") == url:
                prior += 1
with open(log_path, "a", encoding="utf-8") as fh:
    fh.write(json.dumps(entry) + "\n")

state = json.loads(pathlib.Path(os.environ["STUB_BOOT_STATE_FILE"]).read_text(encoding="utf-8"))
spec = state["routes"].get(f"{method} {url}")
if isinstance(spec, list):
    spec = spec[min(prior, len(spec) - 1)]
if spec is None:
    sys.stderr.write(f"unmapped stub curl route: {method} {url}\n")
    raise SystemExit(22)
body = spec.get("body", "")
raw = body if isinstance(body, str) else json.dumps(body)
pathlib.Path(out_path).write_text(raw, encoding="utf-8")
sys.stdout.write(str(int(spec["status"])))
PY
  cat > "${c12d}/bin/curl" <<EOF
#!/usr/bin/env bash
set -euo pipefail
exec "${REAL_PYTHON3}" "${c12d}/fake_curl.py" "\$@"
EOF
  cat > "${c12d}/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == "secret" && "${2:-}" == "set" ]]; then
  cat >/dev/null
fi
exit 0
EOF
  chmod +x "${c12d}/bin/curl" "${c12d}/bin/gh"
  "${REAL_PYTHON3}" - "${c12a}/state.json" "${c12d}/state.json" "${c12c}/state.json" "${c12d}/err_state.json" "${ASC_V1}" <<'PY'
import json, pathlib, sys
ok_in, ok_out, err_in, err_out, asc_v1 = sys.argv[1:6]
app_route = {
    "status": 200,
    "body": {"data": [{"id": "APP_1", "attributes": {"bundleId": "is.suo.impromptu", "name": "Impromptu"}}]},
}
for src, dst in ((ok_in, ok_out), (err_in, err_out)):
    doc = json.loads(pathlib.Path(src).read_text(encoding="utf-8"))
    doc["routes"][f"GET {asc_v1}/apps?filter%5BbundleId%5D=is.suo.impromptu&limit=20"] = app_route
    pathlib.Path(dst).write_text(json.dumps(doc), encoding="utf-8")
PY
  : > "${c12d}/reqs.jsonl"
  rc=0
  out="$(env PATH="${c12d}/bin:${ASC_REAL_OSSL_BIN}:${NO_XCODE_BIN}" TMPDIR="${WORK_DIR}" \
    STUB_BOOT_STATE_FILE="${c12d}/state.json" STUB_BOOT_REQ_LOG="${c12d}/reqs.jsonl" \
    bash "${REPO_ROOT}/clients/mobile/ios/scripts/bootstrap_testflight.sh" \
      --team ABCDE12345 --key-id KEYID12345 \
      --issuer-id 00000000-0000-4000-8000-000000000000 \
      --key-path "${c12d}/key.p8" \
      --skip-trigger --no-wait 2>&1)" || rc=$?
  assert_eq "bootstrap_testflight.sh APP_GROUPS parity run exits 0" "0" "${rc}"
  boot_parity="$("${REAL_PYTHON3}" "${AG_PARITY_PY}" verify "${REPO_ROOT}/clients/mobile/ios" "${c12d}/reqs.jsonl" "${AG_DIR}/id_map.json" "is.suo.impromptu.NotificationService,is.suo.impromptu.share" 2>&1)" || true
  assert_eq "bootstrap_testflight.sh matches *.entitlements APP_GROUPS parity and POST payloads" "ok" "${boot_parity}"
  assert_contains "bootstrap verifies existing host APP_GROUPS and ACTIVE profile" \
    "App Group 'group.is.suo.impromptu' verified in ACTIVE provisioning profile for is.suo.impromptu" "${out}"
  assert_not_contains "bootstrap omits portal note for verified host profile" "bundleId/edit/BID_HOST" "${out}"
  assert_not_contains "bootstrap omits portal note for verified NSE profile" "bundleId/edit/BID_NSE" "${out}"
  assert_contains "bootstrap enables APP_GROUPS on existing Share Bundle ID" \
    "Enabled APP_GROUPS capability on is.suo.impromptu.share (id=CAP_SHARE)" "${out}"
  assert_contains "bootstrap prints direct portal edit URL for unbound Share Bundle ID" \
    "https://developer.apple.com/account/resources/identifiers/bundleId/edit/BID_SHARE" "${out}"
  assert_contains "bootstrap portal note gives Configure -> Continue -> Save -> Confirm steps" \
    "App Groups -> Configure -> check 'group.is.suo.impromptu' -> Continue -> Save -> Confirm" "${out}"
  assert_not_contains "bootstrap omits portal note for LiveActivity" "bundleId/edit/BID_LA" "${out}"
  assert_not_contains "bootstrap never logs Bearer header" "Bearer " "${out}"
  assert_not_contains "bootstrap never logs JWT token" "eyJ" "${out}"
  assert_not_contains "bootstrap never logs profile UDIDs" "UDID_FIXTURE_DO_NOT_LOG" "${out}"

  : > "${c12d}/err_reqs.jsonl"
  rc=0
  out="$(env PATH="${c12d}/bin:${ASC_REAL_OSSL_BIN}:${NO_XCODE_BIN}" TMPDIR="${WORK_DIR}" \
    STUB_BOOT_STATE_FILE="${c12d}/err_state.json" STUB_BOOT_REQ_LOG="${c12d}/err_reqs.jsonl" \
    bash "${REPO_ROOT}/clients/mobile/ios/scripts/bootstrap_testflight.sh" \
      --team ABCDE12345 --key-id KEYID12345 \
      --issuer-id 00000000-0000-4000-8000-000000000000 \
      --key-path "${c12d}/key.p8" \
      --skip-trigger --no-wait 2>&1)" || rc=$?
  assert_eq "bootstrap_testflight.sh capability errors stay non-fatal (exit 0)" "0" "${rc}"
  c12d_err_reqs="$(cat "${c12d}/err_reqs.jsonl")"
  assert_not_contains "bootstrap never sends ASC request for traversal Bundle ID" "EVIL" "${c12d_err_reqs}"
  assert_not_contains "bootstrap never emits portal edit URL for traversal Bundle ID" "bundleId/edit/.." "${out}"
  assert_not_contains "bootstrap never blindly POSTs APP_GROUPS after GET 500" '"id": "BID_NSE"' "${c12d_err_reqs}"
  assert_contains "bootstrap prints NSE portal URL after GET 500" "bundleId/edit/BID_NSE" "${out}"
  assert_contains "bootstrap prints Share portal URL after POST 403" "bundleId/edit/BID_SHARE" "${out}"
fi

# 15b. Zone A OTA bundle packing parity (sync_bundle.sh) & iOS scheme-handler/watchdog wiring.
za_fx="${WORK_DIR}/zone_a_bundle_fx"
mkdir -p "${za_fx}/clients/mobile/ios/Config" "${za_fx}/clients/web/dist"
cat > "${za_fx}/Cargo.toml" <<'TOML'
[workspace]
members = []

[workspace.package]
version = "0.1.0"
edition = "2021"
TOML
cat > "${za_fx}/clients/mobile/ios/Config/Signing.xcconfig" <<'XC'
IMP_BUNDLE_IDENTIFIER = is.suo.impromptu
MARKETING_VERSION = 0.1.0
CURRENT_PROJECT_VERSION = 1
XC
printf ':root{--imp-v:1}\n' > "${za_fx}/clients/web/dist/theme.css"
za_am_hash_file="${WORK_DIR}/za_am_hash.txt"
python3 - "${za_fx}" > "${za_am_hash_file}" <<'PY'
import hashlib, json, pathlib, sys
root = pathlib.Path(sys.argv[1])
data = (root / "clients/web/dist/theme.css").read_bytes()
sha = hashlib.sha256(data).hexdigest()
mime = "text/css; charset=utf-8"
digest = hashlib.sha256(
    f"ui/theme.css\0{sha}\0{sha[:16]}\0{len(data)}\0{len(data)}\0{mime}\n".encode("utf-8")
).hexdigest()[:16]
(root / "clients/web/dist/asset_manifest.json").write_text(json.dumps({
    "asset_manifest_hash": digest,
    "assets": {"ui/theme.css": {"bytes": len(data), "gzip_bytes": len(data), "mime": mime, "sha16": sha[:16], "sha256": sha}},
    "schema_version": 1,
    "ui_version": digest,
}, sort_keys=True) + "\n", encoding="utf-8")
(root / "clients/web/dist/embedded_assets.in").write_text(
    '&[\n    EmbeddedUiAsset { path: "ui/theme.css", bytes: include_bytes!("theme.css") },\n]\n',
    encoding="utf-8",
)
print(digest)
PY
za_am_hash="$(cat "${za_am_hash_file}")"
env -u IMP_MOBILE_DEMO_BIN -u IMP_UI_BUNDLE_ED25519_PRIVATE_KEY \
  bash "${REPO_ROOT}/clients/mobile/scripts/sync_bundle.sh" \
    --root "${za_fx}" --out "${WORK_DIR}/za_out_legacy" \
    --skip-frontend-build --skip-zone-a --skip-store >/dev/null
mkdir -p "${za_fx}/clients/mobile/www/zone-a" "${za_fx}/clients/mobile/www/assets/${za_am_hash}/ui"
printf '<!doctype html><div id="imp-root"></div>\n' > "${za_fx}/clients/mobile/www/index.html"
printf 'export const v = 1;\n' > "${za_fx}/clients/mobile/www/zone-a/app.js"
printf '.imp-za { display: block; }\n' > "${za_fx}/clients/mobile/www/zone-a/zone_a.css"
cp -f "${za_fx}/clients/web/dist/theme.css" "${za_fx}/clients/mobile/www/assets/${za_am_hash}/ui/theme.css"
env -u IMP_MOBILE_DEMO_BIN -u IMP_UI_BUNDLE_ED25519_PRIVATE_KEY \
  bash "${REPO_ROOT}/clients/mobile/scripts/sync_bundle.sh" \
    --root "${za_fx}" --out "${WORK_DIR}/za_out_www" \
    --skip-frontend-build --skip-zone-a --skip-store >/dev/null
env -u IMP_MOBILE_DEMO_BIN -u IMP_UI_BUNDLE_ED25519_PRIVATE_KEY \
  bash "${REPO_ROOT}/clients/mobile/scripts/sync_bundle.sh" \
    --root "${za_fx}" --out "${WORK_DIR}/za_out_explicit" --www "${za_fx}/clients/mobile/www" \
    --skip-frontend-build --skip-zone-a --skip-store >/dev/null
python3 - "${WORK_DIR}/za_out_legacy" "${WORK_DIR}/za_out_www" "${WORK_DIR}/za_out_explicit" "${za_am_hash}" <<'PY'
import hashlib, json, pathlib, sys
legacy_m = json.loads((pathlib.Path(sys.argv[1]) / "ui-bundle/ui-bundle-manifest.json").read_text())
www_dir = pathlib.Path(sys.argv[2]) / "ui-bundle"
www_m = json.loads((www_dir / "ui-bundle-manifest.json").read_text())
exp_m = json.loads((pathlib.Path(sys.argv[3]) / "ui-bundle/ui-bundle-manifest.json").read_text())
am_hash = sys.argv[4]
assert not any(k.startswith("www/") for k in legacy_m["files"])
assert legacy_m["ui_version"] == am_hash
assert www_m["ui_version"] != legacy_m["ui_version"], "Zone A must advance ui_version even with 0 plugins"
assert www_m == exp_m, "pre-staged clients/mobile/www/ and explicit --www must produce identical manifests"
for rel in ("www/index.html", "www/zone-a/app.js", "www/zone-a/zone_a.css", f"www/assets/{am_hash}/ui/theme.css"):
    raw = (www_dir / rel).read_bytes()
    assert www_m["files"][rel] == {"bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()}
PY
pass "sync_bundle.sh packs pre-staged and explicit www/** with identical ui_version and SHA-256s (omits when absent)"

rc=0
env -u IMP_MOBILE_DEMO_BIN -u IMP_UI_BUNDLE_ED25519_PRIVATE_KEY \
  bash "${REPO_ROOT}/clients/mobile/scripts/sync_bundle.sh" \
    --root "${za_fx}" --out "${WORK_DIR}/za_out_missing" --www "${WORK_DIR}/does-not-exist-www" \
    --skip-frontend-build --skip-zone-a --skip-store >/dev/null 2>&1 || rc=$?
assert_eq "sync_bundle.sh rejects missing explicit --www directory" "1" "${rc}"

printf 'hidden\n' > "${za_fx}/clients/mobile/www/.secret.js"
rc=0
env -u IMP_MOBILE_DEMO_BIN -u IMP_UI_BUNDLE_ED25519_PRIVATE_KEY \
  bash "${REPO_ROOT}/clients/mobile/scripts/sync_bundle.sh" \
    --root "${za_fx}" --out "${WORK_DIR}/za_out_dot" \
    --skip-frontend-build --skip-zone-a --skip-store >/dev/null 2>&1 || rc=$?
rm -f "${za_fx}/clients/mobile/www/.secret.js"
assert_eq "sync_bundle.sh rejects hidden dotfile inside www/" "1" "${rc}"

python3 - "${REPO_ROOT}" <<'PY'
import pathlib, sys
root = pathlib.Path(sys.argv[1])
za_wv = (root / "clients/mobile/ios/App/ZoneAWebView.swift").read_text(encoding="utf-8")
rvc = (root / "clients/mobile/ios/App/RootViewController.swift").read_text(encoding="utf-8")
mgr = (root / "clients/mobile/ios/Sources/ImpromptuIOSCore/UIBundleManager.swift").read_text(encoding="utf-8")
bg = (root / "clients/mobile/ios/App/BackgroundEngineController.swift").read_text(encoding="utf-8")
assert "func updateWWWRoot(" in za_wv and "ZoneAAssetResolver.resolve(" in za_wv
assert "loadFileURL" not in rvc and "loadFileURL" not in za_wv, "Zone A must stay on capacitor://localhost"
assert "resolveZoneARoot(" in rvc and "func resolveZoneARootURL(" in mgr
assert "updateWWWRoot(" in rvc and "UIBundleBootWatchdog.awaitReady(" in rvc
assert "surface: .zoneA" in rvc and "handleZoneABootFailure(" in rvc
assert "bundledZoneAURL:" in bg
PY
pass "iOS Zone A OTA keeps capacitor://localhost ZoneASchemeHandler confinement and wires boot watchdog"

python3 - "${REPO_ROOT}" <<'PY'
import pathlib, re, sys
root = pathlib.Path(sys.argv[1])
ios_app = root / "clients/mobile/ios/App"
for swift_path in sorted(ios_app.glob("*.swift")):
    src = swift_path.read_text(encoding="utf-8")
    for forbidden in ("NavigationLink", "NavigationStack", "navigationDestination", "pushViewController(", "UITextField", "UITextView", "addTextField"):
        assert forbidden not in src, f"{swift_path.name} must not introduce separate native input/push view: {forbidden}"

import plistlib
shell = (ios_app / "WebViewShell.swift").read_text(encoding="utf-8")
for needle in (
    "UIScrollViewDelegate",
    "scrollPinner.attach(to: wv)",
    "scrollPinner?.detach(from: webView)",
    "wv.scrollView.delegate = scrollPinner",
    "webView.scrollView.delegate = nil",
    "func scrollViewDidScroll(_ scrollView: UIScrollView)",
    "func scrollViewDidChangeAdjustedContentInset(_ scrollView: UIScrollView)",
    "func scrollViewDidEndDragging(_ scrollView: UIScrollView, willDecelerate decelerate: Bool)",
    "func scrollViewDidEndDecelerating(_ scrollView: UIScrollView)",
    "panGestureRecognizer.addTarget(",
    "panGestureRecognizer.removeTarget(",
    "isResettingScrollOffset",
    "isFlushingLayout",
    "SafeInsets.isOuterScrollUnzoomed(",
    "SafeInsets.shouldPinOuterScrollOffset(",
    "UIView.performWithoutAnimation",
    "bounds.origin",
    "allowsInlineMediaPlayback = true",
    "ignoresViewportScaleLimits = true",
    "WKDownloadDelegate",
    "WebDownloadPolicy.sanitizeFilename(",
    "WebDownloadPolicy.allowsExpectedContentLength(",
    "willPerformHTTPRedirection",
    "webView.endEditing(true)",
):
    assert needle in shell, f"WebViewShell.swift missing shared shell guard: {needle}"
for forbidden in ("applyKeyboardOverlap", "obscuredContentInsets", "clampedKeyboardOverlap", "bottomConstraint", "UIResponder.keyboard"):
    assert forbidden not in shell, f"WebViewShell.swift must stay a thin full-bleed PWA view (found {forbidden})"

info_plist = plistlib.loads((root / "clients/mobile/ios/Info.plist").read_bytes())
assert isinstance(info_plist.get("NSPhotoLibraryAddUsageDescription"), str) and info_plist["NSPhotoLibraryAddUsageDescription"].strip(), (
    "Info.plist must declare NSPhotoLibraryAddUsageDescription for Share Sheet Save Image"
)
pbxproj = (root / "clients/mobile/ios/Impromptu.xcodeproj/project.pbxproj").read_text(encoding="utf-8")
assert "WebViewShell.swift" in pbxproj and "EmbeddedDemoServer.swift" not in pbxproj
assert "WebViewKeyboardGeometryTests.swift" in pbxproj and 'productType = "com.apple.product-type.bundle.unit-test";' in pbxproj
assert "VisualMatrixTests.swift" in pbxproj and "stage_test_fixtures.sh" in pbxproj, (
    "ImpromptuTests must compile VisualMatrixTests.swift and run stage_test_fixtures.sh"
)
assert (root / "clients/mobile/ios/Tests/ImpromptuTests/VisualMatrixTests.swift").is_file()
assert (root / "clients/mobile/ios/scripts/stage_test_fixtures.sh").is_file()
scheme = (root / "clients/mobile/ios/Impromptu.xcodeproj/xcshareddata/xcschemes/Impromptu.xcscheme").read_text(encoding="utf-8")
assert 'BlueprintName = "ImpromptuTests"' in scheme and 'buildForArchiving = "NO"' in scheme

rvc = (ios_app / "RootViewController.swift").read_text(encoding="utf-8")
for needle in (
    "WebViewShell.makeConfiguration(",
    "WebViewShell.makeWebView(",
    "zoneAScrollPinner",
    "WebViewDownloadCoordinator",
    "WebDownloadPolicy.allowsZoneADownload(",
    "HostAppearancePolicy.windowThemeOverride",
    "zoneAWebView?.overrideUserInterfaceStyle = theme.uiUserInterfaceStyle",
    "ImpromptuURI.classifyExternalURL(",
    "case let .openStore(route):",
    "override func pressesBegan(",
    "shouldReloadOnlineForOptimisticPromotion(",
    "forceReload: true",
    "zoneAWebView?.endEditing(true)",
    "zoneBContainer.endEditing(true)",
):
    assert needle in rvc, f"RootViewController.swift missing thin-PWA shell guard: {needle}"
for forbidden in (
    "applyKeyboardOverlap",
    "obscuredContentInsets",
    "zoneASafeAreaSyncScript",
    "zoneABottomConstraint",
    "forNativelyResizedViewport",
    "dockedKeyboardOverlap",
    "keyboardTransition",
    "UIResponder.keyboardWillChangeFrameNotification",
    "UIResponder.keyboardWillShowNotification",
    "UIResponder.keyboardDidChangeFrameNotification",
    "UIResponder.keyboardDidShowNotification",
    "UIResponder.keyboardWillHideNotification",
    "UIResponder.keyboardDidHideNotification",
    "data-imp-host",
    "--imp-inset-",
):
    assert forbidden not in rvc, f"RootViewController must not couple native keyboard/insets to PWA layout (found {forbidden})"

qr_fn = rvc[rvc.index("private func presentQRScanner()"):rvc.index("private func presentExternalURL(")]
assert "view.endEditing(true)" in qr_fn, "presentQRScanner must dismiss active keyboard before presenting"

bridge = (root / "clients/mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift").read_text(encoding="utf-8")
for needle in (
    "public static func isOuterScrollUnzoomed(",
    "public static func shouldPinOuterScrollOffset(",
    "public enum WebDownloadPolicy",
    "public enum ExternalLinkActivationPolicy",
    "public enum HostAppearancePolicy",
    "keyboard: 0,",
):
    assert needle in bridge, f"BridgeEnvelope.swift missing thin-PWA shell guard: {needle}"
for forbidden in (
    "setAttribute('data-imp-host",
    "data-imp-host-kb",
    "data-imp-host-height",
    "--imp-inset-",
    "zoneASafeAreaSyncScript",
    "applyInsetVars",
    "computeEffectiveKb",
    "resetOuterScroll",
    "dispatchInsetResize",
    "syncViewportInsets",
    "window.scrollTo(",
    "new Event('resize')",
    "dockedKeyboardOverlap",
    "keyboardTransition",
    "clampedKeyboardOverlap",
    "forNativelyResizedViewport",
    "toEventJSONValue",
):
    assert forbidden not in bridge, f"BridgeEnvelope must not inject layout/keyboard DOM overrides (found {forbidden})"
assert "share.out" not in bridge and "onIncoming" not in bridge, "BridgeEnvelope must drop dead share bridge ops"

ivm = (ios_app / "InstanceViewManager.swift").read_text(encoding="utf-8")
for needle in (
    "WebViewShell.makeConfiguration(",
    "WebViewShell.makeWebView(",
    "WebViewShell.teardown(",
    "WebDownloadPolicy.allowsZoneBDownload(",
    "ExternalLinkActivationPolicy.isAllowed(",
    "override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent)",
    "static func onlineLoadPolicy(",
    "reloadIgnoringLocalCacheData",
):
    assert needle in ivm, f"InstanceViewManager.swift missing Zone B shell guard: {needle}"
for forbidden in (
    "applyKeyboardOverlap",
    "applyNativeKeyboardOverlap",
    "clearKeyboardOverlap",
    "webViewBottomConstraint",
    "obscuredContentInsets",
    "forNativelyResizedViewport",
    "toEventJSONValue",
):
    assert forbidden not in ivm, f"InstanceViewManager must stay a thin full-bleed PWA view (found {forbidden})"
assert not re.search(r"if insets\.keyboard == 0\s*\{\s*resetKeyboardScrollOffsetIfUnzoomed\(\)", ivm), (
    "InstanceViewManager.updateInsets must pin unzoomed Zone B scrollView while keyboard is open too"
)
assert not (ios_app / "EmbeddedDemoServer.swift").exists(), "EmbeddedDemoServer.swift must stay deleted"

# Permanent repo-wide iOS-purity & visual-matrix coverage gates (shared with doctor.sh).
_verify_dir = str(root / "tools/verify")
if _verify_dir not in sys.path:
    sys.path.insert(0, _verify_dir)
from _path_guards import scan_ios_purity, scan_visual_matrix_coverage
_purity_hits = scan_ios_purity(root)
assert not _purity_hits, "iOS-purity violations:\n" + "\n".join(
    f"  {loc}: {msg}" for _, loc, msg in _purity_hits
)
_vm_hits, _vm_sum = scan_visual_matrix_coverage(root)
assert _vm_sum.get("active") and not _vm_hits, (
    "visual-matrix coverage violations:\n"
    + "\n".join(f"  {loc}: {msg}" for _, loc, msg in _vm_hits)
)

app_ts = (root / "clients/mobile/src/app.ts").read_text(encoding="utf-8")
assert "scrollIntoView(" not in app_ts, "Zone A must scroll only .imp-za-scroll instead of calling scrollIntoView()"
assert "createZoneAKeyboardInsetTracker" not in app_ts, "Zone A must delegate keyboard sizing to <imp-shell>"

scanner = (ios_app / "QRScannerViewController.swift").read_text(encoding="utf-8")
server_url = (root / "clients/mobile/ios/Sources/ImpromptuIOSCore/ServerURL.swift").read_text(encoding="utf-8")
assert "ImpromptuURI.parse(raw)" in scanner
assert 'validatedPath == "/pair" || validatedPath.hasSuffix("/pair")' in server_url
PY
pass "iOS Pair & Connect keeps inline editing (zero push views, deduplicated keyboard inset, pinned scrollView) and /pair#code= QR wiring"

# 16. Ensure archive_testflight.sh and select_xcode.sh left no stray temp directories behind.
stray="$(ls -d "${WORK_DIR}"/impromptu-asc.* "${WORK_DIR}"/impromptu-asc-bootstrap.* "${WORK_DIR}"/impromptu-xcode.* 2>/dev/null || true)"
assert_eq "scripts leave no stray temp directories" "" "${stray}"

echo "=== [ios_toolchain_test] ${PASS_COUNT} passed, ${FAIL_COUNT} failed ==="
if (( FAIL_COUNT > 0 )); then
  exit 1
fi
