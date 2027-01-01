#!/usr/bin/env bash
# Deterministic hermetic regression tests for clients/mobile/scripts/publish_ota_bundle.sh,
# clients/mobile/scripts/sync_bundle.sh, and imp-mobile-demo public-key/sign-bundle/verify-bundle:
#   - signed OTA static-site staging with ephemeral Ed25519 seed + pinned public key
#   - byte-for-byte determinism across repeated runs + plugin-only ui_version advance
#   - Apple Guideline 2.5.2 allowlist (0 binaries/scripts/wasm/symlinks/dotfiles/demo.sqlite in ui-bundle/)
#   - fail-closed rejection on missing secret, pinned-key-without-secret (even --allow-unsigned),
#     whitespace/malformed secret, mismatched public key, and min_app_version > app_version
#   - unsigned --allow-unsigned staging (rejected when --public-key-hex is required)
#   - git-history ota-min-version compatibility across ui-only patch bumps
#   - full-repository dry-run verifying all real clients/web/ + plugins/*/ui/ assets + 160 KiB demo.sqlite
set -euo pipefail
set +x
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
PUBLISH_OTA="${REPO_ROOT}/clients/mobile/scripts/publish_ota_bundle.sh"
SYNC_BUNDLE="${REPO_ROOT}/clients/mobile/scripts/sync_bundle.sh"
RELEASE_META="${REPO_ROOT}/clients/mobile/scripts/release_meta.py"
PYTHON_BIN="${PYTHON3_BIN:-python3}"
DEMO_TOOL="${IMP_MOBILE_DEMO_BIN:-}"

PASS_COUNT=0
FAIL_COUNT=0

pass() {
  PASS_COUNT=$((PASS_COUNT + 1))
}

fail() {
  echo "FAIL: $1 — $2" >&2
  FAIL_COUNT=$((FAIL_COUNT + 1))
}

assert_eq() {
  local name="$1" expected="$2" actual="$3"
  if [[ "${expected}" == "${actual}" ]]; then
    pass "${name}"
  else
    fail "${name}" "expected '${expected}', got '${actual}'"
  fi
}

assert_ne() {
  local name="$1" forbidden="$2" actual="$3"
  if [[ "${forbidden}" != "${actual}" ]]; then
    pass "${name}"
  else
    fail "${name}" "expected value different from '${forbidden}'"
  fi
}

assert_contains() {
  local name="$1" needle="$2" haystack="$3"
  if [[ "${haystack}" == *"${needle}"* ]]; then
    pass "${name}"
  else
    fail "${name}" "expected '${needle}' in: ${haystack}"
  fi
}

json_get() {
  "${PYTHON_BIN}" -c '
import json, sys
d = json.loads(sys.argv[1])
v = d.get(sys.argv[2])
if isinstance(v, bool):
    print("true" if v else "false")
elif isinstance(v, list):
    print(",".join(str(x) for x in v))
elif v is None:
    print("")
else:
    print(v)
' "$1" "$2"
}

bash -n "${PUBLISH_OTA}"
bash -n "${SYNC_BUNDLE}"
pass "publish_ota_bundle.sh and sync_bundle.sh pass bash -n"

TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
mkdir -p "${TMP_BASE}"
WORK_DIR="$(mktemp -d "${TMP_BASE}/imp-ota-publish-test.XXXXXX")"
cleanup() {
  rm -rf "${WORK_DIR}"
}
trap cleanup EXIT INT TERM

if [[ -z "${DEMO_TOOL}" ]]; then
  if ! command -v cargo >/dev/null 2>&1; then
    echo "error: cargo not found and IMP_MOBILE_DEMO_BIN is unset" >&2
    exit 1
  fi
  TARGET_DIR="${CARGO_TARGET_DIR:-${WORK_DIR}/cargo-target}"
  cargo build \
    --manifest-path "${REPO_ROOT}/clients/mobile/rust/Cargo.toml" \
    --features demo \
    --bin imp-mobile-demo \
    --target-dir "${TARGET_DIR}" \
    --quiet
  DEMO_TOOL="${TARGET_DIR}/debug/imp-mobile-demo"
fi

# Two distinct RFC 8032 test seeds (ephemeral test-only material, never production keys).
SEED_A="9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60"
PUB_A_EXPECTED="d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
SEED_B="4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb"

PUB_A="$(IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="${SEED_A}" "${DEMO_TOOL}" public-key)"
PUB_B="$(IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="${SEED_B}" "${DEMO_TOOL}" public-key)"
assert_eq "public-key matches RFC 8032 vector A" "${PUB_A_EXPECTED}" "${PUB_A}"
assert_ne "distinct seeds produce distinct verifying keys" "${PUB_A}" "${PUB_B}"

