#!/usr/bin/env bash
# Tier 1 hermetic 1 GiB RAM-bounded cloud E2E verifier
# (specs/cloud.md §7.1.3, INV-CLOUD-01, INV-CLOUD-02, T-CLOUD-01).
#
# Executes strictly offline (zero cloud credentials, zero external network):
#   1. Enforces a 1 GiB RAM (1073741824 B) + 2 GiB swap (2147483648 B) memory
#      envelope via `systemd-run --user --scope` (or root `systemd-run --scope`)
#      cgroup v2 when delegated/available, falling back to `ulimit -d` +
#      explicit per-process `RLIMIT_AS` containment and printing an explicit
#      structured JSON receipt when unprivileged (use `--require-cgroup` to
#      fail closed if cgroup v2 cannot be enforced).
#   2. Scrubs `cargo`, `rustc`, `gcc`, `cc`, `g++`, `clang`, `npm`, `node` from
#      the bootstrap `PATH` and validates the rendered `cloud-init` 1 GiB
#      profile (256 MiB zram prio 100, 2 GiB 0600 `/var/swap/impromptu.swap`
#      prio 10, zero-compile, `NoNewPrivileges=yes`, `CapabilityBoundingSet=`,
#      strict `0700`/`0600` layout under `config/`, `auth/`, `secrets/`,
#      `provider-homes/{claude,codex,agy,gemini,opencode}/`, non-root UID).
#   3. Runs the real extracted `/usr/local/libexec/impromptu-install-release.sh`
#      against a local mock HTTPS server (TLS 1.2+, ephemeral Ed25519 key):
#      - Rejects 1-bit flipped `SHA256SUMS.sig` (0 files, no `slots/current`).
#      - Rejects valid signature over mismatched tarball SHA-256.
#      - Rejects tarball containing `../` traversal and symlink entries.
#      - Rejects plain `http://` `IMP_RELEASE_BASE_URL`.
#      - Installs a validly signed `--format=ustar` archive (wrapping the real
#        `imp` binary when available, or a minimal `--version` stub with
#        explicit degraded receipt when `--imp-bin` is absent; use
#        `--require-imp` to require a real `imp` binary).
#   4. When PostgreSQL 16 (`initdb`/`pg_ctl`/`psql`) is installed, boots an
#      isolated ephemeral cluster with `tools/deploy/cloud/postgresql-1gib.conf` and
#      asserts `SHOW` matches `shared_buffers=128MB`, `work_mem=4MB`,
#      `maintenance_work_mem=32MB`, `max_connections=20`,
#      `listen_addresses=127.0.0.1`, `password_encryption=scram-sha-256`
#      (otherwise emits explicit degraded receipt; `--require-postgres` fails).
#   5. When a real `imp` binary is present, boots `imp up --supervised` on an
#      ephemeral loopback port (never touching live 7700/7701/7710), polls
#      `GET /readyz == 200`, verifies combined idle RSS <= 600 MiB, exercises
#      a bounded transient 450 MiB child allocation (asserting containment
#      while `imp` and PostgreSQL keep their original PIDs and 0 OOM kills),
#      and verifies cgroup `memory.events` `oom_kill == 0` when in cgroup v2.
#   6. With `--run-cargo-suites`, also runs the targeted cloud integration test
#      targets (pairing, loopback OAuth, mirror/migrate, upgrade, drift, auth).
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
PYTHON_BIN="${PYTHON3_BIN:-python3}"

MEM_MAX_BYTES=1073741824      # 1 GiB
SWAP_MAX_BYTES=2147483648     # 2 GiB
IDLE_RSS_MAX_MIB=600
PEAK_RSS_MAX_MIB=850

IMP_BIN="${IMP_BIN:-}"
REQUIRE_CGROUP=0
REQUIRE_POSTGRES=0
REQUIRE_IMP=0
RUN_CARGO_SUITES=0
RECEIPT_PATH=""
INSIDE_SCOPE="${IMP_CLOUD_1GIB_INSIDE_SCOPE:-0}"
MEM_MODE="${IMP_CLOUD_1GIB_MEM_MODE:-}"
MEM_REASON="${IMP_CLOUD_1GIB_MEM_REASON:-}"

usage() {
  cat <<'EOF'
Usage: tools/verify/verify_cloud_1gib_e2e.sh [OPTIONS]

Options:
  --root <dir>         Repository root (default: repo root)
  --imp-bin <path>     Path to prebuilt `imp` binary (default: $IMP_BIN or
                       $CARGO_TARGET_DIR/debug/imp if executable)
  --receipt <path>     Write structured JSON receipt to <path>
  --require-cgroup     Fail closed if 1 GiB cgroup v2 scope cannot be enforced
  --require-postgres   Fail closed if PostgreSQL (initdb/pg_ctl/psql) is absent
  --require-imp        Fail closed if no prebuilt `imp` binary is available
  --run-cargo-suites   Also run targeted C2-C7 Cargo integration test suites
                       (executed outside the 1 GiB scope so rustc is not capped)
  -h, --help           Show this help message
EOF
}

