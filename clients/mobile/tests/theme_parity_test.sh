#!/usr/bin/env bash
# Deterministic tests for clients/mobile/scripts/sync_theme.py and clients/mobile/scripts/sync_web.sh.
# Verifies canonical clients/web/theme + clients/web/src/logo.rs tethering, idempotent asset generation,
# exact 1024x1024 opaque 8-bit RGB AppIcon.png output, and fail-fast mutation detection
# across default theme ID, color scheme, surface palette, logo geometry, and raw CSS/TS drift.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
SYNC_THEME="${REPO_ROOT}/clients/mobile/scripts/sync_theme.py"
SYNC_WEB="${REPO_ROOT}/clients/mobile/scripts/sync_web.sh"
PYTHON_BIN="${PYTHON3_BIN:-python3}"

PASS=0
FAIL=0

pass() {
  PASS=$((PASS + 1))
  printf '  [PASS] %s\n' "$1"
}

fail() {
  FAIL=$((FAIL + 1))
  printf '  [FAIL] %s\n' "$1" >&2
}

assert_contains() {
  local label="$1" haystack="$2" needle="$3"
  if [[ "${haystack}" == *"${needle}"* ]]; then
    pass "${label}"
  else
    fail "${label}: expected '${needle}' in '${haystack}'"
  fi
}

assert_fails_with() {
  local label="$1" root="$2" needle="$3"
  shift 3
  local rc=0 out=""
  out="$("${PYTHON_BIN}" "${SYNC_THEME}" --root "${root}" --check "$@" 2>&1)" || rc=$?
  if [[ "${rc}" -ne 0 && "${out}" == *"${needle}"* ]]; then
    pass "${label}"
  else
    fail "${label}: expected non-zero exit containing '${needle}', got rc=${rc}: ${out}"
  fi
}

TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
TEST_ROOT="$(mktemp -d "${TMP_BASE%/}/imp-theme-parity.XXXXXX")"
trap 'rm -rf "${TEST_ROOT}"' EXIT

echo "=== [theme_parity_test] live repository parity ==="
if "${PYTHON_BIN}" "${SYNC_THEME}" --root "${REPO_ROOT}" --check; then
  pass "live repo passes sync_theme.py --check"
else
  fail "live repo passes sync_theme.py --check"
fi

if [[ -f "${REPO_ROOT}/clients/mobile/www/index.html" ]]; then
  if "${PYTHON_BIN}" "${SYNC_THEME}" --root "${REPO_ROOT}" --check --check-bundle; then
    pass "live synced clients/mobile/www bundle passes --check-bundle"
  else
    fail "live synced clients/mobile/www bundle passes --check-bundle"
  fi
fi

# Verify AppIcon.png is 1024x1024 8-bit RGB (no alpha), opaque M2 corners + B5 glyph pixels.
"${PYTHON_BIN}" - "${REPO_ROOT}" <<'PY'
import json, pathlib, struct, subprocess, sys, zlib

root = pathlib.Path(sys.argv[1])
meta = json.loads(
    subprocess.check_output([sys.executable, str(root / "clients/mobile/scripts/sync_theme.py"), "--root", str(root), "--json"], text=True)
)
icon = (root / "clients/mobile/ios/App/Assets.xcassets/AppIcon.appiconset/AppIcon.png").read_bytes()
assert icon[:8] == b"\x89PNG\r\n\x1a\n", "PNG signature"
pos = 8
chunks = []
idat = bytearray()
while pos < len(icon):
    (length,) = struct.unpack(">I", icon[pos : pos + 4])
    tag = icon[pos + 4 : pos + 8]
    data = icon[pos + 8 : pos + 8 + length]
    pos += 12 + length
    chunks.append(tag)
    if tag == b"IHDR":
        w, h, depth, ctype, comp, filt, interlace = struct.unpack(">IIBBBBB", data)
        assert (w, h, depth, ctype, comp, filt, interlace) == (1024, 1024, 8, 2, 0, 0, 0), (w, h, depth, ctype)
    elif tag == b"IDAT":
        idat.extend(data)
assert chunks == [b"IHDR", b"IDAT", b"IEND"], f"unexpected non-deterministic chunks: {chunks}"

raw = zlib.decompress(bytes(idat))
stride = 1 + 1024 * 3
assert len(raw) == 1024 * stride

def px(x: int, y: int) -> str:
    off = y * stride + 1 + x * 3
    return f"#{raw[off]:02x}{raw[off + 1]:02x}{raw[off + 2]:02x}"