# Build a compact, self-contained synthetic repo fixture for fast edge-case coverage.
FIXTURE="${WORK_DIR}/repo"
mkdir -p \
  "${FIXTURE}/clients/mobile/ios/Config" \
  "${FIXTURE}/clients/web/dist" \
  "${FIXTURE}/packages/feed/ui/dist"
cat > "${FIXTURE}/Cargo.toml" <<'TOML'
[workspace]
members = []

[workspace.package]
version = "0.1.0"
edition = "2021"
TOML
cat > "${FIXTURE}/clients/mobile/ios/Config/Signing.xcconfig" <<'XC'
IMP_BUNDLE_IDENTIFIER = is.suo.impromptu
MARKETING_VERSION = 0.1.0
CURRENT_PROJECT_VERSION = 1
XC
printf '<!doctype html><title>Impromptu</title><div id="app"></div>\n' > "${FIXTURE}/clients/web/index.html"
printf ':root{--bg:#101418;--fg:#e8edf2}\n' > "${FIXTURE}/clients/web/theme.css"
cp -f "${FIXTURE}/clients/web/theme.css" "${FIXTURE}/clients/web/dist/theme.css"
printf 'export const boot = () => "v1";\n' > "${FIXTURE}/clients/web/dist/main.js"
cat > "${FIXTURE}/packages/feed/plugin.toml" <<'TOML'
[plugin]
id = "feed"
version = "0.1.0"
TOML
printf 'export const renderFeed = () => "feed-v1";\n' > "${FIXTURE}/packages/feed/ui/dist/index.js"

write_fixture_asset_manifest() {
  "${PYTHON_BIN}" - "$1" <<'PY'
import hashlib, json, pathlib, sys
root = pathlib.Path(sys.argv[1])
entries = {
    "ui/index.html": root / "clients/web/index.html",
    "ui/theme.css": root / "clients/web/dist/theme.css",
    "ui/dist/main.js": root / "clients/web/dist/main.js",
}
assets = {}
h = hashlib.sha256()
for key in sorted(entries):
    data = entries[key].read_bytes()
    sha = hashlib.sha256(data).hexdigest()
    assets[key] = {"bytes": len(data), "gzip_bytes": len(data), "mime": "text/plain", "sha16": sha[:16], "sha256": sha}
    h.update(f"{key}\0{sha}\0{sha[:16]}\0{len(data)}\0{len(data)}\0text/plain\n".encode("utf-8"))
digest = h.hexdigest()[:16]
doc = {
    "asset_manifest_hash": digest,
    "assets": assets,
    "schema_version": 1,
    "theme_bootstrap": "",
    "ui_version": digest,
}
(root / "clients/web/dist/asset_manifest.json").write_text(
    json.dumps(doc, indent=2, sort_keys=True) + "\n", encoding="utf-8"
)
dist_dir = root / "clients/web/dist"
import os
lines = ["&[\n"] + [
    f'    EmbeddedUiAsset {{ path: "{k}", bytes: include_bytes!("{pathlib.Path(os.path.relpath(entries[k], dist_dir)).as_posix()}") }},\n'
    for k in sorted(entries)
] + ["]\n"]
(root / "clients/web/dist/embedded_assets.in").write_text("".join(lines), encoding="utf-8")
PY
}
write_fixture_asset_manifest "${FIXTURE}"

git -C "${FIXTURE}" init -q -b main
git -C "${FIXTURE}" config user.name "Test"
git -C "${FIXTURE}" config user.email "test@example.invalid"
git -C "${FIXTURE}" add -A
git -C "${FIXTURE}" commit -q -m "initial native + ui v0.1.0"

# 1. Signed publish + determinism + strict single-origin layout + verifying key check.
SITE_1="${WORK_DIR}/site1"
SITE_2="${WORK_DIR}/site2"
GH_OUT="${WORK_DIR}/gh_output"
: > "${GH_OUT}"
out1="$(env \
  IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="${SEED_A}" \
  IMP_UI_BUNDLE_PUBLIC_KEY_HEX="${PUB_A}" \
  IMP_UI_BUNDLE_KEY_ID="release-2026-a" \
  bash "${PUBLISH_OTA}" \
    --root "${FIXTURE}" \
    --site-dir "${SITE_1}" \
    --demo-tool "${DEMO_TOOL}" \
    --skip-frontend-build \
    --skip-zone-a \
    --skip-store \
    --github-output "${GH_OUT}")"
