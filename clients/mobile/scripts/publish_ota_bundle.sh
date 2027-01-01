#!/usr/bin/env bash
# Deterministically pack, (optionally Ed25519-)sign, fail-closed verify, and stage
# the single-origin HTTPS OTA hot-reload static site (<SITE_DIR>/ui-bundle/**) for
# GitHub Pages deployment (`specs/mobile-native.md` §2.6, Apple Guideline 2.5.2).
#
# Secrets are read strictly from environment variables (default:
# IMP_UI_BUNDLE_ED25519_PRIVATE_KEY) and are never passed in argv or echoed.
set -euo pipefail
set +x
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
SITE_DIR=""
BUNDLE_OUT=""
DEMO_TOOL="${IMP_MOBILE_DEMO_BIN:-}"
UI_VERSION_OVERRIDE=""
MIN_APP_VERSION=""
SIGNING_KEY_ENV="IMP_UI_BUNDLE_ED25519_PRIVATE_KEY"
SIGNING_KEY_ID="${IMP_UI_BUNDLE_KEY_ID:-}"
EXPECTED_PUBLIC_KEY_HEX="${IMP_UI_BUNDLE_PUBLIC_KEY_HEX:-}"
EXPECTED_PUBLIC_KEY_EXPLICIT=0
ALLOW_UNSIGNED=0
SKIP_FRONTEND_BUILD=0
SKIP_ZONE_A=0
SKIP_STORE=0
GITHUB_OUTPUT_PATH=""

