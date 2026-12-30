#!/usr/bin/env bash
# Hermetic deterministic RED->GREEN regression tests for tools/verify/perf_ratchet.sh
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

pad_debug_zlib_baseline() {
  local toml="$1"
  # Standard zlib sets gzip XFL=2 for compresslevel=9 (0-byte margin, exact 0% slack).
  # Debug zlib builds that ignore/vary compresslevel across processes (XFL!=2) get a
  # small fixture byte margin so non-byte assertions stay deterministic; the byte-cap
  # breach test exceeds it by >1 KiB and monotonic +1B raise checks stay exact.
  "${PYTHON_BIN}" - "${toml}" <<'PY'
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

make_fixture() {
  local dir="$1"
  rm -rf "${dir}"
  mkdir -p \
    "${dir}/tools/verify" \
    "${dir}/clients/web/core/dist" \
    "${dir}/clients/web/components" \
    "${dir}/clients/web/theme" \
    "${dir}/clients/web/src" \
    "${dir}/packages/workbench/ui/dist" \
    "${dir}/packages/demo/ui/dist"

  printf 'schema_version = 1\n' > "${dir}/tools/verify/arch_ratchet.toml"
  printf '[package]\nname = "impromptu-ui"\n' > "${dir}/clients/web/Cargo.toml"
  printf 'export const core = 1;\n' > "${dir}/clients/web/core/dist/index.js"
  printf 'export const core = 1;\n' > "${dir}/clients/web/core/index.ts"
  cat > "${dir}/clients/web/components/feed.css" <<'CSS'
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

  cat > "${dir}/clients/web/src/api.rs" <<'RS'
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

  cat > "${dir}/packages/workbench/plugin.toml" <<'TOML'
[plugin]
name = "workbench"
enabled = true

[ui]
shell = true
entry = "ui/dist/index.js"
TOML
  printf 'import { core } from "@imp/core/index.js";\nexport function boot() { return core; }\n' \
    > "${dir}/packages/workbench/ui/dist/boot.js"
  printf 'export function mount() { return 1; }\n' \
    > "${dir}/packages/workbench/ui/dist/index.js"
  cat > "${dir}/packages/workbench/ui/shell.ts" <<'TS'
import type { SettingsOpts } from './settings';
export async function openSettings(opts?: SettingsOpts) {
  return opts ? import('./settings') : null;
}
TS

  cat > "${dir}/packages/demo/plugin.toml" <<'TOML'
[plugin]
name = "demo"
enabled = true

[ui]
entry = "ui/dist/index.js"
TOML
  printf 'export const demo = "hello-world-baseline";\n' \
    > "${dir}/packages/demo/ui/dist/index.js"
  cat > "${dir}/packages/demo/ui/index.ts" <<'TS'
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
  cat > "${dir}/packages/demo/ui/index.test.ts" <<'TS'
// Test files are excluded from production anti-pattern bans.
export const bad = Edges({ src: null, dst: null });
setInterval(() => fetch('/api/x'), 500);
TS

  TMPDIR="${SCRATCH_TMP}" bash "${RATCHET_SH}" --root "${dir}" --print-baseline \
    > "${dir}/tools/verify/perf_ratchet.toml"
  pad_debug_zlib_baseline "${dir}/tools/verify/perf_ratchet.toml"
}

echo "=== [test_perf_ratchet] Running deterministic RED->GREEN tests ==="

SCRATCH_TMP="${TMP_ROOT}/scratch_tmp"
mkdir -p "${SCRATCH_TMP}"

# 0. Validate checked-in tools/verify/perf_ratchet.toml structure & OD-6 (A) policy constants.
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
assert "new_plugin_allowance_gz_bytes" not in d["policy"]
assert d["policy"]["max_store_query_limit"] == 200
assert d["targets"]["cold_root_js_gz_bytes"] == 225280
assert d["targets"]["cold_root_css_gz_bytes"] == 40960
assert d["targets"]["cold_root_modulepreload_count"] == 6
assert d["targets"]["plugin_entry_gz_bytes"] == 61440
assert d["targets"]["plugin_lazy_chunk_gz_bytes"] == 81920
assert len(d["max_legacy_violations"]) == 9
assert all(isinstance(v, int) and v >= 0 for v in d["max_legacy_violations"].values())
assert set(d["metrics"]) == {
    "cold_root_js_gz_bytes",
    "cold_root_css_gz_bytes",
    "cold_root_modulepreload_count",
}
assert all(isinstance(v, int) and v >= 0 for v in d["metrics"].values())
assert all(isinstance(v, int) and v >= 0 for v in d["plugin_entry_gz_bytes"].values())
PY
  then
    pass "checked-in tools/verify/perf_ratchet.toml matches OD-6 (A) schema & targets"
  else
    fail "checked-in tools/verify/perf_ratchet.toml failed schema assertion"
  fi
fi

# 1. Clean baseline GREEN + --json + zero violations + --from-doctor minimal fixture.
FIX="${TMP_ROOT}/fix"
make_fixture "${FIX}"
BASE="${TMP_ROOT}/base.toml"
cp "${FIX}/tools/verify/perf_ratchet.toml" "${BASE}"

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
mkdir -p "${MIN_FIX}/tools/verify"
printf 'schema_version = 1\n' > "${MIN_FIX}/tools/verify/arch_ratchet.toml"
expect_pass "--from-doctor skips minimal non-UI fixture (no clients/web/Cargo.toml)" \
  --root "${MIN_FIX}" --from-doctor

rm -f "${FIX}/tools/verify/perf_ratchet.toml"
expect_fail_contains "--from-doctor fails closed when perf_ratchet.toml deleted from full UI repo" \
  "required write-protected performance ratchet" --root "${FIX}" --from-doctor
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"

# Schema rejection (non-finite / negative / retired keys in active TOML).
if "${PYTHON_BIN}" - "${BASE}" <<'PY'
from pathlib import Path
import sys, tomllib
d = tomllib.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
assert "workspace_js_gz_bytes" not in d["metrics"]
assert "new_plugin_allowance_gz_bytes" not in d["policy"]
PY
then
  pass "--print-baseline omits retired workspace_js_gz_bytes and new_plugin_allowance_gz_bytes keys"
else
  fail "--print-baseline emitted a retired key"
fi

set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "metrics" "cold_root_js_gz_bytes" "nan"
expect_fail_contains "schema rejects non-finite nan ceiling" \
  "perf-ratchet-schema" --root "${FIX}" --base "${BASE}"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"

set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "metrics" "workspace_js_gz_bytes" "999999"
expect_fail_contains "active TOML rejects retired metrics.workspace_js_gz_bytes" \
  "perf-ratchet-schema" --root "${FIX}" --base "${BASE}"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"

set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "policy" "new_plugin_allowance_gz_bytes" "35840"
expect_fail_contains "active TOML rejects retired policy.new_plugin_allowance_gz_bytes" \
  "perf-ratchet-schema" --root "${FIX}" --base "${BASE}"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"

# Legacy base TOML compatibility (closed RETIRED_KEYS): pre-retirement base passes
# without waiver while raising or removing any other key still fails closed.
LEGACY_RETIRED_BASE="${TMP_ROOT}/legacy_retired_base.toml"
cp "${BASE}" "${LEGACY_RETIRED_BASE}"
set_toml_key "${LEGACY_RETIRED_BASE}" "metrics" "workspace_js_gz_bytes" "1693217"
set_toml_key "${LEGACY_RETIRED_BASE}" "policy" "new_plugin_allowance_gz_bytes" "35840"
expect_pass "legacy base with retired keys passes without waiver" \
  --root "${FIX}" --base "${LEGACY_RETIRED_BASE}"

read -r LEG_COLD < <("${PYTHON_BIN}" - "${BASE}" <<'PY'
from pathlib import Path
import sys, tomllib
print(tomllib.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))["metrics"]["cold_root_js_gz_bytes"])
PY
)
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "metrics" "cold_root_js_gz_bytes" "$((LEG_COLD + 1))"
expect_fail_contains "legacy base still blocks +1B raise on cold_root_js_gz_bytes" \
  "perf-ratchet-protected" --root "${FIX}" --base "${LEGACY_RETIRED_BASE}"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"

