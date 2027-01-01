#!/usr/bin/env bash
# Deterministically build/sync the full Impromptu Web UI bundle (clients/web/ + packages/*/ui/dist/),
# emit the fail-closed content-hashed ui-bundle-manifest.json (optionally Ed25519-signed),
# sync clients/mobile/www/ (Zone A shell), and generate + verify the compact Sudoku demo.sqlite Store.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
OUT_DIR=""
WWW_DIR=""
DEMO_TOOL="${IMP_MOBILE_DEMO_BIN:-}"
UI_VERSION_OVERRIDE=""
MIN_APP_VERSION=""
SIGNING_KEY_ENV="IMP_UI_BUNDLE_ED25519_PRIVATE_KEY"
SIGNING_KEY_ID="${IMP_UI_BUNDLE_KEY_ID:-}"
EXPECTED_PUBLIC_KEY_HEX=""
REQUIRE_SIGNATURE=0
SKIP_FRONTEND_BUILD=0
SKIP_ZONE_A=0
SKIP_STORE=0
ZONE_A_ONLY=0
CHECK_ONLY=0

usage() {
  cat <<'EOF'
Usage: clients/mobile/scripts/sync_bundle.sh [options]

Deterministically stages the unified mobile Impromptu Web UI bundle and sample
Sudoku SQLite Store under <OUT_DIR> (default: clients/mobile/bundle/):
  - <OUT_DIR>/ui-bundle/
      - ui-bundle-manifest.json   (SHA-256 per file + asset_manifest_hash + optional Ed25519 sig)
      - ui/dist/asset_manifest.json, ui/dist/shell.html, and all verified ui/* assets
      - plugins/<id>/plugin.toml and plugins/<id>/ui/dist/* interpreted assets
      - www/*                     (Zone A shell assets when staged or pre-staged at --www)
  - <OUT_DIR>/demo.sqlite         (canonical impromptu_store Sudoku demo fixture)
  - <OUT_DIR>/demo.manifest.json  (deterministic fixture digest + entity counts)
  - clients/mobile/www/                   (Zone A companion shell synced via sync_web.sh)

Options:
  --root <DIR>              Repository root (default: auto-detected)
  --out <DIR>               Bundle output directory (default: <root>/clients/mobile/bundle)
  --www <DIR>               Zone A www output directory (default: <root>/clients/mobile/www)
  --demo-tool <BIN>         Prebuilt imp-mobile-demo binary (otherwise built via cargo)
  --ui-version <VER>        Override ui_version (default: 16-hex digest over ui/* + packages/*/ui/* + www/*)
  --min-app-version <VER>   Minimum compatible mobile app semver (default: current app version)
  --signing-key-env <ENV>   Env var holding optional 64-hex Ed25519 seed (never passed in argv)
  --signing-key-id <ID>     Optional key_id recorded when signing
  --expected-public-key-hex <HEX>  Optional pinned 64-hex Ed25519 public key (verified fail-closed)
  --require-signature       Fail closed if the Ed25519 signing seed env var is unset/empty
  --skip-frontend-build     Reuse existing clients/web/dist/ + packages/*/ui/dist/ without rebuilding
  --skip-zone-a             Skip running sync_web.sh (still packs pre-staged --www/index.html if present)
  --skip-store              Skip generating/verifying demo.sqlite (UI bundle only)
  --zone-a-only             Pack only www/** plus the two schema_version=1 anchor files
                            (ui/dist/asset_manifest.json and ui/dist/theme.css), omitting
                            unused ui/* and plugins/* assets (used for OTA publishing)
  --check                   Verify existing <OUT_DIR> matches deterministic output without mutating
  -h, --help                Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --root)
      [[ $# -ge 2 ]] || { echo "  ✗ --root requires a directory" >&2; exit 2; }
      ROOT="$(cd "$2" && pwd)"
      shift 2
      ;;
    --out)
      [[ $# -ge 2 ]] || { echo "  ✗ --out requires a directory" >&2; exit 2; }
      OUT_DIR="$2"
      shift 2
      ;;
    --www)
      [[ $# -ge 2 ]] || { echo "  ✗ --www requires a directory" >&2; exit 2; }
      WWW_DIR="$2"
      shift 2
      ;;
    --demo-tool)
      [[ $# -ge 2 ]] || { echo "  ✗ --demo-tool requires a path" >&2; exit 2; }
      DEMO_TOOL="$2"
      shift 2
      ;;
    --ui-version)
      [[ $# -ge 2 ]] || { echo "  ✗ --ui-version requires a value" >&2; exit 2; }
      UI_VERSION_OVERRIDE="$2"
      shift 2
      ;;
    --min-app-version)
      [[ $# -ge 2 ]] || { echo "  ✗ --min-app-version requires a semver" >&2; exit 2; }
      MIN_APP_VERSION="$2"
      shift 2
      ;;
    --signing-key-env)
      [[ $# -ge 2 ]] || { echo "  ✗ --signing-key-env requires an env var name" >&2; exit 2; }
      SIGNING_KEY_ENV="$2"
      shift 2
      ;;
    --signing-key-id)
      [[ $# -ge 2 ]] || { echo "  ✗ --signing-key-id requires a value" >&2; exit 2; }
      SIGNING_KEY_ID="$2"
      shift 2
      ;;
    --expected-public-key-hex)
      [[ $# -ge 2 ]] || { echo "  ✗ --expected-public-key-hex requires a 64-hex key" >&2; exit 2; }
      EXPECTED_PUBLIC_KEY_HEX="${2#"${2%%[![:space:]]*}"}"
      EXPECTED_PUBLIC_KEY_HEX="${EXPECTED_PUBLIC_KEY_HEX%"${EXPECTED_PUBLIC_KEY_HEX##*[![:space:]]}"}"
      EXPECTED_PUBLIC_KEY_HEX="$(printf '%s' "${EXPECTED_PUBLIC_KEY_HEX}" | tr '[:upper:]' '[:lower:]')"
      [[ "${EXPECTED_PUBLIC_KEY_HEX}" =~ ^[0-9a-f]{64}$ ]] || { echo "  ✗ --expected-public-key-hex must be 64 hex characters" >&2; exit 1; }
      shift 2
      ;;
    --require-signature)
      REQUIRE_SIGNATURE=1
      shift
      ;;
    --skip-frontend-build)
      SKIP_FRONTEND_BUILD=1
      shift
      ;;
    --skip-zone-a)
      SKIP_ZONE_A=1
      shift
      ;;
    --skip-store)
      SKIP_STORE=1
      shift
      ;;
    --zone-a-only)
      ZONE_A_ONLY=1
      shift
      ;;
    --check)
      CHECK_ONLY=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

[[ -n "${OUT_DIR}" ]] || OUT_DIR="${ROOT}/clients/mobile/bundle"
WWW_EXPLICIT=0
if [[ -n "${WWW_DIR}" ]]; then
  WWW_EXPLICIT=1
else
  WWW_DIR="${ROOT}/clients/mobile/www"
fi
PYTHON_BIN="${PYTHON3_BIN:-python3}"

APP_VERSION="$("${PYTHON_BIN}" "${SCRIPT_DIR}/release_meta.py" read-version --root "${ROOT}" --source ios)"
[[ -n "${MIN_APP_VERSION}" ]] || MIN_APP_VERSION="${APP_VERSION}"

mkdir -p "$(dirname "${OUT_DIR}")"
TMP_BASE="${TMPDIR:-/tmp}"
WORK_TMP="$(mktemp -d "${TMP_BASE%/}/imp-mobile-bundle.XXXXXX")"
WORK_STAGE="${WORK_TMP}/stage"
UI_VERSION_FILE="${WORK_TMP}/ui_version.txt"
cleanup() {
  rm -rf "${WORK_TMP}"
}
trap cleanup EXIT

if [[ "${SKIP_FRONTEND_BUILD}" == "0" && "${CHECK_ONLY}" == "0" ]]; then
  (cd "${ROOT}" && bash "${ROOT}/clients/web/scripts/build_frontend.sh") || exit $?
fi

if [[ "${SKIP_ZONE_A}" == "0" ]]; then
  if [[ "${CHECK_ONLY}" == "1" ]]; then
    "${SCRIPT_DIR}/sync_web.sh" --root "${ROOT}" --out "${WWW_DIR}" --check
  elif [[ "${WWW_EXPLICIT}" == "1" ]]; then
    "${SCRIPT_DIR}/sync_web.sh" --root "${ROOT}" --dist "${WORK_TMP}/zone-a-dist" --out "${WWW_DIR}"
  else
    "${SCRIPT_DIR}/sync_web.sh" --root "${ROOT}" --out "${WWW_DIR}"
  fi
  "${PYTHON_BIN}" "${SCRIPT_DIR}/sync_theme.py" --root "${ROOT}" --check
fi

REQUIRE_ZONE_A=0
if [[ "${SKIP_ZONE_A}" == "0" || "${WWW_EXPLICIT}" == "1" ]]; then
  REQUIRE_ZONE_A=1
fi

resolve_demo_tool() {
  if [[ -n "${DEMO_TOOL}" ]]; then
    if [[ ! -x "${DEMO_TOOL}" ]]; then
      echo "  ✗ --demo-tool is not executable: ${DEMO_TOOL}" >&2
      exit 1
    fi
    return 0
  fi
  local target_dir="${CARGO_TARGET_DIR:-${ROOT}/clients/mobile/rust/target}"
  cargo build \
    --manifest-path "${ROOT}/clients/mobile/rust/Cargo.toml" \
    --features demo \
    --bin imp-mobile-demo \
    --target-dir "${target_dir}" \
    --quiet
  DEMO_TOOL="${target_dir}/debug/imp-mobile-demo"
}

STAGE_UI="${WORK_STAGE}/ui-bundle"
mkdir -p "${STAGE_UI}"

# 1. Deterministically assemble ui-bundle/ and ui-bundle-manifest.json (zero symlinks,
#    strictly interpreted HTML/JS/CSS/JSON/SVG/image/font/TOML assets per Guideline 2.5.2).
#    Redirect outside $(...) because macOS Bash 3.2 mis-parses quotes in heredocs inside $(...).
"${PYTHON_BIN}" - "${ROOT}" "${STAGE_UI}" "${UI_VERSION_OVERRIDE}" "${MIN_APP_VERSION}" "${WWW_DIR}" "${REQUIRE_ZONE_A}" "${ZONE_A_ONLY}" > "${UI_VERSION_FILE}" <<'PY'
from __future__ import annotations

import hashlib
import json
import os
import re
import sys
from pathlib import Path

root = Path(sys.argv[1]).resolve()
stage_ui = Path(sys.argv[2]).resolve()
ui_version_override = sys.argv[3].strip()
min_app_version = sys.argv[4].strip()
www_raw = Path(sys.argv[5])
require_zone_a = sys.argv[6] == "1"
zone_a_only = sys.argv[7] == "1"

SCHEMA_V1_ANCHOR_FILES = frozenset({"ui/dist/asset_manifest.json", "ui/dist/theme.css"})

ALLOWED_EXTS = {
    "html", "js", "mjs", "css", "json", "svg", "png", "jpg", "jpeg",
    "webp", "ico", "woff2", "woff", "webmanifest", "txt",
}
UI_VER_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$")
SEMVER_RE = re.compile(r"^(?:0|[1-9][0-9]{0,8})\.(?:0|[1-9][0-9]{0,8})\.(?:0|[1-9][0-9]{0,8})$")
PLUGIN_RE = re.compile(r"^[a-z0-9_-]{1,64}$")

if not SEMVER_RE.fullmatch(min_app_version):
    raise SystemExit(f"  ✗ Invalid min_app_version: {min_app_version!r}")

ui_dist = root / "clients" / "web" / "dist"
manifest_path = ui_dist / "asset_manifest.json"
embedded_path = ui_dist / "embedded_assets.in"
for req in (manifest_path, embedded_path):
    if not req.is_file() or req.is_symlink():
        raise SystemExit(f"  ✗ Missing required UI build artifact: {req} (run clients/web/scripts/build_frontend.sh)")

asset_manifest_bytes = manifest_path.read_bytes()
asset_manifest = json.loads(asset_manifest_bytes.decode("utf-8"))
manifest_hash = str(asset_manifest.get("asset_manifest_hash", ""))
if not re.fullmatch(r"[0-9a-f]{16}", manifest_hash):
    raise SystemExit(f"  ✗ Invalid asset_manifest_hash: {manifest_hash!r}")

if ui_version_override and (not UI_VER_RE.fullmatch(ui_version_override) or ".." in ui_version_override):
    raise SystemExit(f"  ✗ Invalid ui_version: {ui_version_override!r}")

assets_meta = asset_manifest.get("assets")
if not isinstance(assets_meta, dict) or "ui/theme.css" not in assets_meta:
    raise SystemExit("  ✗ clients/web/dist/asset_manifest.json missing assets or ui/theme.css")

embedded_re = re.compile(
    r'EmbeddedUiAsset\s*\{\s*path:\s*"([^"]+)",\s*bytes:\s*include_bytes!\("([^"]+)"\)\s*\}'
)
embedded_map: dict[str, Path] = {}
for logical, rel_src in embedded_re.findall(embedded_path.read_text(encoding="utf-8")):
    src = (ui_dist / rel_src).resolve()
    try:
        src.relative_to((root / "clients" / "web").resolve())
    except ValueError as exc:
        raise SystemExit(f"  ✗ Embedded asset escapes clients/web/: {logical} -> {rel_src}") from exc
    embedded_map[logical] = src

files: dict[str, dict[str, object]] = {}


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def is_allowed_file(rel: str) -> bool:
    if "\\" in rel or "%" in rel or "//" in rel or any(ord(c) < 0x20 or ord(c) == 0x7F for c in rel):
        return False
    parts = rel.split("/")
    if len(parts) < 2 or any(not p or p.startswith(".") or p in (".", "..") for p in parts):
        return False
    if len(parts) == 3 and parts[0] == "plugins" and PLUGIN_RE.fullmatch(parts[1]) and parts[2] == "plugin.toml":
        return True
    if parts[0] not in ("ui", "www") and not (
        len(parts) >= 4 and parts[0] == "plugins" and PLUGIN_RE.fullmatch(parts[1]) and parts[2] in ("ui", "assets")
    ):
        return False
    name = parts[-1]
    if "." not in name:
        return False
    ext = name.rsplit(".", 1)[1].lower()
    return ext in ALLOWED_EXTS


def add_file(rel: str, data: bytes) -> None:
    if not is_allowed_file(rel):
        raise SystemExit(f"  ✗ Disallowed UI bundle path (Apple Guideline 2.5.2 allowlist): {rel}")
    if rel in files:
        raise SystemExit(f"  ✗ Duplicate UI bundle path: {rel}")
    dst = stage_ui / rel
    dst.parent.mkdir(parents=True, exist_ok=True)
    dst.write_bytes(data)
    os.chmod(dst, 0o644)
    files[rel] = {"bytes": len(data), "sha256": sha256_hex(data)}


# Canonical asset_manifest.json + static shell.html + all hashed ui/* assets.
# Under --zone-a-only, retain only the two schema_version=1 anchor files
# (ui/dist/asset_manifest.json and ui/dist/theme.css) required by Swift, Rust,
# and TS verifiers (including already-installed TestFlight builds).
add_file("ui/dist/asset_manifest.json", asset_manifest_bytes)
shell_src = ui_dist / "shell.html"
if not zone_a_only and shell_src.is_file() and not shell_src.is_symlink():
    add_file("ui/dist/shell.html", shell_src.read_bytes())

for logical in sorted(assets_meta.keys()):
    if logical not in embedded_map:
        raise SystemExit(f"  ✗ Asset manifest key missing from embedded_assets.in: {logical}")
    src = embedded_map[logical]
    if not src.is_file() or src.is_symlink():
        raise SystemExit(f"  ✗ Missing or symlinked UI asset: {src}")
    rel = "ui/" + src.relative_to((root / "clients" / "web").resolve()).as_posix()
    if zone_a_only and rel not in SCHEMA_V1_ANCHOR_FILES:
        continue
    data = src.read_bytes()
    actual = sha256_hex(data)
    expected = str(assets_meta[logical].get("sha256", ""))
    if actual != expected:
        raise SystemExit(f"  ✗ SHA-256 mismatch for {logical}: expected {expected}, got {actual}")
    add_file(rel, data)

if "ui/dist/theme.css" not in files:
    raise SystemExit("  ✗ Missing required schema_version=1 anchor ui/dist/theme.css")

# Canonical built-in packages/*/ui/dist/* bundles (+ plugin.toml when present).
# Omitted under --zone-a-only because the iOS app loads Zone B live from paired
# servers and only serves www/** from OTA bundles.
plugins: dict[str, dict[str, object]] = {}
plugin_cands: list[tuple[str, Path]] = []
if not zone_a_only:
    agent_root = root / "agent"
    if agent_root.is_dir() and not agent_root.is_symlink():
        plugin_cands.append(("agents", agent_root))
    plugins_root = root / "packages"
    if plugins_root.is_dir():
        plugin_cands.extend((p.name, p) for p in plugins_root.iterdir())
if plugin_cands:
    for pname, pdir in sorted(plugin_cands, key=lambda item: item[0]):
        if not pdir.is_dir() or pdir.is_symlink() or not PLUGIN_RE.fullmatch(pname):
            continue
        pui = pdir / "ui"
        pdist = pui / "dist"
        if not pdist.is_dir() or pdist.is_symlink():
            continue
        pfiles: list[Path] = []
        # Include plugin-level stylesheets (`plugins/<name>/ui/*.css`), declarative layouts
        # (`plugins/<name>/ui/layouts/*.json`), and declarative `imp.view@1` specs
        # (`plugins/<name>/ui/{*.view.json,views/*.view.json}`) referenced via `spec_ref`,
        # alongside all interpreted `plugins/<name>/ui/dist/**` modules.
        for css in sorted(pui.glob("*.css"), key=lambda p: p.name):
            if not css.name.startswith(".") and (css.is_file() or css.is_symlink()):
                pfiles.append(css)
        for vf in sorted(pui.glob("*.view.json"), key=lambda p: p.name):
            if not vf.name.startswith(".") and (vf.is_file() or vf.is_symlink()):
                pfiles.append(vf)
        playouts = pui / "layouts"
        if playouts.is_dir() and not playouts.is_symlink():
            for lf in sorted(playouts.glob("*.json"), key=lambda p: p.name):
                if not lf.name.startswith(".") and (lf.is_file() or lf.is_symlink()):
                    pfiles.append(lf)
        pviews = pui / "views"
        if pviews.is_dir() and not pviews.is_symlink():
            for vf in sorted(pviews.glob("*.view.json"), key=lambda p: p.name):
                if not vf.name.startswith(".") and (vf.is_file() or vf.is_symlink()):
                    pfiles.append(vf)
        if pviews.is_symlink():
            raise SystemExit(f"  ✗ Refusing symlinked views directory in plugin UI bundle: {pviews}")
        for p in pdist.rglob("*"):
            if (p.is_file() or p.is_symlink()) and not any(
                seg.startswith(".") for seg in p.relative_to(pdist).parts
            ):
                pfiles.append(p)
        pfiles.sort(key=lambda p: p.relative_to(pui).as_posix())
        payloads: list[tuple[str, bytes]] = []
        h = hashlib.sha256()
        for pf in pfiles:
            if pf.is_symlink():
                raise SystemExit(f"  ✗ Refusing symlink in plugin UI bundle: {pf}")
            prel = pf.relative_to(pui).as_posix()
            ext = prel.rsplit(".", 1)[1].lower() if "." in prel.rsplit("/", 1)[-1] else ""
            if ext == "map":
                continue
            pdata = pf.read_bytes()
            h.update(prel.encode("utf-8"))
            h.update(b"\0")
            h.update(pdata)
            h.update(b"\0")
            payloads.append((prel, pdata))
        if not payloads:
            continue
        for prel, pdata in payloads:
            add_file(f"plugins/{pname}/ui/{prel}", pdata)
        ptoml = pdir / "plugin.toml"
        if ptoml.is_file() and not ptoml.is_symlink():
            add_file(f"plugins/{pname}/plugin.toml", ptoml.read_bytes())
        plugins[pname] = {
            "files": len(payloads),
            "hash": h.hexdigest()[:16],
        }

# Canonical Zone A web shell (www/**) staged by sync_web.sh, packed inside the same
# schema_version=1 manifest so both Zone A and Workbench/Demo share one Ed25519
# signature and per-file SHA-256 map. Under --skip-zone-a without explicit --www,
# reuse an already-staged www/index.html (e.g. from sync_web_phase.sh) so the
# in-IPA bundled ui_version matches the published OTA ui_version on the same commit.
zone_a_count = 0
if www_raw.is_symlink():
    raise SystemExit(f"  ✗ Refusing symlinked Zone A www directory: {www_raw}")
www_index = www_raw / "index.html"
pack_zone_a = require_zone_a or (www_raw.is_dir() and (www_index.exists() or www_index.is_symlink()))
if pack_zone_a:
    if not www_raw.is_dir():
        raise SystemExit(f"  ✗ Missing required Zone A www directory: {www_raw} (run clients/mobile/scripts/sync_web.sh)")
    if www_index.is_symlink() or not www_index.is_file() or www_index.stat().st_size == 0:
        raise SystemExit(f"  ✗ Missing, empty, or symlinked Zone A entry point: {www_index}")
    www_root = www_raw.resolve()
    www_rels: list[tuple[str, Path]] = []
    for dirpath, dirnames, filenames in os.walk(www_root, followlinks=False):
        cur = Path(dirpath)
        dirnames.sort()
        filenames.sort()
        for d in dirnames:
            dp = cur / d
            if dp.is_symlink():
                raise SystemExit(f"  ✗ Refusing symlinked directory in Zone A www bundle: {dp}")
            if d.startswith("."):
                raise SystemExit(f"  ✗ Disallowed hidden directory in Zone A www bundle (Apple Guideline 2.5.2 allowlist): {dp}")
        for name in filenames:
            fp = cur / name
            if fp.is_symlink():
                raise SystemExit(f"  ✗ Refusing symlink in Zone A www bundle: {fp}")
            if not fp.is_file():
                raise SystemExit(f"  ✗ Refusing non-regular file in Zone A www bundle: {fp}")
            wrel = fp.relative_to(www_root).as_posix()
            www_rels.append((f"www/{wrel}", fp))
    www_rels.sort(key=lambda item: item[0])
    for rel, fp in www_rels:
        add_file(rel, fp.read_bytes())
        zone_a_count += 1

# Derive the default 16-hex ui_version. When Zone A www/** is packed, hash the
# exact Zone A OTA subset (schema_version=1 anchors + www/**) so a full in-app
# bundle (retaining ui/* + plugins/* for Simulator test fixtures) and a
# --zone-a-only OTA bundle share the exact same ui_version on the same commit,
# avoiding spurious OTA update prompts on fresh installs. When www/** is absent,
# hash all packed files so plugin-only demo packs still advance ui_version.
if ui_version_override:
    ui_version = ui_version_override
elif not plugins and zone_a_count == 0:
    ui_version = manifest_hash
else:
    bundle_digest = hashlib.sha256()
    bundle_digest.update(f"asset_manifest_hash={manifest_hash}\n".encode("utf-8"))
    version_keys = (
        sorted(
            rel
            for rel in files
            if rel in SCHEMA_V1_ANCHOR_FILES or rel.startswith("www/")
        )
        if zone_a_count > 0
        else sorted(files)
    )
    for rel in version_keys:
        entry = files[rel]
        bundle_digest.update(f"{rel}\0{entry['bytes']}\0{entry['sha256']}\n".encode("utf-8"))
    ui_version = bundle_digest.hexdigest()[:16]

bundle_manifest = {
    "asset_manifest_hash": manifest_hash,
    "files": {k: files[k] for k in sorted(files)},
    "min_app_version": min_app_version,
    "plugins": {k: plugins[k] for k in sorted(plugins)},
    "schema_version": 1,
    "ui_version": ui_version,
}
manifest_out = stage_ui / "ui-bundle-manifest.json"
manifest_out.write_bytes((json.dumps(bundle_manifest, indent=2, sort_keys=True) + "\n").encode("utf-8"))
os.chmod(manifest_out, 0o644)
print(ui_version)
PY
UI_VERSION="$(cat "${UI_VERSION_FILE}")"

# 2. Optional Ed25519 signing + fail-closed Rust bundle verification + deterministic demo.sqlite seed.
set +x
if [[ -n "${SIGNING_KEY_ENV}" && ! "${SIGNING_KEY_ENV}" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]]; then
  echo "  ✗ Invalid --signing-key-env identifier: ${SIGNING_KEY_ENV}" >&2
  exit 2
fi
HAVE_SIGNING_KEY=0
if [[ -n "${SIGNING_KEY_ENV}" && -n "${!SIGNING_KEY_ENV+x}" && -n "${!SIGNING_KEY_ENV}" ]]; then
  HAVE_SIGNING_KEY=1
fi
if [[ "${HAVE_SIGNING_KEY}" == "0" ]]; then
  if [[ -n "${EXPECTED_PUBLIC_KEY_HEX}" ]]; then
    echo "  ✗ Ed25519 public key pin is set (--expected-public-key-hex), but signing seed env '${SIGNING_KEY_ENV}' is unset or empty." >&2
    exit 1
  fi
  if [[ "${REQUIRE_SIGNATURE}" == "1" ]]; then
    echo "  ✗ --require-signature requires non-empty Ed25519 signing seed in env '${SIGNING_KEY_ENV}'." >&2
    exit 1
  fi
fi

if [[ "${SKIP_STORE}" == "0" || "${HAVE_SIGNING_KEY}" == "1" || -n "${EXPECTED_PUBLIC_KEY_HEX}" || -n "${DEMO_TOOL}" ]]; then
  resolve_demo_tool
  VERIFY_PUB_HEX="${EXPECTED_PUBLIC_KEY_HEX}"
  if [[ "${HAVE_SIGNING_KEY}" == "1" ]]; then
    SIGN_ARGS=(sign-bundle --dir "${STAGE_UI}" --signing-key-env "${SIGNING_KEY_ENV}")
    if [[ -n "${SIGNING_KEY_ID}" ]]; then
      SIGN_ARGS+=(--key-id "${SIGNING_KEY_ID}")
    fi
    if [[ -n "${EXPECTED_PUBLIC_KEY_HEX}" ]]; then
      SIGN_ARGS+=(--expected-public-key-hex "${EXPECTED_PUBLIC_KEY_HEX}")
    fi
    SIGN_JSON="$("${DEMO_TOOL}" "${SIGN_ARGS[@]}")"
    if [[ -z "${VERIFY_PUB_HEX}" ]]; then
      VERIFY_PUB_HEX="$("${PYTHON_BIN}" -c 'import json,sys; print(json.loads(sys.argv[1])["public_key_hex"])' "${SIGN_JSON}")"
    fi
  fi
  VERIFY_ARGS=(verify-bundle --dir "${STAGE_UI}" --app-version "${APP_VERSION}")
  if [[ -n "${VERIFY_PUB_HEX}" ]]; then
    VERIFY_ARGS+=(--public-key-hex "${VERIFY_PUB_HEX}")
  fi
  "${DEMO_TOOL}" "${VERIFY_ARGS[@]}" >/dev/null
  if [[ "${MIN_APP_VERSION}" != "${APP_VERSION}" ]]; then
    MIN_VERIFY_ARGS=(verify-bundle --dir "${STAGE_UI}" --app-version "${MIN_APP_VERSION}")
    if [[ -n "${VERIFY_PUB_HEX}" ]]; then
      MIN_VERIFY_ARGS+=(--public-key-hex "${VERIFY_PUB_HEX}")
    fi
    "${DEMO_TOOL}" "${MIN_VERIFY_ARGS[@]}" >/dev/null
  fi
  if [[ "${SKIP_STORE}" == "0" ]]; then
    "${DEMO_TOOL}" seed \
      --output "${WORK_STAGE}/demo.sqlite" \
      --manifest-out "${WORK_STAGE}/demo.manifest.json" \
      --app-version "${APP_VERSION}" \
      --ui-version "${UI_VERSION}" >/dev/null
    "${DEMO_TOOL}" verify-store --db "${WORK_STAGE}/demo.sqlite" >/dev/null
    chmod 0644 "${WORK_STAGE}/demo.sqlite" "${WORK_STAGE}/demo.manifest.json"
    if [[ "${CHECK_ONLY}" == "1" && -f "${OUT_DIR}/demo.sqlite" ]]; then
      "${DEMO_TOOL}" verify-store --db "${OUT_DIR}/demo.sqlite" >/dev/null
    fi
  fi
fi

# 3. Check-only drift verification or atomic swap into OUT_DIR.
"${PYTHON_BIN}" - "${WORK_STAGE}" "${OUT_DIR}" "${CHECK_ONLY}" "${SKIP_STORE}" "${UI_VERSION}" <<'PY'
from __future__ import annotations

import hashlib
import json
import shutil
import sys
import tempfile
from pathlib import Path

stage = Path(sys.argv[1]).resolve()
out_dir = Path(sys.argv[2]).resolve()
check_only = sys.argv[3] == "1"
skip_store = sys.argv[4] == "1"
ui_version = sys.argv[5]

STORE_FILES = {"demo.sqlite", "demo.manifest.json"}
manifest = json.loads((stage / "ui-bundle" / "ui-bundle-manifest.json").read_text(encoding="utf-8"))
file_count = len(manifest["files"])
plugin_count = len(manifest["plugins"])
store_note = ""
if not skip_store:
    db_bytes = (stage / "demo.sqlite").stat().st_size
    store_note = f", demo.sqlite={db_bytes}B"

if check_only:
    if not out_dir.is_dir():
        raise SystemExit(f"  ✗ Missing mobile bundle dir: {out_dir} (run clients/mobile/scripts/sync_bundle.sh)")
    expected = sorted(p.relative_to(stage).as_posix() for p in stage.rglob("*") if p.is_file() or p.is_symlink())
    actual = sorted(
        p.relative_to(out_dir).as_posix()
        for p in out_dir.rglob("*")
        if (p.is_file() or p.is_symlink())
        and not (skip_store and p.relative_to(out_dir).as_posix() in STORE_FILES)
    )
    drift = False
    for rel in expected:
        dst = out_dir / rel
        if not dst.is_file() or dst.is_symlink():
            print(f"  ✗ Missing or symlinked bundle file: {rel}", file=sys.stderr)
            drift = True
            continue
        if rel in STORE_FILES:
            continue
        if dst.read_bytes() != (stage / rel).read_bytes():
            print(f"  ✗ Bundle drift: {rel}", file=sys.stderr)
            drift = True
    if not skip_store and not drift:
        db_path = out_dir / "demo.sqlite"
        dm_path = out_dir / "demo.manifest.json"
        actual_dm = json.loads(dm_path.read_text(encoding="utf-8"))
        expected_dm = json.loads((stage / "demo.manifest.json").read_text(encoding="utf-8"))
        db_raw = db_path.read_bytes()
        actual_sha = hashlib.sha256(db_raw).hexdigest()
        if actual_dm.get("sqlite_sha256") != actual_sha or actual_dm.get("sqlite_bytes") != len(db_raw):
            print("  ✗ demo.sqlite digest/size mismatch vs demo.manifest.json", file=sys.stderr)
            drift = True
        for key in ("schema_version", "seed_version", "app_version", "ui_version", "workspace", "counts"):
            if actual_dm.get(key) != expected_dm.get(key):
                print(
                    f"  ✗ demo.manifest.json drift on {key}: got {actual_dm.get(key)!r}, expected {expected_dm.get(key)!r}",
                    file=sys.stderr,
                )
                drift = True
    for rel in sorted(set(actual) - set(expected)):
        print(f"  ✗ Unexpected file in bundle: {rel}", file=sys.stderr)
        drift = True
    if drift:
        raise SystemExit(1)
    print(
        f"  ✓ {out_dir} matches deterministic bundle "
        f"(ui_version={ui_version}, files={file_count}, plugins={plugin_count}{store_note})"
    )
    raise SystemExit(0)

out_dir.parent.mkdir(parents=True, exist_ok=True)
local_stage = Path(tempfile.mkdtemp(prefix=".imp_bundle_stage_", dir=str(out_dir.parent)))
backup: Path | None = None
try:
    local_stage.rmdir()
    shutil.copytree(stage, local_stage, symlinks=False)
    if skip_store and out_dir.is_dir():
        for keep in ("demo.sqlite", "demo.manifest.json"):
            src = out_dir / keep
            if src.is_file() and not src.is_symlink():
                shutil.copy2(src, local_stage / keep)
    if out_dir.exists():
        backup = Path(tempfile.mkdtemp(prefix=".imp_bundle_old_", dir=str(out_dir.parent)))
        backup.rmdir()
        out_dir.rename(backup)
    local_stage.rename(out_dir)
    if backup is not None and backup.exists():
        shutil.rmtree(backup)
        backup = None
    print(
        f"  ✓ Synced mobile bundle -> {out_dir} "
        f"(ui_version={ui_version}, files={file_count}, plugins={plugin_count}{store_note})"
    )
finally:
    if backup is not None and backup.exists() and not out_dir.exists():
        backup.rename(out_dir)
    elif backup is not None and backup.exists():
        shutil.rmtree(backup, ignore_errors=True)
    if local_stage.exists():
        shutil.rmtree(local_stage, ignore_errors=True)
PY