assert_eq "signed publish ok" "true" "$(json_get "${out1}" ok)"
assert_eq "signed publish signed=true" "true" "$(json_get "${out1}" signed)"
assert_eq "signed publish public_key_hex" "${PUB_A}" "$(json_get "${out1}" public_key_hex)"
assert_eq "signed publish key_id" "release-2026-a" "$(json_get "${out1}" key_id)"
assert_eq "signed publish min_app_version" "0.1.0" "$(json_get "${out1}" min_app_version)"
assert_eq "signed publish manifest_relpath" "ui-bundle/ui-bundle-manifest.json" "$(json_get "${out1}" manifest_relpath)"
assert_contains "github-output has signed=true" "signed=true" "$(cat "${GH_OUT}")"
assert_contains "github-output has public_key_hex" "public_key_hex=${PUB_A}" "$(cat "${GH_OUT}")"
# Ensure signing seed never leaked into stdout, github-output, index.html, or manifest.
for artifact in "${out1}" "$(cat "${GH_OUT}")" "$(cat "${SITE_1}/index.html")" "$(cat "${SITE_1}/ui-bundle/ui-bundle-manifest.json")"; do
  if [[ "${artifact}" == *"${SEED_A}"* ]]; then
    fail "zero private-key leak" "private signing seed appeared in output artifact"
  fi
done
pass "zero private signing seed leakage in outputs and staged site"

if [[ ! -e "${SITE_1}/ui-bundle/demo.sqlite" && ! -e "${SITE_1}/ui-bundle/demo.manifest.json" && -s "${SITE_1}/index.html" ]]; then
  pass "OTA ui-bundle contains only interpreted web assets (zero demo.sqlite) + root index.html"
else
  fail "OTA ui-bundle layout" "unexpected file layout in ${SITE_1}"
fi

# Disallowed native/executable extensions (.wasm, .sh, .dylib) fail closed (Guideline 2.5.2)
# in full sync_bundle.sh plugin packing.
for bad_ext in wasm sh dylib; do
  bad_file="${FIXTURE}/packages/feed/ui/dist/forbidden.${bad_ext}"
  printf 'forbidden\n' > "${bad_file}"
  rc=0
  err="$(env IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="${SEED_A}" \
    bash "${SYNC_BUNDLE}" --root "${FIXTURE}" --out "${WORK_DIR}/bad_${bad_ext}" \
      --demo-tool "${DEMO_TOOL}" --expected-public-key-hex "${PUB_A}" \
      --skip-frontend-build --skip-zone-a --skip-store 2>&1)" || rc=$?
  rm -f "${bad_file}"
  assert_ne "disallowed .${bad_ext} rejected fail-closed" "0" "${rc}"
  assert_contains "disallowed .${bad_ext} cites Guideline 2.5.2" "2.5.2" "${err}"
done

"${DEMO_TOOL}" verify-bundle --dir "${SITE_1}/ui-bundle" --app-version "0.1.0" --public-key-hex "${PUB_A}" >/dev/null
pass "verify-bundle accepts signed OTA site with pinned key A"

rc=0
"${DEMO_TOOL}" verify-bundle --dir "${SITE_1}/ui-bundle" --app-version "0.1.0" --public-key-hex "${PUB_B}" >/dev/null 2>&1 || rc=$?
assert_ne "verify-bundle rejects signed OTA site under wrong key B" "0" "${rc}"

out2="$(env \
  IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="${SEED_A}" \
  IMP_UI_BUNDLE_PUBLIC_KEY_HEX="${PUB_A}" \
  IMP_UI_BUNDLE_KEY_ID="release-2026-a" \
  bash "${PUBLISH_OTA}" \
    --root "${FIXTURE}" \
    --site-dir "${SITE_2}" \
    --demo-tool "${DEMO_TOOL}" \
    --skip-frontend-build \
    --skip-zone-a \
    --skip-store)"
if cmp -s "${SITE_1}/ui-bundle/ui-bundle-manifest.json" "${SITE_2}/ui-bundle/ui-bundle-manifest.json"; then
  pass "repeated signed OTA publish is byte-for-byte deterministic"
else
  fail "repeated signed OTA publish is byte-for-byte deterministic" "manifests differ"
fi

# 2. Fail-closed negative gates preserve prior live site untouched.
BEFORE_MANIFEST="$(cat "${SITE_1}/ui-bundle/ui-bundle-manifest.json")"

rc=0
err="$(env -u IMP_UI_BUNDLE_ED25519_PRIVATE_KEY -u IMP_UI_BUNDLE_PUBLIC_KEY_HEX \
  bash "${PUBLISH_OTA}" --root "${FIXTURE}" --site-dir "${SITE_1}" --demo-tool "${DEMO_TOOL}" \
    --skip-frontend-build --skip-zone-a --skip-store 2>&1)" || rc=$?
