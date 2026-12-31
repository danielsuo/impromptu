#!/usr/bin/env bash
# Deterministically stage the Zone A web bundle (clients/mobile/www/) for capacitor://localhost.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
DIST_DIR=""
OUT_DIR=""
SKIP_BUILD=0
CHECK_ONLY=0

usage() {
  cat <<'EOF'
Usage: clients/mobile/scripts/sync_web.sh [--root <DIR>] [--dist <DIR>] [--out <DIR>] [--skip-build] [--check]

Deterministically stages clients/mobile/www/ for the trusted Zone A shell (capacitor://localhost):
  - index.html (relative @imp/* importmap + build-time SHA-256 CSP hashes, zero CDN refs)
  - zone-a/* (compiled clients/mobile/dist/ JS and CSS)
  - assets/<asset_manifest_hash>/ui/* (SHA-256-verified from clients/web/dist/asset_manifest.json)
  - plugin-assets/<plugin>/<sha16>/* (built-in packages/*/ui/dist/ bundles)
  - shell.html (copied from clients/web/dist/shell.html when present)
  - sync_manifest.json (sorted deterministic file digest index, zero timestamps)
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --root)
      [[ $# -ge 2 ]] || { echo "  ✗ --root requires a directory argument" >&2; exit 2; }
      ROOT="$(cd "$2" && pwd)"
      shift 2
      ;;
    --dist)
      [[ $# -ge 2 ]] || { echo "  ✗ --dist requires a directory argument" >&2; exit 2; }
      DIST_DIR="$2"
      shift 2
      ;;
    --out)
      [[ $# -ge 2 ]] || { echo "  ✗ --out requires a directory argument" >&2; exit 2; }
      OUT_DIR="$2"
      shift 2
      ;;
    --skip-build)
      SKIP_BUILD=1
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

[[ -n "${DIST_DIR}" ]] || DIST_DIR="${ROOT}/clients/mobile/dist"
[[ -n "${OUT_DIR}" ]] || OUT_DIR="${ROOT}/clients/mobile/www"

TMP_DIST=""
cleanup() {
  if [[ -n "${TMP_DIST}" && -d "${TMP_DIST}" ]]; then
    rm -rf "${TMP_DIST}"
  fi
}
trap cleanup EXIT

if [[ "${SKIP_BUILD}" == "0" ]]; then
  if [[ "${CHECK_ONLY}" == "1" ]]; then
    TMP_DIST="$(mktemp -d)"
    "${SCRIPT_DIR}/build.sh" --root "${ROOT}" --out "${TMP_DIST}" >/dev/null
    DIST_DIR="${TMP_DIST}"
  else
    "${SCRIPT_DIR}/build.sh" --root "${ROOT}" --out "${DIST_DIR}"
  fi
fi

PYTHON_BIN="${PYTHON3_BIN:-python3}"
"${PYTHON_BIN}" - "${ROOT}" "${DIST_DIR}" "${OUT_DIR}" "${CHECK_ONLY}" "${SCRIPT_DIR}" <<'PY'
from __future__ import annotations

import base64
import hashlib
import json
import os
import re
import shutil
import sys
import tempfile
from pathlib import Path

root = Path(sys.argv[1]).resolve()
dist_dir = Path(sys.argv[2]).resolve()
out_dir = Path(sys.argv[3]).resolve()
check_only = sys.argv[4] == "1"
script_dir = Path(sys.argv[5]).resolve()

sys.path.insert(0, str(script_dir))
import sync_theme  # noqa: E402

theme_root = root if (root / "clients/web/theme/theme.ts").is_file() else script_dir.parents[2]
logo_root = root if (root / "clients/web/src/logo.rs").is_file() else script_dir.parents[2]
theme_spec = sync_theme.read_theme_spec(theme_root)
logo_spec = sync_theme.read_logo_spec(logo_root)

ui_dist = root / "clients" / "web" / "dist"
manifest_path = ui_dist / "asset_manifest.json"
embedded_path = ui_dist / "embedded_assets.in"

for req in (manifest_path, embedded_path, dist_dir / "main.js", dist_dir / "zone_a.css"):
    if not req.is_file():
        print(f"  ✗ Missing required input for sync_web.sh: {req}", file=sys.stderr)
        sys.exit(1)

manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
manifest_hash = str(manifest.get("asset_manifest_hash", ""))
ui_version = str(manifest.get("ui_version", manifest_hash))
if not re.fullmatch(r"[0-9a-f]{16}", manifest_hash):
    print(f"  ✗ Invalid asset_manifest_hash: {manifest_hash!r}", file=sys.stderr)
    sys.exit(1)

assets_meta = manifest.get("assets")
if not isinstance(assets_meta, dict) or "ui/theme.css" not in assets_meta:
    print("  ✗ clients/web/dist/asset_manifest.json missing assets or ui/theme.css", file=sys.stderr)
    sys.exit(1)

theme_bootstrap = manifest.get("theme_bootstrap", "")
if not isinstance(theme_bootstrap, str) or "</script" in theme_bootstrap.lower():
    print("  ✗ Invalid or unsafe theme_bootstrap in asset_manifest.json", file=sys.stderr)
    sys.exit(1)

embedded_re = re.compile(
    r'EmbeddedUiAsset\s*\{\s*path:\s*"([^"]+)",\s*bytes:\s*include_bytes!\("([^"]+)"\)\s*\}'
)
embedded_map: dict[str, Path] = {}
for logical, rel_src in embedded_re.findall(embedded_path.read_text(encoding="utf-8")):
    if logical in embedded_map:
        print(f"  ✗ Duplicate embedded asset entry: {logical}", file=sys.stderr)
        sys.exit(1)
    src = (ui_dist / rel_src).resolve()
    try:
        src.relative_to(root / "clients" / "web")
    except ValueError:
        print(f"  ✗ Embedded asset escapes clients/web/: {logical} -> {rel_src}", file=sys.stderr)
        sys.exit(1)
    embedded_map[logical] = src

missing_keys = sorted(set(assets_meta.keys()) - set(embedded_map.keys()))
if missing_keys:
    print(f"  ✗ Asset manifest entries missing from embedded_assets.in: {missing_keys[:5]}", file=sys.stderr)
    sys.exit(1)


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def csp_sha256(text: str) -> str:
    digest = hashlib.sha256(text.encode("utf-8")).digest()
    return "sha256-" + base64.b64encode(digest).decode("ascii")


def write_staged(stage: Path, rel: str, data: bytes, records: dict[str, dict[str, object]]) -> None:
    if rel.startswith("/") or ".." in rel.split("/"):
        raise ValueError(f"unsafe staged path: {rel}")
    dst = stage / rel
    dst.parent.mkdir(parents=True, exist_ok=True)
    dst.write_bytes(data)
    os.chmod(dst, 0o644)
    records[rel] = {"bytes": len(data), "sha256": sha256_hex(data)}


out_dir.parent.mkdir(parents=True, exist_ok=True)
stage_parent = out_dir.parent if not check_only else Path(tempfile.gettempdir())
stage_dir = Path(tempfile.mkdtemp(prefix=".imp_mobile_www_", dir=str(stage_parent)))
backup_dir: Path | None = None

try:
    file_records: dict[str, dict[str, object]] = {}

    # 1. Stage SHA-256-verified @imp/{theme,core,components} assets under assets/<sha16>/ui/*.
    for logical in sorted(assets_meta.keys()):
        meta = assets_meta[logical]
        src = embedded_map[logical]
        if not src.is_file():
            print(f"  ✗ Missing UI asset source: {src}", file=sys.stderr)
            sys.exit(1)
        data = src.read_bytes()
        actual_sha = sha256_hex(data)
        expected_sha = str(meta.get("sha256", ""))
        if actual_sha != expected_sha:
            print(
                f"  ✗ SHA-256 mismatch for {logical}: got {actual_sha}, expected {expected_sha} "
                "(run clients/web/scripts/build_frontend.sh)",
                file=sys.stderr,
            )
            sys.exit(1)
        write_staged(stage_dir, f"assets/{manifest_hash}/{logical}", data, file_records)

    # 2. Stage built-in packages/*/ui/dist/ bundles with deterministic per-plugin sha16.
    plugin_cands: list[tuple[str, Path]] = []
    agent_dir = root / "agent"
    if agent_dir.is_dir() and not agent_dir.is_symlink():
        plugin_cands.append(("agents", agent_dir))
    plugins_dir = root / "packages"
    if plugins_dir.is_dir():
        plugin_cands.extend((p.name, p) for p in plugins_dir.iterdir())
    plugins_index: dict[str, dict[str, object]] = {}
    if plugin_cands:
        for pname, pdir in sorted(plugin_cands, key=lambda item: item[0]):
            if not pdir.is_dir() or pdir.is_symlink() or not re.fullmatch(r"[a-z0-9_-]+", pname):
                continue
            pdist = pdir / "ui" / "dist"
            if not pdist.is_dir():
                continue
            pfiles = sorted(
                (p for p in pdist.rglob("*") if p.is_file() and not p.is_symlink()),
                key=lambda p: p.relative_to(pdist).as_posix(),
            )
            if not pfiles:
                continue
            h = hashlib.sha256()
            payloads: list[tuple[str, bytes]] = []
            for pf in pfiles:
                prel = pf.relative_to(pdist).as_posix()
                pdata = pf.read_bytes()
                h.update(prel.encode("utf-8"))
                h.update(b"\0")
                h.update(str(len(pdata)).encode("ascii"))
                h.update(b"\0")
                h.update(pdata)
                payloads.append((prel, pdata))
            psha16 = h.hexdigest()[:16]
            for prel, pdata in payloads:
                write_staged(stage_dir, f"plugin-assets/{pname}/{psha16}/{prel}", pdata, file_records)
            plugins_index[pname] = {
                "files": [prel for prel, _ in payloads],
                "sha16": psha16,
            }

    # 3. Stage compiled Zone A bundle (clients/mobile/dist/ -> zone-a/).
    zone_a_files = sorted(
        (p for p in dist_dir.rglob("*") if p.is_file() and not p.is_symlink()),
        key=lambda p: p.relative_to(dist_dir).as_posix(),
    )
    for zf in zone_a_files:
        zrel = zf.relative_to(dist_dir).as_posix()
        if zf.suffix not in (".js", ".css"):
            print(f"  ✗ Unexpected file in mobile dist: {zrel}", file=sys.stderr)
            sys.exit(1)
        write_staged(stage_dir, f"zone-a/{zrel}", zf.read_bytes(), file_records)

    # 4. Copy static clients/web/dist/shell.html when present (M1.6 artifact).
    shell_src = ui_dist / "shell.html"
    has_shell_html = shell_src.is_file()
    if has_shell_html:
        write_staged(stage_dir, "shell.html", shell_src.read_bytes(), file_records)

    # 5. Stage canonical Concept B5 favicon and emit Zone A index.html from canonical clients/web/theme defaults.
    write_staged(stage_dir, "icon.svg", str(logo_spec["svg"]).encode("utf-8"), file_records)
    importmap_json = json.dumps(
        {
            "imports": {
                "@imp/components/": f"./assets/{manifest_hash}/ui/components/",
                "@imp/core/": f"./assets/{manifest_hash}/ui/core/",
                "@imp/theme": f"./assets/{manifest_hash}/ui/theme/index.js",
                "@imp/theme/": f"./assets/{manifest_hash}/ui/theme/",
            }
        },
        separators=(",", ":"),
        sort_keys=True,
    )
    ordered_css: list[str] = ["ui/theme.css"]
    preset_keys = [
        f"ui/theme/themes/{tid}.css"
        for tid in theme_spec["builtin_theme_ids"]
        if tid != "default" and f"ui/theme/themes/{tid}.css" in assets_meta
    ]
    for extra_key in sorted(assets_meta.keys()):
        if (
            extra_key.startswith("ui/theme/themes/")
            and extra_key.endswith(".css")
            and extra_key != "ui/theme/themes/default.css"
            and extra_key not in preset_keys
        ):
            preset_keys.append(extra_key)
    ordered_css.extend(preset_keys)
    if "ui/boot.css" in assets_meta:
        ordered_css.append("ui/boot.css")
    lazy_css = ("ui/components/canvas_annotator.css", "ui/components/diff_view.css")
    for key in sorted(assets_meta.keys()):
        if key.startswith("ui/components/") and key.endswith(".css") and key not in lazy_css:
            ordered_css.append(key)

    css_links = "\n".join(
        f'  <link rel="stylesheet" href="./assets/{manifest_hash}/{key}">' for key in ordered_css
    )
    script_hashes = [f"'{csp_sha256(importmap_json)}'"]
    bootstrap_tag = ""
    if theme_bootstrap:
        script_hashes.insert(0, f"'{csp_sha256(theme_bootstrap)}'")
        bootstrap_tag = f"  <script>{theme_bootstrap}</script>\n"

    csp = (
        f"default-src 'self'; script-src 'self' {' '.join(script_hashes)}; "
        "style-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self'; "
        "connect-src 'self'; worker-src 'self'; frame-src 'none'; "
        "object-src 'none'; base-uri 'none'; form-action 'self'"
    )
    safe_ui_version = re.sub(r"[^A-Za-z0-9._:-]", "", ui_version)
    default_theme_id = str(theme_spec["default_theme_id"])
    default_scheme = str(theme_spec["default_color_scheme"])
    scheme_attr = f' data-scheme="{default_scheme}"' if default_scheme in ("light", "dark") else ""
    color_scheme_meta = str(theme_spec["color_scheme_meta"])
    default_theme_color = str(theme_spec["default_theme_color"])
    index_html = (
        "<!doctype html>\n"
        f'<html lang="en" data-theme="{default_theme_id}"{scheme_attr}>\n'
        "<head>\n"
        '  <meta charset="utf-8">\n'
        '  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content">\n'
        f'  <meta http-equiv="Content-Security-Policy" content="{csp}">\n'
        f'  <meta name="color-scheme" content="{color_scheme_meta}">\n'
        f'  <meta name="theme-color" content="{default_theme_color}">\n'
        f'  <meta name="imp-asset-manifest" content="{manifest_hash}">\n'
        f'  <meta name="imp-ui-build-id" content="{safe_ui_version}">\n'
        '  <meta name="imp-zone" content="a">\n'
        '  <meta name="mobile-web-app-capable" content="yes">\n'
        '  <meta name="apple-mobile-web-app-capable" content="yes">\n'
        '  <meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">\n'
        '  <meta name="apple-mobile-web-app-title" content="Impromptu">\n'
        '  <link rel="icon" type="image/svg+xml" href="./icon.svg">\n'
        "  <title>Impromptu</title>\n"
        f"{bootstrap_tag}"
        f'  <script type="importmap">{importmap_json}</script>\n'
        f"{css_links}\n"
        '  <link rel="stylesheet" href="./zone-a/zone_a.css">\n'
        "</head>\n"
        "<body>\n"
        '  <div id="imp-root" data-imp-shell="zone-a"></div>\n'
        '  <script type="module" src="./zone-a/main.js"></script>\n'
        "</body>\n"
        "</html>\n"
    )
    write_staged(stage_dir, "index.html", index_html.encode("utf-8"), file_records)

    # 6. Emit deterministic sync_manifest.json (sorted keys, zero timestamps).
    sync_manifest = {
        "asset_manifest_hash": manifest_hash,
        "files": {k: file_records[k] for k in sorted(file_records)},
        "has_shell_html": has_shell_html,
        "origin": "capacitor://localhost",
        "plugins": plugins_index,
        "schema_version": 1,
        "ui_version": safe_ui_version,
    }
    sync_bytes = (json.dumps(sync_manifest, indent=2, sort_keys=True) + "\n").encode("utf-8")
    sync_dst = stage_dir / "sync_manifest.json"
    sync_dst.write_bytes(sync_bytes)
    os.chmod(sync_dst, 0o644)

    expected_files = sorted(list(file_records.keys()) + ["sync_manifest.json"])
    if check_only:
        if not out_dir.is_dir():
            print(f"  ✗ Missing staged directory: {out_dir} (run clients/mobile/scripts/sync_web.sh)", file=sys.stderr)
            sys.exit(1)
        actual_files = sorted(
            p.relative_to(out_dir).as_posix() for p in out_dir.rglob("*") if p.is_file() or p.is_symlink()
        )
        drift = False
        for rel in expected_files:
            dst = out_dir / rel
            if not dst.is_file() or dst.read_bytes() != (stage_dir / rel).read_bytes():
                print(f"  ✗ Staged bundle drift: {rel}", file=sys.stderr)
                drift = True
        for rel in sorted(set(actual_files) - set(expected_files)):
            print(f"  ✗ Unexpected staged file: {rel}", file=sys.stderr)
            drift = True
        if drift:
            sys.exit(1)
        print(
            f"  ✓ {out_dir} matches deterministic stage "
            f"({len(expected_files)} files, hash={manifest_hash}, plugins={len(plugins_index)}, shell_html={has_shell_html})"
        )
        sys.exit(0)

    if out_dir.exists():
        backup_dir = Path(tempfile.mkdtemp(prefix=".imp_mobile_www_old_", dir=str(out_dir.parent)))
        backup_dir.rmdir()
        out_dir.rename(backup_dir)
    stage_dir.rename(out_dir)
    if backup_dir is not None and backup_dir.exists():
        shutil.rmtree(backup_dir)
        backup_dir = None
    print(
        f"  ✓ Staged Zone A bundle -> {out_dir} "
        f"({len(expected_files)} files, hash={manifest_hash}, plugins={len(plugins_index)}, shell_html={has_shell_html})"
    )
finally:
    if backup_dir is not None and backup_dir.exists() and not out_dir.exists():
        backup_dir.rename(out_dir)
    elif backup_dir is not None and backup_dir.exists():
        shutil.rmtree(backup_dir, ignore_errors=True)
    if stage_dir.exists():
        shutil.rmtree(stage_dir, ignore_errors=True)
PY