usage() {
  cat <<'EOF'
Usage: clients/mobile/scripts/publish_ota_bundle.sh --site-dir <DIR> [options]

Packs the Zone A web shell (www/) plus the two schema_version=1 anchor files
(ui/dist/asset_manifest.json and ui/dist/theme.css) via
clients/mobile/scripts/sync_bundle.sh --zone-a-only, enforces fail-closed Ed25519
signing and imp-mobile-demo verify-bundle validation (Apple Guideline 2.5.2
interpreted-asset allowlist, exact per-file SHA-256 + byte lengths, canonical
asset_manifest_hash, and min_app_version <= app_version), and atomically stages
a single-origin static HTTPS site at <SITE_DIR>:
  - <SITE_DIR>/index.html
  - <SITE_DIR>/ui-bundle/ui-bundle-manifest.json
  - <SITE_DIR>/ui-bundle/ui/dist/{asset_manifest.json,theme.css}
  - <SITE_DIR>/ui-bundle/www/**

Options:
  --site-dir <DIR>                  Destination static site directory (required)
  --root <DIR>                      Repository root (default: auto-detected)
  --bundle-out <DIR>                Optional directory to also retain clients/mobile/bundle/
  --demo-tool <BIN>                 Prebuilt imp-mobile-demo binary (else built via cargo)
  --ui-version <VER>                Optional ui_version override
  --min-app-version <VER>           Minimum compatible iOS app semver (default: ota-min-version)
  --signing-key-env <ENV>           Env var holding 64-hex Ed25519 seed
                                    (default: IMP_UI_BUNDLE_ED25519_PRIVATE_KEY)
  --signing-key-id <ID>             Optional key_id recorded when signing
  --expected-public-key-hex <HEX>   Optional pinned 64-hex Ed25519 verifying key
  --allow-unsigned                  Allow unsigned SHA-256-only staging when signing
                                    secret AND expected public key are both unset
  --skip-frontend-build             Reuse existing clients/web/dist/ + packages/*/ui/dist/
  --skip-zone-a                     Skip rebuilding clients/mobile/www/ (packs pre-staged clients/mobile/www/ if present)
  --skip-store                      Skip seeding/verifying demo.sqlite during staging
  --github-output <FILE>            Append structured key=value outputs for GitHub Actions
  -h, --help                        Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --site-dir)
      [[ $# -ge 2 ]] || { echo "error: --site-dir requires a directory" >&2; exit 2; }
      SITE_DIR="$2"
      shift 2
      ;;
    --root)
      [[ $# -ge 2 ]] || { echo "error: --root requires a directory" >&2; exit 2; }
      ROOT="$(cd "$2" && pwd)"
      shift 2
      ;;
    --bundle-out)
      [[ $# -ge 2 ]] || { echo "error: --bundle-out requires a directory" >&2; exit 2; }
      BUNDLE_OUT="$2"
      shift 2
      ;;
    --demo-tool)
      [[ $# -ge 2 ]] || { echo "error: --demo-tool requires a binary path" >&2; exit 2; }
      DEMO_TOOL="$2"
      shift 2
      ;;
    --ui-version)
      [[ $# -ge 2 ]] || { echo "error: --ui-version requires a value" >&2; exit 2; }
      UI_VERSION_OVERRIDE="$2"
      shift 2
      ;;
    --min-app-version)
      [[ $# -ge 2 ]] || { echo "error: --min-app-version requires X.Y.Z" >&2; exit 2; }
      MIN_APP_VERSION="$2"
      shift 2
      ;;
    --signing-key-env)
      [[ $# -ge 2 ]] || { echo "error: --signing-key-env requires an env var name" >&2; exit 2; }
      SIGNING_KEY_ENV="$2"
      shift 2
      ;;
    --signing-key-id)
      [[ $# -ge 2 ]] || { echo "error: --signing-key-id requires a value" >&2; exit 2; }
      SIGNING_KEY_ID="$2"
      shift 2
      ;;
    --expected-public-key-hex)
      [[ $# -ge 2 ]] || { echo "error: --expected-public-key-hex requires a 64-hex key" >&2; exit 2; }
      EXPECTED_PUBLIC_KEY_HEX="$2"
      EXPECTED_PUBLIC_KEY_EXPLICIT=1
      shift 2
      ;;
    --allow-unsigned)
      ALLOW_UNSIGNED=1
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
    --github-output)
      [[ $# -ge 2 ]] || { echo "error: --github-output requires a file path" >&2; exit 2; }
      GITHUB_OUTPUT_PATH="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ -z "${SITE_DIR}" ]]; then
  echo "error: --site-dir is required" >&2
  exit 2
fi

if [[ ! "${SIGNING_KEY_ENV}" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]]; then
  echo "error: invalid --signing-key-env identifier: ${SIGNING_KEY_ENV}" >&2
  exit 2
fi

RAW_EXPECTED_PUBLIC_KEY_HEX="${EXPECTED_PUBLIC_KEY_HEX}"
EXPECTED_PUBLIC_KEY_HEX="${EXPECTED_PUBLIC_KEY_HEX#"${EXPECTED_PUBLIC_KEY_HEX%%[![:space:]]*}"}"
EXPECTED_PUBLIC_KEY_HEX="${EXPECTED_PUBLIC_KEY_HEX%"${EXPECTED_PUBLIC_KEY_HEX##*[![:space:]]}"}"
if [[ "${EXPECTED_PUBLIC_KEY_EXPLICIT}" == "1" && -z "${EXPECTED_PUBLIC_KEY_HEX}" ]]; then
  echo "error: --expected-public-key-hex must not be empty" >&2
  exit 1
fi
if [[ -n "${RAW_EXPECTED_PUBLIC_KEY_HEX}" && -z "${EXPECTED_PUBLIC_KEY_HEX}" ]]; then
  echo "error: expected Ed25519 public key must not be whitespace-only" >&2
  exit 1
fi
if [[ -n "${EXPECTED_PUBLIC_KEY_HEX}" ]]; then
  EXPECTED_PUBLIC_KEY_HEX="$(printf '%s' "${EXPECTED_PUBLIC_KEY_HEX}" | tr '[:upper:]' '[:lower:]')"
  if [[ ! "${EXPECTED_PUBLIC_KEY_HEX}" =~ ^[0-9a-f]{64}$ ]]; then
    echo "error: expected Ed25519 public key must be exactly 64 hex characters" >&2
    exit 1
  fi
fi

SIGNING_KEY_ID="${SIGNING_KEY_ID#"${SIGNING_KEY_ID%%[![:space:]]*}"}"
SIGNING_KEY_ID="${SIGNING_KEY_ID%"${SIGNING_KEY_ID##*[![:space:]]}"}"

HAVE_SIGNING_KEY=0
if [[ -n "${!SIGNING_KEY_ENV+x}" && -n "${!SIGNING_KEY_ENV}" ]]; then
  HAVE_SIGNING_KEY=1
fi

if [[ "${HAVE_SIGNING_KEY}" == "0" ]]; then
  if [[ -n "${EXPECTED_PUBLIC_KEY_HEX}" ]]; then
    echo "error: Ed25519 public key pin is configured (IMP_UI_BUNDLE_PUBLIC_KEY_HEX), but signing secret '${SIGNING_KEY_ENV}' is not set; refusing to stage an unsigned OTA UI bundle." >&2
    exit 1
  fi
  if [[ "${ALLOW_UNSIGNED}" != "1" ]]; then
    echo "error: missing Ed25519 signing secret '${SIGNING_KEY_ENV}' (configure the GitHub Actions secret or pass --allow-unsigned for unsigned dry-run/SHA-256-only staging)." >&2
    exit 1
  fi
fi

PYTHON_BIN="${PYTHON3_BIN:-python3}"
RELEASE_META="${SCRIPT_DIR}/release_meta.py"
SYNC_BUNDLE="${SCRIPT_DIR}/sync_bundle.sh"

APP_VERSION="$("${PYTHON_BIN}" "${RELEASE_META}" read-version --root "${ROOT}" --source ios)"
if [[ -z "${MIN_APP_VERSION}" ]]; then
  if [[ -e "${ROOT}/.git" ]]; then
    MIN_APP_VERSION="$("${PYTHON_BIN}" "${RELEASE_META}" ota-min-version --root "${ROOT}" --rev HEAD)"
  else
    MIN_APP_VERSION="${APP_VERSION}"
  fi
fi

# Validate both semvers and enforce min_app_version <= app_version fail-closed.
"${PYTHON_BIN}" - "${RELEASE_META}" "${MIN_APP_VERSION}" "${APP_VERSION}" <<'PY'
import importlib.util, sys

spec = importlib.util.spec_from_file_location("_rm", sys.argv[1])
assert spec and spec.loader
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
min_v = mod.parse_semver(sys.argv[2], "min_app_version")
app_v = mod.parse_semver(sys.argv[3], "app_version")
if min_v > app_v:
    raise SystemExit(
        f"error: min_app_version ({sys.argv[2]}) exceeds current app_version ({sys.argv[3]})"
    )
PY

if [[ -n "${DEMO_TOOL}" ]]; then
  if [[ ! -x "${DEMO_TOOL}" ]]; then
    echo "error: --demo-tool is not executable: ${DEMO_TOOL}" >&2
    exit 1
  fi
else
  TARGET_DIR="${CARGO_TARGET_DIR:-${ROOT}/clients/mobile/rust/target}"
  cargo build \
    --manifest-path "${ROOT}/clients/mobile/rust/Cargo.toml" \
    --features demo \
    --bin imp-mobile-demo \
    --target-dir "${TARGET_DIR}" \
    --quiet
  DEMO_TOOL="${TARGET_DIR}/debug/imp-mobile-demo"
fi

umask 022
TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
mkdir -p "${TMP_BASE}"
WORK_DIR="$(mktemp -d "${TMP_BASE}/imp-ota-publish.XXXXXX")"
cleanup() {
  rm -rf "${WORK_DIR}"
}
trap cleanup EXIT INT TERM

PACK_DIR="${BUNDLE_OUT:-${WORK_DIR}/bundle}"
SYNC_ARGS=(
  --root "${ROOT}"
  --out "${PACK_DIR}"
  --demo-tool "${DEMO_TOOL}"
  --min-app-version "${MIN_APP_VERSION}"
  --signing-key-env "${SIGNING_KEY_ENV}"
  --zone-a-only
)
if [[ -n "${UI_VERSION_OVERRIDE}" ]]; then
  SYNC_ARGS+=(--ui-version "${UI_VERSION_OVERRIDE}")
fi
if [[ -n "${SIGNING_KEY_ID}" ]]; then
  SYNC_ARGS+=(--signing-key-id "${SIGNING_KEY_ID}")
fi
if [[ -n "${EXPECTED_PUBLIC_KEY_HEX}" ]]; then
  SYNC_ARGS+=(--expected-public-key-hex "${EXPECTED_PUBLIC_KEY_HEX}")
fi
if [[ "${HAVE_SIGNING_KEY}" == "1" ]]; then
  SYNC_ARGS+=(--require-signature)
fi
if [[ "${SKIP_FRONTEND_BUILD}" == "1" ]]; then
  SYNC_ARGS+=(--skip-frontend-build)
fi
if [[ "${SKIP_ZONE_A}" == "1" ]]; then
  SYNC_ARGS+=(--skip-zone-a)
else
  # Stage Zone A into WORK_DIR so publishing never mutates <root>/clients/mobile/{dist,www}.
  SYNC_ARGS+=(--www "${WORK_DIR}/www")
fi
if [[ "${SKIP_STORE}" == "1" ]]; then
  SYNC_ARGS+=(--skip-store)
fi

bash "${SYNC_BUNDLE}" "${SYNC_ARGS[@]}" >&2

# Resolve the verifying public key when signed so the staged Pages tree is
# re-verified end-to-end (signature + per-file SHA-256 + allowlist) in place.
DERIVED_PUBLIC_KEY_HEX="${EXPECTED_PUBLIC_KEY_HEX}"
if [[ "${HAVE_SIGNING_KEY}" == "1" ]]; then
  DERIVED_PUBLIC_KEY_HEX="$("${DEMO_TOOL}" public-key --signing-key-env "${SIGNING_KEY_ENV}")"
  if [[ -n "${EXPECTED_PUBLIC_KEY_HEX}" && "${DERIVED_PUBLIC_KEY_HEX}" != "${EXPECTED_PUBLIC_KEY_HEX}" ]]; then
    echo "error: Ed25519 signing key public key mismatch: derived ${DERIVED_PUBLIC_KEY_HEX} != expected ${EXPECTED_PUBLIC_KEY_HEX}" >&2
    exit 1
  fi
fi

# Stage the clean static Pages site (<SITE_DIR>/index.html + <SITE_DIR>/ui-bundle/**)
# with strictly interpreted web assets (zero demo.sqlite, zero symlinks, zero dotfiles).
STAGE_SITE="${WORK_DIR}/site"
mkdir -p "${STAGE_SITE}"
cp -R "${PACK_DIR}/ui-bundle" "${STAGE_SITE}/ui-bundle"

VERIFY_FINAL=(verify-bundle --dir "${STAGE_SITE}/ui-bundle" --app-version "${APP_VERSION}")
VERIFY_MIN=(verify-bundle --dir "${STAGE_SITE}/ui-bundle" --app-version "${MIN_APP_VERSION}")
if [[ -n "${DERIVED_PUBLIC_KEY_HEX}" ]]; then
  VERIFY_FINAL+=(--public-key-hex "${DERIVED_PUBLIC_KEY_HEX}")
  VERIFY_MIN+=(--public-key-hex "${DERIVED_PUBLIC_KEY_HEX}")
fi
"${DEMO_TOOL}" "${VERIFY_FINAL[@]}" >/dev/null
"${DEMO_TOOL}" "${VERIFY_MIN[@]}" >/dev/null

SUMMARY_FILE="${WORK_DIR}/summary.json"
"${PYTHON_BIN}" - \
  "${STAGE_SITE}" \
  "${SITE_DIR}" \
  "${PACK_DIR}" \
  "${APP_VERSION}" \
  "${HAVE_SIGNING_KEY}" \
  "${DERIVED_PUBLIC_KEY_HEX}" \
  "${SKIP_STORE}" \
  "${SKIP_ZONE_A}" \
  "${GITHUB_OUTPUT_PATH}" > "${SUMMARY_FILE}" <<'PY'
from __future__ import annotations

import html
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

stage_site = Path(sys.argv[1]).resolve()
site_dir = Path(sys.argv[2]).resolve()
pack_dir = Path(sys.argv[3]).resolve()
app_version = sys.argv[4]
signed = sys.argv[5] == "1"
public_key_hex = sys.argv[6]
skip_store = sys.argv[7] == "1"
skip_zone_a = sys.argv[8] == "1"
gh_out = sys.argv[9]

ALLOWED_EXTS = {
    "html", "js", "mjs", "css", "json", "svg", "png", "jpg", "jpeg",
    "webp", "ico", "woff2", "woff", "webmanifest", "txt",
}

stage_ui = stage_site / "ui-bundle"
manifest_path = stage_ui / "ui-bundle-manifest.json"
manifest = json.loads(manifest_path.read_text(encoding="utf-8"))

if signed:
    sig = manifest.get("signature")
    if not isinstance(sig, str) or len(sig) != 128:
        raise SystemExit("error: expected 128-hex Ed25519 signature in ui-bundle-manifest.json")
else:
    if "signature" in manifest:
        raise SystemExit("error: unexpected signature field in unsigned ui-bundle-manifest.json")

# Defense-in-depth audit: zero symlinks, zero dotfiles, zero non-interpreted files,
# and exact 1:1 file-set match with ui-bundle-manifest.json.
declared = set(manifest["files"].keys())
actual: set[str] = set()
total_bytes = 0
for dirpath, dirnames, filenames in os.walk(stage_ui, followlinks=False):
    cur = Path(dirpath)
    for d in dirnames:
        dp = cur / d
        if d.startswith(".") or dp.is_symlink():
            raise SystemExit(f"error: forbidden directory in OTA ui-bundle: {dp}")
    for name in filenames:
        fp = cur / name
        if name.startswith(".") or fp.is_symlink() or not fp.is_file():
            raise SystemExit(f"error: forbidden file in OTA ui-bundle: {fp}")
        rel = fp.relative_to(stage_ui).as_posix()
        if rel == "ui-bundle-manifest.json":
            continue
        parts = rel.split("/")
        if rel not in ("ui/dist/asset_manifest.json", "ui/dist/theme.css") and (
            len(parts) < 2 or parts[0] != "www"
        ):
            raise SystemExit(f"error: disallowed non-Zone-A file in OTA ui-bundle: {rel}")
        ext = name.rsplit(".", 1)[1].lower() if "." in name else ""
        if ext not in ALLOWED_EXTS:
            raise SystemExit(f"error: disallowed file in OTA ui-bundle: {rel}")
        actual.add(rel)
        total_bytes += fp.stat().st_size

if actual != declared:
    diff = sorted(actual.symmetric_difference(declared))[:5]
    raise SystemExit(f"error: OTA ui-bundle file set mismatch: {diff}")

zone_a_file_count = sum(1 for rel in declared if rel.startswith("www/"))
if not skip_zone_a and "www/index.html" not in declared:
    raise SystemExit("error: expected Zone A entry point www/index.html in OTA ui-bundle-manifest.json")

ui_version = str(manifest["ui_version"])
asset_manifest_hash = str(manifest["asset_manifest_hash"])
min_app_version = str(manifest["min_app_version"])
key_id = str(manifest.get("key_id") or "")
file_count = len(declared)
plugin_count = len(manifest.get("plugins") or {})

index_body = (
    "<!doctype html>\n"
    '<html lang="en">\n'
    "<head>\n"
    '  <meta charset="utf-8">\n'
    '  <meta name="viewport" content="width=device-width, initial-scale=1">\n'
    "  <title>Impromptu Mobile UI Bundle Channel</title>\n"
    "</head>\n"
    "<body>\n"
    "  <main>\n"
    "    <h1>Impromptu Mobile UI Bundle</h1>\n"
    f"    <p>Active UI version: <code>{html.escape(ui_version)}</code>"
    f" (min app <code>{html.escape(min_app_version)}</code>,"
    f" {file_count} verified assets, signed: <code>{'true' if signed else 'false'}</code>).</p>\n"
    '    <p><a href="./ui-bundle/ui-bundle-manifest.json">ui-bundle-manifest.json</a></p>\n'
    "  </main>\n"
    "</body>\n"
    "</html>\n"
)
index_path = stage_site / "index.html"
index_path.write_bytes(index_body.encode("utf-8"))
os.chmod(index_path, 0o644)

demo_sqlite_bytes = 0
if not skip_store:
    db_file = pack_dir / "demo.sqlite"
    if not db_file.is_file() or db_file.is_symlink() or db_file.stat().st_size == 0:
        raise SystemExit(f"error: expected verified demo.sqlite at {db_file}")
    demo_sqlite_bytes = db_file.stat().st_size

# Atomic swap into site_dir.
site_dir.parent.mkdir(parents=True, exist_ok=True)
local_stage = Path(tempfile.mkdtemp(prefix=".imp_ota_site_stage_", dir=str(site_dir.parent)))
backup: Path | None = None
try:
    local_stage.rmdir()
    shutil.copytree(stage_site, local_stage, symlinks=False)
    for dirpath, dirnames, _ in os.walk(local_stage):
        os.chmod(dirpath, 0o755)
        for d in dirnames:
            os.chmod(Path(dirpath) / d, 0o755)
    if site_dir.exists():
        backup = Path(tempfile.mkdtemp(prefix=".imp_ota_site_old_", dir=str(site_dir.parent)))
        backup.rmdir()
        site_dir.rename(backup)
    local_stage.rename(site_dir)
    if backup is not None and backup.exists():
        shutil.rmtree(backup)
        backup = None
finally:
    if backup is not None and backup.exists() and not site_dir.exists():
        backup.rename(site_dir)
    elif backup is not None and backup.exists():
        shutil.rmtree(backup, ignore_errors=True)
    if local_stage.exists():
        shutil.rmtree(local_stage, ignore_errors=True)

summary: dict[str, object] = {
    "app_version": app_version,
    "asset_manifest_hash": asset_manifest_hash,
    "demo_sqlite_bytes": demo_sqlite_bytes,
    "files": file_count,
    "key_id": key_id or None,
    "manifest_relpath": "ui-bundle/ui-bundle-manifest.json",
    "min_app_version": min_app_version,
    "ok": True,
    "plugins": plugin_count,
    "public_key_hex": public_key_hex or None,
    "signed": signed,
    "site_dir": str(site_dir),
    "total_bytes": total_bytes,
    "ui_version": ui_version,
    "zone_a_files": zone_a_file_count,
}

if gh_out:
    with Path(gh_out).open("a", encoding="utf-8") as fh:
        fh.write(f"ui_version={ui_version}\n")
        fh.write(f"asset_manifest_hash={asset_manifest_hash}\n")
        fh.write(f"min_app_version={min_app_version}\n")
        fh.write(f"app_version={app_version}\n")
        fh.write(f"signed={'true' if signed else 'false'}\n")
        fh.write(f"public_key_hex={public_key_hex}\n")
        fh.write(f"key_id={key_id}\n")
        fh.write(f"file_count={file_count}\n")
        fh.write(f"plugin_count={plugin_count}\n")
        fh.write(f"zone_a_file_count={zone_a_file_count}\n")
        fh.write(f"total_bytes={total_bytes}\n")
        fh.write(f"demo_sqlite_bytes={demo_sqlite_bytes}\n")
        fh.write("manifest_relpath=ui-bundle/ui-bundle-manifest.json\n")

print(json.dumps(summary, sort_keys=True))
PY

cat "${SUMMARY_FILE}"