ORIG_ARGS=("$@")
while [[ $# -gt 0 ]]; do
  case "$1" in
    --root)
      [[ $# -ge 2 ]] || { echo "error: --root requires a directory" >&2; exit 2; }
      ROOT="$(cd "$2" && pwd)"
      shift 2
      ;;
    --imp-bin)
      [[ $# -ge 2 ]] || { echo "error: --imp-bin requires a path" >&2; exit 2; }
      IMP_BIN="$2"
      shift 2
      ;;
    --receipt)
      [[ $# -ge 2 ]] || { echo "error: --receipt requires a path" >&2; exit 2; }
      RECEIPT_PATH="$2"
      shift 2
      ;;
    --require-cgroup)
      REQUIRE_CGROUP=1
      shift
      ;;
    --require-postgres)
      REQUIRE_POSTGRES=1
      shift
      ;;
    --require-imp)
      REQUIRE_IMP=1
      shift
      ;;
    --run-cargo-suites)
      RUN_CARGO_SUITES=1
      shift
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

CLOUD_DIR="${ROOT}/tools/deploy/cloud"
if [[ ! -d "${CLOUD_DIR}" ]]; then
  echo "error: missing ${CLOUD_DIR}" >&2
  exit 1
fi

if [[ -z "${IMP_BIN}" ]]; then
  for cand in \
    "${CARGO_TARGET_DIR:-${ROOT}/target}/debug/imp" \
    "${CARGO_TARGET_DIR:-${ROOT}/target}/release/imp"; do
    if [[ -x "${cand}" ]]; then
      IMP_BIN="${cand}"
      break
    fi
  done
fi

run_cargo_suites() {
  # shellcheck source=_cargo_env.sh
  source "${SCRIPT_DIR}/_cargo_env.sh"
  scope_cargo_target_dir "${ROOT}"
  local -a offline_flag=()
  if [[ "${CARGO_OFFLINE:-0}" == "1" ]]; then
    offline_flag=(--offline)
  fi
  (
    cd "${ROOT}"
    unset IMP_UI_ASSETS_ROOT
    cargo test "${offline_flag[@]}" -p impromptu_store_http --test cloud_pairing_test
    cargo test "${offline_flag[@]}" -p impromptu_services --test loopback_oauth_bridge_test --test provider_auth_contract_test
    cargo test "${offline_flag[@]}" -p impromptu_postgres_store --test state_mirror_migrate_test
    cargo test "${offline_flag[@]}" -p impromptu --test cloud_upgrade_test --test cloud_contract_drift_test
  )
  echo "  ✓ targeted C2-C7 Cargo integration suites passed"
}

TMP_BASE="${TEST_TMPDIR:-${SWARM_TMP_ROOT:-${TMPDIR:-/tmp}}}"
PREP_DIR=""

# Re-exec the E2E portion inside a 1 GiB cgroup v2 scope when available,
# keeping optional --run-cargo-suites and debuginfo stripping of > 128 MiB
# unstripped debug binaries outside the scope so prep cannot OOM the 1 GiB cap.
if [[ "${INSIDE_SCOPE}" != "1" ]]; then
  CHILD_ARGS=()
  for arg in "${ORIG_ARGS[@]}"; do
    [[ "${arg}" == "--run-cargo-suites" ]] || CHILD_ARGS+=("${arg}")
  done
  if [[ -n "${IMP_BIN}" && -x "${IMP_BIN}" ]] && command -v strip >/dev/null 2>&1; then
    IMP_BIN_BYTES="$(wc -c < "${IMP_BIN}" | tr -d '[:space:]')"
    if [[ "${IMP_BIN_BYTES}" -gt $((128 * 1024 * 1024)) ]]; then
      mkdir -p "${TMP_BASE}"
      PREP_DIR="$(mktemp -d "${TMP_BASE%/}/imp-cloud-1gib-prep.XXXXXX")"
      chmod 0700 "${PREP_DIR}"
      trap '[[ -n "${PREP_DIR}" ]] && rm -rf "${PREP_DIR}"' EXIT
      if strip --strip-debug -o "${PREP_DIR}/imp-stripped" "${IMP_BIN}" >/dev/null 2>&1 \
          && [[ -f "${PREP_DIR}/imp-stripped" ]]; then
        chmod 0755 "${PREP_DIR}/imp-stripped"
        IMP_BIN="${PREP_DIR}/imp-stripped"
        CHILD_ARGS+=(--imp-bin "${IMP_BIN}")
      fi
    fi
  fi
  if [[ -f /sys/fs/cgroup/cgroup.controllers ]] && grep -qw memory /sys/fs/cgroup/cgroup.controllers \
      && command -v systemd-run >/dev/null 2>&1; then
    SCOPE_ARGS=(
      --quiet --scope
      -p "MemoryAccounting=yes"
      -p "MemoryMax=${MEM_MAX_BYTES}"
      -p "MemorySwapMax=${SWAP_MAX_BYTES}"
    )
    if [[ "$(id -u)" -eq 0 ]] && systemd-run "${SCOPE_ARGS[@]}" true >/dev/null 2>&1; then
      IMP_CLOUD_1GIB_INSIDE_SCOPE=1 \
      IMP_CLOUD_1GIB_MEM_MODE="cgroup-v2-system" \
      IMP_CLOUD_1GIB_MEM_REASON="systemd-run --scope MemoryMax=${MEM_MAX_BYTES} MemorySwapMax=${SWAP_MAX_BYTES}" \
        systemd-run "${SCOPE_ARGS[@]}" -- "$0" "${CHILD_ARGS[@]}"
      if [[ "${RUN_CARGO_SUITES}" == "1" ]]; then
        run_cargo_suites
      fi
      exit 0
    elif systemd-run --user "${SCOPE_ARGS[@]}" true >/dev/null 2>&1; then
      IMP_CLOUD_1GIB_INSIDE_SCOPE=1 \
      IMP_CLOUD_1GIB_MEM_MODE="cgroup-v2-user" \
      IMP_CLOUD_1GIB_MEM_REASON="systemd-run --user --scope MemoryMax=${MEM_MAX_BYTES} MemorySwapMax=${SWAP_MAX_BYTES}" \
        systemd-run --user "${SCOPE_ARGS[@]}" -- "$0" "${CHILD_ARGS[@]}"
      if [[ "${RUN_CARGO_SUITES}" == "1" ]]; then
        run_cargo_suites
      fi
      exit 0
    fi
  fi

  if [[ "${REQUIRE_CGROUP}" == "1" ]]; then
    echo "error: --require-cgroup set, but delegated cgroup v2 systemd-run scope is unavailable" >&2
    exit 1
  fi
  MEM_MODE="ulimit-degraded"
  MEM_REASON="unprivileged or no delegated cgroup v2 systemd-run session; applying RLIMIT_DATA=1GiB and RLIMIT_AS child cap"
fi

mkdir -p "${TMP_BASE}"
WORK_DIR="$(mktemp -d "${TMP_BASE%/}/imp-cloud-1gib.XXXXXX")"
chmod 0700 "${WORK_DIR}"
trap 'rm -rf "${WORK_DIR}"; if [[ -n "${PREP_DIR}" ]]; then rm -rf "${PREP_DIR}"; fi' EXIT

if [[ -n "${IMP_BIN}" && ! -x "${IMP_BIN}" ]]; then
  echo "error: --imp-bin '${IMP_BIN}' is not executable" >&2
  exit 1
fi
if [[ -z "${IMP_BIN}" && "${REQUIRE_IMP}" == "1" ]]; then
  echo "error: --require-imp set, but no prebuilt imp binary found" >&2
  exit 1
fi

echo "=== [Tier 1: Cloud 1 GiB E2E] memory_mode=${MEM_MODE} ==="
echo "  info: ${MEM_REASON}"

# Locate PostgreSQL 16 (or any installed initdb/pg_ctl/psql >= 16).
PG_BIN_DIR="${IMP_PG_BIN_DIR:-}"
if [[ -z "${PG_BIN_DIR}" ]]; then
  if [[ -x /usr/lib/postgresql/16/bin/initdb ]]; then
    PG_BIN_DIR="/usr/lib/postgresql/16/bin"
  elif command -v initdb >/dev/null 2>&1 && command -v pg_ctl >/dev/null 2>&1 && command -v psql >/dev/null 2>&1; then
    PG_BIN_DIR="$(dirname "$(command -v initdb)")"
  fi
fi
if [[ -z "${PG_BIN_DIR}" && "${REQUIRE_POSTGRES}" == "1" ]]; then
  echo "error: --require-postgres set, but PostgreSQL initdb/pg_ctl/psql not found" >&2
  exit 1
fi
if [[ "${REQUIRE_POSTGRES}" == "1" && "$(id -u)" -eq 0 ]]; then
  echo "error: --require-postgres set, but PostgreSQL initdb cannot run as root (uid 0)" >&2
  exit 1
fi

(
  # Apply soft 1 GiB data-segment cap (RLIMIT_DATA) inside the bounded subshell.
  # Note: RLIMIT_AS is intentionally NOT set to 1 GiB on the parent because
  # multi-threaded Rust/glibc arenas reserve virtual address space without
  # committing RSS; the transient-child probe below applies a strict RLIMIT_AS.
  ulimit -S -d $((MEM_MAX_BYTES / 1024)) 2>/dev/null || true

  "${PYTHON_BIN}" -B - \
    "${ROOT}" "${WORK_DIR}" "${MEM_MODE}" "${MEM_REASON}" \
    "${IMP_BIN}" "${PG_BIN_DIR}" "${RECEIPT_PATH}" \
    "${MEM_MAX_BYTES}" "${SWAP_MAX_BYTES}" "${IDLE_RSS_MAX_MIB}" "${PEAK_RSS_MAX_MIB}" <<'PY'
from __future__ import annotations

import functools
import hashlib
import http.server
import importlib.util
import io
import json
import os
import pathlib
import platform
import resource
import shutil
import signal
import socket
import ssl
import stat
import subprocess
import sys
import tarfile
import threading
import time
import urllib.error
import urllib.request

(
    root_s,
    work_s,
    mem_mode,
    mem_reason,
    imp_bin_s,
    pg_bin_s,
    receipt_s,
    mem_max_s,
    swap_max_s,
    idle_max_s,
    peak_max_s,
) = sys.argv[1:12]

root = pathlib.Path(root_s).resolve()
work = pathlib.Path(work_s).resolve()
cloud_dir = root / "tools" / "deploy" / "cloud"
mem_max_bytes = int(mem_max_s)
swap_max_bytes = int(swap_max_s)
idle_rss_max_mib = int(idle_max_s)
peak_rss_max_mib = int(peak_max_s)

# Detect current cgroup v2 directory (if any) and read memory.events oom_kill.
def current_cgroup_dir() -> pathlib.Path | None:
  cg = pathlib.Path("/proc/self/cgroup")
  if not cg.is_file():
    return None
  for line in cg.read_text(encoding="utf-8", errors="ignore").splitlines():
    if line.startswith("0::"):
      rel = line[3:].lstrip("/")
      p = pathlib.Path("/sys/fs/cgroup") / rel
      return p if p.is_dir() else None
  return None


def read_oom_kills(cg_dir: pathlib.Path | None) -> int | None:
  if cg_dir is None:
    return None
  ev = cg_dir / "memory.events"
  if not ev.is_file():
    return None
  try:
    for line in ev.read_text(encoding="utf-8").splitlines():
      parts = line.split()
      if len(parts) == 2 and parts[0] == "oom_kill":
        return int(parts[1])
  except OSError:
    return None
  return None


def read_rss_tree_mib(root_pids: list[int]) -> float:
  if not root_pids:
    return 0.0
  children: dict[int, list[int]] = {}
  rss_kb: dict[int, int] = {}
  proc = pathlib.Path("/proc")
  for entry in proc.iterdir():
    if not entry.name.isdigit():
      continue
    pid = int(entry.name)
    try:
      st = (entry / "status").read_text(encoding="utf-8", errors="ignore")
    except OSError:
      continue
    ppid = 0
    rss = 0
    for ln in st.splitlines():
      if ln.startswith("PPid:"):
        ppid = int(ln.split()[1])
      elif ln.startswith("VmRSS:"):
        rss = int(ln.split()[1])
    children.setdefault(ppid, []).append(pid)
    rss_kb[pid] = rss
  seen: set[int] = set()
  stack = list(root_pids)
  total_kb = 0
  while stack:
    p = stack.pop()
    if p in seen:
      continue
    seen.add(p)
    # Prefer Pss from smaps_rollup so shared .text (supervisor + child imp) and
    # PostgreSQL shared_buffers are not double-counted across worker processes.
    pss: int | None = None
    try:
      for ln in (proc / str(p) / "smaps_rollup").read_text(encoding="utf-8", errors="ignore").splitlines():
        if ln.startswith("Pss:"):
          pss = int(ln.split()[1])
          break
    except (OSError, IndexError, ValueError):
      pss = None
    total_kb += pss if pss is not None else rss_kb.get(p, 0)
    stack.extend(children.get(p, []))
  return round(total_kb / 1024.0, 2)


def pid_alive(pid: int) -> bool:
  try:
    os.kill(pid, 0)
    return True
  except OSError:
    return False


def free_loopback_port() -> int:
  with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
    s.bind(("127.0.0.1", 0))
    return int(s.getsockname()[1])


def assert_true(cond: bool, msg: str) -> None:
  if not cond:
    print(f"FAIL: {msg}", file=sys.stderr)
    sys.exit(1)


cg_dir = current_cgroup_dir() if mem_mode.startswith("cgroup-v2") else None
oom_before = read_oom_kills(cg_dir)
cg_mem_max = None
if cg_dir is not None and (cg_dir / "memory.max").is_file():
  cg_mem_max = (cg_dir / "memory.max").read_text(encoding="utf-8").strip()

# 1. Verify rendered 1 GiB cloud-init profile (swap/zram, zero-compile, systemd).
spec = importlib.util.spec_from_file_location("_imp_cloud_render", cloud_dir / "render.py")
assert spec is not None and spec.loader is not None
render = importlib.util.module_from_spec(spec)
spec.loader.exec_module(render)
_, bundle_bytes, _ = render.compute_outputs(cloud_dir, None)
bundle = json.loads(bundle_bytes.decode("utf-8"))
files_by_path = {f["path"]: f for f in bundle["files"]}

zram_cfg = files_by_path["/etc/default/zramswap"]["content"]
assert_true("SIZE=256" in zram_cfg, "zramswap must configure SIZE=256 (256 MiB)")
bootstrap_sh = files_by_path["/usr/local/libexec/impromptu-bootstrap.sh"]["content"]
for needle, desc in (
    ("268435456", "256 MiB zram disksize"),
    ("swapon --priority 100 /dev/zram0", "zram0 priority 100"),
    ("/var/swap/impromptu.swap", "2 GiB swapfile path"),
    ("bs=1M count=2048", "2 GiB swapfile size"),
    ('swapon --priority 10 "${SWAP_FILE}"', "swapfile priority 10"),
    ("unattended-upgrades", "unattended-upgrades package/service"),
):
  assert_true(needle in bootstrap_sh, f"bootstrap missing {desc}")
for tool, sub in (("cargo", "build"), ("cargo", "install"), ("rustc", ""), ("npm", "run build"), ("npm", "install")):
  forbidden = f"{tool} {sub}"
  assert_true(forbidden not in bootstrap_sh, f"bootstrap must never run on-box compile: {forbidden}")

svc_txt = (cloud_dir / "systemd" / "impromptu.service").read_text(encoding="utf-8")
for needle in ("User=imp", "NoNewPrivileges=yes", "CapabilityBoundingSet=", "UMask=0077", "MemoryMax=704M"):
  assert_true(needle in svc_txt, f"impromptu.service missing {needle}")

# 2. Create persistent directory layout & assert strict 0700/0600 permissions.
state_dir = work / "var-lib-impromptu"
state_dir.mkdir(mode=0o700)
for sub in ("config", "auth", "secrets", "provider-homes", "run", "backups", "workspaces"):
  d = state_dir / sub
  d.mkdir(mode=0o700)
  os.chmod(d, 0o700)
  assert_true(stat.S_IMODE(d.stat().st_mode) == 0o700, f"{sub} must be mode 0700")
for prov in ("claude", "codex", "agy", "gemini", "opencode"):
  d = state_dir / "provider-homes" / prov
  d.mkdir(mode=0o700)
  os.chmod(d, 0o700)
  assert_true(stat.S_IMODE(d.stat().st_mode) == 0o700, f"provider-homes/{prov} must be mode 0700")
slots_dir = state_dir / "slots"
slots_dir.mkdir(mode=0o755)

# 3. Build compiler-free PATH (no cargo/rustc/gcc/cc/g++/clang/npm/node).
clean_bin = work / "clean-bin"
clean_bin.mkdir(mode=0o755)
needed_tools = (
    "bash", "sh", "cat", "chmod", "chown", "cmp", "cp", "curl", "dirname",
    "grep", "gunzip", "gzip", "id", "install", "ln", "mkdir", "mktemp", "mv",
    "openssl", "python3", "readlink", "rm", "sha256sum", "tar", "tr", "uname",
    "wc",
)
for tool in needed_tools:
  src = shutil.which(tool)
  if src:
    os.symlink(src, clean_bin / tool)
for banned in ("cargo", "rustc", "gcc", "cc", "g++", "clang", "npm", "node"):
  assert_true(not (clean_bin / banned).exists(), f"compiler {banned} leaked into clean PATH")

# 4. Run real impromptu-install-release.sh against local mock HTTPS server.
installer_result = "skipped"
if shutil.which("openssl") and shutil.which("curl"):
  installer = work / "impromptu-install-release.sh"
  installer.write_text(files_by_path["/usr/local/libexec/impromptu-install-release.sh"]["content"], encoding="utf-8")
  os.chmod(installer, 0o755)

  machine = platform.machine()
  triple = {"x86_64": "x86_64-unknown-linux-gnu", "aarch64": "aarch64-unknown-linux-gnu"}.get(machine)
  assert_true(triple is not None, f"unsupported host arch for installer test: {machine}")
  tag = "v0.0.1-e2e.1"
  pkg_name = f"imp-{tag}-{triple}"
  archive_name = f"{pkg_name}.tar.gz"

  # Prepare minimal stub (for fast adversarial archives) and payload binary
  # (> 128 MiB debug binaries are stripped before entering the 1 GiB scope).
  stub_bin = work / "imp-stub"
  stub_bin.write_text("#!/bin/sh\necho 'imp 0.0.1-e2e.1'\n", encoding="utf-8")
  os.chmod(stub_bin, 0o755)
  payload_bin = pathlib.Path(imp_bin_s).resolve() if imp_bin_s else stub_bin

  keys_dir = work / "keys"
  keys_dir.mkdir(mode=0o700)
  priv_key = keys_dir / "ed25519.pem"
  pub_key = keys_dir / "ed25519.pub"
  tls_key = keys_dir / "tls.key"
  tls_cert = keys_dir / "tls.crt"
  subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(priv_key)], check=True, capture_output=True)
  subprocess.run(["openssl", "pkey", "-in", str(priv_key), "-pubout", "-out", str(pub_key)], check=True, capture_output=True)
  subprocess.run(
      [
          "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
          "-keyout", str(tls_key), "-out", str(tls_cert), "-days", "1",
          "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1",
      ],
      check=True,
      capture_output=True,
  )

  srv_root = work / "https-root"
  dl_dir = srv_root / "download" / tag
  dl_dir.mkdir(parents=True)

  def build_ustar(path: pathlib.Path, src_bin: pathlib.Path, *, bad_traversal: bool = False) -> None:
    with tarfile.open(path, "w:gz", format=tarfile.USTAR_FORMAT, compresslevel=1) as tf:
      tf.add(src_bin, arcname=f"{pkg_name}/bin/imp", recursive=False)
      if bad_traversal:
        ti = tarfile.TarInfo(name="../etc/cron.d/pwn")
        data = b"nope\n"
        ti.size = len(data)
        ti.mode = 0o644
        tf.addfile(ti, io.BytesIO(data))
        sym = tarfile.TarInfo(name=f"{pkg_name}/bin/evil-link")
        sym.type = tarfile.SYMTYPE
        sym.linkname = "/etc/passwd"
        tf.addfile(sym)

  def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
      for chunk in iter(lambda: fh.read(1024 * 1024), b""):
        h.update(chunk)
    return h.hexdigest()

  def sign_sums(sums_text: str, *, flip_bit: bool = False) -> None:
    sums_p = dl_dir / "SHA256SUMS"
    sig_p = dl_dir / "SHA256SUMS.sig"
    sums_p.write_text(sums_text, encoding="ascii")
    subprocess.run(
        ["openssl", "pkeyutl", "-sign", "-inkey", str(priv_key), "-rawin", "-in", str(sums_p), "-out", str(sig_p)],
        check=True,
        capture_output=True,
    )
    if flip_bit:
      raw = bytearray(sig_p.read_bytes())
      raw[0] ^= 0x01
      sig_p.write_bytes(bytes(raw))

  class _Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, fmt: str, *args: object) -> None:
      pass

  handler = functools.partial(_Quiet, directory=str(srv_root))
  httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
  ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
  ctx.minimum_version = ssl.TLSVersion.TLSv1_2
  ctx.load_cert_chain(certfile=str(tls_cert), keyfile=str(tls_key))
  httpd.socket = ctx.wrap_socket(httpd.socket, server_side=True)
  port = httpd.server_address[1]
  t = threading.Thread(target=httpd.serve_forever, daemon=True)
  t.start()

  def run_install(base_url: str) -> subprocess.CompletedProcess[str]:
    env = {
        "PATH": str(clean_bin),
        "HOME": str(work),
        "TMPDIR": str(work),
        "PYTHONDONTWRITEBYTECODE": "1",
        "CURL_CA_BUNDLE": str(tls_cert),
        "IMP_RELEASE_BASE_URL": base_url,
        "IMP_RELEASE_TAG": tag,
        "IMP_SIGNING_PUBKEY": str(pub_key),
        "IMP_SLOTS_DIR": str(slots_dir),
        "IMP_OWNER_USER": str(os.getuid()),
        "IMP_OWNER_GROUP": str(os.getgid()),
    }
    return subprocess.run([str(installer)], env=env, text=True, capture_output=True, timeout=60)

  try:
    base_https = f"https://127.0.0.1:{port}"
    arch_p = dl_dir / archive_name
    build_ustar(arch_p, stub_bin)
    stub_sha = sha256_file(arch_p)

    def no_current_slot() -> bool:
      cur = slots_dir / "current"
      return not cur.exists() and not cur.is_symlink()

    # (a) 1-bit flipped SHA256SUMS.sig
    sign_sums(f"{stub_sha}  {archive_name}\n", flip_bit=True)
    r = run_install(base_https)
    assert_true(r.returncode != 0 and no_current_slot(), "tampered SHA256SUMS.sig must fail closed")

    # (b) valid signature over mismatched SHA-256
    sign_sums(f"{'0' * 64}  {archive_name}\n")
    r = run_install(base_https)
    assert_true(r.returncode != 0 and no_current_slot(), "mismatched SHA-256 must fail closed")

    # (c) traversal + symlink tarball
    build_ustar(arch_p, stub_bin, bad_traversal=True)
    bad_sha = sha256_file(arch_p)
    sign_sums(f"{bad_sha}  {archive_name}\n")
    r = run_install(base_https)
    assert_true(r.returncode != 0 and no_current_slot(), "traversal/symlink archive must fail closed")

    # (d) plain http:// URL
    r = run_install("http://releases.example.invalid")
    assert_true(r.returncode != 0 and no_current_slot(), "plain http:// release URL must fail closed")

    # (e) valid signed ustar archive (carries the real imp binary when --imp-bin is set)
    build_ustar(arch_p, payload_bin)
    good_sha = sha256_file(arch_p)
    sign_sums(f"{good_sha}  {archive_name}\n")
    r = run_install(base_https)
    assert_true(r.returncode == 0, f"valid signed ustar install failed: {r.stderr}")
    installed_imp = slots_dir / "current" / "bin" / "imp"
    assert_true(installed_imp.is_file() and os.access(installed_imp, os.X_OK), "slots/current/bin/imp missing")
    installer_result = "passed (4 adversarial rejections + 1 valid ustar install)"
  finally:
    httpd.shutdown()
    httpd.server_close()