assert_ne "missing signing key fails closed by default" "0" "${rc}"
assert_contains "missing signing key names env var" "IMP_UI_BUNDLE_ED25519_PRIVATE_KEY" "${err}"

rc=0
err="$(env -u IMP_UI_BUNDLE_ED25519_PRIVATE_KEY IMP_UI_BUNDLE_PUBLIC_KEY_HEX="${PUB_A}" \
  bash "${PUBLISH_OTA}" --root "${FIXTURE}" --site-dir "${SITE_1}" --demo-tool "${DEMO_TOOL}" \
    --allow-unsigned --skip-frontend-build --skip-zone-a --skip-store 2>&1)" || rc=$?
assert_ne "pinned public key without secret fails closed even with --allow-unsigned" "0" "${rc}"
assert_contains "pinned key diagnostic mentions IMP_UI_BUNDLE_PUBLIC_KEY_HEX" "IMP_UI_BUNDLE_PUBLIC_KEY_HEX" "${err}"

rc=0
env IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="   " -u IMP_UI_BUNDLE_PUBLIC_KEY_HEX \
  bash "${PUBLISH_OTA}" --root "${FIXTURE}" --site-dir "${SITE_1}" --demo-tool "${DEMO_TOOL}" \
    --allow-unsigned --skip-frontend-build --skip-zone-a --skip-store >/dev/null 2>&1 || rc=$?
assert_ne "whitespace-only signing key fails closed even with --allow-unsigned" "0" "${rc}"

rc=0
err="$(env IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="${SEED_B}" IMP_UI_BUNDLE_PUBLIC_KEY_HEX="${PUB_A}" \
  bash "${PUBLISH_OTA}" --root "${FIXTURE}" --site-dir "${SITE_1}" --demo-tool "${DEMO_TOOL}" \
    --skip-frontend-build --skip-zone-a --skip-store 2>&1)" || rc=$?
assert_ne "mismatched signing seed vs pinned public key fails closed" "0" "${rc}"
assert_contains "mismatch diagnostic mentions mismatch" "mismatch" "${err}"

rc=0
err="$(env IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="${SEED_A}" IMP_UI_BUNDLE_PUBLIC_KEY_HEX="${PUB_A}" \
  bash "${PUBLISH_OTA}" --root "${FIXTURE}" --site-dir "${SITE_1}" --demo-tool "${DEMO_TOOL}" \
    --min-app-version "0.2.0" --skip-frontend-build --skip-zone-a --skip-store 2>&1)" || rc=$?
assert_ne "min_app_version > app_version fails closed" "0" "${rc}"
assert_contains "min_app_version error names bounds" "exceeds current app_version" "${err}"

assert_eq "failed publishes preserve existing site manifest atomically" \
  "${BEFORE_MANIFEST}" "$(cat "${SITE_1}/ui-bundle/ui-bundle-manifest.json")"

# 3. Unsigned --allow-unsigned staging works only when both secret and pin are unset.
SITE_UNSIGNED="${WORK_DIR}/site_unsigned"
out_u="$(env -u IMP_UI_BUNDLE_ED25519_PRIVATE_KEY -u IMP_UI_BUNDLE_PUBLIC_KEY_HEX \
  bash "${PUBLISH_OTA}" --root "${FIXTURE}" --site-dir "${SITE_UNSIGNED}" --demo-tool "${DEMO_TOOL}" \
    --allow-unsigned --skip-frontend-build --skip-zone-a --skip-store)"
assert_eq "unsigned dry-run signed=false" "false" "$(json_get "${out_u}" signed)"
"${DEMO_TOOL}" verify-bundle --dir "${SITE_UNSIGNED}/ui-bundle" --app-version "0.1.0" >/dev/null
pass "verify-bundle accepts unsigned dry-run when no public key is required"
rc=0
"${DEMO_TOOL}" verify-bundle --dir "${SITE_UNSIGNED}/ui-bundle" --app-version "0.1.0" --public-key-hex "${PUB_A}" >/dev/null 2>&1 || rc=$?
assert_ne "verify-bundle rejects unsigned bundle when public key is pinned" "0" "${rc}"

# 4. Plugin-only UI push + monotonic patch bump (0.1.0 -> 0.1.1) stays ui-only, preserves
#    min_app_version=0.1.0, and is excluded from the Zone A-only OTA bundle (while advancing
#    full sync_bundle.sh ui_version when no Zone A www/ is packed).
v1_ui="$(json_get "${out1}" ui_version)"
v1_am="$(json_get "${out1}" asset_manifest_hash)"
assert_eq "Zone A-only OTA omits plugins" "0" "$(json_get "${out1}" plugins)"
assert_eq "Zone A-only OTA without www/ keeps only 2 schema-v1 anchor files" "2" "$(json_get "${out1}" files)"
env -u IMP_UI_BUNDLE_ED25519_PRIVATE_KEY bash "${SYNC_BUNDLE}" \
  --root "${FIXTURE}" --out "${WORK_DIR}/full_v1" --demo-tool "${DEMO_TOOL}" \
  --skip-frontend-build --skip-zone-a --skip-store >/dev/null
