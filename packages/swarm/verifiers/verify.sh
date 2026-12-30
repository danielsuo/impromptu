#!/usr/bin/env bash
# Self-contained verifier for packages/swarm (impromptu_swarm).
set -euo pipefail
PLUGIN_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
REPO_ROOT="$(cd -- "${PLUGIN_DIR}/../.." && pwd)"
if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then mkdir -p -- "${CARGO_TARGET_DIR}"; CARGO_TARGET_DIR="$(cd -- "${CARGO_TARGET_DIR}" && pwd)"; export CARGO_TARGET_DIR; fi
# shellcheck source=/dev/null
if [[ -f "${REPO_ROOT}/tools/verify/_cargo_env.sh" ]]; then source "${REPO_ROOT}/tools/verify/_cargo_env.sh"; scope_cargo_target_dir "${REPO_ROOT}"; fi
CARGO_FLAGS=(--manifest-path "${REPO_ROOT}/Cargo.toml")
if [[ "${CARGO_OFFLINE:-0}" == "1" ]]; then CARGO_FLAGS+=(--offline); fi
PYTHONDONTWRITEBYTECODE=1 python3 - "${PLUGIN_DIR}" "swarm" "impromptu_swarm" <<'PY'
import pathlib, re, sys, tomllib
pdir, expected, pkg = pathlib.Path(sys.argv[1]), sys.argv[2], sys.argv[3]
assert (pdir / "README.md").is_file() and (pdir / "src").is_dir() and any(re.search(r"#\[(?:[\w:]+::)?test\b", p.read_text(encoding="utf-8")) for p in (pdir / "tests").rglob("*.rs"))
cargo = tomllib.loads((pdir / "Cargo.toml").read_text(encoding="utf-8")); assert cargo.get("package", {}).get("name") == pkg
deps = {k for s in ("dependencies", "dev-dependencies", "build-dependencies") for k in cargo.get(s, {})}
assert not (deps & {"impromptu", "impromptu_ui", "impromptu_eval", "impromptu_host"}), f"forbidden deps: {deps}"
m = tomllib.loads((pdir / "plugin.toml").read_text(encoding="utf-8"))
assert m.get("name") == expected and m.get("rpc_version") == 1 and m.get("handshake") is True
assert isinstance(m.get("capabilities"), dict) and "*" not in m["capabilities"].get("emit_allow", [])
assert all(t.get("door") in {"read", "two_way", "one_way"} for t in m.get("tools", []))
assert not any(c.get("include_state") is True or (m.get("scope") != "store" and c.get("state") == "full") for k in ("callbacks", "events") for c in m.get(k, []))
assert not [p for p in (pdir / "ui").rglob("*.js") if "dist" not in p.relative_to(pdir / "ui").parts]
assert not any(re.search(rf"(?:from\s+|import\s*\(\s*|import\s+)['\"][^'\"]*(?:packages/|plugins/|\.\./)(?!{re.escape(pdir.name)}/)[a-z0-9_-]+/ui/", p.read_text(encoding="utf-8")) for p in (pdir / "ui").rglob("*.ts") if not p.name.endswith(".test.ts"))
PY
if [[ -n "${IMP_BIN:-}" ]]; then if [[ "${IMP_BIN}" == */* && "${IMP_BIN}" != /* ]]; then IMP_BIN="${PWD}/${IMP_BIN}"; fi; IMP_CMD=("${IMP_BIN}")
elif [[ -x "${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/debug/imp" ]]; then IMP_CMD=("${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/debug/imp")
else IMP_CMD=(cargo run -q "${CARGO_FLAGS[@]}" -p impromptu --bin imp --); fi
(cd -- "${REPO_ROOT}"; "${IMP_CMD[@]}" --config /dev/null pkg check --all --strict); "${IMP_CMD[@]}" --config /dev/null pkg compat "${PLUGIN_DIR}"
if [[ -n "${TSC_BIN:-}" ]] || command -v tsc >/dev/null 2>&1; then "${REPO_ROOT}/clients/web/scripts/build_frontend.sh" --check --root "${REPO_ROOT}"; elif [[ "${REQUIRE_TSC:-0}" == "1" ]]; then echo "error: REQUIRE_TSC=1 but tsc not found" >&2; exit 1; fi
cargo clippy "${CARGO_FLAGS[@]}" --no-deps -p impromptu_swarm --no-default-features --all-targets -- -D warnings
cargo clippy "${CARGO_FLAGS[@]}" --no-deps -p impromptu_swarm --features store --all-targets -- -D warnings
cargo test "${CARGO_FLAGS[@]}" -p impromptu_swarm --no-default-features
cargo build -q "${CARGO_FLAGS[@]}" -p impromptu_store --features sqlite --bin impromptu-store; cargo build -q "${CARGO_FLAGS[@]}" -p impromptu_workspace --bin impromptu-workspace
cargo test "${CARGO_FLAGS[@]}" -p impromptu_swarm --features store