set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "metrics" "cold_root_css_gz_bytes" "__DELETE__"
expect_fail_contains "legacy base still blocks removing cold_root_css_gz_bytes" \
  "perf-ratchet-schema" --root "${FIX}" --base "${LEGACY_RETIRED_BASE}"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"

set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "policy" "byte_hysteresis_pct" "__DELETE__"
expect_fail_contains "legacy base still blocks removing policy.byte_hysteresis_pct" \
  "removed ceiling \`policy.byte_hysteresis_pct\`" --root "${FIX}" --base "${LEGACY_RETIRED_BASE}"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"

set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "policy" "max_store_query_limit" "__DELETE__"
expect_fail_contains "legacy base still blocks removing policy.max_store_query_limit" \
  "perf-ratchet-schema" --root "${FIX}" --base "${LEGACY_RETIRED_BASE}"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"

LEGACY_NAN_BASE="${TMP_ROOT}/legacy_nan_base.toml"
cp "${LEGACY_RETIRED_BASE}" "${LEGACY_NAN_BASE}"
set_toml_key "${LEGACY_NAN_BASE}" "metrics" "workspace_js_gz_bytes" "nan"
expect_fail_contains "legacy base with nan retired metric still fails closed" \
  "must be a non-negative number" --root "${FIX}" --base "${LEGACY_NAN_BASE}"
rm -f "${LEGACY_RETIRED_BASE}" "${LEGACY_NAN_BASE}"

# 2. Write-guard: raise vs tighten vs waiver (OD-6 (A)).
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "metrics" "cold_root_js_gz_bytes" "999999"
expect_fail_contains "raising metrics ceiling without waiver fails with file:line" \
  "tools/verify/perf_ratchet.toml:" --root "${FIX}" --base "${BASE}"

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
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "max_legacy_violations" "unbounded_store_reads" "1"
expect_fail_contains "raising max_legacy_violations without waiver fails" \
  "raised \`max_legacy_violations.unbounded_store_reads\`" --root "${FIX}" --base "${BASE}"

cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "allowlists" "no_store_json_routes" '["/api/nonce"]'
expect_fail_contains "expanding no_store_json_routes allowlist without waiver fails" \
  "added \`/api/nonce\`" --root "${FIX}" --base "${BASE}"

# Removing a plugin entry ceiling while plugin still ships JS fails.
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "plugin_entry_gz_bytes" "demo" "__DELETE__"
expect_fail_contains "removing plugin_entry_gz_bytes for active plugin fails" \
  "removed \`plugin_entry_gz_bytes.demo\`" --root "${FIX}" --base "${BASE}"

# Tightening ceilings & shrinking allowlist pass with ZERO waiver.
HIGH_BASE="${TMP_ROOT}/high_base.toml"
cp "${BASE}" "${HIGH_BASE}"
set_toml_key "${HIGH_BASE}" "metrics" "cold_root_js_gz_bytes" "50000"
set_toml_key "${HIGH_BASE}" "plugin_entry_gz_bytes" "demo" "5000"
set_toml_key "${HIGH_BASE}" "max_legacy_violations" "unbounded_store_reads" "4"
set_toml_key "${HIGH_BASE}" "allowlists" "no_store_json_routes" '["/api/nonce"]'
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
expect_pass "monotonic tightening of bytes, counts, and allowlist passes without waiver" \
  --root "${FIX}" --base "${HIGH_BASE}"

# IMP_CHANGED_FILES without VCS or base fails closed.
rc=0
out="$(env -u IMPROMPTU_PERF_RATCHET_CHANGE -u IMPROMPTU_PERF_RATCHET_REASON -u IMP_PERF_RATCHET_BASE \
  IMP_CHANGED_FILES="tools/verify/perf_ratchet.toml" \
  TMPDIR="${SCRATCH_TMP}" bash "${RATCHET_SH}" --root "${FIX}" 2>&1)" || rc=$?
if [[ "${rc}" -ne 0 && "${out}" == *"IMP_CHANGED_FILES"* ]]; then
  pass "IMP_CHANGED_FILES without VCS/base fails closed"
else
  fail "expected IMP_CHANGED_FILES without base to fail (rc=${rc})" "${out}"
fi

# New plugins & multi-chunk lazy growth > 35 KiB pass with 0 [metrics] edits and
# 0 warnings/waivers when <= 60 KiB entry / <= 80 KiB per-chunk and 0 B on cold /,
# while informational workspace_js_gz_bytes telemetry increases and hard gates stay strict.
run_ratchet --root "${FIX}" --base "${BASE}" --json
BASE_INFO_JSON="${TMP_ROOT}/base_info.json"
printf '%s\n' "${LAST_OUT}" > "${BASE_INFO_JSON}"
BASE_WS_INFO="$("${PYTHON_BIN}" - "${BASE_INFO_JSON}" <<'PY'
import json, sys
from pathlib import Path
print(json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))["metrics"]["workspace_js_gz_bytes"])
PY
)"
rm -f "${BASE_INFO_JSON}"
read -r BASE_COLD < <("${PYTHON_BIN}" - "${BASE}" <<'PY'
from pathlib import Path
import sys, tomllib
m = tomllib.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))["metrics"]
print(m["cold_root_js_gz_bytes"])
PY
)
mkdir -p "${FIX}/packages/extra/ui/dist"
printf '[plugin]\nname = "extra"\nenabled = false\n[ui]\nentry = "ui/dist/index.js"\n' \
  > "${FIX}/packages/extra/plugin.toml"
"${PYTHON_BIN}" - "${FIX}/packages/extra/ui/dist" <<'PY'
import hashlib, sys
from pathlib import Path
d = Path(sys.argv[1])
def mk_blob(prefix: str, blocks: int) -> str:
    body = "".join(hashlib.sha256(f"{prefix}-{i}".encode()).hexdigest() for i in range(blocks))
    return f'export const payload = "{body}";\n'
# ~40 KiB gz entry (> 35 KiB old allowance, <= 60 KiB target) + two ~25 KiB gz lazy chunks
# (each <= 80 KiB target, totaling > 35 KiB).
(d / "index.js").write_text(mk_blob("entry40k", 1180), encoding="utf-8")
(d / "lazy_a.js").write_text(mk_blob("lazya25k", 740), encoding="utf-8")
(d / "lazy_b.js").write_text(mk_blob("lazyb25k", 740), encoding="utf-8")
PY
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
run_ratchet --root "${FIX}" --base "${BASE}" --json
EXTRA_JSON="${TMP_ROOT}/extra.json"
printf '%s\n' "${LAST_OUT}" > "${EXTRA_JSON}"
if [[ "${LAST_RC}" -eq 0 ]] && "${PYTHON_BIN}" - "${EXTRA_JSON}" "${BASE_WS_INFO}" <<'PY'
import json, sys
from pathlib import Path
d = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
base_ws = int(sys.argv[2])
assert d["ok"] is True
assert d["warnings"] == []
assert not any("workspace_js_gz_bytes" in tc for tc in d["tighten_candidates"])
assert 35840 < d["plugin_entry_gz_bytes"]["extra"] <= 61440, d["plugin_entry_gz_bytes"]["extra"]
assert 20000 < d["plugin_lazy_chunk_gz_bytes"]["extra"] <= 81920, d["plugin_lazy_chunk_gz_bytes"]["extra"]
assert d["metrics"]["workspace_js_gz_bytes"] - base_ws > 75000, (d["metrics"]["workspace_js_gz_bytes"], base_ws)
PY
then
  pass "new disabled plugin (>35 KiB entry + multi-chunk lazy >35 KiB, 0B cold /) passes with 0 [metrics] edits and updates info telemetry"