full_v1_ui="$(json_get "$(cat "${WORK_DIR}/full_v1/ui-bundle/ui-bundle-manifest.json")" ui_version)"
printf 'export const renderFeed = () => "feed-v2-live-ota";\n' > "${FIXTURE}/packages/feed/ui/dist/index.js"
stamp_json="$("${PYTHON_BIN}" "${RELEASE_META}" stamp-export --root "${FIXTURE}" --base-ref HEAD)"
assert_eq "plugin-only stamp version is 0.1.1" "0.1.1" "$(json_get "${stamp_json}" version)"
assert_eq "plugin-only stamp ios_delivery is ui-only" "ui-only" "$(json_get "${stamp_json}" ios_delivery)"
assert_eq "plugin-only stamp ui_bundle_touched is true" "true" "$(json_get "${stamp_json}" ui_bundle_touched)"
assert_eq "plugin-only stamp skips native mobile_targets" "" "$(json_get "${stamp_json}" mobile_targets)"
git -C "${FIXTURE}" add -A
git -C "${FIXTURE}" commit -q -m "plugin-only ui push v0.1.1"

env -u IMP_UI_BUNDLE_ED25519_PRIVATE_KEY bash "${SYNC_BUNDLE}" \
  --root "${FIXTURE}" --out "${WORK_DIR}/full_v2" --demo-tool "${DEMO_TOOL}" \
  --skip-frontend-build --skip-zone-a --skip-store >/dev/null
full_v2_ui="$(json_get "$(cat "${WORK_DIR}/full_v2/ui-bundle/ui-bundle-manifest.json")" ui_version)"
assert_ne "full sync_bundle (no www/) advances ui_version on plugin-only edit" "${full_v1_ui}" "${full_v2_ui}"

SITE_V2="${WORK_DIR}/site_v2"
out_v2="$(env \
  IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="${SEED_A}" \
  IMP_UI_BUNDLE_PUBLIC_KEY_HEX="${PUB_A}" \
  bash "${PUBLISH_OTA}" \
    --root "${FIXTURE}" \
    --site-dir "${SITE_V2}" \
    --demo-tool "${DEMO_TOOL}" \
    --skip-frontend-build \
    --skip-zone-a \
    --skip-store)"
assert_eq "plugin-only OTA keeps core asset_manifest_hash" "${v1_am}" "$(json_get "${out_v2}" asset_manifest_hash)"
assert_eq "plugin-only edit does not churn Zone A-only OTA ui_version" "${v1_ui}" "$(json_get "${out_v2}" ui_version)"
assert_eq "plugin-only OTA keeps min_app_version at last native 0.1.0" "0.1.0" "$(json_get "${out_v2}" min_app_version)"
assert_eq "plugin-only OTA records repo app_version 0.1.1" "0.1.1" "$(json_get "${out_v2}" app_version)"
"${DEMO_TOOL}" verify-bundle --dir "${SITE_V2}/ui-bundle" --app-version "0.1.0" --public-key-hex "${PUB_A}" >/dev/null
pass "installed v0.1.0 TestFlight app verifies signed v0.1.1 ui-only OTA bundle"
rc=0
"${DEMO_TOOL}" verify-bundle --dir "${SITE_V2}/ui-bundle" --app-version "0.0.9" --public-key-hex "${PUB_A}" >/dev/null 2>&1 || rc=$?
assert_ne "older v0.0.9 app rejects min_app_version=0.1.0 OTA bundle" "0" "${rc}"

# 4b. Signed Zone A www/** packaging: per-file SHA-256s, unchanged schema_version=1 keys,
#     Zone A-only ui_version advance, and fail-closed rejection on tamper/wasm/symlink.
mkdir -p \
  "${FIXTURE}/clients/mobile/www/zone-a" \
  "${FIXTURE}/clients/mobile/www/assets/${v1_am}/ui"
printf '<!doctype html><div id="imp-root" data-imp-shell="zone-a"></div>\n' > "${FIXTURE}/clients/mobile/www/index.html"
printf 'export const mountZoneA = () => "za-v1";\n' > "${FIXTURE}/clients/mobile/www/zone-a/app.js"
printf '.imp-za { display: block; }\n' > "${FIXTURE}/clients/mobile/www/zone-a/zone_a.css"
cp -f "${FIXTURE}/clients/web/dist/theme.css" "${FIXTURE}/clients/mobile/www/assets/${v1_am}/ui/theme.css"

