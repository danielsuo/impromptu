#!/usr/bin/env bash
# Stage 2: Automated unit/integration tests, fail-closed headless Chrome CDP UI suites, & CLI contracts
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
# Strip ambient IMP_UI_ASSETS_ROOT from parent daemon/agent shells so Cargo
# tests neither load stale live assets nor shadow per-test frontend_dir
# fixtures; Node UI/CDP suites explicitly bind IMP_UI_ASSETS_ROOT="${ROOT}".
unset IMP_UI_ASSETS_ROOT

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
# shellcheck source=_cargo_env.sh
source "${SCRIPT_DIR}/_cargo_env.sh"
scope_cargo_target_dir "${ROOT}"

if [[ ! -f "${ROOT}/Cargo.toml" ]]; then
  echo "  ✗ Workspace Cargo.toml not found at ${ROOT}" >&2
  exit 1
fi

OFFLINE_FLAG=()
if [[ "${CARGO_OFFLINE:-0}" == "1" ]]; then
  OFFLINE_FLAG=(--offline)
fi

TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
mkdir -p "${TMP_BASE}"
XDG_STATE_HOME="$(mktemp -d "${TMP_BASE}/imp_test_xdg.XXXXXX")"
TMP_BEFORE_SNAP="$(mktemp "${TMP_BASE}/imp_tmp_before.XXXXXX")"
export XDG_STATE_HOME
if [[ -z "${SWARM_TMP_ROOT:-}" ]]; then
  SWARM_TMP_ROOT="${XDG_STATE_HOME}/tmp"
  mkdir -p -m 0700 "${SWARM_TMP_ROOT}"
  export SWARM_TMP_ROOT
fi
IMP_TEST_RT=""
if [[ -z "${IMP_RUNTIME_DIR:-}" ]]; then
  # Keep the bridge runtime root short so Unix domain socket paths stay under
  # the OS limit, while cleaning it up on exit instead of leaving /tmp/imp-ag-*.
  IMP_TEST_RT="$(mktemp -d /tmp/imp_rt.XXXXXX)"
  export IMP_RUNTIME_DIR="${IMP_TEST_RT}"
fi
trap 'rm -rf "${XDG_STATE_HOME}" "${TMP_BEFORE_SNAP}" ${IMP_TEST_RT:+"${IMP_TEST_RT}"}' EXIT

snapshot_tmp_artifacts() {
  local scan_dir="$1"
  local out_file="$2"
  IMP_TEST_RT="${IMP_TEST_RT}" python3 - "${scan_dir}" "${out_file}" "${XDG_STATE_HOME}" "${TMP_BEFORE_SNAP}" <<'PY'
import os
import sys
from pathlib import Path

scan_dir = Path(sys.argv[1])
out_file = Path(sys.argv[2])
ignore_paths = {os.path.realpath(p) for p in [*sys.argv[2:], os.environ.get("IMP_TEST_RT", "")] if p}
uid = os.getuid()
prefixes = (
    "imp_", "imp-", "impromptu", "pr2_chrome_", "u5_chrome_",
    "u_source_cdp_", "tool_ui_cdp_", ".org.chromium.",
)
entries: list[str] = []
if scan_dir.is_dir():
    for entry in os.scandir(scan_dir):
        name = entry.name
        if not name.startswith(prefixes):
            continue
        try:
            st = entry.stat(follow_symlinks=False)
        except OSError:
            continue
        if st.st_uid != uid:
            continue
        if os.path.realpath(entry.path) in ignore_paths:
            continue
        entries.append(name)
entries.sort()
out_file.write_text("\n".join(entries) + ("\n" if entries else ""), encoding="utf-8")
PY
}

check_tmp_orphans() {
  local before_file="$1"
  local scan_dir="${2:-/tmp}"
  local after_file
  after_file="$(mktemp "${TMP_BASE}/imp_tmp_after.XXXXXX")"
  if ! snapshot_tmp_artifacts "${scan_dir}" "${after_file}"; then
    rm -f "${after_file}"
    echo "  ✗ Post-run ${scan_dir} orphan artifact check failed (snapshot failed)" >&2
    return 1
  fi
  local leaked=""
  local comm_rc=0
  # Match Python entries.sort() UTF-8 byte/code-point order regardless of caller
  # LC_ALL/LC_COLLATE, and fail closed if comm reports an error.
  leaked="$(LC_ALL=C comm -13 "${before_file}" "${after_file}")" || comm_rc=$?
  rm -f "${after_file}"
  if [[ "${comm_rc}" -ne 0 ]]; then
    echo "  ✗ Post-run ${scan_dir} orphan artifact check failed (comm exited ${comm_rc} comparing '${before_file}')" >&2
    return "${comm_rc}"
  fi
  if [[ -n "${leaked}" ]]; then
    echo "  ✗ Post-run ${scan_dir} orphan artifact(s) leaked during test run:" >&2
    while IFS= read -r item; do
      [[ -z "${item}" ]] && continue
      echo "      - ${scan_dir}/${item}" >&2
    done <<< "${leaked}"
    return 1
  fi
  echo "  ✓ Post-run ${scan_dir} orphan artifact check passed (0 leaked artifacts)"
  return 0
}

FULL_UI_CDP_TESTS=(
  view_spec_and_frame_test
  plugin_disable_modularity_test
  ui_cdp_core_test
)

# All CDP targets are active and fail-closed under IMP_REQUIRE_CDP=1 (quarantine emptied).
KNOWN_BROKEN_CDP_QUARANTINE=()