logo = meta["logo"]
assert px(0, 0) == logo["bg"], f"corner {px(0, 0)} != {logo['bg']}"
assert px(1023, 1023) == logo["bg"], "bottom-right corner"
assert px(512, 256) == logo["accent"], f"cursor center {px(512, 256)} != {logo['accent']}"
assert px(512, 352) == logo["bg"], f"cursor-to-stem gap {px(512, 352)} != {logo['bg']}"
assert px(416, 432) == logo["fg"], f"top-left flag overhang {px(416, 432)} != {logo['fg']}"
assert px(416, 600) == logo["bg"], f"below flag left of stem {px(416, 600)} != {logo['bg']}"
assert px(512, 600) == logo["fg"], f"vertical stem center {px(512, 600)} != {logo['fg']}"
assert px(512, 900) == logo["bg"], f"footless bottom margin {px(512, 900)} != {logo['bg']}"
# Rounded cursor corner (448, 192) is smoothly clipped to bg, while interior is accent.
assert px(448, 192) == logo["bg"], f"rounded cursor outer corner {px(448, 192)}"
PY
pass "AppIcon.png is deterministic 1024x1024 8-bit RGB (no alpha) with exact Concept B5 pixels"

echo "=== [theme_parity_test] mutation & auto-propagation suite ==="
make_fixture() {
  local dst="${TEST_ROOT}/fixture"
  rm -rf "${dst}"
  mkdir -p \
    "${dst}/clients/web/theme/themes" \
    "${dst}/clients/web/theme/dist" \
    "${dst}/clients/web/components" \
    "${dst}/clients/web/src" \
    "${dst}/clients/web/dist" \
    "${dst}/clients/mobile/src" \
    "${dst}/clients/mobile/dist" \
    "${dst}/clients/mobile/scripts" \
    "${dst}/clients/mobile/ios/App/Assets.xcassets/LaunchBackground.colorset" \
    "${dst}/clients/mobile/ios/App/Assets.xcassets/AppIcon.appiconset" \
    "${dst}/clients/mobile/ios/Sources/ImpromptuIOSCore"
  cp "${REPO_ROOT}/clients/web/theme/theme.ts" "${dst}/clients/web/theme/theme.ts"
  cp "${REPO_ROOT}/clients/web/theme/tokens.css" "${dst}/clients/web/theme/tokens.css"
  cp "${REPO_ROOT}/clients/web/theme/scales.css" "${dst}/clients/web/theme/scales.css"
  cp "${REPO_ROOT}/clients/web/theme/base.css" "${dst}/clients/web/theme/base.css"
  cp "${REPO_ROOT}"/clients/web/theme/themes/*.css "${dst}/clients/web/theme/themes/"
  cp "${REPO_ROOT}/clients/web/components/omnibox.css" "${dst}/clients/web/components/omnibox.css"
  cp "${REPO_ROOT}/clients/web/components/shell.ts" "${dst}/clients/web/components/shell.ts"
  cp "${REPO_ROOT}/clients/web/src/logo.rs" "${dst}/clients/web/src/logo.rs"
  cp "${REPO_ROOT}/clients/web/src/settings.rs" "${dst}/clients/web/src/settings.rs"
  cp "${REPO_ROOT}"/clients/mobile/src/*.ts "${REPO_ROOT}"/clients/mobile/src/*.css "${dst}/clients/mobile/src/"
  cp "${REPO_ROOT}/clients/mobile/scripts/sync_theme.py" "${REPO_ROOT}/clients/mobile/scripts/sync_web.sh" "${REPO_ROOT}/clients/mobile/scripts/release_meta.py" "${dst}/clients/mobile/scripts/"
  cp "${REPO_ROOT}/clients/mobile/ios/Info.plist" "${dst}/clients/mobile/ios/Info.plist"
  cp "${REPO_ROOT}/clients/mobile/ios/App/RootViewController.swift" "${dst}/clients/mobile/ios/App/"
  cp "${REPO_ROOT}/clients/mobile/ios/App/InstanceViewManager.swift" "${dst}/clients/mobile/ios/App/"
  cp "${REPO_ROOT}/clients/mobile/ios/App/SSOAuthController.swift" "${dst}/clients/mobile/ios/App/"
  cp "${REPO_ROOT}/clients/mobile/ios/App/WebViewShell.swift" "${dst}/clients/mobile/ios/App/"
  cp "${REPO_ROOT}/clients/mobile/ios/App/Assets.xcassets/LaunchBackground.colorset/Contents.json" \
    "${dst}/clients/mobile/ios/App/Assets.xcassets/LaunchBackground.colorset/Contents.json"
  cp "${REPO_ROOT}/clients/mobile/ios/App/Assets.xcassets/AppIcon.appiconset/Contents.json" \
    "${dst}/clients/mobile/ios/App/Assets.xcassets/AppIcon.appiconset/Contents.json"
  cp "${REPO_ROOT}/clients/mobile/ios/App/Assets.xcassets/AppIcon.appiconset/AppIcon.png" \
    "${dst}/clients/mobile/ios/App/Assets.xcassets/AppIcon.appiconset/AppIcon.png"
  cp "${REPO_ROOT}/clients/mobile/ios/Sources/ImpromptuIOSCore/InstanceRegistry.swift" \
    "${dst}/clients/mobile/ios/Sources/ImpromptuIOSCore/InstanceRegistry.swift"
  printf '%s\n' "${dst}"
}

FX="$(make_fixture)"
sync_out="$("${PYTHON_BIN}" "${SYNC_THEME}" --root "${FX}" --sync)"
assert_contains "idempotent --sync makes zero changes" "${sync_out}" "already up to date"

# 1. Switching DEFAULT_THEME_ID to warm-paper + DEFAULT_COLOR_SCHEME to light fails --check,
# then --sync + sync_web.sh propagate both automatically (zero manual mobile/theme edits).
"${PYTHON_BIN}" - "${FX}" <<'PY'
import hashlib, json, pathlib, sys
fx = pathlib.Path(sys.argv[1])
for rel, old, new in [
    ("clients/web/theme/theme.ts", "DEFAULT_THEME_ID = 'terminal-one-dark'", "DEFAULT_THEME_ID = 'warm-paper'"),
    ("clients/web/theme/theme.ts", "DEFAULT_COLOR_SCHEME: ColorSchemePref = 'dark'", "DEFAULT_COLOR_SCHEME: ColorSchemePref = 'light'"),
    ("clients/web/src/settings.rs", 'DEFAULT_UI_THEME_ID: &str = "terminal-one-dark"', 'DEFAULT_UI_THEME_ID: &str = "warm-paper"'),
    ("clients/web/src/settings.rs", 'DEFAULT_UI_COLOR_SCHEME: &str = "dark"', 'DEFAULT_UI_COLOR_SCHEME: &str = "light"'),
]:
    p = fx / rel
    p.write_text(p.read_text().replace(old, new, 1))
PY
assert_fails_with "detects LaunchBackground drift when default theme changes to warm-paper" "${FX}" "LaunchBackground.colorset"
assert_fails_with "detects InstanceRegistry.swift default scheme drift" "${FX}" "InstanceRegistry.swift"

"${PYTHON_BIN}" - "${FX}" <<'PY'
import hashlib, json, pathlib, sys
fx = pathlib.Path(sys.argv[1])
rs = fx / "clients/mobile/ios/Sources/ImpromptuIOSCore/InstanceRegistry.swift"
rs.write_text(rs.read_text().replace("theme: ThemePreference = .dark", "theme: ThemePreference = .light", 1))
# Minimal clients/web/dist fixture to verify sync_web.sh auto-propagates warm-paper + light + #f7f3ed.
assets = {}
emb = ["&["]
files = {
    "ui/theme.css": ("theme.css", "@layer tokens{}\n"),
    "ui/boot.css": ("boot.css", "@layer base{}\n"),
    "ui/theme/index.js": ("../theme/dist/index.js", "export {};\n"),
    "ui/theme/themes/warm-paper.css": ("../theme/themes/warm-paper.css", (fx / "clients/web/theme/themes/warm-paper.css").read_text()),
    "ui/theme/themes/terminal.css": ("../theme/themes/terminal.css", (fx / "clients/web/theme/themes/terminal.css").read_text()),
    "ui/theme/themes/terminal-one-dark.css": ("../theme/themes/terminal-one-dark.css", (fx / "clients/web/theme/themes/terminal-one-dark.css").read_text()),
}
for key, (inc, body) in files.items():
    data = body.encode()
    if not inc.startswith("../theme/themes/"):
        (fx / "clients/web/dist" / inc).write_bytes(data)
    assets[key] = {"sha256": hashlib.sha256(data).hexdigest(), "bytes": len(data)}
    emb.append(f'  EmbeddedUiAsset {{ path: "{key}", bytes: include_bytes!("{inc}") }},')
emb.append("]\n")
(fx / "clients/web/dist/asset_manifest.json").write_text(json.dumps({"asset_manifest_hash": "abcdef0123456789", "assets": assets}))
(fx / "clients/web/dist/embedded_assets.in").write_text("\n".join(emb))
(fx / "clients/mobile/dist/main.js").write_text("export {};\n")
(fx / "clients/mobile/dist/zone_a.css").write_text("@layer widgets {}\n")
PY
"${PYTHON_BIN}" "${SYNC_THEME}" --root "${FX}" --sync >/dev/null
bash "${FX}/clients/mobile/scripts/sync_web.sh" --root "${FX}" --skip-build >/dev/null
if "${PYTHON_BIN}" "${SYNC_THEME}" --root "${FX}" --check --check-bundle; then
  pass "sync_theme.py + sync_web.sh auto-propagate warm-paper + light (#f7f3ed) to iOS & Zone A"
else
  fail "sync_theme.py + sync_web.sh auto-propagate warm-paper + light (#f7f3ed) to iOS & Zone A"
fi
assert_contains "warm-paper index.html tag" "$(cat "${FX}/clients/mobile/www/index.html")" '<html lang="en" data-theme="warm-paper" data-scheme="light">'
assert_contains "warm-paper theme-color" "$(cat "${FX}/clients/mobile/www/index.html")" '<meta name="theme-color" content="#f7f3ed">'

# 2. Mutating clients/web/src/logo.rs fails --check until --sync re-renders AppIcon.png.
FX="$(make_fixture)"
"${PYTHON_BIN}" - "${FX}" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1]) / "clients/web/src/logo.rs"
p.write_text(p.read_text().replace('DEFAULT_LOGO_BG: &str = "#18181b"', 'DEFAULT_LOGO_BG: &str = "#101820"', 1))
PY
assert_fails_with "detects AppIcon.png drift when clients/web/src/logo.rs changes" "${FX}" "AppIcon.png: out of sync"
"${PYTHON_BIN}" "${SYNC_THEME}" --root "${FX}" --sync >/dev/null
if "${PYTHON_BIN}" "${SYNC_THEME}" --root "${FX}" --check; then
  pass "sync_theme.py --sync resolves clients/web/src/logo.rs colorway update"
else
  fail "sync_theme.py --sync resolves clients/web/src/logo.rs colorway update"
fi

# 3. Injecting raw CSS color, non-token font/radius, hardcoded theme ID, or .systemBackground fails --check.
FX="$(make_fixture)"
printf '\n  .bad { color: #ff00aa; }\n' >> "${FX}/clients/mobile/src/zone_a.css"
assert_fails_with "rejects raw #hex color in clients/mobile/src/*.css" "${FX}" "hardcoded color forbidden"

FX="$(make_fixture)"
printf '\n  .bad { font-family: Helvetica, sans-serif; border-radius: 12px; }\n' >> "${FX}/clients/mobile/src/zone_a.css"
assert_fails_with "rejects non-token font-family in clients/mobile/src/*.css" "${FX}" "non-token font-family"
assert_fails_with "rejects non-token border-radius in clients/mobile/src/*.css" "${FX}" "non-token border-radius"

FX="$(make_fixture)"
printf "\nexport const BAD_THEME = 'terminal-one-dark';\n" >> "${FX}/clients/mobile/src/demo.ts"
assert_fails_with "rejects hardcoded theme ID literal in clients/mobile/src/*.ts" "${FX}" "hardcoded theme preset ID forbidden"

FX="$(make_fixture)"
printf '\n        view.backgroundColor = .systemBackground\n' >> "${FX}/clients/mobile/ios/App/RootViewController.swift"
assert_fails_with "rejects bare .systemBackground in clients/mobile/ios/App/*.swift" "${FX}" "bare \`.systemBackground\`"

# 4. iOS <-> PWA typography parity & focus-zoom/pinch-zoom contract mutations fail --check.
FX="$(make_fixture)"
printf '\n  .bad-input { font-size: max(1rem, var(--imp-fs-md)); }\n' >> "${FX}/clients/mobile/src/zone_a.css"
assert_fails_with "rejects non-token font-size in clients/mobile/src/*.css" "${FX}" "non-token font-size"

FX="$(make_fixture)"
printf '\n  .imp-za-omnibox-host .imp-omnibox-input { font-size: var(--imp-fs-md); }\n' >> "${FX}/clients/mobile/src/zone_a.css"
assert_fails_with "rejects Zone A omnibox font-size override" "${FX}" "omnibox font-size override forbidden"

FX="$(make_fixture)"
printf '\n@layer widgets { @supports (-webkit-touch-callout: none) { input { font-size: 16px; } } }\n' >> "${FX}/clients/web/theme/base.css"
assert_fails_with "rejects iOS-only @supports font-size fork in base.css" "${FX}" "iOS-only \`font-size\` override"

FX="$(make_fixture)"
"${PYTHON_BIN}" - "${FX}" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1]) / "clients/web/components/omnibox.css"
p.write_text(p.read_text().replace("font-size: var(--imp-fs-base);", "font-size: var(--imp-fs-md);", 1))
PY
assert_fails_with "rejects omnibox.css drifting from var(--imp-fs-base)" "${FX}" "must set \`font-size: var(--imp-fs-base);\`"

FX="$(make_fixture)"
"${PYTHON_BIN}" - "${FX}" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1]) / "clients/mobile/ios/App/WebViewShell.swift"
p.write_text(p.read_text().replace("config.ignoresViewportScaleLimits = true", "// config.ignoresViewportScaleLimits = true"))
PY
assert_fails_with "rejects missing ignoresViewportScaleLimits in WebViewShell.swift" "${FX}" "config.ignoresViewportScaleLimits = true"

FX="$(make_fixture)"
"${PYTHON_BIN}" - "${FX}" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1]) / "clients/web/components/shell.ts"
p.write_text(p.read_text().replace("maximum-scale=1", "initial-scale=1"))
PY
assert_fails_with "rejects missing iOS viewport focus-zoom guard in shell.ts" "${FX}" "syncIosViewportFocusZoom"

FX="$(make_fixture)"
"${PYTHON_BIN}" - "${FX}" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1]) / "clients/web/components/shell.ts"
p.write_text(p.read_text().replace("syncIosViewportFocusZoom(doc, win);", ""))
PY
assert_fails_with "rejects missing syncIosViewportFocusZoom call in shell.ts" "${FX}" "must invoke \`syncIosViewportFocusZoom\`"

FX="$(make_fixture)"
"${PYTHON_BIN}" - "${FX}" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1]) / "clients/mobile/ios/App/RootViewController.swift"
p.write_text(p.read_text().replace(".systemFont(ofSize: 13, weight: .medium)", ".systemFont(ofSize: 16, weight: .medium)", 1))
PY
assert_fails_with "rejects RootViewController banner font drifting from --_scale-fs-sm" "${FX}" "uiBundleBannerLabel font size (16pt)"

FX="$(make_fixture)"
"${PYTHON_BIN}" - "${FX}" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1]) / "clients/mobile/src/zone_a.css"
p.write_text(p.read_text() + "\n.imp-za-bad { padding-top: env(safe-area-inset-top, 0px); }\n")
PY
assert_fails_with "rejects raw env(safe-area-inset-*) in zone_a.css" "${FX}" "env(safe-area-inset-*)"

FX="$(make_fixture)"
"${PYTHON_BIN}" - "${FX}" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1]) / "clients/mobile/src/zone_a.css"
p.write_text(p.read_text().replace("overscroll-behavior: contain;", "overscroll-behavior: none;", 1))
PY
assert_fails_with "rejects overscroll-behavior: none in zone_a.css" "${FX}" "overscroll-behavior: none"

FX="$(make_fixture)"
"${PYTHON_BIN}" - "${FX}" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1]) / "clients/web/theme/base.css"
p.write_text(p.read_text() + "\n@supports (-webkit-touch-callout: none) { :root { --imp-font-sans: system-ui; --imp-lh-base: 1.8; } }\n")
PY
assert_fails_with "rejects --imp-font-* override inside iOS @supports" "${FX}" 'iOS-only `--imp-font-sans` override'
assert_fails_with "rejects --imp-lh-* override inside iOS @supports" "${FX}" 'iOS-only `--imp-lh-base` override'

FX="$(make_fixture)"
"${PYTHON_BIN}" - "${FX}" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1]) / "clients/mobile/src/zone_a.css"
p.write_text(p.read_text() + "\n@supports (-webkit-touch-callout: none) { .imp-za-bad { display: block; } }\n")
PY
assert_fails_with "rejects @supports (-webkit-touch-callout) in zone_a.css" "${FX}" 'unapproved `@supports (-webkit-touch-callout)` fork'

printf '=== [theme_parity_test] %d passed, %d failed ===\n' "${PASS}" "${FAIL}"
[[ "${FAIL}" -eq 0 ]]