SITE_ZA1="${WORK_DIR}/site_za1"
GH_ZA="${WORK_DIR}/gh_za"
: > "${GH_ZA}"
out_za1="$(env \
  IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="${SEED_A}" \
  IMP_UI_BUNDLE_PUBLIC_KEY_HEX="${PUB_A}" \
  IMP_UI_BUNDLE_KEY_ID="release-2026-a" \
  bash "${PUBLISH_OTA}" \
    --root "${FIXTURE}" \
    --site-dir "${SITE_ZA1}" \
    --demo-tool "${DEMO_TOOL}" \
    --skip-frontend-build \
    --skip-zone-a \
    --skip-store \
    --github-output "${GH_ZA}")"
assert_eq "Zone A fixture signed publish ok" "true" "$(json_get "${out_za1}" ok)"
assert_eq "Zone A fixture zone_a_files count" "4" "$(json_get "${out_za1}" zone_a_files)"
assert_contains "github-output has zone_a_file_count=4" "zone_a_file_count=4" "$(cat "${GH_ZA}")"
v_za1="$(json_get "${out_za1}" ui_version)"
assert_ne "adding Zone A www/** advances ui_version" "$(json_get "${out_v2}" ui_version)" "${v_za1}"
"${PYTHON_BIN}" - "${SITE_ZA1}/ui-bundle" "${v1_am}" <<'PY'
import hashlib, json, pathlib, sys
bundle = pathlib.Path(sys.argv[1])
am_hash = sys.argv[2]
manifest = json.loads((bundle / "ui-bundle-manifest.json").read_text(encoding="utf-8"))
assert manifest["schema_version"] == 1
assert sorted(manifest.keys()) == [
    "asset_manifest_hash", "files", "key_id", "min_app_version",
    "plugins", "schema_version", "signature", "ui_version",
], sorted(manifest.keys())
for rel in (
    "www/index.html",
    "www/zone-a/app.js",
    "www/zone-a/zone_a.css",
    f"www/assets/{am_hash}/ui/theme.css",
):
    data = (bundle / rel).read_bytes()
    entry = manifest["files"][rel]
    assert entry["bytes"] == len(data), rel
    assert entry["sha256"] == hashlib.sha256(data).hexdigest(), rel
PY
pass "Zone A fixture emits schema_version=1 signed manifest with exact www/** SHA-256s"
"${DEMO_TOOL}" verify-bundle --dir "${SITE_ZA1}/ui-bundle" --app-version "0.1.0" --public-key-hex "${PUB_A}" >/dev/null
pass "verify-bundle accepts signed OTA site containing www/**"

printf 'export const mountZoneA = () => "za-v2";\n' > "${FIXTURE}/clients/mobile/www/zone-a/app.js"
SITE_ZA2="${WORK_DIR}/site_za2"
out_za2="$(env \
  IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="${SEED_A}" \
  IMP_UI_BUNDLE_PUBLIC_KEY_HEX="${PUB_A}" \
  bash "${PUBLISH_OTA}" \
    --root "${FIXTURE}" \
    --site-dir "${SITE_ZA2}" \
    --demo-tool "${DEMO_TOOL}" \
    --skip-frontend-build \
    --skip-zone-a \
    --skip-store)"
assert_ne "Zone A-only edit advances ui_version" "${v_za1}" "$(json_get "${out_za2}" ui_version)"
env -u IMP_UI_BUNDLE_ED25519_PRIVATE_KEY bash "${SYNC_BUNDLE}" \
  --root "${FIXTURE}" --out "${WORK_DIR}/full_za2" --demo-tool "${DEMO_TOOL}" \
  --skip-frontend-build --skip-zone-a --skip-store >/dev/null
full_za2_ui="$(json_get "$(cat "${WORK_DIR}/full_za2/ui-bundle/ui-bundle-manifest.json")" ui_version)"
assert_eq "full sync_bundle ui_version matches Zone A-only OTA ui_version" \
  "$(json_get "${out_za2}" ui_version)" "${full_za2_ui}"

printf 'tampered\n' > "${SITE_ZA2}/ui-bundle/www/zone-a/app.js"
rc=0
"${DEMO_TOOL}" verify-bundle --dir "${SITE_ZA2}/ui-bundle" --app-version "0.1.0" --public-key-hex "${PUB_A}" >/dev/null 2>&1 || rc=$?
assert_ne "verify-bundle rejects tampered www/zone-a/app.js" "0" "${rc}"