else
  fail "new plugin >35 KiB / multi-chunk lazy growth check failed (rc=${LAST_RC})" "${LAST_OUT}"
fi
run_ratchet --root "${FIX}" --base "${BASE}" --verbose
if [[ "${LAST_RC}" -eq 0 && "${LAST_OUT}" == *"workspace_js="*"B gz (info)"* ]]; then
  pass "--verbose labels workspace_js_gz_bytes as (info)"
else
  fail "expected --verbose to label workspace_js as (info) (rc=${LAST_RC})" "${LAST_OUT}"
fi
# Remaining hard gates still fail closed with strict 0 hysteresis.
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "metrics" "cold_root_js_gz_bytes" "$((BASE_COLD + 1))"
expect_fail_contains "new plugin raising cold_root_js_gz_bytes by 1B fails" \
  "raised \`metrics.cold_root_js_gz_bytes\`" --root "${FIX}" --base "${BASE}"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "plugin_entry_gz_bytes" "extra" "61441"
expect_fail_contains "newly listed plugin_entry_gz_bytes above 60 KiB target fails" \
  "exceeds target \`61440\`" --root "${FIX}" --base "${BASE}"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "policy" "byte_hysteresis_pct" "1.5"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "policy" "byte_hysteresis_min_bytes" "1024"
"${PYTHON_BIN}" - "${FIX}/packages/extra/ui/dist/index.js" <<'PY'
import hashlib, sys
from pathlib import Path
body = "".join(hashlib.sha256(f"entry65k-{i}".encode()).hexdigest() for i in range(1950))
Path(sys.argv[1]).write_text(f'export const payload = "{body}";\n', encoding="utf-8")
PY
expect_fail_contains "unlisted new plugin exceeding 60 KiB entry target fails with strict 0 hysteresis" \
  "exceeds ceiling 61440B gz" --root "${FIX}" --base "${FIX}/tools/verify/perf_ratchet.toml"
"${PYTHON_BIN}" - "${FIX}/packages/extra/ui/dist" <<'PY'
import hashlib, sys
from pathlib import Path
d = Path(sys.argv[1])
(d / "index.js").write_text('export const extra = 42;\n', encoding="utf-8")
body = "".join(hashlib.sha256(f"lazy85k-{i}".encode()).hexdigest() for i in range(2550))
(d / "lazy_big.js").write_text(f'export const big = "{body}";\n', encoding="utf-8")
PY
expect_fail_contains "disabled plugin lazy chunk exceeding 80 KiB target fails with strict 0 hysteresis" \
  "exceeds ceiling 81920B gz" --root "${FIX}" --base "${FIX}/tools/verify/perf_ratchet.toml"
rm -rf "${FIX}/packages/extra" "${EXTRA_JSON}"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"

# Git-backed VCS write-guard (raise fails, tighten passes, delete fails).
if command -v git >/dev/null 2>&1; then
  GFIX="${TMP_ROOT}/gfix"
  make_fixture "${GFIX}"
  set_toml_key "${GFIX}/tools/verify/perf_ratchet.toml" "max_legacy_violations" "unbounded_store_reads" "2"
  git -C "${GFIX}" init -q
  git -C "${GFIX}" -c user.name=t -c user.email=t@example.com add -A
  git -C "${GFIX}" -c user.name=t -c user.email=t@example.com commit -q -m "base"
  set_toml_key "${GFIX}/tools/verify/perf_ratchet.toml" "max_legacy_violations" "unbounded_store_reads" "3"
  expect_fail_contains "git VCS guard blocks raising ceiling without waiver" \
    "raised \`max_legacy_violations.unbounded_store_reads\`" --root "${GFIX}"
  set_toml_key "${GFIX}/tools/verify/perf_ratchet.toml" "max_legacy_violations" "unbounded_store_reads" "0"
  expect_pass "git VCS guard allows tightening ceiling without waiver" --root "${GFIX}"
  set_toml_key "${GFIX}/tools/verify/perf_ratchet.toml" "max_legacy_violations" "unbounded_store_reads" "4"
  git -C "${GFIX}" -c user.name=t -c user.email=t@example.com commit -q -am "committed raise"
  rc=0
  out="$(env -u IMPROMPTU_PERF_RATCHET_CHANGE -u IMPROMPTU_PERF_RATCHET_REASON -u IMP_PERF_RATCHET_BASE \
    IMP_CHANGED_FILES="tools/verify/perf_ratchet.toml" \
    TMPDIR="${SCRATCH_TMP}" bash "${RATCHET_SH}" --root "${GFIX}" 2>&1)" || rc=$?
  if [[ "${rc}" -ne 0 && "${out}" == *"IMP_CHANGED_FILES"* ]]; then
    pass "git VCS guard fails closed on IMP_CHANGED_FILES when HEAD is unchanged"
  else
    fail "expected git IMP_CHANGED_FILES with unchanged HEAD to fail (rc=${rc})" "${out}"
  fi
  rm -f "${GFIX}/tools/verify/perf_ratchet.toml" "${GFIX}/clients/web/Cargo.toml"
  expect_fail_contains "git VCS guard blocks deleting perf_ratchet.toml even under --from-doctor" \
    "required write-protected performance ratchet" --root "${GFIX}" --from-doctor
fi

# 2b. Corrupt plugin.toml / asset_manifest.json fail closed (no silent fallback).
cp "${FIX}/packages/demo/plugin.toml" "${TMP_ROOT}/demo_plugin.toml.bak"
printf '[plugin\nbroken = \n' > "${FIX}/packages/demo/plugin.toml"
expect_fail_contains "corrupt plugin.toml fails closed with perf-ratchet-schema" \
  "packages/demo/plugin.toml:1" --root "${FIX}" --base "${BASE}"
printf 'plugin = "not-a-table"\n' > "${FIX}/packages/demo/plugin.toml"
expect_fail_contains "non-table [plugin] in plugin.toml fails closed" \
  "packages/demo/plugin.toml:1" --root "${FIX}" --base "${BASE}"
cp "${TMP_ROOT}/demo_plugin.toml.bak" "${FIX}/packages/demo/plugin.toml"
mkdir -p "${FIX}/clients/web/dist"
printf '{invalid json' > "${FIX}/clients/web/dist/asset_manifest.json"
expect_fail_contains "corrupt clients/web/dist/asset_manifest.json fails closed" \
  "clients/web/dist/asset_manifest.json:1" --root "${FIX}" --base "${BASE}"
rm -f "${FIX}/clients/web/dist/asset_manifest.json"

# 3. Byte & modulepreload ratchets (RED -> GREEN).
"${PYTHON_BIN}" - "${FIX}/packages/demo/ui/dist/index.js" <<'PY'
from pathlib import Path
import sys
p = Path(sys.argv[1])
p.write_text("export const demo = [" + ",".join(f"\"tok_{i:04x}_{i*31%997}\"" for i in range(400)) + "];\n")
PY
expect_fail_contains "exceeding plugin entry byte cap fails with actionable path" \
  "packages/demo/ui/dist:1" --root "${FIX}" --base "${BASE}"
printf 'export const demo = "hello-world-baseline";\n' > "${FIX}/packages/demo/ui/dist/index.js"

printf 'export const helper = 2;\n' > "${FIX}/packages/workbench/ui/dist/helper.js"
printf 'import { core } from "@imp/core/index.js";\nimport { helper } from "./helper.js";\nexport function boot() { return core + helper; }\n' \
  > "${FIX}/packages/workbench/ui/dist/boot.js"
expect_fail_contains "exceeding cold_root_modulepreload_count fails" \
  "metrics.cold_root_modulepreload_count" --root "${FIX}" --base "${BASE}"
rm -f "${FIX}/packages/workbench/ui/dist/helper.js"
printf 'import { core } from "@imp/core/index.js";\nexport function boot() { return core; }\n' \
  > "${FIX}/packages/workbench/ui/dist/boot.js"

