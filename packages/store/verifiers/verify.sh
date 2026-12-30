#!/usr/bin/env bash
# Self-contained verifier for packages/store (impromptu_store).
set -euo pipefail
unset IMP_STORE_SOCKET IMP_STORE_SOCKET_BACKEND IMP_STORE_AUTH_TOKEN \
  IMP_STORE_ADMIN_TOKEN IMP_STORE_AUTH_SCOPE IMP_STORE_PLUGIN_ROOTS \
  IMP_STORE_PATH IMP_STORE_TARGET IMP_STORE_SCOPE IMP_STORE_BIN \
  IMP_POSTGRES_STORE_BIN IMP_POSTGRES_URL IMP_POSTGRES_DIRECT_URL IMP_SWARM_CONFIG \
  IMP_CONFIG_PATH IMP_PARENT_AGENT_ID IMP_SPAWN_DEPTH IMP_DIE_WITH_PARENT || true
PLUGIN_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
REPO_ROOT="$(cd -- "${PLUGIN_DIR}/../.." && pwd)"
if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then mkdir -p -- "${CARGO_TARGET_DIR}"; CARGO_TARGET_DIR="$(cd -- "${CARGO_TARGET_DIR}" && pwd)"; export CARGO_TARGET_DIR; fi
# shellcheck source=/dev/null
if [[ -f "${REPO_ROOT}/tools/verify/_cargo_env.sh" ]]; then source "${REPO_ROOT}/tools/verify/_cargo_env.sh"; scope_cargo_target_dir "${REPO_ROOT}"; fi
CARGO_FLAGS=(--manifest-path "${REPO_ROOT}/Cargo.toml")
if [[ "${CARGO_OFFLINE:-0}" == "1" ]]; then CARGO_FLAGS+=(--offline); fi
PYTHONDONTWRITEBYTECODE=1 python3 - "${PLUGIN_DIR}" "store" "impromptu_store" <<'PY'
import pathlib, re, sys, tomllib
pdir, expected, pkg = pathlib.Path(sys.argv[1]), sys.argv[2], sys.argv[3]
assert (pdir / "README.md").is_file() and (pdir / "src").is_dir() and any(re.search(r"#\[(?:[\w:]+::)?test\b", p.read_text(encoding="utf-8")) for p in (pdir / "tests").rglob("*.rs"))
for req in ("src/conformance.rs", "src/conformance/checks.rs", "tests/conformance_test.rs", "skills/store/SKILL.md", "skills/store/references/contract-surface.md", "verifiers/contract_matrix.toml"):
    assert (pdir / req).is_file(), f"missing required store contract file: {req}"
cargo = tomllib.loads((pdir / "Cargo.toml").read_text(encoding="utf-8")); assert cargo.get("package", {}).get("name") == pkg
assert cargo.get("features", {}).get("default") == [], "packages/store must keep default = []"
deps = {k for s in ("dependencies", "dev-dependencies", "build-dependencies") for k in cargo.get(s, {})}
assert not (deps & {"impromptu", "impromptu_ui", "impromptu_eval", "impromptu_host"}), f"forbidden deps: {deps}"
m = tomllib.loads((pdir / "plugin.toml").read_text(encoding="utf-8"))
assert m.get("name") == expected and m.get("rpc_version") == 1 and m.get("handshake") is True
assert m.get("contracts", {}).get("store") == 1, "missing [contracts] store = 1"
assert isinstance(m.get("capabilities"), dict) and "*" not in m["capabilities"].get("emit_allow", [])
assert {"tools", "skills"} <= set(m["capabilities"].get("allow", [])), "plugin.toml must allow tools and skills"
assert all(t.get("door") in {"read", "two_way", "one_way"} for t in m.get("tools", []))
assert not any(c.get("include_state") is True or (m.get("scope") != "store" and c.get("state") == "full") for k in ("callbacks", "events") for c in m.get(k, []))
mat = tomllib.loads((pdir / "verifiers/contract_matrix.toml").read_text(encoding="utf-8"))
assert mat.get("schema_version") == 1 and isinstance(mat.get("backends"), dict) and isinstance(mat.get("rpc_methods"), dict)
PY
if [[ -n "${IMP_BIN:-}" ]]; then IMP_CMD=("${IMP_BIN}")
elif [[ -x "${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/debug/imp" ]]; then IMP_CMD=("${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/debug/imp")
else IMP_CMD=(cargo run -q "${CARGO_FLAGS[@]}" -p impromptu --bin imp --); fi
"${IMP_CMD[@]}" --config /dev/null pkg check "${PLUGIN_DIR}" --strict; "${IMP_CMD[@]}" --config /dev/null pkg compat "${PLUGIN_DIR}"
if [[ -x "${REPO_ROOT}/tools/verify/doctor.sh" ]]; then
  bash "${REPO_ROOT}/tools/verify/doctor.sh" --root "${REPO_ROOT}" --strict --skip-build-fe
fi
cargo clippy "${CARGO_FLAGS[@]}" --no-deps -p impromptu_store --no-default-features --all-targets -- -D warnings
cargo clippy "${CARGO_FLAGS[@]}" --no-deps -p impromptu_store --features sqlite --all-targets -- -D warnings
cargo test "${CARGO_FLAGS[@]}" -p impromptu_store --no-default-features
cargo test "${CARGO_FLAGS[@]}" -p impromptu_store --features sqlite