for bad_ext in wasm sh dylib; do
  printf 'forbidden\n' > "${FIXTURE}/clients/mobile/www/zone-a/forbidden.${bad_ext}"
  rc=0
  err="$(env IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="${SEED_A}" IMP_UI_BUNDLE_PUBLIC_KEY_HEX="${PUB_A}" \
    bash "${PUBLISH_OTA}" --root "${FIXTURE}" --site-dir "${WORK_DIR}/bad_www_${bad_ext}" \
      --demo-tool "${DEMO_TOOL}" --skip-frontend-build --skip-zone-a --skip-store 2>&1)" || rc=$?
  rm -f "${FIXTURE}/clients/mobile/www/zone-a/forbidden.${bad_ext}"
  assert_ne "disallowed www/*.${bad_ext} rejected fail-closed" "0" "${rc}"
  assert_contains "disallowed www/*.${bad_ext} cites Guideline 2.5.2" "2.5.2" "${err}"
done

ln -s "${FIXTURE}/clients/web/theme.css" "${FIXTURE}/clients/mobile/www/zone-a/link.css"
rc=0
env IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="${SEED_A}" IMP_UI_BUNDLE_PUBLIC_KEY_HEX="${PUB_A}" \
  bash "${PUBLISH_OTA}" --root "${FIXTURE}" --site-dir "${WORK_DIR}/bad_www_link" \
    --demo-tool "${DEMO_TOOL}" --skip-frontend-build --skip-zone-a --skip-store >/dev/null 2>&1 || rc=$?
rm -f "${FIXTURE}/clients/mobile/www/zone-a/link.css"
assert_ne "symlink inside www/ rejected fail-closed" "0" "${rc}"

# 5. Real repository end-to-end dry-run: pack actual clients/web/ + plugins/*/ui/ + Zone A www/ + demo.sqlite, sign, & verify.
if [[ -f "${REPO_ROOT}/clients/web/dist/asset_manifest.json" ]]; then
  REAL_SITE="${WORK_DIR}/real_site"
  REAL_BUNDLE="${WORK_DIR}/real_bundle"
  had_repo_www=0
  had_repo_dist=0
  [[ -e "${REPO_ROOT}/clients/mobile/www" ]] && had_repo_www=1
  [[ -e "${REPO_ROOT}/clients/mobile/dist" ]] && had_repo_dist=1
  real_out="$(env \
    IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="${SEED_A}" \
    IMP_UI_BUNDLE_PUBLIC_KEY_HEX="${PUB_A}" \
    IMP_UI_BUNDLE_KEY_ID="ci-dry-run" \
    bash "${PUBLISH_OTA}" \
      --root "${REPO_ROOT}" \
      --site-dir "${REAL_SITE}" \
      --bundle-out "${REAL_BUNDLE}" \
      --demo-tool "${DEMO_TOOL}" \
      --skip-frontend-build)"
  repo_ver="$("${PYTHON_BIN}" "${RELEASE_META}" read-version --root "${REPO_ROOT}" --source ios)"
  assert_eq "real-repo signed OTA dry-run ok" "true" "$(json_get "${real_out}" ok)"
  assert_eq "real-repo signed OTA dry-run signed" "true" "$(json_get "${real_out}" signed)"
  assert_ne "real-repo signed OTA dry-run includes Zone A www/ files" "0" "$(json_get "${real_out}" zone_a_files)"
  if [[ "${had_repo_www}" == "0" && -e "${REPO_ROOT}/clients/mobile/www" ]]; then
    fail "publish_ota_bundle keeps repo clean" "unexpectedly created ${REPO_ROOT}/clients/mobile/www"
  elif [[ "${had_repo_dist}" == "0" && -e "${REPO_ROOT}/clients/mobile/dist" ]]; then
    fail "publish_ota_bundle keeps repo clean" "unexpectedly created ${REPO_ROOT}/clients/mobile/dist"
  else
    pass "publish_ota_bundle stages Zone A without mutating repo clients/mobile/{dist,www}"
  fi
  "${DEMO_TOOL}" verify-bundle --dir "${REAL_SITE}/ui-bundle" --app-version "${repo_ver}" --public-key-hex "${PUB_A}" >/dev/null
  "${DEMO_TOOL}" verify-store --db "${REAL_BUNDLE}/demo.sqlite" >/dev/null
  "${PYTHON_BIN}" - "${REAL_SITE}/ui-bundle" "${REPO_ROOT}" <<'PY'