# Lazy chunk cap (tighten target to 10B and add a non-entry chunk).
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "targets" "plugin_lazy_chunk_gz_bytes" "10"
printf 'export const lazyChunk = "abcdefghijklmnopqrstuvwxyz0123456789";\n' \
  > "${FIX}/packages/demo/ui/dist/lazy.js"
expect_fail_contains "exceeding plugin lazy chunk cap fails with chunk file:line" \
  "packages/demo/ui/dist/lazy.js:1" --root "${FIX}" --base "${BASE}"
rm -f "${FIX}/packages/demo/ui/dist/lazy.js"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"

# 4. All 9 §6.1 structural anti-pattern bans (RED with exact file:line -> GREEN).
# Ban #1: static import of lazy module in shell.ts (including hard-0 lock on settings/feedback even when legacy cap > 0).
printf "import { open } from './settings';\nexport { open };\n" > "${FIX}/packages/workbench/ui/shell.ts"
expect_fail_contains "ban #1: static import of ./settings in shell.ts fails with file:line" \
  "packages/workbench/ui/shell.ts:1" --root "${FIX}" --base "${BASE}"
HARD0_BASE="${TMP_ROOT}/hard0_base.toml"
cp "${BASE}" "${HARD0_BASE}"
set_toml_key "${HARD0_BASE}" "max_legacy_violations" "static_lazy_imports" "3"
set_toml_key "${HARD0_BASE}" "max_legacy_violations" "unbounded_store_reads" "12"
cp "${HARD0_BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
expect_fail_contains "ban #1b: hard-0 lock rejects static ./settings import even when static_lazy_imports=3" \
  "hard-0 lock" --root "${FIX}" --base "${HARD0_BASE}"
printf "import { fb } from './feedback.js';\nexport { fb };\n" > "${FIX}/packages/workbench/ui/shell.ts"
expect_fail_contains "ban #1c: hard-0 lock rejects static ./feedback.js import even when static_lazy_imports=3" \
  "hard-0 lock" --root "${FIX}" --base "${HARD0_BASE}"
printf "import { ob } from './omnibox';\nexport { ob };\n" > "${FIX}/packages/workbench/ui/shell.ts"
expect_pass "ban #1d: legacy ./omnibox import still respects static_lazy_imports=3 ceiling" \
  --root "${FIX}" --base "${HARD0_BASE}"
printf "export const open = () => import('./settings');\n" > "${FIX}/packages/workbench/ui/shell.ts"
printf "export const dump = { Edges: { src: null, dst: null, kind: null } };\n" > "${FIX}/packages/demo/ui/probe.ts"
expect_fail_contains "ban #2-hard0: full-store Edges dump fails even when unbounded_store_reads=12" \
  "hard-0 lock: full-store" --root "${FIX}" --base "${HARD0_BASE}"
rm -f "${FIX}/packages/demo/ui/probe.ts"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"

# Ban #2: Edges({src:null,dst:null}), unbounded state.query, REACTION_QUERY_LIMIT > 200.
printf "export const x = Edges({ src: null, dst: null });\n" > "${FIX}/packages/demo/ui/probe.ts"
expect_fail_contains "ban #2a: Edges({src:null,dst:null}) fails with file:line" \
  "packages/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
printf "export const f = (state: any) => state.query({ kind: 'nodes' });\n" > "${FIX}/packages/demo/ui/probe.ts"
expect_fail_contains "ban #2b: state.query without limit fails with file:line" \
  "packages/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
printf "export const f = (state: any) => state.query({ kind: 'table', limit: 201 });\n" > "${FIX}/packages/demo/ui/probe.ts"
expect_fail_contains "ban #2c: state.query with limit 201 fails with file:line" \
  "packages/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
printf "export const REACTION_QUERY_LIMIT = 500;\n" > "${FIX}/packages/demo/ui/probe.ts"
expect_fail_contains "ban #2d: REACTION_QUERY_LIMIT > 200 fails with file:line" \
  "packages/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
printf "const LIMIT = 100 * 10;\nexport const f = (state: any) => state.query({ kind: 'nodes', limit: LIMIT });\n" \
  > "${FIX}/packages/demo/ui/probe.ts"
expect_fail_contains "ban #2e: arithmetic const LIMIT = 100 * 10 is not treated as 100" \
  "packages/demo/ui/probe.ts:2" --root "${FIX}" --base "${BASE}"
printf "export const f = (state: any, a: number, b: number) => state.query({ kind: 'nodes', limit: Math.min(Math.max(a, 10, b), 5000) });\n" \
  > "${FIX}/packages/demo/ui/probe.ts"
expect_fail_contains "ban #2f: nested Math.min(Math.max(a, 10, b), 5000) fails" \
  "packages/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
cat > "${FIX}/packages/demo/ui/probe.ts" <<'TS'
export function q(state: any) {
  const spec = { kind: 'nodes' as const, limit: 50 };
  const open = (s: AbortSignal): ReadonlySignal<any> => state.query(spec, { signal: s });
  return open;
}
TS
expect_pass "ban #2g: nested generic-return arrow resolves outer bounded const spec" \
  --root "${FIX}" --base "${BASE}"

# Ban #3: raw sync.lastSeq & raw setInterval fetch (direct + 1-hop) in plugin UI.
printf "export const f = (sync: any) => sync.value.lastSeq;\n" > "${FIX}/packages/demo/ui/probe.ts"
expect_fail_contains "ban #3a: raw sync.value.lastSeq in plugin UI fails with file:line" \
  "packages/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
printf "export const t = setInterval(() => fetch('/api/poll'), 1000);\n" > "${FIX}/packages/demo/ui/probe.ts"
expect_fail_contains "ban #3b: raw setInterval fetch in plugin UI fails with file:line" \
  "packages/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
printf "function poll() { return fetch('/api/poll'); }\nexport const t = setInterval(() => poll(), 1000);\n" \
  > "${FIX}/packages/demo/ui/probe.ts"
expect_fail_contains "ban #3c: 1-hop setInterval fetch helper fails with file:line" \
  "packages/demo/ui/probe.ts:2" --root "${FIX}" --base "${BASE}"
printf "const poll = async (): Promise<void> => { await fetch('/api/poll'); };\nexport const t = setInterval(poll, 1000);\n" \
  > "${FIX}/packages/demo/ui/probe.ts"
expect_fail_contains "ban #3d: Promise<void> arrow + bare setInterval(poll, 1000) fails" \
  "packages/demo/ui/probe.ts:2" --root "${FIX}" --base "${BASE}"

# Ban #4: registerWorkbenchPlugin / nav-badge init calling fetch/client.get/state.query.
printf "export const initNavBadge = async (client: any): Promise<void> => {\n  await client.get('/api/badge');\n};\n" \
  > "${FIX}/packages/demo/ui/probe.ts"
expect_fail_contains "ban #4: Promise<void> arrow nav-badge initializer calling client.get fails with file:line" \
  "packages/demo/ui/probe.ts:2" --root "${FIX}" --base "${BASE}"

# Ban #5: unthumbnailed /api/blobs/ <img> and unsized <img>.
printf 'export const h = (id: string) => `<img src="/api/blobs/${id}" width="64" height="64" />`;\n' \
  > "${FIX}/packages/demo/ui/probe.ts"
expect_fail_contains "ban #5a: unthumbnailed /api/blobs/ <img> fails with file:line" \
  "packages/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"
printf 'export const h = () => `<img src="/static/pic.png" style="max-width:100%%;max-height:100%%" />`;\n' \
  > "${FIX}/packages/demo/ui/probe.ts"
expect_fail_contains "ban #5b: <img> with only max-width/max-height fails as unsized" \
  "packages/demo/ui/probe.ts:1" --root "${FIX}" --base "${BASE}"

