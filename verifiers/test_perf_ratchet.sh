#!/usr/bin/env bash
# Hermetic deterministic RED->GREEN regression tests for verifiers/perf_ratchet.sh
# (specs/instant-local-ui.md §6.1, OD-6 (A)). Zero network calls; cleans up all temp files.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RATCHET_SH="${SCRIPT_DIR}/perf_ratchet.sh"
REPO_RATCHET_TOML="${SCRIPT_DIR}/perf_ratchet.toml"
PYTHON_BIN="${PYTHON3_BIN:-python3}"
if [[ "${PYTHON_BIN}" == */* && "${PYTHON_BIN}" != /* ]]; then
  PYTHON_BIN="$(pwd)/${PYTHON_BIN}"
  export PYTHON3_BIN="${PYTHON_BIN}"
fi

if [[ ! -f "${RATCHET_SH}" ]]; then
  echo "FAIL: missing ${RATCHET_SH}" >&2
  exit 1
fi

TMP_ROOT="$(mktemp -d "${TEST_TMPDIR:-${TMPDIR:-/tmp}}/perf_ratchet_test.XXXXXX")"
trap 'rm -rf "${TMP_ROOT}"' EXIT

PASS_COUNT=0
FAIL_COUNT=0

pass() {
  PASS_COUNT=$((PASS_COUNT + 1))
  echo "  ✓ $1"
}

fail() {
  FAIL_COUNT=$((FAIL_COUNT + 1))
  echo "  ✗ $1" >&2
  if [[ $# -ge 2 ]]; then
    printf '%s\n' "$2" | sed 's/^/      /' >&2
  fi
}

run_ratchet() {
  local rc=0
  LAST_OUT=""
  LAST_OUT="$(env -u IMPROMPTU_PERF_RATCHET_CHANGE -u IMPROMPTU_PERF_RATCHET_REASON \
    -u IMP_PERF_RATCHET_BASE -u IMP_CHANGED_FILES \
    TMPDIR="${SCRATCH_TMP}" bash "${RATCHET_SH}" "$@" 2>&1)" || rc=$?
  LAST_RC="${rc}"
}

expect_pass() {
  local label="$1"
  shift
  run_ratchet "$@"
  if [[ "${LAST_RC}" -eq 0 ]]; then
    pass "${label}"
  else
    fail "${label} (expected rc=0, got rc=${LAST_RC})" "${LAST_OUT}"
  fi
}

expect_fail_contains() {
  local label="$1"
  local needle="$2"
  shift 2
  run_ratchet "$@"
  if [[ "${LAST_RC}" -ne 0 && "${LAST_OUT}" == *"${needle}"* ]]; then
    pass "${label}"
  else
    fail "${label} (expected rc!=0 containing '${needle}', got rc=${LAST_RC})" "${LAST_OUT}"
  fi
}

set_toml_key() {
  local file="$1"
  local section="$2"
  local key="$3"
  local value="$4"
  "${PYTHON_BIN}" - "${file}" "${section}" "${key}" "${value}" <<'PY'
from pathlib import Path
import re, sys

path, sec, key, val = Path(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4]
lines = path.read_text(encoding="utf-8").splitlines()
out = []
cur = ""
replaced = False
sec_idx = -1
for line in lines:
    m = re.match(r"^\s*\[([A-Za-z0-9_.-]+)\]\s*(?:#.*)?$", line)
    if m:
        if cur == sec and not replaced:
            out.append(f"{key} = {val}")
            replaced = True
        cur = m.group(1)
        if cur == sec:
            sec_idx = len(out)
        out.append(line)
        continue
    if cur == sec and re.match(rf"^\s*{re.escape(key)}\s*=", line):
        if val != "__DELETE__":
            out.append(f"{key} = {val}")
        replaced = True
        continue
    out.append(line)
if cur == sec and not replaced and val != "__DELETE__":
    out.append(f"{key} = {val}")
    replaced = True
if sec_idx == -1:
    raise SystemExit(f"missing section [{sec}] in {path}")
path.write_text("\n".join(out) + "\n", encoding="utf-8")
PY
}

make_fixture() {
  local dir="$1"
  rm -rf "${dir}"
  mkdir -p \
    "${dir}/verifiers" \
    "${dir}/ui/core/dist" \
    "${dir}/ui/components" \
    "${dir}/ui/theme" \
    "${dir}/ui/src" \
    "${dir}/plugins/workbench/ui/dist" \
    "${dir}/plugins/demo/ui/dist"

  printf 'schema_version = 1\n' > "${dir}/verifiers/arch_ratchet.toml"
  printf '[package]\nname = "impromptu-ui"\n' > "${dir}/ui/Cargo.toml"
  printf 'export const core = 1;\n' > "${dir}/ui/core/dist/index.js"
  printf 'export const core = 1;\n' > "${dir}/ui/core/index.ts"
  cat > "${dir}/ui/components/feed.css" <<'CSS'
.imp-feed-item {
  contain: layout style;
}
.sized-thumb {
  aspect-ratio: 16 / 9;
}
.spinner[data-busy='true'] {
  animation: spin 1s linear infinite;
  transition: transform 0.2s ease;
}
@keyframes spin {
  to { transform: rotate(360deg); }
}
@media (prefers-reduced-motion: reduce) {
  .spinner[data-busy='true'] { animation: none; }
}
CSS

  cat > "${dir}/ui/src/api.rs" <<'RS'
pub fn router() -> Router {
    Router::new()
        .route("/api/ok", get(handle_ok))
        .route("/api/stream", get(handle_stream))
}

async fn handle_ok() -> Response {
    build_private_weak_etag_response(headers, etag, body)
}

async fn handle_stream() -> Response {
    Sse::new(stream).into_response()
}
RS

  cat > "${dir}/plugins/workbench/plugin.toml" <<'TOML'
[plugin]
name = "workbench"
enabled = true

[ui]
shell = true
entry = "ui/dist/index.js"
TOML
  printf 'import { core } from "@imp/core/index.js";\nexport function boot() { return core; }\n' \
    > "${dir}/plugins/workbench/ui/dist/boot.js"
  printf 'export function mount() { return 1; }\n' \
    > "${dir}/plugins/workbench/ui/dist/index.js"
  cat > "${dir}/plugins/workbench/ui/shell.ts" <<'TS'
import type { SettingsOpts } from './settings';
export async function openSettings(opts?: SettingsOpts) {
  return opts ? import('./settings') : null;
}
TS

  cat > "${dir}/plugins/demo/plugin.toml" <<'TOML'
[plugin]
name = "demo"
enabled = true

[ui]
entry = "ui/dist/index.js"
TOML
  printf 'export const demo = "hello-world-baseline";\n' \
    > "${dir}/plugins/demo/ui/dist/index.js"
  cat > "${dir}/plugins/demo/ui/index.ts" <<'TS'
// Comment-only banned patterns must be ignored:
// Edges({ src: null, dst: null }); setInterval(() => fetch('/api/x'), 1000);
export const REACTION_QUERY_LIMIT = 200;
export function registerWorkbenchPlugin() {
  return { badgeKey: 'demo.count' };
}
export function loadScoped(state: any) {
  const e = Edges({ src: 'n1', dst: null });
  const q = state.query({ kind: 'nodes', limit: 200 });
  const seq = state.sync.peek().lastSeq;
  const t = setInterval(() => { void Date.now(); }, 1000);
  return { e, q, seq, t };
}
export function openLightbox(img: HTMLImageElement, id: string) {
  img.src = `/api/blobs/${id}`;
}
export function renderThumb(id: string) {
  return `<img src="/api/blobs/${id}?thumb=sm" class="sized-thumb" />`;
}
TS
  cat > "${dir}/plugins/demo/ui/index.test.ts" <<'TS'
// Test files are excluded from production anti-pattern bans.
export const bad = Edges({ src: null, dst: null });
setInterval(() => fetch('/api/x'), 500);
TS

  TMPDIR="${SCRATCH_TMP}" bash "${RATCHET_SH}" --root "${dir}" --print-baseline \
    > "${dir}/verifiers/perf_ratchet.toml"
  # Standard zlib sets gzip XFL=2 for compresslevel=9 (0-byte margin, exact 0% slack).
  # Debug zlib builds that ignore/vary compresslevel across processes (XFL!=2) get a
  # small fixture byte margin so non-byte assertions stay deterministic; the byte-cap
  # breach test exceeds it by >1 KiB and monotonic +1B raise checks stay exact.
  "${PYTHON_BIN}" - "${dir}/verifiers/perf_ratchet.toml" <<'PY'
import gzip, re, sys
from pathlib import Path
if gzip.compress(b"x" * 64, compresslevel=9, mtime=0)[8] == 2:
    raise SystemExit(0)
p = Path(sys.argv[1])
out, sec = [], ""
for line in p.read_text(encoding="utf-8").splitlines():
    ms = re.match(r"^\s*\[([A-Za-z0-9_.-]+)\]\s*$", line)
    if ms:
        sec = ms.group(1)
        out.append(line)
        continue
    mk = re.match(r"^([A-Za-z0-9_-]+)\s*=\s*([0-9]+)\s*$", line)
    if mk and (
        (sec == "metrics" and mk.group(1).endswith("_gz_bytes"))
        or sec == "plugin_entry_gz_bytes"
    ):
        out.append(f"{mk.group(1)} = {int(mk.group(2)) + 128}")
    else:
        out.append(line)
p.write_text("\n".join(out) + "\n", encoding="utf-8")
PY
}

echo "=== [test_perf_ratchet] Running deterministic RED->GREEN tests ==="

SCRATCH_TMP="${TMP_ROOT}/scratch_tmp"
mkdir -p "${SCRATCH_TMP}"

# 0. Validate checked-in verifiers/perf_ratchet.toml structure & OD-6 (A) policy constants.
if [[ -f "${REPO_RATCHET_TOML}" ]]; then
  if "${PYTHON_BIN}" - "${REPO_RATCHET_TOML}" <<'PY'
from pathlib import Path
import sys, tomllib
d = tomllib.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
assert d["schema_version"] == 1
assert d["policy"]["deterministic_slack_pct"] == 0
assert d["policy"]["byte_hysteresis_pct"] == 1.5
assert d["policy"]["byte_hysteresis_min_bytes"] == 1024
assert d["policy"]["timing_headroom_pct"] == 5
assert d["policy"]["auto_tighten_min_improvement_pct"] == 10
assert d["policy"]["new_plugin_allowance_gz_bytes"] == 35840
assert d["policy"]["max_store_query_limit"] == 200
assert d["targets"]["cold_root_js_gz_bytes"] == 225280
assert d["targets"]["cold_root_css_gz_bytes"] == 40960
assert d["targets"]["cold_root_modulepreload_count"] == 6
assert d["targets"]["plugin_entry_gz_bytes"] == 61440
assert d["targets"]["plugin_lazy_chunk_gz_bytes"] == 81920
assert len(d["max_legacy_violations"]) == 9
assert all(isinstance(v, int) and v >= 0 for v in d["max_legacy_violations"].values())
assert all(isinstance(v, int) and v >= 0 for v in d["metrics"].values())
assert all(isinstance(v, int) and v >= 0 for v in d["plugin_entry_gz_bytes"].values())
PY
  then
    pass "checked-in verifiers/perf_ratchet.toml matches OD-6 (A) schema & targets"
  else
    fail "checked-in verifiers/perf_ratchet.toml failed schema assertion"
  fi
fi

# 1. Clean baseline GREEN + --json + zero violations + --from-doctor minimal fixture.
FIX="${TMP_ROOT}/fix"
make_fixture "${FIX}"
BASE="${TMP_ROOT}/base.toml"
cp "${FIX}/verifiers/perf_ratchet.toml" "${BASE}"

expect_pass "clean fixture passes baseline (comments/tests/compliant code ignored)" \
  --root "${FIX}" --base "${BASE}"

run_ratchet --root "${FIX}" --base "${BASE}" --json
JSON_FILE="${TMP_ROOT}/baseline.json"
printf '%s\n' "${LAST_OUT}" > "${JSON_FILE}"
if [[ "${LAST_RC}" -eq 0 ]] && "${PYTHON_BIN}" - "${JSON_FILE}" <<'PY'
import json, sys
from pathlib import Path
d = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
assert d["ok"] is True and sum(d["violation_counts"].values()) == 0
assert len(d["violation_counts"]) == 9
PY
then
  pass "--json reports ok=true and 0 violations across all 9 bans"
else
  fail "--json baseline check failed" "${LAST_OUT}"
fi

MIN_FIX="${TMP_ROOT}/min_fix"
mkdir -p "${MIN_FIX}/verifiers"
printf 'schema_version = 1\n' > "${MIN_FIX}/verifiers/arch_ratchet.toml"
expect_pass "--from-doctor skips minimal non-UI fixture (no ui/Cargo.toml)" \
  --root "${MIN_FIX}" --from-doctor

rm -f "${FIX}/verifiers/perf_ratchet.toml"
expect_fail_contains "--from-doctor fails closed when perf_ratchet.toml deleted from full UI repo" \
  "required write-protected performance ratchet" --root "${FIX}" --from-doctor
cp "${BASE}" "${FIX}/verifiers/perf_ratchet.toml"

# Schema rejection (non-finite / negative).
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "metrics" "workspace_js_gz_bytes" "nan"
expect_fail_contains "schema rejects non-finite nan ceiling" \
  "perf-ratchet-schema" --root "${FIX}" --base "${BASE}"
cp "${BASE}" "${FIX}/verifiers/perf_ratchet.toml"

# 2. Write-guard: raise vs tighten vs waiver (OD-6 (A)).
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "metrics" "cold_root_js_gz_bytes" "999999"
expect_fail_contains "raising metrics ceiling without waiver fails with file:line" \
  "verifiers/perf_ratchet.toml:" --root "${FIX}" --base "${BASE}"

# Partial waivers must all fail.
rc=0
out="$(IMPROMPTU_PERF_RATCHET_CHANGE=1 IMPROMPTU_PERF_RATCHET_REASON="no token here" \
  TMPDIR="${SCRATCH_TMP}" bash "${RATCHET_SH}" --root "${FIX}" --base "${BASE}" 2>&1)" || rc=$?
if [[ "${rc}" -ne 0 && "${out}" == *"[ratchet-waiver]"* ]]; then
  pass "raising ceiling with reason missing [ratchet-waiver] fails"
else
  fail "expected failure when [ratchet-waiver] token missing (rc=${rc})" "${out}"
fi

rc=0
out="$(IMPROMPTU_PERF_RATCHET_CHANGE=1 IMPROMPTU_PERF_RATCHET_REASON="[ratchet-waiver]   " \
  TMPDIR="${SCRATCH_TMP}" bash "${RATCHET_SH}" --root "${FIX}" --base "${BASE}" 2>&1)" || rc=$?
if [[ "${rc}" -ne 0 && "${out}" == *"non-empty justification"* ]]; then
  pass "raising ceiling with bare [ratchet-waiver] and empty justification fails"
else
  fail "expected failure for bare [ratchet-waiver] (rc=${rc})" "${out}"
fi

rc=0
out="$(IMPROMPTU_PERF_RATCHET_CHANGE=1 \
  IMPROMPTU_PERF_RATCHET_REASON="[ratchet-waiver] owner-approved test bump" \
  TMPDIR="${SCRATCH_TMP}" bash "${RATCHET_SH}" --root "${FIX}" --base "${BASE}" 2>&1)" || rc=$?
if [[ "${rc}" -eq 0 && "${out}" == *"unlocked"* && "${out}" == *"tighten candidate"* ]]; then
  pass "raising ceiling with valid [ratchet-waiver] passes with warning & tighten candidate"
else
  fail "expected pass with valid [ratchet-waiver] (rc=${rc})" "${out}"
fi

# Raising legacy violation count and expanding allowlist fail without waiver.
cp "${BASE}" "${FIX}/verifiers/perf_ratchet.toml"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "max_legacy_violations" "unbounded_store_reads" "1"
expect_fail_contains "raising max_legacy_violations without waiver fails" \
  "raised \`max_legacy_violations.unbounded_store_reads\`" --root "${FIX}" --base "${BASE}"

cp "${BASE}" "${FIX}/verifiers/perf_ratchet.toml"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "allowlists" "no_store_json_routes" '["/api/nonce"]'
expect_fail_contains "expanding no_store_json_routes allowlist without waiver fails" \
  "added \`/api/nonce\`" --root "${FIX}" --base "${BASE}"

# Removing a plugin entry ceiling while plugin still ships JS fails.
cp "${BASE}" "${FIX}/verifiers/perf_ratchet.toml"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "plugin_entry_gz_bytes" "demo" "__DELETE__"
expect_fail_contains "removing plugin_entry_gz_bytes for active plugin fails" \
  "removed \`plugin_entry_gz_bytes.demo\`" --root "${FIX}" --base "${BASE}"

# Tightening ceilings & shrinking allowlist pass with ZERO waiver.
HIGH_BASE="${TMP_ROOT}/high_base.toml"
cp "${BASE}" "${HIGH_BASE}"
set_toml_key "${HIGH_BASE}" "metrics" "cold_root_js_gz_bytes" "50000"
set_toml_key "${HIGH_BASE}" "plugin_entry_gz_bytes" "demo" "5000"
set_toml_key "${HIGH_BASE}" "max_legacy_violations" "unbounded_store_reads" "4"
set_toml_key "${HIGH_BASE}" "allowlists" "no_store_json_routes" '["/api/nonce"]'
cp "${BASE}" "${FIX}/verifiers/perf_ratchet.toml"
expect_pass "monotonic tightening of bytes, counts, and allowlist passes without waiver" \
  --root "${FIX}" --base "${HIGH_BASE}"

# IMP_CHANGED_FILES without VCS or base fails closed.
rc=0
out="$(env -u IMPROMPTU_PERF_RATCHET_CHANGE -u IMPROMPTU_PERF_RATCHET_REASON -u IMP_PERF_RATCHET_BASE \
  IMP_CHANGED_FILES="verifiers/perf_ratchet.toml" \
  TMPDIR="${SCRATCH_TMP}" bash "${RATCHET_SH}" --root "${FIX}" 2>&1)" || rc=$?
if [[ "${rc}" -ne 0 && "${out}" == *"IMP_CHANGED_FILES"* ]]; then
  pass "IMP_CHANGED_FILES without VCS/base fails closed"
else
  fail "expected IMP_CHANGED_FILES without base to fail (rc=${rc})" "${out}"
fi

# New-plugin sub-linear allowance (+35 KiB gz max on workspace_js, 0 B on cold /).
read -r BASE_WS BASE_COLD < <("${PYTHON_BIN}" - "${BASE}" <<'PY'
from pathlib import Path
import sys, tomllib
m = tomllib.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))["metrics"]
print(m["workspace_js_gz_bytes"], m["cold_root_js_gz_bytes"])
PY
)
mkdir -p "${FIX}/plugins/extra/ui/dist"
printf '[plugin]\nname = "extra"\nenabled = false\n[ui]\nentry = "ui/dist/index.js"\n' \
  > "${FIX}/plugins/extra/plugin.toml"
printf 'export const extra = 42;\n' > "${FIX}/plugins/extra/ui/dist/index.js"
cp "${BASE}" "${FIX}/verifiers/perf_ratchet.toml"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "plugin_entry_gz_bytes" "extra" "500"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "metrics" "workspace_js_gz_bytes" "$((BASE_WS + 35840))"
expect_pass "new plugin within +35 KiB gz workspace allowance passes without waiver" \
  --root "${FIX}" --base "${BASE}"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "metrics" "workspace_js_gz_bytes" "$((BASE_WS + 35841))"
expect_fail_contains "new plugin exceeding +35 KiB gz workspace allowance by 1B fails" \
  "raised \`metrics.workspace_js_gz_bytes\`" --root "${FIX}" --base "${BASE}"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "metrics" "workspace_js_gz_bytes" "$((BASE_WS + 35840))"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "metrics" "cold_root_js_gz_bytes" "$((BASE_COLD + 1))"
expect_fail_contains "new plugin raising cold_root_js_gz_bytes by 1B fails" \
  "raised \`metrics.cold_root_js_gz_bytes\`" --root "${FIX}" --base "${BASE}"
rm -rf "${FIX}/plugins/extra"
cp "${BASE}" "${FIX}/verifiers/perf_ratchet.toml"

# Git-backed VCS write-guard (raise fails, tighten passes, delete fails).
if command -v git >/dev/null 2>&1; then
  GFIX="${TMP_ROOT}/gfix"
  make_fixture "${GFIX}"
  set_toml_key "${GFIX}/verifiers/perf_ratchet.toml" "max_legacy_violations" "unbounded_store_reads" "2"
  git -C "${GFIX}" init -q
  git -C "${GFIX}" -c user.name=t -c user.email=t@example.com add -A
  git -C "${GFIX}" -c user.name=t -c user.email=t@example.com commit -q -m "base"
  set_toml_key "${GFIX}/verifiers/perf_ratchet.toml" "max_legacy_violations" "unbounded_store_reads" "3"
  expect_fail_contains "git VCS guard blocks raising ceiling without waiver" \
    "raised \`max_legacy_violations.unbounded_store_reads\`" --root "${GFIX}"
  set_toml_key "${GFIX}/verifiers/perf_ratchet.toml" "max_legacy_violations" "unbounded_store_reads" "0"
  expect_pass "git VCS guard allows tightening ceiling without waiver" --root "${GFIX}"
  set_toml_key "${GFIX}/verifiers/perf_ratchet.toml" "max_legacy_violations" "unbounded_store_reads" "4"
  git -C "${GFIX}" -c user.name=t -c user.email=t@example.com commit -q -am "committed raise"
  rc=0
  out="$(env -u IMPROMPTU_PERF_RATCHET_CHANGE -u IMPROMPTU_PERF_RATCHET_REASON -u IMP_PERF_RATCHET_BASE \
    IMP_CHANGED_FILES="verifiers/perf_ratchet.toml" \
    TMPDIR="${SCRATCH_TMP}" bash "${RATCHET_SH}" --root "${GFIX}" 2>&1)" || rc=$?
  if [[ "${rc}" -ne 0 && "${out}" == *"IMP_CHANGED_FILES"* ]]; then
    pass "git VCS guard fails closed on IMP_CHANGED_FILES when HEAD is unchanged"
  else
    fail "expected git IMP_CHANGED_FILES with unchanged HEAD to fail (rc=${rc})" "${out}"
  fi
  rm -f "${GFIX}/verifiers/perf_ratchet.toml" "${GFIX}/ui/Cargo.toml"
  expect_fail_contains "git VCS guard blocks deleting perf_ratchet.toml even under --from-doctor" \
    "required write-protected performance ratchet" --root "${GFIX}" --from-doctor
fi

# 2b. Corrupt plugin.toml / asset_manifest.json fail closed (no silent fallback).
cp "${FIX}/plugins/demo/plugin.toml" "${TMP_ROOT}/demo_plugin.toml.bak"
printf '[plugin\nbroken = \n' > "${FIX}/plugins/demo/plugin.toml"
expect_fail_contains "corrupt plugin.toml fails closed with perf-ratchet-schema" \
  "plugins/demo/plugin.toml:1" --root "${FIX}" --base "${BASE}"
printf 'plugin = "not-a-table"\n' > "${FIX}/plugins/demo/plugin.toml"
expect_fail_contains "non-table [plugin] in plugin.toml fails closed" \
  "plugins/demo/plugin.toml:1" --root "${FIX}" --base "${BASE}"
cp "${TMP_ROOT}/demo_plugin.toml.bak" "${FIX}/plugins/demo/plugin.toml"
mkdir -p "${FIX}/ui/dist"
printf '{invalid json' > "${FIX}/ui/dist/asset_manifest.json"
expect_fail_contains "corrupt ui/dist/asset_manifest.json fails closed" \
  "ui/dist/asset_manifest.json:1" --root "${FIX}" --base "${BASE}"
rm -f "${FIX}/ui/dist/asset_manifest.json"

# 3. Byte & modulepreload ratchets (RED -> GREEN).
"${PYTHON_BIN}" - "${FIX}/plugins/demo/ui/dist/index.js" <<'PY'
from pathlib import Path
import sys
p = Path(sys.argv[1])
p.write_text("export const demo = [" + ",".join(f"\"tok_{i:04x}_{i*31%997}\"" for i in range(400)) + "];\n")
PY
expect_fail_contains "exceeding plugin entry byte cap fails with actionable path" \
  "plugins/demo/ui/dist:1" --root "${FIX}" --base "${BASE}"
printf 'export const demo = "hello-world-baseline";\n' > "${FIX}/plugins/demo/ui/dist/index.js"

printf 'export const helper = 2;\n' > "${FIX}/plugins/workbench/ui/dist/helper.js"
printf 'import { core } from "@imp/core/index.js";\nimport { helper } from "./helper.js";\nexport function boot() { return core + helper; }\n' \
  > "${FIX}/plugins/workbench/ui/dist/boot.js"
expect_fail_contains "exceeding cold_root_modulepreload_count fails" \
  "metrics.cold_root_modulepreload_count" --root "${FIX}" --base "${BASE}"
rm -f "${FIX}/plugins/workbench/ui/dist/helper.js"
printf 'import { core } from "@imp/core/index.js";\nexport function boot() { return core; }\n' \
  > "${FIX}/plugins/workbench/ui/dist/boot.js"

# Lazy chunk cap (tighten target to 10B and add a non-entry chunk).
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "targets" "plugin_lazy_chunk_gz_bytes" "10"
printf 'export const lazyChunk = "abcdefghijklmnopqrstuvwxyz0123456789";\n' \
  > "${FIX}/plugins/demo/ui/dist/lazy.js"
expect_fail_contains "exceeding plugin lazy chunk cap fails with chunk file:line" \
  "plugins/demo/ui/dist/lazy.js:1" --root "${FIX}" --base "${BASE}"
rm -f "${FIX}/plugins/demo/ui/dist/lazy.js"
cp "${BASE}" "${FIX}/verifiers/perf_ratchet.toml"

# 4. All 9 §6.1 structural anti-pattern bans (RED with exact file:line -> GREEN).
# Ban #1: static import of lazy module in shell.ts (including hard-0 lock on settings/feedback even when legacy cap > 0).
printf "import { open } from './settings';\nexport { open };\n" > "${FIX}/plugins/workbench/ui/shell.ts"
expect_fail_contains "ban #1: static import of ./settings in shell.ts fails with file:line" \
  "plugins/workbench/ui/shell.ts:1" --root "${FIX}" --base "${BASE}"
HARD0_BASE="${TMP_ROOT}/hard0_base.toml"
cp "${BASE}" "${HARD0_BASE}"
set_toml_key "${HARD0_BASE}" "max_legacy_violations" "static_lazy_imports" "3"
set_toml_key "${HARD0_BASE}" "max_legacy_violations" "unbounded_store_reads" "12"
cp "${HARD0_BASE}" "${FIX}/verifiers/perf_ratchet.toml"
expect_fail_contains "ban #1b: hard-0 lock rejects static ./settings import even when static_lazy_imports=3" \
  "hard-0 lock" --root "${FIX}" --base "${HARD0_BASE}"
printf "import { fb } from './feedback.js';\nexport { fb };\n" > "${FIX}/plugins/workbench/ui/shell.ts"
expect_fail_contains "ban #1c: hard-0 lock rejects static ./feedback.js import even when static_lazy_imports=3" \
  "hard-0 lock" --root "${FIX}" --base "${HARD0_BASE}"
printf "import { ob } from './omnibox';\nexport { ob };\n" > "${FIX}/plugins/workbench/ui/shell.ts"
expect_pass "ban #1d: legacy ./omnibox import still respects static_lazy_imports=3 ceiling" \
  --root "${FIX}" --base "${HARD0_BASE}"
printf "export const open = () => import('./settings');\n" > "${FIX}/plugins/workbench/ui/shell.ts"
printf "export const dump = { Edges: { src: null, dst: null, kind: null } };\n" > "${FIX}/plugins/demo/ui/probe.ts"
expect_fail_contains "ban #2-hard0: full-store Edges dump fails even when unbounded_store_reads=12" \
  "hard-0 lock: full-store" --root "${FIX}" --base "${HARD0_BASE}"
rm -f "${FIX}/plugins/demo/ui/probe.ts"
cp "${BASE}" "${FIX}/verifiers/perf_ratchet.toml"

# Ban #2: Edges({src:null,dst:null}), unbounded state.query, REACTION_QUERY_LIMIT > 200.
printf "export const x = Edges({ src: null, dst: null });\n" > "${FIX}/plugins/demo/ui/probe.ts"
expect_fail_contains "ban #2a: Edges({src:null,dst:null}) fails with file:line" \
  "plugins/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
printf "export const f = (state: any) => state.query({ kind: 'nodes' });\n" > "${FIX}/plugins/demo/ui/probe.ts"
expect_fail_contains "ban #2b: state.query without limit fails with file:line" \
  "plugins/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
printf "export const f = (state: any) => state.query({ kind: 'table', limit: 201 });\n" > "${FIX}/plugins/demo/ui/probe.ts"
expect_fail_contains "ban #2c: state.query with limit 201 fails with file:line" \
  "plugins/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
printf "export const REACTION_QUERY_LIMIT = 500;\n" > "${FIX}/plugins/demo/ui/probe.ts"
expect_fail_contains "ban #2d: REACTION_QUERY_LIMIT > 200 fails with file:line" \
  "plugins/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
printf "const LIMIT = 100 * 10;\nexport const f = (state: any) => state.query({ kind: 'nodes', limit: LIMIT });\n" \
  > "${FIX}/plugins/demo/ui/probe.ts"
expect_fail_contains "ban #2e: arithmetic const LIMIT = 100 * 10 is not treated as 100" \
  "plugins/demo/ui/probe.ts:2" --root "${FIX}" --base "${BASE}"
printf "export const f = (state: any, a: number, b: number) => state.query({ kind: 'nodes', limit: Math.min(Math.max(a, 10, b), 5000) });\n" \
  > "${FIX}/plugins/demo/ui/probe.ts"
expect_fail_contains "ban #2f: nested Math.min(Math.max(a, 10, b), 5000) fails" \
  "plugins/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
cat > "${FIX}/plugins/demo/ui/probe.ts" <<'TS'
export function q(state: any) {
  const spec = { kind: 'nodes' as const, limit: 50 };
  const open = (s: AbortSignal): ReadonlySignal<any> => state.query(spec, { signal: s });
  return open;
}
TS
expect_pass "ban #2g: nested generic-return arrow resolves outer bounded const spec" \
  --root "${FIX}" --base "${BASE}"

# Ban #3: raw sync.lastSeq & raw setInterval fetch (direct + 1-hop) in plugin UI.
printf "export const f = (sync: any) => sync.value.lastSeq;\n" > "${FIX}/plugins/demo/ui/probe.ts"
expect_fail_contains "ban #3a: raw sync.value.lastSeq in plugin UI fails with file:line" \
  "plugins/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
printf "export const t = setInterval(() => fetch('/api/poll'), 1000);\n" > "${FIX}/plugins/demo/ui/probe.ts"
expect_fail_contains "ban #3b: raw setInterval fetch in plugin UI fails with file:line" \
  "plugins/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
printf "function poll() { return fetch('/api/poll'); }\nexport const t = setInterval(() => poll(), 1000);\n" \
  > "${FIX}/plugins/demo/ui/probe.ts"
expect_fail_contains "ban #3c: 1-hop setInterval fetch helper fails with file:line" \
  "plugins/demo/ui/probe.ts:2" --root "${FIX}" --base "${BASE}"
printf "const poll = async (): Promise<void> => { await fetch('/api/poll'); };\nexport const t = setInterval(poll, 1000);\n" \
  > "${FIX}/plugins/demo/ui/probe.ts"
expect_fail_contains "ban #3d: Promise<void> arrow + bare setInterval(poll, 1000) fails" \
  "plugins/demo/ui/probe.ts:2" --root "${FIX}" --base "${BASE}"

# Ban #4: registerWorkbenchPlugin / nav-badge init calling fetch/client.get/state.query.
printf "export const initNavBadge = async (client: any): Promise<void> => {\n  await client.get('/api/badge');\n};\n" \
  > "${FIX}/plugins/demo/ui/probe.ts"
expect_fail_contains "ban #4: Promise<void> arrow nav-badge initializer calling client.get fails with file:line" \
  "plugins/demo/ui/probe.ts:2" --root "${FIX}" --base "${BASE}"

# Ban #5: unthumbnailed /api/blobs/ <img> and unsized <img>.
printf 'export const h = (id: string) => `<img src="/api/blobs/${id}" width="64" height="64" />`;\n' \
  > "${FIX}/plugins/demo/ui/probe.ts"
expect_fail_contains "ban #5a: unthumbnailed /api/blobs/ <img> fails with file:line" \
  "plugins/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
printf 'export const h = () => `<img src="/static/pic.png" style="max-width:100%%;max-height:100%%" />`;\n' \
  > "${FIX}/plugins/demo/ui/probe.ts"
expect_fail_contains "ban #5b: <img> with only max-width/max-height fails as unsized" \
  "plugins/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"

# Ban #6: missing contain: layout style on repeated row class.
rm -f "${FIX}/plugins/demo/ui/probe.ts"
printf ".swarm-msg { display: block; }\n" > "${FIX}/plugins/demo/ui/probe.css"
expect_fail_contains "ban #6: .swarm-msg missing contain: layout style fails with file:line" \
  "plugins/demo/ui/probe.css:1" --root "${FIX}" --base "${BASE}"

# Ban #7: unbounded infinite animation & layout-triggering transition.
printf ".pulse { animation: p 1s infinite; }\n" > "${FIX}/plugins/demo/ui/probe.css"
expect_fail_contains "ban #7a: unbounded infinite animation fails with file:line" \
  "plugins/demo/ui/probe.css:1" --root "${FIX}" --base "${BASE}"
printf ".drawer { transition: width 0.2s ease; }\n" > "${FIX}/plugins/demo/ui/probe.css"
expect_fail_contains "ban #7b: layout-triggering transition: width fails with file:line" \
  "plugins/demo/ui/probe.css:1" --root "${FIX}" --base "${BASE}"
printf ".drawer { transition: margin-inline 0.2s ease; }\n" > "${FIX}/plugins/demo/ui/probe.css"
expect_fail_contains "ban #7c: layout-triggering transition: margin-inline fails" \
  "plugins/demo/ui/probe.css:1" --root "${FIX}" --base "${BASE}"
printf ".card { transition: border-left-color 150ms ease, opacity var(--dur-left); }\n" \
  > "${FIX}/plugins/demo/ui/probe.css"
expect_pass "ban #7d: border-left-color and var(--dur-left) transitions pass" \
  --root "${FIX}" --base "${BASE}"
rm -f "${FIX}/plugins/demo/ui/probe.css"

# Ban #8: forced-sync layout in scroll handler (named) & after DOM write in loop.
cat > "${FIX}/plugins/demo/ui/probe.ts" <<'TS'
const measure = async (el: HTMLElement): Promise<void> => {
  void el.getBoundingClientRect();
};
export function bind(el: HTMLElement) {
  el.addEventListener('scroll', measure);
}
TS
expect_fail_contains "ban #8a: getBoundingClientRect in named scroll listener fails with file:line" \
  "plugins/demo/ui/probe.ts:2" --root "${FIX}" --base "${BASE}"
cat > "${FIX}/plugins/demo/ui/probe.ts" <<'TS'
export function thrash(els: HTMLElement[]) {
  for (const el of els) {
    el.style.width = '10px';
    void el.offsetHeight;
  }
}
TS
expect_fail_contains "ban #8b: offsetHeight after DOM write in loop fails with file:line" \
  "plugins/demo/ui/probe.ts:4" --root "${FIX}" --base "${BASE}"
cat > "${FIX}/plugins/demo/ui/probe.ts" <<'TS'
export function safe(el: HTMLElement) {
  el.addEventListener('scroll', () => requestAnimationFrame(() => el.getBoundingClientRect()));
}
TS
expect_pass "ban #8c: scroll layout read deferred inside rAF passes" \
  --root "${FIX}" --base "${BASE}"
rm -f "${FIX}/plugins/demo/ui/probe.ts"

# Ban #9: GET /api/* JSON route without ETag or allowlisted no_store_json.
cat > "${FIX}/ui/src/extra.rs" <<'RS'
pub fn r() -> Router {
    Router::new().route("/api/nonce", get(handle_nonce))
}
// no_store_json: one-shot nonce (not yet allowlisted)
async fn handle_nonce() -> Json<Value> {
    Json(json!({"ok": true}))
}
RS
expect_fail_contains "ban #9a: GET /api/nonce without ETag or allowlist fails with file:line" \
  "ui/src/extra.rs:2" --root "${FIX}" --base "${BASE}"
ALLOW_BASE="${TMP_ROOT}/allow_base.toml"
cp "${BASE}" "${ALLOW_BASE}"
set_toml_key "${ALLOW_BASE}" "allowlists" "no_store_json_routes" '["/api/nonce"]'
cp "${ALLOW_BASE}" "${FIX}/verifiers/perf_ratchet.toml"
expect_pass "ban #9b: allowlisted no_store_json GET /api/nonce passes" \
  --root "${FIX}" --base "${ALLOW_BASE}"
cp "${BASE}" "${FIX}/verifiers/perf_ratchet.toml"
cat > "${FIX}/ui/src/extra.rs" <<'RS'
pub fn r() -> Router {
    Router::new()
        .route("/api/post_only", post(|map: Map| async move { map.get("k") }))
        .route("/api/braced", get(handle_braced))
}
async fn handle_braced() -> Response {
    let _s = "unbalanced } brace \
continued";
    let _r = r#"inner " quote }"#;
    build_private_weak_etag_response(headers, etag, body)
}
RS
expect_pass "ban #9c: post closure map.get and unbalanced braces in Rust strings pass" \
  --root "${FIX}" --base "${BASE}"
rm -f "${FIX}/ui/src/extra.rs"
cp "${BASE}" "${FIX}/verifiers/perf_ratchet.toml"

# Packed-chunk + EXTRA_UI_JS/EXTRA_UI_CSS + minified CSS tracking (M1.3).
mkdir -p "${FIX}/ui/components/dist"
cat > "${FIX}/ui/src/asset_pack.rs" <<'RS'
const LAZY_UI_CSS: &[&str] = &[];
const LAZY_UI_JS: &[&str] = &[];
const EXTRA_UI_CSS: &[&str] = &["ui/components/extra.css"];
pub(crate) const EXTRA_UI_JS: &[&str] = &["ui/components/extra.js"];
fn _markers() {
    let _ = pack_ui_chunks();
    let _ = pack_plugin_chunks();
    let _ = append_minified_css_chunk();
}
RS
printf 'export const extra = 1;\n' > "${FIX}/ui/components/dist/extra.js"
printf '/* stripped comment */ .extra { color: red; padding: 12px 24px 36px 48px; }\n' > "${FIX}/ui/components/extra.css"
PACK_BASE="${BASE}.pack"
"${RATCHET_SH}" --root "${FIX}" --print-baseline > "${PACK_BASE}"
cp "${PACK_BASE}" "${FIX}/verifiers/perf_ratchet.toml"
expect_pass "packed mode baseline excludes unused EXTRA_UI_JS/EXTRA_UI_CSS" \
  --root "${FIX}" --base "${PACK_BASE}"
# Adding a comment to an active CSS sheet does not change minified cold_root_css_gz_bytes.
printf '/* huge ignored comment %s */\n.btn { color: blue; }\n' "$(printf 'x%.0s' {1..200})" > "${FIX}/ui/components/btn.css"
"${RATCHET_SH}" --root "${FIX}" --print-baseline > "${PACK_BASE}"
cp "${PACK_BASE}" "${FIX}/verifiers/perf_ratchet.toml"
printf '/* even bigger ignored comment %s */\n.btn { color: blue; }\n' "$(printf 'y%.0s' {1..400})" > "${FIX}/ui/components/btn.css"
expect_pass "packed mode minifies CSS comments out of cold_root_css_gz_bytes" \
  --root "${FIX}" --base "${PACK_BASE}"
# Importing an EXTRA_UI_JS module from cold / bumps both modulepreload_count and cold_root_css_gz_bytes.
printf 'import { core } from "@imp/core/index.js";\nimport { extra } from "@imp/components/extra.js";\nexport function boot() { return core + extra; }\n' \
  > "${FIX}/plugins/workbench/ui/dist/boot.js"
expect_fail_contains "packed mode flags cold / import of EXTRA_UI_JS (preload count)" \
  "metrics.cold_root_modulepreload_count" --root "${FIX}" --base "${PACK_BASE}"
expect_fail_contains "packed mode flags cold / import of EXTRA_UI_JS (extra CSS)" \
  "metrics.cold_root_css_gz_bytes" --root "${FIX}" --base "${PACK_BASE}"
printf 'import { core } from "@imp/core/index.js";\nexport function boot() { return core; }\n' \
  > "${FIX}/plugins/workbench/ui/dist/boot.js"
rm -f "${FIX}/ui/src/asset_pack.rs" "${FIX}/ui/components/dist/extra.js" \
  "${FIX}/ui/components/extra.css" "${FIX}/ui/components/btn.css" "${PACK_BASE}"
cp "${BASE}" "${FIX}/verifiers/perf_ratchet.toml"

# Calibrated byte hysteresis: warn in (cap, hard], fail closed above hard, strict 0 on
# counts/hard-0/unlisted plugins/lazy chunks, clamped to [targets], monotonic-protected.
HYST_BASE="${TMP_ROOT}/hyst_base.toml"
HYST_LEGACY="${TMP_ROOT}/hyst_legacy.toml"
DEMO_ORIG="${TMP_ROOT}/demo_orig.js"
cp "${FIX}/plugins/demo/ui/dist/index.js" "${DEMO_ORIG}"
"${PYTHON_BIN}" - "${FIX}/plugins/demo/ui/dist/index.js" <<'PY'
import hashlib, sys
from pathlib import Path
blob = "".join(hashlib.sha256(f"hyst-{i}".encode()).hexdigest() for i in range(60))
Path(sys.argv[1]).write_text(f'export const demo = "{blob}";\n', encoding="utf-8")
PY
TMPDIR="${SCRATCH_TMP}" bash "${RATCHET_SH}" --root "${FIX}" --print-baseline > "${HYST_BASE}"
read -r H_WS H_DEMO H_PRE < <("${PYTHON_BIN}" - "${HYST_BASE}" <<'PY'
import sys, tomllib
from pathlib import Path
d = tomllib.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
assert d["policy"]["byte_hysteresis_pct"] == 0
assert d["policy"]["byte_hysteresis_min_bytes"] == 0
print(d["metrics"]["workspace_js_gz_bytes"], d["plugin_entry_gz_bytes"]["demo"], d["metrics"]["cold_root_modulepreload_count"])
PY
)
# Raising hysteresis above a locked-0 base requires [ratchet-waiver].
cp "${HYST_BASE}" "${FIX}/verifiers/perf_ratchet.toml"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "policy" "byte_hysteresis_pct" "0.5"
expect_fail_contains "raising policy.byte_hysteresis_pct without waiver fails" \
  "raised \`policy.byte_hysteresis_pct\`" --root "${FIX}" --base "${HYST_BASE}"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "policy" "byte_hysteresis_pct" "__DELETE__"
expect_fail_contains "removing policy.byte_hysteresis_pct without waiver fails" \
  "removed ceiling \`policy.byte_hysteresis_pct\`" --root "${FIX}" --base "${HYST_BASE}"
# Legacy base omitting optional keys accepts <= calibrated caps (1.5% / 1024B) and rejects above.
cp "${HYST_BASE}" "${HYST_LEGACY}"
set_toml_key "${HYST_LEGACY}" "policy" "byte_hysteresis_pct" "__DELETE__"
set_toml_key "${HYST_LEGACY}" "policy" "byte_hysteresis_min_bytes" "__DELETE__"
cp "${HYST_LEGACY}" "${FIX}/verifiers/perf_ratchet.toml"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "policy" "byte_hysteresis_pct" "1.5"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "policy" "byte_hysteresis_min_bytes" "1024"
expect_pass "legacy base allows adding calibrated byte hysteresis (1.5% / 1024B)" \
  --root "${FIX}" --base "${HYST_LEGACY}"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "policy" "byte_hysteresis_pct" "1.6"
expect_fail_contains "legacy base rejects byte_hysteresis_pct above calibrated cap" \
  "exceeds calibrated cap \`1.5\`" --root "${FIX}" --base "${HYST_LEGACY}"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "policy" "byte_hysteresis_pct" "1.5"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "policy" "byte_hysteresis_min_bytes" "1025"
expect_fail_contains "legacy base rejects byte_hysteresis_min_bytes above calibrated cap" \
  "exceeds calibrated cap \`1024\`" --root "${FIX}" --base "${HYST_LEGACY}"
# Within (cap, hard] warns with [perf-byte-hysteresis] and exits 0 (min_bytes floor).
set_toml_key "${HYST_BASE}" "policy" "byte_hysteresis_pct" "1.5"
set_toml_key "${HYST_BASE}" "policy" "byte_hysteresis_min_bytes" "1024"
cp "${HYST_BASE}" "${FIX}/verifiers/perf_ratchet.toml"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "metrics" "workspace_js_gz_bytes" "$((H_WS - 400))"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "plugin_entry_gz_bytes" "demo" "$((H_DEMO - 400))"
run_ratchet --root "${FIX}" --base "${HYST_BASE}"
if [[ "${LAST_RC}" -eq 0 && "${LAST_OUT}" == *"[perf-byte-hysteresis]"* && "${LAST_OUT}" == *"metrics.workspace_js_gz_bytes"* && "${LAST_OUT}" == *"plugin \`demo\`"* ]]; then
  pass "byte drift within (cap, hard] passes with [perf-byte-hysteresis] warnings"
else
  fail "expected hysteresis warning pass (rc=${LAST_RC})" "${LAST_OUT}"
fi
# Exceeding hard ceiling (genuine bloat) still fails closed with perf-byte-ratchet.
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "metrics" "workspace_js_gz_bytes" "$((H_WS - 1300))"
expect_fail_contains "byte bloat above hard ceiling fails closed (workspace_js)" \
  "exceeds hard ceiling" --root "${FIX}" --base "${HYST_BASE}"
# Percentage branch (min_bytes=0, pct=20): ~+10% warns, ~+40% fails closed.
cp "${HYST_BASE}" "${FIX}/verifiers/perf_ratchet.toml"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "policy" "byte_hysteresis_pct" "20"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "policy" "byte_hysteresis_min_bytes" "0"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "metrics" "workspace_js_gz_bytes" "$((H_WS * 90 / 100))"
run_ratchet --root "${FIX}" --base "${FIX}/verifiers/perf_ratchet.toml"
if [[ "${LAST_RC}" -eq 0 && "${LAST_OUT}" == *"[perf-byte-hysteresis]"* ]]; then
  pass "percentage hysteresis warns and passes within pct ceiling"
else
  fail "expected percentage hysteresis pass (rc=${LAST_RC})" "${LAST_OUT}"
fi
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "metrics" "workspace_js_gz_bytes" "$((H_WS * 70 / 100))"
expect_fail_contains "percentage hysteresis fails closed above pct ceiling" \
  "exceeds hard ceiling" --root "${FIX}" --base "${FIX}/verifiers/perf_ratchet.toml"
# Hard-0 ceiling stays 0 even with byte_hysteresis_min_bytes=1024.
cp "${HYST_BASE}" "${FIX}/verifiers/perf_ratchet.toml"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "plugin_entry_gz_bytes" "demo" "0"
expect_fail_contains "hard-0 byte ceiling gets zero hysteresis" \
  "exceeds ceiling 0B gz" --root "${FIX}" --base "${HYST_BASE}"
# Sub-target plugin hysteresis is clamped to targets.plugin_entry_gz_bytes.
cp "${HYST_BASE}" "${FIX}/verifiers/perf_ratchet.toml"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "plugin_entry_gz_bytes" "demo" "$((H_DEMO - 400))"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "targets" "plugin_entry_gz_bytes" "$((H_DEMO - 200))"
expect_fail_contains "sub-target plugin hysteresis clamps to targets.plugin_entry_gz_bytes" \
  "exceeds hard ceiling $((H_DEMO - 200))B gz" --root "${FIX}" --base "${FIX}/verifiers/perf_ratchet.toml"
# Unlisted new plugin gets strict 0 hysteresis above targets.plugin_entry_gz_bytes.
cp "${HYST_BASE}" "${FIX}/verifiers/perf_ratchet.toml"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "plugin_entry_gz_bytes" "demo" "__DELETE__"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "targets" "plugin_entry_gz_bytes" "$((H_DEMO - 200))"
expect_fail_contains "unlisted plugin gets zero hysteresis above target" \
  "exceeds ceiling $((H_DEMO - 200))B gz" --root "${FIX}" --base "${FIX}/verifiers/perf_ratchet.toml"
# Lazy chunk gets strict 0 hysteresis above targets.plugin_lazy_chunk_gz_bytes.
cp "${FIX}/plugins/demo/ui/dist/index.js" "${FIX}/plugins/demo/ui/dist/lazy.js"
cp "${HYST_BASE}" "${FIX}/verifiers/perf_ratchet.toml"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "metrics" "workspace_js_gz_bytes" "$((H_WS + H_DEMO + 512))"
set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "targets" "plugin_lazy_chunk_gz_bytes" "$((H_DEMO - 200))"
expect_fail_contains "lazy chunk gets zero hysteresis above target" \
  "lazy chunk is" --root "${FIX}" --base "${FIX}/verifiers/perf_ratchet.toml"
rm -f "${FIX}/plugins/demo/ui/dist/lazy.js"
# Deterministic modulepreload count keeps strict 0 hysteresis.
if [[ "${H_PRE}" -ge 1 ]]; then
  cp "${HYST_BASE}" "${FIX}/verifiers/perf_ratchet.toml"
  set_toml_key "${FIX}/verifiers/perf_ratchet.toml" "metrics" "cold_root_modulepreload_count" "$((H_PRE - 1))"
  expect_fail_contains "cold_root_modulepreload_count keeps strict 0 hysteresis" \
    "exceeds ceiling $((H_PRE - 1))" --root "${FIX}" --base "${HYST_BASE}"
else
  fail "expected fixture cold_root_modulepreload_count >= 1" "got ${H_PRE}"
fi
cp "${DEMO_ORIG}" "${FIX}/plugins/demo/ui/dist/index.js"
rm -f "${HYST_BASE}" "${HYST_LEGACY}" "${DEMO_ORIG}"
cp "${BASE}" "${FIX}/verifiers/perf_ratchet.toml"

# Final GREEN check + zero leftover temp files created by perf_ratchet.sh.
expect_pass "fixture returns to GREEN after removing all injected violations" \
  --root "${FIX}" --base "${BASE}"

leftovers="$(ls -A "${SCRATCH_TMP}")"
if [[ -z "${leftovers}" ]]; then
  pass "perf_ratchet.sh left zero temp files in TMPDIR"
else
  fail "perf_ratchet.sh left temp files in TMPDIR" "${leftovers}"
fi

if [[ "${FAIL_COUNT}" -ne 0 ]]; then
  echo "=== [test_perf_ratchet] FAILED (${PASS_COUNT} passed, ${FAIL_COUNT} failed) ===" >&2
  exit 1
fi
echo "=== [test_perf_ratchet] ALL ${PASS_COUNT} ASSERTIONS PASSED ==="