is_quarantined_cdp_target() {
  local target="$1"
  (( ${#KNOWN_BROKEN_CDP_QUARANTINE[@]} == 0 )) && return 1
  local entry
  for entry in "${KNOWN_BROKEN_CDP_QUARANTINE[@]}"; do
    if [[ "${entry%%:*}" == "${target}" ]]; then
      return 0
    fi
  done
  return 1
}

warn_quarantined_targets() {
  if [[ "${INCLUDE_QUARANTINED:-0}" == "1" || "${#KNOWN_BROKEN_CDP_QUARANTINE[@]}" -eq 0 ]]; then
    return 0
  fi
  echo "  ⚠ [KNOWN_BROKEN_CDP_QUARANTINE] Skipping ${#KNOWN_BROKEN_CDP_QUARANTINE[@]} pre-existing broken CDP target(s) (pass --include-quarantined to run):" >&2
  local entry
  for entry in "${KNOWN_BROKEN_CDP_QUARANTINE[@]}"; do
    echo "      - ${entry%%:*} (tracked by ${entry#*:})" >&2
  done
}

resolve_pkg_from_toml() {
  local toml_path="$1"
  sed -n 's/^[[:space:]]*name[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "${toml_path}" | head -n 1
}

resolve_owning_crate_for_path() {
  local target_path="$1"
  python3 - "${ROOT}" "${target_path}" <<'PY'
import pathlib, re, sys

try:
    import tomllib
except ImportError:
    tomllib = None

root = pathlib.Path(sys.argv[1]).resolve()
raw = sys.argv[2]
p = pathlib.Path(raw)
if not p.is_absolute():
    p = root / p
p = p.resolve()
try:
    rel_from_root = p.relative_to(root)
except ValueError:
    print("||")
    sys.exit(0)

cur = p if p.is_dir() else p.parent
crate_dir = None
pkg_name = ""
manifest_data = None
while True:
    toml_path = cur / "Cargo.toml"
    if toml_path.is_file():
        text = toml_path.read_text(encoding="utf-8", errors="ignore")
        if tomllib is not None:
            try:
                data = tomllib.loads(text)
            except Exception:
                data = {}
            pkg = data.get("package", {})
            if isinstance(pkg, dict) and pkg.get("name"):
                crate_dir = cur
                pkg_name = str(pkg["name"])
                manifest_data = data
                break
        else:
            m = re.search(r'(?ms)^\[package\]\s.*?^name\s*=\s*"([^"]+)"', text)
            if m:
                crate_dir = cur
                pkg_name = m.group(1)
                break
    if cur == root or cur.parent == cur:
        break
    cur = cur.parent

if not crate_dir:
    print("||")
    sys.exit(0)

test_target = ""
if p.is_file() and p.suffix == ".rs":
    rel_to_crate = p.relative_to(crate_dir).as_posix()
    if manifest_data and isinstance(manifest_data.get("test"), list):
        for entry in manifest_data["test"]:
            if isinstance(entry, dict) and entry.get("path") == rel_to_crate and entry.get("name"):
                test_target = str(entry["name"])
                break
    if not test_target and (rel_to_crate.startswith("tests/") and "/" not in rel_to_crate[len("tests/"):]):
        test_target = p.stem

crate_rel = crate_dir.relative_to(root).as_posix()
print(f"{pkg_name}|{test_target}|{crate_rel}")
PY
}

map_changed_files_to_crates() {
  local changed_list="$1"
  python3 - "${ROOT}" "${changed_list}" <<'PY'
import pathlib, re, sys

try:
    import tomllib
except ImportError:
    tomllib = None

root = pathlib.Path(sys.argv[1]).resolve()
files = [l.strip().lstrip("./") for l in sys.argv[2].splitlines() if l.strip()]

code_exts = (".rs", ".ts", ".tsx", ".css", ".html", ".toml", ".lock")
has_code = False
root_manifest = False
pkgs = []
seen = set()

def read_pkg_name(toml_path: pathlib.Path) -> str:
    text = toml_path.read_text(encoding="utf-8", errors="ignore")
    if tomllib is not None:
        try:
            data = tomllib.loads(text)
            pkg = data.get("package", {})
            if isinstance(pkg, dict) and pkg.get("name"):
                return str(pkg["name"])
        except Exception:
            pass
    m = re.search(r'(?ms)^\[package\]\s.*?^name\s*=\s*"([^"]+)"', text)
    return m.group(1) if m else ""

for rel in files:
    if rel in ("Cargo.toml", "Cargo.lock", "tsconfig.json", "tsconfig.base.json"):
        has_code = True
        root_manifest = True
        continue
    if rel.endswith(code_exts) or rel.startswith("clients/web/") or "/ui/" in rel:
        has_code = True
    p = (root / rel)
    cur = p if p.is_dir() else p.parent
    while True:
        toml_path = cur / "Cargo.toml"
        if toml_path.is_file():
            name = read_pkg_name(toml_path)
            if name:
                if name not in seen:
                    seen.add(name)
                    pkgs.append(name)
                break
        if cur == root or cur.parent == cur:
            break
        cur = cur.parent

print(f"{1 if has_code else 0}|{1 if root_manifest else 0}|{' '.join(pkgs)}")
PY
}

maybe_build_store_bin_for_pkgs() {
  local pkg
  for pkg in "$@"; do
    case "${pkg}" in
      impromptu_store|impromptu_swarm|impromptu|impromptu_ui|impromptu_automations|impromptu_models|impromptu_services|impromptu_skills|impromptu_views)
        cargo build -q "${OFFLINE_FLAG[@]}" -p impromptu_store --features sqlite --bin impromptu-store
        cargo build -q "${OFFLINE_FLAG[@]}" -p impromptu_swarm --features store --bin impromptu-swarm
        cargo build -q "${OFFLINE_FLAG[@]}" -p impromptu_services --bin impromptu-rbac
        return 0
        ;;
    esac
  done
}

has_explicit_features_flag() {
  local arg
  for arg in "$@"; do
    if [[ "${arg}" == "--features" || "${arg}" == --features=* || "${arg}" == "--all-features" || "${arg}" == "--no-default-features" ]]; then
      return 0
    fi
  done
  return 1
}

run_cargo_test_for_pkg() {
  local pkg="$1"
  shift
  local args=("$@")
  local feat_flags=()
  if ! has_explicit_features_flag "${args[@]}"; then
    if [[ "${pkg}" == "impromptu_store" ]]; then
      feat_flags=(--features sqlite)
    elif [[ "${pkg}" == "impromptu_swarm" ]]; then
      feat_flags=(--features store)
    elif [[ "${pkg}" == "impromptu_ui" ]]; then
      feat_flags=(--features bin-assets)
    fi
  fi
  cargo test "${OFFLINE_FLAG[@]}" -p "${pkg}" "${feat_flags[@]}" "${args[@]}"
}

collect_changed_files() {
  local extra_csv="${1:-}"
  if [[ -n "${extra_csv}" ]]; then
    echo "${extra_csv}" | tr ',' '\n' | sed '/^[[:space:]]*$/d'
    return 0
  fi
  if [[ -n "${IMP_CHANGED_FILES:-}" ]]; then
    echo "${IMP_CHANGED_FILES}" | tr ',;' '\n\n' | sed '/^[[:space:]]*$/d'
    return 0
  fi
  if [[ -e "${ROOT}/.git" ]] && command -v git >/dev/null 2>&1 && git -C "${ROOT}" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    {
      git -C "${ROOT}" diff --no-renames --name-only HEAD 2>/dev/null || true
      git -C "${ROOT}" diff --no-renames --cached --name-only 2>/dev/null || true
      git -C "${ROOT}" ls-files --others --exclude-standard 2>/dev/null || true
    } | sort -u | sed '/^[[:space:]]*$/d'
    return 0
  fi
  local probe="${ROOT}"
  while true; do
    if [[ -e "${probe}/.jj" ]] && command -v jj >/dev/null 2>&1; then
      (cd "${ROOT}" && jj --no-pager diff --name-only --from 'heads(::@ & immutable())' --to @ . 2>/dev/null || true) \
        | sed -e 's|^\./||' -e '/^[[:space:]]*$/d' | sort -u
      return 0
    fi
    if [[ -e "${probe}/.git" ]] && command -v git >/dev/null 2>&1; then
      {
        git -C "${ROOT}" diff --no-renames --name-only HEAD 2>/dev/null || true
        git -C "${ROOT}" diff --no-renames --cached --name-only 2>/dev/null || true
        git -C "${ROOT}" ls-files --others --exclude-standard 2>/dev/null || true
      } | sort -u | sed '/^[[:space:]]*$/d'
      return 0
    fi
    [[ "${probe}" == "/" ]] && break
    probe="$(dirname "${probe}")"
  done
}

classify_ui_changes() {
  local changed_list="$1"
  python3 - "$changed_list" <<'PY'
import sys

files = [l.strip().lstrip("./") for l in sys.argv[1].splitlines() if l.strip()]
ui_files = [
    f for f in files
    if f.startswith(("clients/web/", "agent/ui/")) or (f.startswith("packages/") and "/ui/" in f)
]
if not ui_files:
    print("none")
    sys.exit(0)

major_prefixes = (
    "clients/web/core/",
    "clients/web/components/",
    "clients/web/theme/",
    "clients/web/static/",
)
major_exact = {
    "clients/web/src/server.rs",
    "clients/web/src/surface_verify.rs",
    "clients/web/src/asset_pack.rs",
    "clients/web/Cargo.toml",
}
if len(ui_files) >= 4 or any(f.startswith(major_prefixes) or f in major_exact for f in ui_files):
    print("full")
    sys.exit(0)

targets = []
def add(t):
    if t not in targets:
        targets.append(t)

for f in ui_files:
    if f.startswith("agent/ui/") or (f.startswith("packages/") and "/ui/" in f):
        add("ui_cdp_core_test")
        add("view_spec_and_frame_test")
    elif f.startswith("clients/web/tests/") and f.endswith("_test.rs"):
        stem = f.rsplit("/", 1)[-1][:-3]
        if stem in {
            "view_spec_and_frame_test",
            "plugin_disable_modularity_test",
            "ui_cdp_core_test",
        }:
            add(stem)
        else:
            add("ui_cdp_core_test")
    else:
        add("ui_cdp_core_test")

add("ui_cdp_core_test")
print("feature:" + ",".join(targets))
PY
}

resolve_node_bin() {
  if [[ -n "${NODE_BIN:-}" ]]; then
    [[ -x "${NODE_BIN}" ]] && { printf '%s\n' "${NODE_BIN}"; return 0; }
    return 1
  fi
  if command -v node >/dev/null 2>&1; then
    command -v node
    return 0
  fi
  if [[ -n "${HOME:-}" && -x "${HOME}/.linuxbrew/bin/node" ]]; then
    printf '%s\n' "${HOME}/.linuxbrew/bin/node"
    return 0
  fi
  if [[ -n "${HOME:-}" && -d "${HOME}/.linuxbrew/Cellar/node" ]]; then
    local cand="" best=""
    for cand in "${HOME}"/.linuxbrew/Cellar/node/*/bin/node; do
      [[ -x "${cand}" ]] && best="${cand}"
    done
    [[ -n "${best}" ]] && { printf '%s\n' "${best}"; return 0; }
  fi
  return 1
}

select_ui_cdp_invariant_pattern() {
  local changed_list="$1"
  python3 - "${changed_list}" <<'PY'
import sys
files = [l.strip().removeprefix("./") for l in sys.argv[1].splitlines() if l.strip()]
tags = []
def add(*ts):
    for t in ts:
        if t not in tags:
            tags.append(t)
def starts(f, prefixes):
    return any(f.startswith(p) for p in prefixes)
for f in files:
    if f == "clients/web/tests/invariants_cdp.test.ts":
        add("INV-SCROLL-01", "INV-FOCUS-02", "INV-COMPOSER-03", "INV-FEED-04", "INV-LAYOUT-05")
    elif starts(f, ("clients/web/theme/",)) or f in ("clients/web/dist/boot.css", "clients/web/dist/theme.css"):
        add("INV-SCROLL-01", "INV-LAYOUT-05")
    elif starts(f, ("clients/web/core/gesture", "clients/web/core/dist/gesture")):
        add("INV-SCROLL-01")
    elif starts(f, (
        "clients/web/core/focus", "clients/web/core/dist/focus",
        *(f"clients/web/components/{d}{n}" for d in ("", "dist/") for n in ("nav_stack", "dialog", "drawer", "popover", "menu", "sheet", "select")),
    )):
        add("INV-FOCUS-02")
    elif starts(f, tuple(f"clients/web/components/{d}{n}" for d in ("", "dist/") for n in ("scroll", "feed"))):
        add("INV-SCROLL-01", "INV-FEED-04")
    elif starts(f, tuple(f"clients/web/components/{d}{n}" for d in ("", "dist/") for n in ("shell", "pane"))):
        add("INV-SCROLL-01", "INV-LAYOUT-05")
    elif starts(f, (
        *(f"clients/web/components/{d}{n}" for d in ("", "dist/") for n in ("omnibox", "composer")),
        "packages/workbench/ui/omnibox", "packages/workbench/ui/dist/omnibox",
    )):
        add("INV-COMPOSER-03", "INV-FOCUS-02")
    elif starts(f, tuple(f"clients/web/components/{d}{n}" for d in ("", "dist/") for n in ("message", "chip", "markdown"))):
        add("INV-FEED-04", "INV-LAYOUT-05")
    elif starts(f, tuple(f"packages/workbench/ui/{d}{n}" for d in ("", "dist/") for n in ("shell", "topbar", "bottombar", "boot", "index"))):
        add("INV-SCROLL-01", "INV-FOCUS-02", "INV-LAYOUT-05")
    elif starts(f, tuple(f"packages/swarm/ui/{d}{n}" for d in ("", "dist/") for n in ("feed", "thread"))):
        add("INV-SCROLL-01", "INV-FOCUS-02", "INV-FEED-04", "INV-LAYOUT-05")
    elif starts(f, tuple(f"packages/swarm/ui/{d}{n}" for d in ("", "dist/") for n in ("bus", "channel_crud", "channels"))):
        add("INV-FOCUS-02")
    elif starts(f, tuple(f"packages/swarm/ui/{d}{n}" for d in ("", "dist/") for n in ("graph", "tokens", "message_body", "message_status", "reactions"))):
        add("INV-FEED-04", "INV-LAYOUT-05")
print("|".join(tags))
PY
}

run_ui_invariant_gate() {
  local changed_list="${1:-}"
  local node_bin=""
  if ! node_bin="$(resolve_node_bin)"; then
    echo "  ✗ node not found (set NODE_BIN to run clients/web/tests/invariants.test.ts)" >&2
    return 1
  fi
  if [[ -f "${ROOT}/clients/web/tests/invariants.test.ts" ]]; then
    echo "  ▶ Running UI static invariants (clients/web/tests/invariants.test.ts)"
    (cd "${ROOT}" && IMP_UI_ASSETS_ROOT="${ROOT}" "${node_bin}" --experimental-strip-types --no-warnings clients/web/tests/invariants.test.ts)
  fi
  if [[ -f "${ROOT}/clients/web/tests/s2a_state_perf.test.ts" ]]; then
    echo "  ▶ Running 10k-node state/IDB/boot-snapshot perf gate (clients/web/tests/s2a_state_perf.test.ts)"
    (cd "${ROOT}" && IMP_UI_ASSETS_ROOT="${ROOT}" "${node_bin}" --experimental-strip-types --no-warnings clients/web/tests/s2a_state_perf.test.ts)
  fi
  if [[ -f "${ROOT}/clients/web/shell/store_http_client.test.ts" ]]; then
    echo "  ▶ Running StoreHttpClient & /config.json tests (clients/web/shell/store_http_client.test.ts)"
    (cd "${ROOT}" && IMP_UI_ASSETS_ROOT="${ROOT}" "${node_bin}" --experimental-strip-types --no-warnings clients/web/shell/store_http_client.test.ts)
  fi
  if [[ -f "${ROOT}/clients/web/tests/direct_store_transport.test.ts" ]]; then
    echo "  ▶ Running DirectStoreTransport & sw.ts /stores/ tests (clients/web/tests/direct_store_transport.test.ts)"
    (cd "${ROOT}" && IMP_UI_ASSETS_ROOT="${ROOT}" "${node_bin}" --experimental-strip-types --no-warnings clients/web/tests/direct_store_transport.test.ts)
  fi
  if [[ -f "${ROOT}/clients/web/tests/direct_store_boot.test.ts" ]]; then
    echo "  ▶ Running Direct-Store Web PWA boot & 6-primitive view tests (clients/web/tests/direct_store_boot.test.ts)"
    (cd "${ROOT}" && IMP_UI_ASSETS_ROOT="${ROOT}" "${node_bin}" --experimental-strip-types --no-warnings clients/web/tests/direct_store_boot.test.ts)
  fi
  if [[ -x "${SCRIPT_DIR}/doctor.sh" ]]; then
    echo "  ▶ Running UI doctor gate (tools/verify/doctor.sh --ui-only --skip-build-fe --strict)"
    IMP_UI_ASSETS_ROOT="${ROOT}" NODE_BIN="${node_bin}" "${SCRIPT_DIR}/doctor.sh" --root "${ROOT}" --ui-only --skip-build-fe --strict
  fi
  if [[ -n "${changed_list}" && -f "${ROOT}/clients/web/tests/invariants_cdp.test.ts" ]]; then
    local pat=""
    pat="$(select_ui_cdp_invariant_pattern "${changed_list}")"
    if [[ -n "${pat}" ]]; then
      echo "  ▶ Running targeted UI CDP invariants (${pat})"
      (cd "${ROOT}" && IMP_UI_ASSETS_ROOT="${ROOT}" "${node_bin}" --experimental-strip-types --no-warnings --test-name-pattern="${pat}" clients/web/tests/invariants_cdp.test.ts)
    fi
  fi
}

run_node_ui_suites() {
  local node_bin=""
  node_bin="$(resolve_node_bin || true)"
  if [[ -z "${node_bin}" ]]; then
    if [[ "${IMP_REQUIRE_CDP:-0}" == "1" ]]; then
      echo "  ✗ node not found in PATH while IMP_REQUIRE_CDP=1 (set NODE_BIN to run *.test.ts)" >&2
      return 1
    fi
    echo "  ⚠ node not found in PATH; skipping Node UI tests (set NODE_BIN to run *.test.ts)"
    return 0
  fi
  local ts_tests=()
  local f
  for f in "$@"; do
    [[ -f "${ROOT}/${f}" ]] && ts_tests+=("${f}")
  done
  if [[ "${#ts_tests[@]}" -eq 0 ]]; then
    return 0
  fi
  echo "  ▶ Running ${#ts_tests[@]} Node UI test file(s) with IMP_REQUIRE_CDP=${IMP_REQUIRE_CDP:-0}"
  local f
  for f in "${ts_tests[@]}"; do
    (cd "${ROOT}" && IMP_UI_ASSETS_ROOT="${ROOT}" "${node_bin}" --experimental-strip-types --no-warnings "${f}")
  done
}

run_full_ui_cdp_suite() {
  local extra_args=("$@")
  export IMP_REQUIRE_CDP=1
  local active_targets=()
  local t
  for t in "${FULL_UI_CDP_TESTS[@]}"; do
    if [[ "${INCLUDE_QUARANTINED:-0}" == "1" ]] || ! is_quarantined_cdp_target "${t}"; then
      active_targets+=("${t}")
    fi
  done
  warn_quarantined_targets
  echo "=== [Stage 2: Full-UI Headless Chrome CDP Suite] IMP_REQUIRE_CDP=1 across ${#active_targets[@]} active CDP target(s) ==="
  cd "${ROOT}"
  run_ui_invariant_gate ""
  cargo build "${OFFLINE_FLAG[@]}" -p impromptu_store --features sqlite --bin impromptu-store
  cargo build "${OFFLINE_FLAG[@]}" -p impromptu_swarm --features store --bin impromptu-swarm
  cargo build "${OFFLINE_FLAG[@]}" -p impromptu_services --bin impromptu-rbac
  local test_flags=()
  for t in "${active_targets[@]}"; do
    test_flags+=(--test "$t")
  done
  local sep_args=()
  if [[ "${#extra_args[@]}" -eq 0 ]]; then
    sep_args=(-- --test-threads=1)
  else
    sep_args=(-- "${extra_args[@]}")
  fi
  cargo test "${OFFLINE_FLAG[@]}" -p impromptu_ui "${test_flags[@]}" "${sep_args[@]}"
  if [[ "${#extra_args[@]}" -eq 0 ]]; then
    local ts_roots=("${ROOT}/clients/web/tests" "${ROOT}/packages")
    if [[ -d "${ROOT}/agent/ui" ]]; then
      ts_roots+=("${ROOT}/agent/ui")
    fi
    local all_ts=()
    while IFS= read -r tf; do
      all_ts+=("${tf#${ROOT}/}")
    done < <(find "${ts_roots[@]}" -path "*/tests/*.test.ts" | sort)
    run_node_ui_suites "${all_ts[@]}"
  fi
  echo "  ✓ Full-UI headless Chrome CDP suite passed (${#active_targets[@]} target(s) verified, 0 skipped)"
}

run_feature_ui_cdp_suite() {
  local targets_csv="$1"
  shift
  local extra_args=("$@")
  export IMP_REQUIRE_CDP=1
  cd "${ROOT}"
  run_ui_invariant_gate "${CHANGED_LIST:-}"
  cargo build "${OFFLINE_FLAG[@]}" -p impromptu_store --features sqlite --bin impromptu-store
  cargo build "${OFFLINE_FLAG[@]}" -p impromptu_swarm --features store --bin impromptu-swarm
  cargo build "${OFFLINE_FLAG[@]}" -p impromptu_services --bin impromptu-rbac
  local test_flags=()
  local active_csv=()
  local skipped_q=()
  IFS=',' read -r -a target_arr <<< "${targets_csv}"
  for t in "${target_arr[@]}"; do
    [[ -z "$t" ]] && continue
    if [[ "${INCLUDE_QUARANTINED:-0}" == "1" ]] || ! is_quarantined_cdp_target "${t}"; then
      test_flags+=(--test "$t")
      active_csv+=("$t")
    else
      skipped_q+=("$t")
    fi
  done
  if [[ "${#skipped_q[@]}" -gt 0 ]]; then
    warn_quarantined_targets
  fi
  local sep_args=()
  if [[ "${#extra_args[@]}" -eq 0 ]]; then
    sep_args=(-- --test-threads=1)
  else
    sep_args=(-- "${extra_args[@]}")
  fi
  echo "=== [Stage 2: Feature Headless Chrome CDP Suite] IMP_REQUIRE_CDP=1 targets=${active_csv[*]} ==="
  cargo test "${OFFLINE_FLAG[@]}" -p impromptu_ui "${test_flags[@]}" "${sep_args[@]}"
  if [[ "${#extra_args[@]}" -eq 0 ]]; then
    local feat_ts=()
    while IFS= read -r cf; do
      if [[ "${cf}" == agent/ui/* || "${cf}" == packages/*/ui/* ]]; then
        local plug_dir="${cf%%/ui/*}/ui/tests"
        if [[ -d "${ROOT}/${plug_dir}" ]]; then
          while IFS= read -r tf; do
            feat_ts+=("${tf#${ROOT}/}")
          done < <(find "${ROOT}/${plug_dir}" -maxdepth 2 -name "*.test.ts" | sort)
        fi
        if [[ "${cf}" != */tests/* && ( "${cf}" == *.ts || "${cf}" == *.js ) ]]; then
          feat_ts+=("clients/web/tests/multitab_budget_cdp.test.ts")
          feat_ts+=("packages/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts")
        fi
      elif [[ "${cf}" == clients/web/core/* || "${cf}" == clients/web/src/* ]]; then
        if [[ "${cf}" != *.md && "${cf}" != *.css ]]; then
          feat_ts+=("clients/web/tests/multitab_budget_cdp.test.ts")
          feat_ts+=("packages/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts")
        fi
      elif [[ "${cf}" == clients/web/tests/*.test.ts ]]; then
        feat_ts+=("${cf}")
      fi
    done <<< "${CHANGED_LIST:-}"
    if [[ "${#feat_ts[@]}" -gt 0 ]]; then
      mapfile -t feat_ts < <(printf '%s\n' "${feat_ts[@]}" | sort -u)
      run_node_ui_suites "${feat_ts[@]}"
    fi
  fi
  echo "  ✓ Feature headless Chrome CDP suite passed (IMP_REQUIRE_CDP=1)"
}

MODE=""
FAST=0
INCLUDE_QUARANTINED=0
REQUIRE_CDP_EXPLICIT="${IMP_REQUIRE_CDP:-0}"
CHANGED_FILES_ARG=""
POSITIONAL=()

usage() {
  cat <<'EOF'
Usage: tools/verify/test.sh [OPTIONS] [TARGET] [EXTRA_CARGO_ARGS...]

Options:
  --fast                  Inner-loop mode: run only affected crate/UI tests (from
                          TARGET or changed files), skipping unrelated crates, workspace
                          bin rebuilds, CLI smoke loops, and pre_push_audit.sh
  --ui                    Run feature-scoped (or full) headless Chrome CDP UI suite
  --full-ui               Run all active headless Chrome CDP UI targets
  --include-quarantined   Include quarantined CDP targets
  --require-cdp           Enforce IMP_REQUIRE_CDP=1
  --changed-file <path>   Specify changed file(s) for crate/UI scoping (repeatable)
  -h, --help              Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --fast)
      FAST=1
      shift
      ;;
    --ui)
      MODE="ui"
      shift
      ;;
    --full-ui)
      MODE="full-ui"
      shift
      ;;
    --include-quarantined)
      INCLUDE_QUARANTINED=1
      shift
      ;;
    --require-cdp)
      export IMP_REQUIRE_CDP=1
      REQUIRE_CDP_EXPLICIT=1
      shift
      ;;
    --changed-file)
      if [[ $# -lt 2 ]]; then
        echo "  ✗ --changed-file requires a path argument" >&2
        exit 2
      fi
      if [[ -n "${CHANGED_FILES_ARG}" ]]; then
        CHANGED_FILES_ARG="${CHANGED_FILES_ARG},$2"
      else
        CHANGED_FILES_ARG="$2"
      fi
      shift 2
      ;;
    --snapshot-tmp)
      if [[ $# -lt 3 ]]; then
        echo "  ✗ --snapshot-tmp requires <dir> <out_file>" >&2
        exit 2
      fi
      snapshot_tmp_artifacts "$2" "$3"
      exit 0
      ;;
    --check-tmp-orphans)
      if [[ $# -lt 3 ]]; then
        echo "  ✗ --check-tmp-orphans requires <before_file> <dir>" >&2
        exit 2
      fi
      check_tmp_orphans "$2" "$3"
      exit $?
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      POSITIONAL+=("$@")
      break
      ;;
    *)
      POSITIONAL+=("$1")
      shift
      ;;
  esac
done

snapshot_tmp_artifacts /tmp "${TMP_BEFORE_SNAP}"

if [[ "${MODE}" == "full-ui" ]]; then
  run_full_ui_cdp_suite "${POSITIONAL[@]}"
  check_tmp_orphans "${TMP_BEFORE_SNAP}" /tmp
  exit 0
fi

if [[ "${MODE}" == "ui" ]]; then
  CHANGED_LIST="$(collect_changed_files "${CHANGED_FILES_ARG}")"
  UI_CLASS="$(classify_ui_changes "${CHANGED_LIST}")"
  if [[ "${UI_CLASS}" == "full" ]]; then
    run_full_ui_cdp_suite "${POSITIONAL[@]}"
  elif [[ "${UI_CLASS}" == feature:* ]]; then
    run_feature_ui_cdp_suite "${UI_CLASS#feature:}" "${POSITIONAL[@]}"
  else
    run_feature_ui_cdp_suite "ui_cdp_core_test,ui_cdp_feedback_test,ui_cdp_layout_test" "${POSITIONAL[@]}"
  fi
  check_tmp_orphans "${TMP_BEFORE_SNAP}" /tmp
  exit 0
fi

TARGET="${POSITIONAL[0]:-}"
if [[ -n "${TARGET}" ]]; then
  EXTRA_ARGS=("${POSITIONAL[@]:1}")
  cd "${ROOT}"
  if [[ "${TARGET}" == -* ]]; then
    echo "=== [Tier 0: Targeted test] Running cargo test ${TARGET} ${EXTRA_ARGS[*]} ==="
    cargo test "${OFFLINE_FLAG[@]}" "${TARGET}" "${EXTRA_ARGS[@]}"
  elif [[ -e "${ROOT}/${TARGET}" || -e "${TARGET}" ]]; then
    TARGET_REL="${TARGET#${ROOT}/}"
    TARGET_REL="${TARGET_REL#./}"
    if [[ "${TARGET_REL}" == clients/web/* || "${TARGET_REL}" == agent/ui/* || "${TARGET_REL}" =~ ^packages/[^/]+/ui/ ]]; then
      run_ui_invariant_gate "${TARGET_REL}"
    fi
    IFS='|' read -r OWNING_PKG TEST_TARGET CRATE_REL <<< "$(resolve_owning_crate_for_path "${TARGET}")"
    if [[ -n "${TEST_TARGET}" && -n "${OWNING_PKG}" ]]; then
      if [[ "${OWNING_PKG}" == "impromptu_ui" && "${TEST_TARGET}" != "ui_test" && "${TEST_TARGET}" != "health_probes_test" ]]; then
        export IMP_REQUIRE_CDP=1
      fi
      maybe_build_store_bin_for_pkgs "${OWNING_PKG}"
      echo "=== [Tier 0: Targeted integration test] Running cargo test -p ${OWNING_PKG} --test ${TEST_TARGET} ${EXTRA_ARGS[*]} ==="
      run_cargo_test_for_pkg "${OWNING_PKG}" --test "${TEST_TARGET}" "${EXTRA_ARGS[@]}"
    elif [[ "${OWNING_PKG}" == "impromptu_ui" ]]; then
      if [[ "${FAST}" == "1" && "${REQUIRE_CDP_EXPLICIT}" != "1" ]]; then
        echo "=== [Tier 0 (--fast): Scoped UI unit/probe tests] Running cargo test -p impromptu_ui --lib --bins --test ui_test --test health_probes_test ${EXTRA_ARGS[*]} ==="
        run_cargo_test_for_pkg impromptu_ui --lib --bins --test ui_test --test health_probes_test "${EXTRA_ARGS[@]}"
      else
        export IMP_REQUIRE_CDP=1
        maybe_build_store_bin_for_pkgs impromptu_ui
        echo "=== [Tier 0: Targeted crate] Running cargo test -p impromptu_ui ${EXTRA_ARGS[*]} ==="
        run_cargo_test_for_pkg impromptu_ui "${EXTRA_ARGS[@]}"
      fi
    elif [[ -n "${OWNING_PKG}" ]]; then
      maybe_build_store_bin_for_pkgs "${OWNING_PKG}"
      echo "=== [Tier 0: Targeted crate (${TARGET} -> ${OWNING_PKG})] Running cargo test -p ${OWNING_PKG} ${EXTRA_ARGS[*]} ==="
      run_cargo_test_for_pkg "${OWNING_PKG}" "${EXTRA_ARGS[@]}"
    else
      echo "=== [Tier 0: Non-Rust target '${TARGET}'] Running Stage 0 doctor check ==="
      "${SCRIPT_DIR}/doctor.sh" --strict
    fi
  elif cargo metadata --no-deps --format-version 1 2>/dev/null | python3 -c "
import json, sys
meta = json.load(sys.stdin)
names = {p['name'] for p in meta.get('packages', [])}
sys.exit(0 if sys.argv[1] in names else 1)
" "${TARGET}"; then
    if [[ "${TARGET}" == "impromptu_ui" ]]; then
      if [[ "${FAST}" == "1" && "${REQUIRE_CDP_EXPLICIT}" != "1" ]]; then
        echo "=== [Tier 0 (--fast): Scoped UI unit/probe tests] Running cargo test -p impromptu_ui --lib --bins --test ui_test --test health_probes_test ${EXTRA_ARGS[*]} ==="
        run_cargo_test_for_pkg impromptu_ui --lib --bins --test ui_test --test health_probes_test "${EXTRA_ARGS[@]}"
      else
        export IMP_REQUIRE_CDP=1
        maybe_build_store_bin_for_pkgs impromptu_ui
        echo "=== [Tier 0: Targeted package] Running cargo test -p ${TARGET} ${EXTRA_ARGS[*]} ==="
        run_cargo_test_for_pkg "${TARGET}" "${EXTRA_ARGS[@]}"
      fi
    else
      maybe_build_store_bin_for_pkgs "${TARGET}"
      echo "=== [Tier 0: Targeted package] Running cargo test -p ${TARGET} ${EXTRA_ARGS[*]} ==="
      run_cargo_test_for_pkg "${TARGET}" "${EXTRA_ARGS[@]}"
    fi
  else
    echo "=== [Tier 0: Targeted test filter] Running cargo test --workspace ${TARGET} ${EXTRA_ARGS[*]} ==="
    cargo test "${OFFLINE_FLAG[@]}" --workspace "${TARGET}" "${EXTRA_ARGS[@]}"
  fi
  echo "  ✓ Targeted test passed: ${TARGET}"
  check_tmp_orphans "${TMP_BEFORE_SNAP}" /tmp
  exit 0
fi

run_imp_zero_pkg_guard() {
  if [[ ! -f "${ROOT}/imp/Cargo.toml" ]]; then
    return 0
  fi
  echo "  ▶ [Guardrail 3 / T-PKG-02] Checking impromptu --no-default-features (0 plugin/package crates)"
  local -a lock_flag=()
  if [[ -f "${ROOT}/Cargo.lock" ]]; then
    lock_flag=(--locked)
  fi
  cargo check "${OFFLINE_FLAG[@]}" "${lock_flag[@]}" -p impromptu --no-default-features
  local tree_out leaked item
  tree_out="$(cargo tree "${OFFLINE_FLAG[@]}" "${lock_flag[@]}" -p impromptu --no-default-features -e normal --prefix none --format '{p}')"
  leaked="$(printf '%s\n' "${tree_out}" | awk '{print $1}' | grep -E '^impromptu_' | grep -vx 'impromptu_core' | sort -u || true)"
  if [[ -n "${leaked}" ]]; then
    echo "  ✗ impromptu --no-default-features linked unexpected plugin/package crate(s):" >&2
    while IFS= read -r item; do
      [[ -z "${item}" ]] && continue
      echo "      - ${item}" >&2
    done <<< "${leaked}"
    return 1
  fi
  echo "  ✓ impromptu --no-default-features check passed (0 plugin/package crates linked)"
}

CHANGED_LIST="$(collect_changed_files "${CHANGED_FILES_ARG}")"
UI_CLASS="$(classify_ui_changes "${CHANGED_LIST}")"

if [[ "${FAST}" == "1" ]]; then
  echo "=== [Stage 2 (--fast): Scoped tests] ==="
  echo "  ✓ XDG_STATE_HOME isolated to ${XDG_STATE_HOME}"
  HAS_CODE=0
  ROOT_MANIFEST=0
  PKGS=""
  IFS='|' read -r HAS_CODE ROOT_MANIFEST PKGS <<< "$(map_changed_files_to_crates "${CHANGED_LIST}")"
  read -r -a AFFECTED_PKGS <<< "${PKGS}"

  if [[ -n "${CHANGED_LIST}" && "${#AFFECTED_PKGS[@]}" -eq 0 && "${UI_CLASS}" == "none" && "${HAS_CODE}" == "0" ]]; then
    echo "  ✓ Docs/skills/scripts-only diff detected; skipping Cargo/CDP suite and running doctor.sh --strict"
    "${SCRIPT_DIR}/doctor.sh" --strict
    check_tmp_orphans "${TMP_BEFORE_SNAP}" /tmp
    echo "  ✓ Stage 2 (--fast) passed"
    exit 0
  fi

  cd "${ROOT}"
  if [[ "${#AFFECTED_PKGS[@]}" -gt 0 && "${ROOT_MANIFEST}" == "0" ]]; then
    maybe_build_store_bin_for_pkgs "${AFFECTED_PKGS[@]}"
    HAS_UI_PKG=0
    NON_UI_PKGS=()
    for pkg in "${AFFECTED_PKGS[@]}"; do
      if [[ "${pkg}" == "impromptu_ui" ]]; then
        HAS_UI_PKG=1
      else
        NON_UI_PKGS+=("${pkg}")
      fi
    done
    for pkg in "${NON_UI_PKGS[@]}"; do
      echo "  [fast] Running cargo test -p ${pkg}"
      run_cargo_test_for_pkg "${pkg}"
      if [[ "${pkg}" == "impromptu" ]]; then
        run_imp_zero_pkg_guard
      fi
    done
    if [[ "${HAS_UI_PKG}" == "1" || "${UI_CLASS}" != "none" ]]; then
      if [[ "${UI_CLASS}" == "full" || "${REQUIRE_CDP_EXPLICIT}" == "1" ]]; then
        export IMP_REQUIRE_CDP=1
        run_full_ui_cdp_suite
      elif [[ "${UI_CLASS}" == feature:* ]]; then
        export IMP_REQUIRE_CDP=1
        cargo test "${OFFLINE_FLAG[@]}" -p impromptu_ui --features bin-assets --lib --bins --test ui_test --test health_probes_test
        run_feature_ui_cdp_suite "${UI_CLASS#feature:}"
      else
        echo "  [fast] Running cargo test -p impromptu_ui --features bin-assets --lib --bins --test ui_test --test health_probes_test (CDP skipped: UI_CLASS=none)"
        cargo test "${OFFLINE_FLAG[@]}" -p impromptu_ui --features bin-assets --lib --bins --test ui_test --test health_probes_test
      fi
    fi
    echo "  ✓ Stage 2 (--fast) passed (${#AFFECTED_PKGS[@]} affected crate(s))"
    check_tmp_orphans "${TMP_BEFORE_SNAP}" /tmp
    exit 0
  fi

  echo "  [fast] Running workspace Rust unit/integration tests (skipping bin rebuilds, CLI smoke loops, pre-push audit, and non-affected CDP)"
  cargo build -q "${OFFLINE_FLAG[@]}" -p impromptu_store --features sqlite --bin impromptu-store
  cargo build -q "${OFFLINE_FLAG[@]}" -p impromptu_swarm --features store --bin impromptu-swarm
  cargo build -q "${OFFLINE_FLAG[@]}" -p impromptu_services --bin impromptu-rbac
  cargo test "${OFFLINE_FLAG[@]}" --workspace --exclude impromptu_ui
  cargo test "${OFFLINE_FLAG[@]}" -p impromptu_swarm --features store
  run_imp_zero_pkg_guard
  if [[ "${UI_CLASS}" == "full" || "${REQUIRE_CDP_EXPLICIT}" == "1" ]]; then
    export IMP_REQUIRE_CDP=1
    run_full_ui_cdp_suite
  elif [[ "${UI_CLASS}" == feature:* ]]; then
    cargo test "${OFFLINE_FLAG[@]}" -p impromptu_ui --features bin-assets --lib --bins --test ui_test --test health_probes_test
    run_feature_ui_cdp_suite "${UI_CLASS#feature:}"
  else
    cargo test "${OFFLINE_FLAG[@]}" -p impromptu_ui --features bin-assets --lib --bins --test ui_test --test health_probes_test
  fi
  check_tmp_orphans "${TMP_BEFORE_SNAP}" /tmp
  echo "  ✓ Stage 2 (--fast) passed"
  exit 0
fi

echo "=== [Stage 2: Automated tests] Running workspace test suite & CLI contracts ==="
echo "  ✓ XDG_STATE_HOME isolated to ${XDG_STATE_HOME}"

if [[ "${UI_CLASS}" != "none" ]]; then
  export IMP_REQUIRE_CDP=1
  echo "  ✓ UI change detected (${UI_CLASS}): enforcing IMP_REQUIRE_CDP=1"
  run_ui_invariant_gate "${CHANGED_LIST}"
elif [[ "${REQUIRE_CDP_EXPLICIT}" == "1" ]]; then
  export IMP_REQUIRE_CDP=1
  echo "  ✓ CDP explicitly required (IMP_REQUIRE_CDP=1)"
else
  echo "  ✓ UI unchanged (UI_CLASS=none): skipping headless Chrome CDP suites (pass --ui or --full-ui to run)"
fi

NO_FAIL_FAST_FLAG=()
if [[ "${CI:-}" == "true" ]]; then
  # Surface every failing target in one CI run instead of stopping at the first.
  NO_FAIL_FAST_FLAG=(--no-fail-fast)
fi
TEST_RC=0
run_stage_cargo_test() {
  local rc=0
  cargo test "${OFFLINE_FLAG[@]}" "${NO_FAIL_FAST_FLAG[@]}" "$@" || rc=$?
  if (( rc != 0 )); then
    TEST_RC="${rc}"
    [[ "${CI:-}" == "true" ]] || exit "${rc}"
  fi
}

cd "${ROOT}"
# Unify sqlite and store features in one workspace build and test pass instead
# of recompiling store/swarm under separate per-crate feature sets.
STAGE2_WORKSPACE_FEATURES="impromptu_store/sqlite,impromptu_swarm/store"
cargo build "${OFFLINE_FLAG[@]}" --workspace --bins --features "${STAGE2_WORKSPACE_FEATURES}"
run_stage_cargo_test --workspace --exclude impromptu_ui --features "${STAGE2_WORKSPACE_FEATURES}"
if ! run_imp_zero_pkg_guard; then
  TEST_RC=1
  [[ "${CI:-}" == "true" ]] || exit 1
fi

UI_STAGE_FLAGS=(
  --lib --bins
  --test ui_test
  --test health_probes_test
  --test ui_cdp_feedback_test
  --test ui_cdp_layout_test
  --test impromptu_ui_test
  --test static_host_test
  --test shell_http2_cache_test
  --test device_auth_test
  --test tailscale_test
  --test speech2text_api_test
)
if [[ "${UI_CLASS}" == feature:* && "${INCLUDE_QUARANTINED}" != "1" ]]; then
  # When only a specific UI feature changed, run its mapped CDP targets + ui_test
  # rather than skipping UI verification; full refactors run all FULL_UI_CDP_TESTS.
  IFS=',' read -r -a feat_arr <<< "${UI_CLASS#feature:}"
  for t in "${FULL_UI_CDP_TESTS[@]}"; do
    for ft in "${feat_arr[@]}"; do
      if [[ "${t}" == "${ft}" ]] && ! is_quarantined_cdp_target "${t}"; then
        UI_STAGE_FLAGS+=(--test "${t}")
        break
      fi
    done
  done
  warn_quarantined_targets
elif [[ "${UI_CLASS}" == "full" || "${REQUIRE_CDP_EXPLICIT}" == "1" ]]; then
  for t in "${FULL_UI_CDP_TESTS[@]}"; do
    if [[ "${INCLUDE_QUARANTINED}" == "1" ]] || ! is_quarantined_cdp_target "${t}"; then
      UI_STAGE_FLAGS+=(--test "${t}")
    fi
  done
  warn_quarantined_targets
fi
run_stage_cargo_test -p impromptu_ui --features bin-assets "${UI_STAGE_FLAGS[@]}" -- --test-threads=1
if (( TEST_RC != 0 )); then
  exit "${TEST_RC}"
fi
echo "  ✓ workspace & single-pass UI tests passed"

# Reuse the imp binary built above so CLI checks do not recompile -p impromptu
# under a separate feature-unification set.
IMP_BUILT_BIN="${CARGO_TARGET_DIR:-${ROOT}/target}/debug/imp"
run_imp_cli() {
  if [[ -z "${CARGO_BUILD_TARGET:-}" && -x "${IMP_BUILT_BIN}" ]]; then
    "${IMP_BUILT_BIN}" "$@"
  else
    cargo run -q "${OFFLINE_FLAG[@]}" -p impromptu --bin imp -- "$@"
  fi
}

IMP_HELP="$(run_imp_cli --help)"
for subcmd in up down status upgrade state ui agent pair secret pkg; do
  if ! echo "${IMP_HELP}" | grep -qE "^[[:space:]]+${subcmd}([[:space:]]|$)"; then
    echo "  ✗ imp --help missing expected subcommand '${subcmd}'" >&2
    exit 1
  fi
done
for hidden_subcmd in plugin serve; do
  if echo "${IMP_HELP}" | grep -qE "^[[:space:]]+${hidden_subcmd}([[:space:]]|$)"; then
    echo "  ✗ imp --help still exposes removed/hidden subcommand '${hidden_subcmd}'" >&2
    exit 1
  fi
done
run_imp_cli -v --help >/dev/null
run_imp_cli --verbose --help >/dev/null
SCHEMA_OUT="$(run_imp_cli pkg schema)"
if ! echo "${SCHEMA_OUT}" | python3 -c "import json, sys; d = json.load(sys.stdin); assert isinstance(d, dict) and d"; then
  echo "  ✗ imp pkg schema did not emit valid JSON schema object" >&2
  exit 1
fi
COMPAT_OUT="$(run_imp_cli pkg compat --all --json)"
if ! echo "${COMPAT_OUT}" | python3 -c "import json, sys; d = json.load(sys.stdin); assert d.get('ok') is True and d.get('schema_compatible') is True"; then
  echo "  ✗ imp pkg compat --all --json failed" >&2
  exit 1
fi
echo "  ✓ imp CLI flags, subcommands, and pkg schema/compat contracts validated"

VIEWS_SKILL_TEST="${ROOT}/tools/verify/test_views_skill.py"
if [[ -f "${VIEWS_SKILL_TEST}" ]]; then
  python3 "${VIEWS_SKILL_TEST}"
  echo "  ✓ views skill scaffold, validator & UX lint tests passed"
fi

CLOUD_TEMPLATES_SH="${ROOT}/tools/verify/verify_cloud_templates.sh"
if [[ -x "${CLOUD_TEMPLATES_SH}" && -d "${ROOT}/tools/deploy/cloud" ]]; then
  "${CLOUD_TEMPLATES_SH}" --root "${ROOT}" --self-test
  echo "  ✓ Tier 1 cloud template, schema & mutation self-tests passed"
fi

CLOUD_1GIB_E2E_SH="${ROOT}/tools/verify/verify_cloud_1gib_e2e.sh"
if [[ -x "${CLOUD_1GIB_E2E_SH}" && -d "${ROOT}/tools/deploy/cloud" ]]; then
  IMP_BUILT_BIN="${CARGO_TARGET_DIR:-${ROOT}/target}/debug/imp"
  if [[ -x "${IMP_BUILT_BIN}" ]]; then
    "${CLOUD_1GIB_E2E_SH}" --root "${ROOT}" --imp-bin "${IMP_BUILT_BIN}"
  else
    "${CLOUD_1GIB_E2E_SH}" --root "${ROOT}"
  fi
  echo "  ✓ Tier 1 hermetic 1 GiB cloud E2E verification passed"
fi

AUDIT_SH="${ROOT}/tools/verify/pre_push_audit.sh"
if [[ -x "${AUDIT_SH}" ]]; then
  IMP_UI_ASSETS_ROOT="${ROOT}" "${AUDIT_SH}" --root "${ROOT}" --skip-tests
fi

check_tmp_orphans "${TMP_BEFORE_SNAP}" /tmp
echo "  ✓ Stage 2 test suite passed"