else:
  assert_true(False, "openssl and curl are required for mock-HTTPS installer verification")

# 5. Optional live PostgreSQL 16 verification with postgresql-1gib.conf.
pg_status = "skipped-not-installed"
pg_pid: int | None = None
pg_data = work / "pgdata"
pg_ctl = pathlib.Path(pg_bin_s) / "pg_ctl" if pg_bin_s else None
imp_proc: subprocess.Popen[str] | None = None
imp_status = "skipped-no-imp-bin"
idle_rss_mib: float | None = None
peak_rss_mib: float | None = None
transient_status = "not-run"

try:
  if pg_bin_s and os.geteuid() != 0:
    pg_bin = pathlib.Path(pg_bin_s)
    pg_sock = work / "pgsock"
    pg_sock.mkdir(mode=0o700)
    pg_port = free_loopback_port()
    subprocess.run(
        [str(pg_bin / "initdb"), "-D", str(pg_data), "-U", "postgres", "--auth-local=trust", "--auth-host=reject", "--encoding=UTF8", "--no-sync"],
        check=True,
        capture_output=True,
        timeout=60,
    )
    conf_d = pg_data / "conf.d"
    conf_d.mkdir()
    shutil.copy2(cloud_dir / "postgresql-1gib.conf", conf_d / "90-impromptu-1gib.conf")
    with (pg_data / "postgresql.conf").open("a", encoding="utf-8") as fh:
      fh.write(
          "\ninclude_dir = 'conf.d'\n"
          f"port = {pg_port}\n"
          f"unix_socket_directories = '{pg_sock}'\n"
      )
    pg_log = work / "postgres.log"
    subprocess.run(
        [str(pg_bin / "pg_ctl"), "-D", str(pg_data), "-l", str(pg_log), "-w", "start"],
        check=True,
        capture_output=True,
        timeout=60,
    )
    pg_pid = int((pg_data / "postmaster.pid").read_text(encoding="utf-8").splitlines()[0].strip())
    expected_show = {
        "shared_buffers": "128MB",
        "work_mem": "4MB",
        "maintenance_work_mem": "32MB",
        "max_connections": "20",
        "listen_addresses": "127.0.0.1",
        "password_encryption": "scram-sha-256",
    }
    for param, want in expected_show.items():
      out = subprocess.check_output(
          [str(pg_bin / "psql"), "-h", str(pg_sock), "-p", str(pg_port), "-U", "postgres", "-d", "postgres", "-Atc", f"SHOW {param};"],
          text=True,
          timeout=15,
      ).strip()
      assert_true(out == want, f"PostgreSQL SHOW {param} = {out!r} (expected {want!r})")
    pg_status = f"passed (pid={pg_pid}, port={pg_port})"
  elif pg_bin_s and os.geteuid() == 0:
    pg_status = "skipped-running-as-root"

  # 6. Optional live `imp up --supervised` /readyz + RSS check (non-root, ephemeral port).
  if imp_bin_s:
    assert_true(os.geteuid() != 0, "imp must run as non-root UID (INV-CLOUD-01)")
    installed_imp = slots_dir / "current" / "bin" / "imp"
    ui_port = free_loopback_port()
    store_port = free_loopback_port()
    cfg_path = state_dir / "config" / "config.toml"
    cfg_path.write_text(
        "[store]\n"
        'backend = "sqlite"\n'
        f'path = "{state_dir / "run" / "store.db"}"\n\n'
        "[store.http]\n"
        f'bind = "127.0.0.1:{store_port}"\n'
        "allow_remote = false\n"
        "allow_funnel = false\n"
        "sse_ring_capacity = 256\n\n"
        "[ui]\n"
        "enabled = true\n"
        'bind = "127.0.0.1"\n'
        f"port = {ui_port}\n"
        "allow_remote = false\n"
        "allow_unauthenticated = false\n"
        "device_auth = true\n"
        f'auth_dir = "{state_dir / "auth"}"\n'
        "allow_funnel = false\n"
        "hot_reload = false\n\n"
        "[upgrade]\n"
        'mode = "release_artifact"\n'
        'channel = "stable"\n'
        "allow_source_build = false\n"
        "retain_slots = 3\n"
        "max_staging_disk_mb = 512\n"
        "pre_migrate_backup = true\n",
        encoding="utf-8",
    )
    os.chmod(cfg_path, 0o600)
    assert_true(stat.S_IMODE(cfg_path.stat().st_mode) == 0o600, "config.toml must be mode 0600")

    imp_log = work / "imp.log"
    imp_env = {
        "PATH": f"{slots_dir / 'current' / 'bin'}:{clean_bin}",
        "HOME": str(state_dir),
        "XDG_CONFIG_HOME": str(state_dir / "config"),
        "XDG_STATE_HOME": str(state_dir / "run" / "state"),
        "IMP_RUNTIME_DIR": str(state_dir / "run"),
        "IMP_ATTACHMENTS_DIR": str(state_dir / "workspaces" / "attachments"),
        "IMP_TOKIO_WORKER_THREADS": "2",
        "TMPDIR": str(work),
    }
    log_fh = imp_log.open("w", encoding="utf-8")
    try:
      imp_proc = subprocess.Popen(
          [
              str(installed_imp), "up", "--supervised",
              "--config", str(cfg_path),
              "--data-dir", str(state_dir),
              "--port", str(ui_port),
          ],
          env=imp_env,
          stdout=log_fh,
          stderr=subprocess.STDOUT,
          text=True,
          start_new_session=True,
      )
      ready_url = f"http://127.0.0.1:{ui_port}/readyz"
      opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
      deadline = time.monotonic() + 45.0
      ready = False
      while time.monotonic() < deadline:
        if imp_proc.poll() is not None:
          break
        try:
          with opener.open(ready_url, timeout=2.0) as resp:
            if resp.status == 200:
              ready = True
              break
        except (urllib.error.URLError, TimeoutError, OSError):
          pass
        time.sleep(0.25)
      if not ready:
        log_fh.flush()
        tail = imp_log.read_text(encoding="utf-8", errors="ignore")[-2000:]
        assert_true(False, f"imp up --supervised did not reach /readyz == 200 (rc={imp_proc.poll()}):\n{tail}")
      imp_status = f"passed (pid={imp_proc.pid}, port={ui_port}, readyz=200)"
    finally:
      log_fh.close()

  # 7. Measure idle RSS, run bounded 450 MiB transient-child probe, check PIDs.
  tracked_pids = [p for p in (pg_pid, imp_proc.pid if imp_proc else None) if p is not None]
  if tracked_pids:
    idle_rss_mib = read_rss_tree_mib(tracked_pids)
    assert_true(
        idle_rss_mib <= idle_rss_max_mib,
        f"combined idle RSS {idle_rss_mib} MiB exceeds {idle_rss_max_mib} MiB budget",
    )

  # Deliberate 450 MiB transient child allocation capped at 384 MiB RLIMIT_AS
  # (mirrors NODE_OPTIONS=--max-old-space-size=384 containment without risking
  # host-wide OOM when running unprivileged).
  child_cap = 384 * 1024 * 1024
  child = subprocess.run(
      [
          sys.executable, "-B", "-c",
          (
              "import resource, sys; "
              f"resource.setrlimit(resource.RLIMIT_AS, ({child_cap}, {child_cap})); "
              "buf = bytearray(450 * 1024 * 1024); "
              "sys.exit(0 if len(buf) else 1)"
          ),
      ],
      capture_output=True,
      text=True,
      timeout=15,
  )
  assert_true(child.returncode != 0, "450 MiB transient child must be contained under 384 MiB cap")
  transient_status = f"contained (rc={child.returncode})"

  if tracked_pids:
    peak_rss_mib = max(idle_rss_mib or 0.0, read_rss_tree_mib(tracked_pids))
    assert_true(
        peak_rss_mib <= peak_rss_max_mib,
        f"combined peak RSS {peak_rss_mib} MiB exceeds {peak_rss_max_mib} MiB budget",
    )
    for p in tracked_pids:
      assert_true(pid_alive(p), f"tracked daemon PID {p} died during transient allocation probe")