# Ban #6: missing contain: layout style on repeated row class.
rm -f "${FIX}/packages/demo/ui/probe.ts"
printf ".swarm-msg { display: block; }\n" > "${FIX}/packages/demo/ui/probe.css"
expect_fail_contains "ban #6: .swarm-msg missing contain: layout style fails with file:line" \
  "packages/demo/ui/probe.css:1" --root "${FIX}" --base "${BASE}"

# Ban #7: unbounded infinite animation & layout-triggering transition.
printf ".pulse { animation: p 1s infinite; }\n" > "${FIX}/packages/demo/ui/probe.css"
expect_fail_contains "ban #7a: unbounded infinite animation fails with file:line" \
  "packages/demo/ui/probe.css:1" --root "${FIX}" --base "${BASE}"
printf ".drawer { transition: width 0.2s ease; }\n" > "${FIX}/packages/demo/ui/probe.css"
expect_fail_contains "ban #7b: layout-triggering transition: width fails with file:line" \
  "packages/demo/ui/probe.css:1" --root "${FIX}" --base "${BASE}"
printf ".drawer { transition: margin-inline 0.2s ease; }\n" > "${FIX}/packages/demo/ui/probe.css"
expect_fail_contains "ban #7c: layout-triggering transition: margin-inline fails" \
  "packages/demo/ui/probe.css:1" --root "${FIX}" --base "${BASE}"
printf ".card { transition: border-left-color 150ms ease, opacity var(--dur-left); }\n" \
  > "${FIX}/packages/demo/ui/probe.css"
expect_pass "ban #7d: border-left-color and var(--dur-left) transitions pass" \
  --root "${FIX}" --base "${BASE}"
rm -f "${FIX}/packages/demo/ui/probe.css"

# Ban #8: forced-sync layout in scroll handler (named) & after DOM write in loop.
cat > "${FIX}/packages/demo/ui/probe.ts" <<'TS'
const measure = async (el: HTMLElement): Promise<void> => {
  void el.getBoundingClientRect();
};
export function bind(el: HTMLElement) {
  el.addEventListener('scroll', measure);
}
TS
expect_fail_contains "ban #8a: getBoundingClientRect in named scroll listener fails with file:line" \
  "packages/demo/ui/probe.ts:2" --root "${FIX}" --base "${BASE}"
cat > "${FIX}/packages/demo/ui/probe.ts" <<'TS'
export function thrash(els: HTMLElement[]) {
  for (const el of els) {
    el.style.width = '10px';
    void el.offsetHeight;
  }
}
TS
expect_fail_contains "ban #8b: offsetHeight after DOM write in loop fails with file:line" \
  "packages/demo/ui/probe.ts:4" --root "${FIX}" --base "${BASE}"
cat > "${FIX}/packages/demo/ui/probe.ts" <<'TS'
export function safe(el: HTMLElement) {
  el.addEventListener('scroll', () => requestAnimationFrame(() => el.getBoundingClientRect()));
}
TS
expect_pass "ban #8c: scroll layout read deferred inside rAF passes" \
  --root "${FIX}" --base "${BASE}"
rm -f "${FIX}/packages/demo/ui/probe.ts"

# Ban #9: GET /api/* JSON route without ETag or allowlisted no_store_json.
cat > "${FIX}/clients/web/src/extra.rs" <<'RS'
pub fn r() -> Router {
    Router::new().route("/api/nonce", get(handle_nonce))
}
// no_store_json: one-shot nonce (not yet allowlisted)
async fn handle_nonce() -> Json<Value> {
    Json(json!({"ok": true}))
}
RS
expect_fail_contains "ban #9a: GET /api/nonce without ETag or allowlist fails with file:line" \
  "clients/web/src/extra.rs:2" --root "${FIX}" --base "${BASE}"
ALLOW_BASE="${TMP_ROOT}/allow_base.toml"
cp "${BASE}" "${ALLOW_BASE}"
set_toml_key "${ALLOW_BASE}" "allowlists" "no_store_json_routes" '["/api/nonce"]'
cp "${ALLOW_BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
expect_pass "ban #9b: allowlisted no_store_json GET /api/nonce passes" \
  --root "${FIX}" --base "${ALLOW_BASE}"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
cat > "${FIX}/clients/web/src/extra.rs" <<'RS'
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
rm -f "${FIX}/clients/web/src/extra.rs"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"

# Packed-chunk + EXTRA_UI_JS/EXTRA_UI_CSS + minified CSS tracking (M1.3).
mkdir -p "${FIX}/clients/web/components/dist"
cat > "${FIX}/clients/web/src/asset_pack.rs" <<'RS'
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
printf 'export const extra = 1;\n' > "${FIX}/clients/web/components/dist/extra.js"
printf '/* stripped comment */ .extra { color: red; padding: 12px 24px 36px 48px; }\n' > "${FIX}/clients/web/components/extra.css"
PACK_BASE="${BASE}.pack"
"${RATCHET_SH}" --root "${FIX}" --print-baseline > "${PACK_BASE}"
cp "${PACK_BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
expect_pass "packed mode baseline excludes unused EXTRA_UI_JS/EXTRA_UI_CSS" \
  --root "${FIX}" --base "${PACK_BASE}"
# Adding a comment to an active CSS sheet does not change minified cold_root_css_gz_bytes.
printf '/* huge ignored comment %s */\n.btn { color: blue; }\n' "$(printf 'x%.0s' {1..200})" > "${FIX}/clients/web/components/btn.css"
"${RATCHET_SH}" --root "${FIX}" --print-baseline > "${PACK_BASE}"
cp "${PACK_BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
printf '/* even bigger ignored comment %s */\n.btn { color: blue; }\n' "$(printf 'y%.0s' {1..400})" > "${FIX}/clients/web/components/btn.css"
expect_pass "packed mode minifies CSS comments out of cold_root_css_gz_bytes" \
  --root "${FIX}" --base "${PACK_BASE}"
# Importing an EXTRA_UI_JS module from cold / bumps both modulepreload_count and cold_root_css_gz_bytes.
printf 'import { core } from "@imp/core/index.js";\nimport { extra } from "@imp/components/extra.js";\nexport function boot() { return core + extra; }\n' \
  > "${FIX}/packages/workbench/ui/dist/boot.js"
expect_fail_contains "packed mode flags cold / import of EXTRA_UI_JS (preload count)" \
  "metrics.cold_root_modulepreload_count" --root "${FIX}" --base "${PACK_BASE}"
expect_fail_contains "packed mode flags cold / import of EXTRA_UI_JS (extra CSS)" \
  "metrics.cold_root_css_gz_bytes" --root "${FIX}" --base "${PACK_BASE}"
printf 'import { core } from "@imp/core/index.js";\nexport function boot() { return core; }\n' \
  > "${FIX}/packages/workbench/ui/dist/boot.js"
rm -f "${FIX}/clients/web/src/asset_pack.rs" "${FIX}/clients/web/components/dist/extra.js" \
  "${FIX}/clients/web/components/extra.css" "${FIX}/clients/web/components/btn.css" "${PACK_BASE}"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"

# Packed vs. unpacked workspace_js_gz_bytes bucketing, 1:1 coverage, and edge cases.
WS_FIX="${TMP_ROOT}/ws_pack"
mkdir -p \
  "${WS_FIX}/tools/verify" \
  "${WS_FIX}/clients/web/dist" \
  "${WS_FIX}/clients/web/theme/dist" \
  "${WS_FIX}/clients/web/core/dist/sub" \
  "${WS_FIX}/clients/web/core/host/dist" \
  "${WS_FIX}/clients/web/components/dist" \
  "${WS_FIX}/clients/web/misc/dist" \
  "${WS_FIX}/clients/web/src" \
  "${WS_FIX}/packages/workbench/ui/dist" \
  "${WS_FIX}/packages/demo/ui/dist" \
  "${WS_FIX}/packages/unseeded/ui/dist" \
  "${WS_FIX}/packages/disabled/ui/dist"

