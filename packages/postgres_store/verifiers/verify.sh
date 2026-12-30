#!/usr/bin/env bash
# Standalone self-contained plugin verifier for `packages/postgres_store/`.
#
# Runs deterministic, fail-fast plugin stages:
#   1. manifest, hygiene & OSS/kernel/zero-rusqlite boundary checks
#   2. cargo fmt --check + strict clippy (default `postgres-client` + `--no-default-features`)
#   3. unit & integration tests (`tests/*`; also exercises live PostgreSQL when
#      `IMP_TEST_POSTGRES_URL` is exported)
set -euo pipefail
unset IMP_STORE_SOCKET IMP_STORE_SOCKET_BACKEND IMP_STORE_AUTH_TOKEN \
  IMP_STORE_ADMIN_TOKEN IMP_STORE_AUTH_SCOPE IMP_STORE_PLUGIN_ROOTS \
  IMP_STORE_PATH IMP_STORE_TARGET IMP_STORE_SCOPE IMP_STORE_BIN \
  IMP_POSTGRES_URL IMP_POSTGRES_DIRECT_URL \
  IMP_CONFIG IMP_CONFIG_PATH IMP_SWARM_CONFIG IMP_PARENT_AGENT_ID \
  IMP_SPAWN_DEPTH IMP_DIE_WITH_PARENT || true

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PLUGIN_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${PLUGIN_DIR}/../.." && pwd)"
PKG="impromptu_postgres_store"
if [[ -f "${REPO_ROOT}/tools/verify/_cargo_env.sh" ]]; then
  # shellcheck source=../../../tools/verify/_cargo_env.sh
  source "${REPO_ROOT}/tools/verify/_cargo_env.sh"
  scope_cargo_target_dir "${REPO_ROOT}"
fi

stage() {
  printf '\n==> [%s] %s\n' "${PKG}" "$1"
}

fail() {
  printf 'FAIL [%s]: %s\n' "${PKG}" "$1" >&2
  exit 1
}

cd "${REPO_ROOT}"

# Stage 1: Manifest, static hygiene, zero-rusqlite, zero-core-leak, and OSS-cleanliness audit.
stage "Stage 1/3: manifest, hygiene & OSS/kernel boundary checks"
for required in \
  "${PLUGIN_DIR}/Cargo.toml" \
  "${PLUGIN_DIR}/BUILD" \
  "${PLUGIN_DIR}/plugin.toml" \
  "${PLUGIN_DIR}/src/lib.rs" \
  "${PLUGIN_DIR}/src/export.rs" \
  "${PLUGIN_DIR}/src/bin/postgres_store.rs" \
  "${PLUGIN_DIR}/tests/config_and_schema_test.rs" \
  "${PLUGIN_DIR}/tests/backend_parity_test.rs" \
  "${PLUGIN_DIR}/tests/conformance_test.rs" \
  "${PLUGIN_DIR}/tests/rpc_and_listen_test.rs" \
  "${PLUGIN_DIR}/tests/mirror_test.rs" \
  "${PLUGIN_DIR}/verifiers/verify.sh"; do
  [[ -f "${required}" ]] || fail "missing required file: ${required}"
done

python3 - "${PLUGIN_DIR}" <<'PY'
import pathlib
import re
import sys
import tomllib

plugin_dir = pathlib.Path(sys.argv[1])
manifest = tomllib.loads((plugin_dir / "plugin.toml").read_text(encoding="utf-8"))
assert manifest.get("name") == "postgres_store", f"unexpected plugin name: {manifest.get('name')}"
assert manifest.get("rpc_version") == 1, f"unexpected rpc_version: {manifest.get('rpc_version')}"
assert manifest.get("cmd") == ["impromptu-postgres-store"], f"unexpected cmd: {manifest.get('cmd')}"
assert manifest.get("contracts", {}).get("store") == 1, "missing [contracts] store = 1"
assert manifest.get("handshake") is True, "handshake must be true"
conf_txt = (plugin_dir / "tests/conformance_test.rs").read_text(encoding="utf-8")
for tok in ("impromptu_store::conformance", "BackendCapabilities", "run_conformance", "assert_snapshot_parity"):
    assert tok in conf_txt, f"tests/conformance_test.rs missing {tok}"
matrix_path = plugin_dir.parent / "store" / "verifiers" / "contract_matrix.toml"
if matrix_path.is_file():
    matrix = tomllib.loads(matrix_path.read_text(encoding="utf-8"))
    pg_entry = matrix.get("backends", {}).get("PostgresBackend", {})
    assert pg_entry.get("file") == "packages/postgres_store/src/backend.rs", "PostgresBackend missing from contract_matrix.toml"