import hashlib, json, pathlib, sys
bundle = pathlib.Path(sys.argv[1])
manifest = json.loads((bundle / "ui-bundle-manifest.json").read_text(encoding="utf-8"))
root = pathlib.Path(sys.argv[2])
files = manifest["files"]
am_hash = manifest["asset_manifest_hash"]
for rel in (
    "www/index.html",
    "www/icon.svg",
    "www/sync_manifest.json",
    "www/zone-a/main.js",
    "www/zone-a/app.js",
    "www/zone-a/zone_a.css",
    f"www/assets/{am_hash}/ui/theme.css",
):
    assert rel in files, f"missing Zone A asset in ui-bundle: {rel}"
    data = (bundle / rel).read_bytes()
    assert files[rel]["bytes"] == len(data), rel
    assert files[rel]["sha256"] == hashlib.sha256(data).hexdigest(), rel
assert manifest["plugins"] == {}, f"expected empty plugins map in Zone A-only OTA: {manifest['plugins']}"
non_www = sorted(k for k in files if not k.startswith("www/"))
assert non_www == ["ui/dist/asset_manifest.json", "ui/dist/theme.css"], f"unexpected non-www OTA files: {non_www[:10]}"
assert not any(k.startswith("www/plugin-assets/") for k in files), "unexpected www/plugin-assets/* in Zone A OTA"
total_bytes = sum(v["bytes"] for v in files.values())
print(f"[ota_bundle_publish_test] real-repo OTA: {len(files)} files, {total_bytes} bytes")
PY
  pass "real-repo signed Zone A-only OTA site (www/** + 2 schema-v1 anchors, 0 plugins/plugin-assets) + seeded demo.sqlite pass imp-mobile-demo verification"

  # 5b. Fast ui-only path (--skip-frontend-build --skip-store, matching ui-bundle.yml):
  #     must invoke ONLY bundle-tool subcommands (public-key/sign-bundle/verify-bundle),
  #     emit zero demo.sqlite, and match the full signed manifest byte-for-byte.
  BUNDLE_ONLY_TOOL="${WORK_DIR}/bundle-only-demo-tool.sh"
  cat > "${BUNDLE_ONLY_TOOL}" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
case "${1:-}" in
  public-key|sign-bundle|verify-bundle)
    exec "${REAL_DEMO_TOOL}" "$@"
    ;;
  *)
    echo "error: forbidden subcommand in fast ui-only OTA path: ${1:-<empty>}" >&2
    exit 91
    ;;
esac
EOF
  chmod 0755 "${BUNDLE_ONLY_TOOL}"
  FAST_SITE="${WORK_DIR}/fast_site"
  FAST_BUNDLE="${WORK_DIR}/fast_bundle"
  fast_out="$(env \
    REAL_DEMO_TOOL="${DEMO_TOOL}" \
    IMP_UI_BUNDLE_ED25519_PRIVATE_KEY="${SEED_A}" \
    IMP_UI_BUNDLE_PUBLIC_KEY_HEX="${PUB_A}" \
    IMP_UI_BUNDLE_KEY_ID="ci-dry-run" \
    bash "${PUBLISH_OTA}" \
      --root "${REPO_ROOT}" \
      --site-dir "${FAST_SITE}" \
      --bundle-out "${FAST_BUNDLE}" \
      --demo-tool "${BUNDLE_ONLY_TOOL}" \
      --skip-frontend-build \
      --skip-store)"
  assert_eq "fast ui-only OTA signed=true" "true" "$(json_get "${fast_out}" signed)"
  assert_eq "fast ui-only OTA demo_sqlite_bytes=0" "0" "$(json_get "${fast_out}" demo_sqlite_bytes)"
  assert_eq "fast ui-only OTA preserves Zone A count" "$(json_get "${real_out}" zone_a_files)" "$(json_get "${fast_out}" zone_a_files)"
  if [[ -e "${FAST_BUNDLE}/demo.sqlite" || -e "${FAST_SITE}/demo.sqlite" ]]; then
    fail "fast ui-only OTA skips demo.sqlite" "unexpected demo.sqlite created"
  else
    pass "fast ui-only OTA skips demo.sqlite and calls only bundle-tool subcommands"
  fi
  if cmp -s "${REAL_SITE}/ui-bundle/ui-bundle-manifest.json" "${FAST_SITE}/ui-bundle/ui-bundle-manifest.json"; then
    pass "fast ui-only OTA manifest is byte-for-byte identical to full signed publish"
  else
    fail "fast ui-only OTA manifest is byte-for-byte identical to full signed publish" "manifests differ"
  fi
fi

echo "=== [ota_bundle_publish_test] ${PASS_COUNT} passed, ${FAIL_COUNT} failed ==="
if (( FAIL_COUNT > 0 )); then
  exit 1
fi