printf 'schema_version = 1\n' > "${WS_FIX}/tools/verify/arch_ratchet.toml"
printf '[package]\nname = "impromptu-ui"\n' > "${WS_FIX}/clients/web/Cargo.toml"
cat > "${WS_FIX}/clients/web/src/asset_pack.rs" <<'RS'
const LAZY_UI_CSS: &[&str] = &[];
const LAZY_UI_JS: &[&str] = &["ui/components/canvas_annotator.js"];
const EXTRA_UI_CSS: &[&str] = &[];
pub(crate) const EXTRA_UI_JS: &[&str] = &[
    "ui/components/extra_a.js",
    "ui/core/extra_core.js",
];
fn _markers() {
    let _ = pack_ui_chunks();
    let _ = pack_plugin_chunks();
}
RS

"${PYTHON_BIN}" - "${WS_FIX}" <<'PY'
import hashlib, sys
from pathlib import Path

root = Path(sys.argv[1])

def mk_dict(tag: str) -> str:
    body = "".join(
        hashlib.sha256(f"{tag}-{i}".encode()).hexdigest() + "\n"
        for i in range(44)
    )
    return f"const D = `{body}`;\n"

# Distinct ~1.5 KiB incompressible dictionaries per bucket so any misplaced,
# dropped, double-counted, or wrongly merged file shifts gz bytes by ~1.5 KiB.
d_theme = mk_dict("theme")
d_core = mk_dict("core")
d_shell = mk_dict("shell")
d_extra = mk_dict("extra")
d_wb = mk_dict("workbench")
d_demo = mk_dict("demo")
d_unseeded = mk_dict("unseeded")
d_disabled = mk_dict("disabled")

files = {
    "clients/web/dist/boot.js": f"export const boot = 1;\n{d_core}",
    "clients/web/dist/shell_boot.js": f"export const shellBoot = 1;\n{d_shell}",
    "clients/web/theme/dist/a.js": f"export const themeA = 1;\n{d_theme}",
    "clients/web/theme/dist/b.js": f"export const themeB = 2;\n{d_theme}",
    "clients/web/core/dist/index.js": f"export const coreIdx = 1;\n{d_core}",
    "clients/web/core/dist/sw.js": f"export const swCore = 2;\n{d_core}",
    "clients/web/core/dist/sub/nested.mjs": f"export const nested = 3;\n{d_core}",
    "clients/web/core/dist/cache.sw.js": f"export const cacheSw = 4;\n{d_core}",
    "clients/web/core/dist/bg.worker.mjs": f"export const bgWorker = 5;\n{d_core}",
    "clients/web/core/dist/extra_core.js": f"export const extraCore = 6;\n{d_extra}",
    "clients/web/core/host/dist/sse_worker.js": f"export const sseWorker = 7;\n{d_core}",
    "clients/web/components/dist/shell_a.js": f"export const shellA = 1;\n{d_shell}",
    "clients/web/components/dist/shell_b.js": f"export const shellB = 2;\n{d_shell}",
    "clients/web/components/dist/extra_a.js": f"export const extraA = 3;\n{d_extra}",
    "clients/web/components/dist/canvas_annotator.js": f"export const annotator = 4;\n{d_shell}",
    "clients/web/misc/dist/other.js": f"export const other = 5;\n{d_theme}",
    "packages/workbench/plugin.toml": (
        '[plugin]\nname = "workbench"\n[ui]\nshell = true\nentry = "ui/dist/index.js"\n'
    ),
    "packages/workbench/ui/dist/boot.js": (
        f'import {{ coreIdx }} from "@imp/core/index.js";\n'
        f'import {{ sh }} from "./shell.js";\n'
        f"export const wbBoot = coreIdx + sh;\n{d_wb}"
    ),
    "packages/workbench/ui/dist/shell.js": f"export const sh = 1;\n{d_wb}",
    "packages/workbench/ui/dist/index.js": f"export const wbIdx = 2;\n{d_wb}",
    "packages/workbench/ui/dist/lazy.js": f"export const wbLazy = 3;\n{d_wb}",
    "packages/demo/plugin.toml": '[plugin]\nname = "demo"\n[ui]\nentry = "ui/dist/index.js"\n',
    "packages/demo/ui/dist/index.js": (
        f'import {{ helper }} from "./helper.js";\nexport const demo = helper;\n{d_demo}'
    ),
    "packages/demo/ui/dist/helper.js": f"export const helper = 1;\n{d_demo}",
    "packages/demo/ui/dist/lazy_chunk.js": f"export const lazyChunk = 2;\n{d_demo}",
    "packages/unseeded/plugin.toml": '[plugin]\nname = "unseeded"\n',
    "packages/unseeded/ui/dist/orphan_a.js": f"export const orphanA = 1;\n{d_unseeded}",
    "packages/unseeded/ui/dist/orphan_b.js": f"export const orphanB = 2;\n{d_unseeded}",
    "packages/disabled/plugin.toml": (
        '[plugin]\nname = "disabled"\ndefault_enabled = false\n'
        '[ui]\nentry = "ui/dist/index.js"\n'
    ),
    "packages/disabled/ui/dist/index.js": (
        f'import {{ dep }} from "./dep.js";\nexport const dis = dep;\n{d_disabled}'
    ),
    "packages/disabled/ui/dist/dep.js": f"export const dep = 1;\n{d_disabled}",
    "packages/disabled/ui/dist/disabled_lazy.js": f"export const disLazy = 2;\n{d_disabled}",
}
for rel, content in files.items():
    p = root / rel
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(content, encoding="utf-8")
PY

WS_PACK_BASE="${TMP_ROOT}/ws_pack.toml"
TMPDIR="${SCRATCH_TMP}" bash "${RATCHET_SH}" --root "${WS_FIX}" --print-baseline > "${WS_PACK_BASE}"
pad_debug_zlib_baseline "${WS_PACK_BASE}"
cp "${WS_PACK_BASE}" "${WS_FIX}/tools/verify/perf_ratchet.toml"
run_ratchet --root "${WS_FIX}" --base "${WS_PACK_BASE}" --json
WS_PACK_JSON="${TMP_ROOT}/ws_pack.json"
printf '%s\n' "${LAST_OUT}" > "${WS_PACK_JSON}"
WS_PACK_RC="${LAST_RC}"

rm -f "${WS_FIX}/clients/web/src/asset_pack.rs"
WS_UNPACK_BASE="${TMP_ROOT}/ws_unpack.toml"
TMPDIR="${SCRATCH_TMP}" bash "${RATCHET_SH}" --root "${WS_FIX}" --print-baseline > "${WS_UNPACK_BASE}"
pad_debug_zlib_baseline "${WS_UNPACK_BASE}"
cp "${WS_UNPACK_BASE}" "${WS_FIX}/tools/verify/perf_ratchet.toml"
run_ratchet --root "${WS_FIX}" --base "${WS_UNPACK_BASE}" --json
WS_UNPACK_JSON="${TMP_ROOT}/ws_unpack.json"
printf '%s\n' "${LAST_OUT}" > "${WS_UNPACK_JSON}"
WS_UNPACK_RC="${LAST_RC}"

if [[ "${WS_PACK_RC}" -eq 0 && "${WS_UNPACK_RC}" -eq 0 ]] \
  && "${PYTHON_BIN}" - "${WS_FIX}" "${WS_PACK_JSON}" "${WS_UNPACK_JSON}" <<'PY'
import gzip, json, sys
from pathlib import Path

root = Path(sys.argv[1])
packed = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8"))
unpacked = json.loads(Path(sys.argv[3]).read_text(encoding="utf-8"))
exact_zlib = gzip.compress(b"x" * 64, compresslevel=9, mtime=0)[8] == 2

def gz9(data: bytes) -> int:
    return len(gzip.compress(data, compresslevel=9, mtime=0))