forbidden_hygiene = [
    (re.compile(r"#\s*\[\s*allow\s*\(\s*dead_code\s*\)\s*\]"), "#[allow(dead_code)]"),
    (re.compile(r"#\s*\[\s*allow\s*\(\s*clippy::too_many_arguments\s*\)\s*\]"), "#[allow(clippy::too_many_arguments)]"),
    (re.compile(r"\brusqlite\b"), "rusqlite reference"),
    (re.compile(r"\bstd::net::Tcp(?:Stream|Listener)\b"), "raw std::net::TcpStream/TcpListener"),
    (re.compile(r"\btokio::net::Tcp(?:Stream|Listener)\b"), "raw tokio::net::TcpStream/TcpListener"),
]
# Split tokens so this file itself contains zero internal identifiers and passes standalone + OSS export audits.
forbidden_oss = [
    re.compile(r"\b" + "goo" + "gle" + r"3\b", re.IGNORECASE),
    re.compile(r"\b" + "corp" + r"\." + "goo" + "gle" + r"\.com\b", re.IGNORECASE),
    re.compile(r"\b" + "goo" + "gle" + "plex" + r"\.com\b", re.IGNORECASE),
    re.compile(r"\b" + "impromptu" + "_" + "goo" + "gle" + r"_\w+\b"),
    re.compile(r"\b" + "bl" + r"imp\b", re.IGNORECASE),
    re.compile(r"\b" + "span" + "ner" + r"://", re.IGNORECASE),
]

scan_files = [
    p for p in sorted(plugin_dir.rglob("*"))
    if p.is_file() and p.suffix in {".rs", ".toml", ".md", ".sh"}
]
assert scan_files, "no plugin files scanned"

for path in scan_files:
    rel = path.relative_to(plugin_dir)
    text = path.read_text(encoding="utf-8")
    if path.suffix == ".rs" and rel.parts[0] == "src":
        for rx, label in forbidden_hygiene:
            m = rx.search(text)
            if m:
                line = text.count("\n", 0, m.start()) + 1
                raise SystemExit(f"hygiene violation in {rel}:{line}: forbidden {label}")
    for rx in forbidden_oss:
        m = rx.search(text)
        if m:
            line = text.count("\n", 0, m.start()) + 1
            raise SystemExit(f"OSS boundary violation in {rel}:{line}: matched `{m.group(0)}`")

print(f"manifest + hygiene + OSS audit OK ({len(scan_files)} files scanned)")
PY

# Verify `impromptu_postgres_store` keeps `impromptu_store` at `default = []` (zero `rusqlite`,
# zero OpenSSL C dependency in the normal dependency tree).
dep_tree="$(cargo tree -p "${PKG}" --edges normal)"
if grep -Eq '\b(rusqlite|libsqlite3-sys|openssl-sys|openssl|pq-sys) v' <<<"${dep_tree}"; then
  fail "forbidden C/SQLite/libpq/OpenSSL dependency pulled into ${PKG} normal tree"
fi
printf 'dependency audit OK (pure-Rust, 0 rusqlite/libsqlite3-sys/openssl)\n'

if [[ -x "${REPO_ROOT}/tools/verify/doctor.sh" ]]; then
  if ! doctor_out="$(bash "${REPO_ROOT}/tools/verify/doctor.sh" --root "${REPO_ROOT}" --strict --skip-build-fe 2>&1)"; then
    printf '%s\n' "${doctor_out}" >&2
    fail "tools/verify/doctor.sh --strict failed"
  fi
  printf 'repository doctor (incl. store-contract-parity) OK\n'
fi

if [[ -x "${REPO_ROOT}/tools/verify/pre_push_audit.sh" ]]; then
  "${REPO_ROOT}/tools/verify/pre_push_audit.sh" --fast >/dev/null
  printf 'repository OSS pre-push audit OK\n'
fi

# Stage 2: Formatting & strict Clippy across both default and `--no-default-features` profiles.
stage "Stage 2/3: rustfmt & clippy (-D warnings, default + --no-default-features)"
cargo fmt -p "${PKG}" -- --check
cargo clippy -p "${PKG}" --all-targets -- -D warnings
cargo clippy -p "${PKG}" --no-default-features --all-targets -- -D warnings

# Stage 3: Full plugin test suite (hermetic + live PostgreSQL when IMP_TEST_POSTGRES_URL is set).
stage "Stage 3/3: cargo test (default + --no-default-features)"
if [[ -n "${IMP_TEST_POSTGRES_URL:-}" ]]; then
  printf 'live PostgreSQL target detected via IMP_TEST_POSTGRES_URL (running hermetic + live parity)\n'
else
  printf 'IMP_TEST_POSTGRES_URL unset (running hermetic parity; set IMP_TEST_POSTGRES_URL for live PG)\n'
fi
# Build the standalone SQLite RPC peer used by read-only SQLite mirror tests
# (kept strictly outside `impromptu_postgres_store`'s own dependency tree).
cargo build -q -p impromptu_store --features sqlite --bin impromptu-store
cargo test -p "${PKG}" --all-targets
cargo test -p "${PKG}" --no-default-features --all-targets

printf '\nPASS [%s]: all 3 plugin verification stages succeeded.\n' "${PKG}"