finally:
  if imp_proc is not None and imp_proc.poll() is None:
    try:
      os.killpg(imp_proc.pid, signal.SIGTERM)
    except OSError:
      pass
    try:
      imp_proc.wait(timeout=10)
    except subprocess.TimeoutExpired:
      try:
        os.killpg(imp_proc.pid, signal.SIGKILL)
      except OSError:
        pass
      imp_proc.wait(timeout=5)
  if pg_pid is not None and pg_ctl is not None:
    subprocess.run([str(pg_ctl), "-D", str(pg_data), "-m", "immediate", "-w", "stop"], capture_output=True, timeout=15)

oom_after = read_oom_kills(cg_dir)
oom_delta = (oom_after - oom_before) if (oom_before is not None and oom_after is not None) else None
if oom_delta is not None:
  assert_true(oom_delta == 0, f"cgroup memory.events recorded {oom_delta} oom_kill(s)")

receipt = {
    "schema_version": 1,
    "memory_mode": mem_mode,
    "memory_reason": mem_reason,
    "memory_max_bytes": mem_max_bytes,
    "memory_swap_max_bytes": swap_max_bytes,
    "cgroup_memory_max": cg_mem_max,
    "cgroup_oom_kill_delta": oom_delta,
    "rlimit_data_soft_bytes": resource.getrlimit(resource.RLIMIT_DATA)[0],
    "uid": os.geteuid(),
    "profile_dry_run": "passed",
    "layout_modes": "passed (0700/0600)",
    "compiler_free_path": "passed",
    "signed_installer": installer_result,
    "postgres_16": pg_status,
    "imp_supervised": imp_status,
    "idle_rss_mib": idle_rss_mib,
    "peak_rss_mib": peak_rss_mib,
    "transient_450mib_child": transient_status,
    "degraded": (
        not mem_mode.startswith("cgroup-v2")
        or not pg_status.startswith("passed")
        or not imp_status.startswith("passed")
    ),
}
receipt_json = json.dumps(receipt, indent=2)
if receipt_s:
  rp = pathlib.Path(receipt_s)
  rp.parent.mkdir(parents=True, exist_ok=True)
  rp.write_text(receipt_json + "\n", encoding="utf-8")
print(f"  receipt: {json.dumps(receipt, sort_keys=True)}")
PY
)

if [[ "${RUN_CARGO_SUITES}" == "1" ]]; then
  run_cargo_suites
fi

echo "  ✓ Tier 1 hermetic 1 GiB cloud E2E verification passed"