def pack_paths(rels: list[str]) -> int:
    paths = sorted(root / r for r in rels)
    return gz9(b"\n".join(p.read_bytes() for p in paths))

def check_bytes(actual: int, expected: int, streams: int, label: str) -> None:
    tol = 0 if exact_zlib else streams * 12
    assert abs(actual - expected) <= tol, (label, actual, expected, tol)

# Exact expected packed buckets (1:1 over all 28 shipped JS files).
expected_buckets = [
    ["clients/web/theme/dist/a.js", "clients/web/theme/dist/b.js"],
    ["clients/web/core/dist/index.js", "clients/web/core/dist/sw.js", "clients/web/core/dist/sub/nested.mjs"],
    ["clients/web/components/dist/shell_a.js", "clients/web/components/dist/shell_b.js"],
    ["clients/web/components/dist/extra_a.js", "clients/web/core/dist/extra_core.js"],
    ["clients/web/dist/boot.js"],
    ["clients/web/dist/shell_boot.js"],
    ["clients/web/core/dist/cache.sw.js"],
    ["clients/web/core/dist/bg.worker.mjs"],
    ["clients/web/core/host/dist/sse_worker.js"],
    ["clients/web/components/dist/canvas_annotator.js"],
    ["clients/web/misc/dist/other.js"],
    ["packages/workbench/ui/dist/boot.js", "packages/workbench/ui/dist/shell.js"],
    ["packages/workbench/ui/dist/index.js"],
    ["packages/workbench/ui/dist/lazy.js"],
    ["packages/demo/ui/dist/index.js", "packages/demo/ui/dist/helper.js"],
    ["packages/demo/ui/dist/lazy_chunk.js"],
    ["packages/unseeded/ui/dist/orphan_a.js"],
    ["packages/unseeded/ui/dist/orphan_b.js"],
    ["packages/disabled/ui/dist/index.js", "packages/disabled/ui/dist/dep.js"],
    ["packages/disabled/ui/dist/disabled_lazy.js"],
]
all_expected = [r for b in expected_buckets for r in b]
assert len(all_expected) == len(set(all_expected)) == 28

exp_packed_ws = sum(pack_paths(b) for b in expected_buckets)
exp_unpacked_ws = sum(gz9((root / r).read_bytes()) for r in all_expected)

assert packed["ok"] is True and unpacked["ok"] is True
check_bytes(
    packed["metrics"]["workspace_js_gz_bytes"],
    exp_packed_ws,
    len(expected_buckets),
    "packed workspace_js_gz_bytes",
)
check_bytes(
    unpacked["metrics"]["workspace_js_gz_bytes"],
    exp_unpacked_ws,
    len(all_expected),
    "unpacked workspace_js_gz_bytes",
)
assert (
    unpacked["metrics"]["workspace_js_gz_bytes"]
    - packed["metrics"]["workspace_js_gz_bytes"]
) > 8000

# Cold `/` packed closure uses core + workbench entry (2 buckets) and matches exact bytes.
exp_cold_packed = pack_paths(["clients/web/core/dist/index.js"]) + pack_paths(
    ["packages/workbench/ui/dist/boot.js", "packages/workbench/ui/dist/shell.js"]
)
check_bytes(packed["metrics"]["cold_root_js_gz_bytes"], exp_cold_packed, 2, "cold packed")
assert packed["metrics"]["cold_root_modulepreload_count"] == 2
exp_cold_unpacked = sum(
    gz9((root / r).read_bytes())
    for r in [
        "clients/web/core/dist/index.js",
        "packages/workbench/ui/dist/boot.js",
        "packages/workbench/ui/dist/shell.js",
    ]
)
check_bytes(
    unpacked["metrics"]["cold_root_js_gz_bytes"],
    exp_cold_unpacked,
    3,
    "cold unpacked",
)
assert unpacked["metrics"]["cold_root_modulepreload_count"] == 3

# plugin_entry_gz_bytes and plugin_lazy_chunk_gz_bytes stay unchanged (per-file sum,
# including unseeded plugins counting all shipped JS and workbench including index.js).
check_bytes(
    packed["plugin_entry_gz_bytes"]["workbench"],
    sum(
        gz9((root / r).read_bytes())
        for r in [
            "packages/workbench/ui/dist/boot.js",
            "packages/workbench/ui/dist/shell.js",
            "packages/workbench/ui/dist/index.js",
        ]
    ),
    3,
    "workbench entry",
)
check_bytes(
    packed["plugin_entry_gz_bytes"]["unseeded"],
    gz9((root / "packages/unseeded/ui/dist/orphan_a.js").read_bytes())
    + gz9((root / "packages/unseeded/ui/dist/orphan_b.js").read_bytes()),
    2,
    "unseeded entry",
)
check_bytes(
    packed["plugin_entry_gz_bytes"]["disabled"],
    gz9((root / "packages/disabled/ui/dist/index.js").read_bytes())
    + gz9((root / "packages/disabled/ui/dist/dep.js").read_bytes()),
    2,
    "disabled entry",
)
check_bytes(
    packed["plugin_lazy_chunk_gz_bytes"]["disabled"],
    gz9((root / "packages/disabled/ui/dist/disabled_lazy.js").read_bytes()),
    1,
    "disabled lazy",
)
if exact_zlib:
    assert packed["plugin_entry_gz_bytes"] == unpacked["plugin_entry_gz_bytes"]
    assert packed["plugin_lazy_chunk_gz_bytes"] == unpacked["plugin_lazy_chunk_gz_bytes"]
PY
then
  pass "packed vs unpacked workspace_js_gz_bytes matches exact 1:1 wire buckets (UI, workers, sw.js, nested dist, lazy/extra, plugins)"
else
  fail "packed vs unpacked workspace_js_gz_bytes oracle failed (pack_rc=${WS_PACK_RC}, unpack_rc=${WS_UNPACK_RC})" "${LAST_OUT}"
fi
rm -rf "${WS_FIX}" "${WS_PACK_BASE}" "${WS_UNPACK_BASE}" "${WS_PACK_JSON}" "${WS_UNPACK_JSON}"

# Calibrated byte hysteresis: warn in (cap, hard], fail closed above hard, strict 0 on
# counts/hard-0/unlisted packages/lazy chunks, clamped to [targets], monotonic-protected.
HYST_BASE="${TMP_ROOT}/hyst_base.toml"
HYST_LEGACY="${TMP_ROOT}/hyst_legacy.toml"
DEMO_ORIG="${TMP_ROOT}/demo_orig.js"
CORE_ORIG="${TMP_ROOT}/core_orig.js"
cp "${FIX}/packages/demo/ui/dist/index.js" "${DEMO_ORIG}"
cp "${FIX}/clients/web/core/dist/index.js" "${CORE_ORIG}"
"${PYTHON_BIN}" - "${FIX}/packages/demo/ui/dist/index.js" "${FIX}/clients/web/core/dist/index.js" <<'PY'
import hashlib, sys
from pathlib import Path
demo_blob = "".join(hashlib.sha256(f"hyst-{i}".encode()).hexdigest() for i in range(60))
Path(sys.argv[1]).write_text(f'export const demo = "{demo_blob}";\n', encoding="utf-8")
core_blob = "".join(hashlib.sha256(f"core-hyst-{i}".encode()).hexdigest() for i in range(60))
Path(sys.argv[2]).write_text(f'export const core = "{core_blob}";\n', encoding="utf-8")
PY
TMPDIR="${SCRATCH_TMP}" bash "${RATCHET_SH}" --root "${FIX}" --print-baseline > "${HYST_BASE}"
read -r H_COLD H_DEMO H_PRE < <("${PYTHON_BIN}" - "${HYST_BASE}" <<'PY'
import sys, tomllib
from pathlib import Path
d = tomllib.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
assert d["policy"]["byte_hysteresis_pct"] == 0
assert d["policy"]["byte_hysteresis_min_bytes"] == 0
assert d["metrics"]["cold_root_js_gz_bytes"] > 1300, d["metrics"]["cold_root_js_gz_bytes"]
print(d["metrics"]["cold_root_js_gz_bytes"], d["plugin_entry_gz_bytes"]["demo"], d["metrics"]["cold_root_modulepreload_count"])
PY
)
# Raising hysteresis above a locked-0 base requires [ratchet-waiver].
cp "${HYST_BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "policy" "byte_hysteresis_pct" "0.5"
expect_fail_contains "raising policy.byte_hysteresis_pct without waiver fails" \
  "raised \`policy.byte_hysteresis_pct\`" --root "${FIX}" --base "${HYST_BASE}"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "policy" "byte_hysteresis_pct" "__DELETE__"
expect_fail_contains "removing policy.byte_hysteresis_pct without waiver fails" \
  "removed ceiling \`policy.byte_hysteresis_pct\`" --root "${FIX}" --base "${HYST_BASE}"
# Legacy base omitting optional keys accepts <= calibrated caps (1.5% / 1024B) and rejects above.
cp "${HYST_BASE}" "${HYST_LEGACY}"
set_toml_key "${HYST_LEGACY}" "policy" "byte_hysteresis_pct" "__DELETE__"
set_toml_key "${HYST_LEGACY}" "policy" "byte_hysteresis_min_bytes" "__DELETE__"
cp "${HYST_LEGACY}" "${FIX}/tools/verify/perf_ratchet.toml"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "policy" "byte_hysteresis_pct" "1.5"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "policy" "byte_hysteresis_min_bytes" "1024"
expect_pass "legacy base allows adding calibrated byte hysteresis (1.5% / 1024B)" \
  --root "${FIX}" --base "${HYST_LEGACY}"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "policy" "byte_hysteresis_pct" "1.6"
expect_fail_contains "legacy base rejects byte_hysteresis_pct above calibrated cap" \
  "exceeds calibrated cap \`1.5\`" --root "${FIX}" --base "${HYST_LEGACY}"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "policy" "byte_hysteresis_pct" "1.5"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "policy" "byte_hysteresis_min_bytes" "1025"
expect_fail_contains "legacy base rejects byte_hysteresis_min_bytes above calibrated cap" \
  "exceeds calibrated cap \`1024\`" --root "${FIX}" --base "${HYST_LEGACY}"
# Within (cap, hard] warns with [perf-byte-hysteresis] and exits 0 (min_bytes floor).
set_toml_key "${HYST_BASE}" "policy" "byte_hysteresis_pct" "1.5"
set_toml_key "${HYST_BASE}" "policy" "byte_hysteresis_min_bytes" "1024"
cp "${HYST_BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "metrics" "cold_root_js_gz_bytes" "$((H_COLD - 400))"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "plugin_entry_gz_bytes" "demo" "$((H_DEMO - 400))"
run_ratchet --root "${FIX}" --base "${HYST_BASE}"
if [[ "${LAST_RC}" -eq 0 && "${LAST_OUT}" == *"[perf-byte-hysteresis]"* && "${LAST_OUT}" == *"metrics.cold_root_js_gz_bytes"* && "${LAST_OUT}" == *"plugin \`demo\`"* ]]; then
  pass "byte drift within (cap, hard] passes with [perf-byte-hysteresis] warnings"
else
  fail "expected hysteresis warning pass (rc=${LAST_RC})" "${LAST_OUT}"
fi
# Exceeding hard ceiling (genuine bloat) still fails closed with perf-byte-ratchet.
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "metrics" "cold_root_js_gz_bytes" "$((H_COLD - 1300))"
expect_fail_contains "byte bloat above hard ceiling fails closed (cold_root_js)" \
  "exceeds hard ceiling" --root "${FIX}" --base "${HYST_BASE}"
# Percentage branch (min_bytes=0, pct=20): ~+10% warns, ~+40% fails closed.
cp "${HYST_BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "policy" "byte_hysteresis_pct" "20"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "policy" "byte_hysteresis_min_bytes" "0"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "metrics" "cold_root_js_gz_bytes" "$((H_COLD * 90 / 100))"
run_ratchet --root "${FIX}" --base "${FIX}/tools/verify/perf_ratchet.toml"
if [[ "${LAST_RC}" -eq 0 && "${LAST_OUT}" == *"[perf-byte-hysteresis]"* ]]; then
  pass "percentage hysteresis warns and passes within pct ceiling"
else
  fail "expected percentage hysteresis pass (rc=${LAST_RC})" "${LAST_OUT}"
fi
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "metrics" "cold_root_js_gz_bytes" "$((H_COLD * 70 / 100))"
expect_fail_contains "percentage hysteresis fails closed above pct ceiling" \
  "exceeds hard ceiling" --root "${FIX}" --base "${FIX}/tools/verify/perf_ratchet.toml"
# Hard-0 ceiling stays 0 even with byte_hysteresis_min_bytes=1024.
cp "${HYST_BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "plugin_entry_gz_bytes" "demo" "0"
expect_fail_contains "hard-0 byte ceiling gets zero hysteresis" \
  "exceeds ceiling 0B gz" --root "${FIX}" --base "${HYST_BASE}"
# Sub-target plugin hysteresis is clamped to targets.plugin_entry_gz_bytes.
cp "${HYST_BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "plugin_entry_gz_bytes" "demo" "$((H_DEMO - 400))"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "targets" "plugin_entry_gz_bytes" "$((H_DEMO - 200))"
expect_fail_contains "sub-target plugin hysteresis clamps to targets.plugin_entry_gz_bytes" \
  "exceeds hard ceiling $((H_DEMO - 200))B gz" --root "${FIX}" --base "${FIX}/tools/verify/perf_ratchet.toml"
# Unlisted new plugin gets strict 0 hysteresis above targets.plugin_entry_gz_bytes.
cp "${HYST_BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "plugin_entry_gz_bytes" "demo" "__DELETE__"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "targets" "plugin_entry_gz_bytes" "$((H_DEMO - 200))"
expect_fail_contains "unlisted plugin gets zero hysteresis above target" \
  "exceeds ceiling $((H_DEMO - 200))B gz" --root "${FIX}" --base "${FIX}/tools/verify/perf_ratchet.toml"
# Lazy chunk gets strict 0 hysteresis above targets.plugin_lazy_chunk_gz_bytes.
cp "${FIX}/packages/demo/ui/dist/index.js" "${FIX}/packages/demo/ui/dist/lazy.js"
cp "${HYST_BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "targets" "plugin_lazy_chunk_gz_bytes" "$((H_DEMO - 200))"
expect_fail_contains "lazy chunk gets zero hysteresis above target" \
  "lazy chunk is" --root "${FIX}" --base "${FIX}/tools/verify/perf_ratchet.toml"
rm -f "${FIX}/packages/demo/ui/dist/lazy.js"
# Deterministic modulepreload count keeps strict 0 hysteresis.
if [[ "${H_PRE}" -ge 1 ]]; then
  cp "${HYST_BASE}" "${FIX}/tools/verify/perf_ratchet.toml"
  set_toml_key "${FIX}/tools/verify/perf_ratchet.toml" "metrics" "cold_root_modulepreload_count" "$((H_PRE - 1))"
  expect_fail_contains "cold_root_modulepreload_count keeps strict 0 hysteresis" \
    "exceeds ceiling $((H_PRE - 1))" --root "${FIX}" --base "${HYST_BASE}"
else
  fail "expected fixture cold_root_modulepreload_count >= 1" "got ${H_PRE}"
fi
cp "${DEMO_ORIG}" "${FIX}/packages/demo/ui/dist/index.js"
cp "${CORE_ORIG}" "${FIX}/clients/web/core/dist/index.js"
rm -f "${HYST_BASE}" "${HYST_LEGACY}" "${DEMO_ORIG}" "${CORE_ORIG}"
cp "${BASE}" "${FIX}/tools/verify/perf_ratchet.toml"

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
