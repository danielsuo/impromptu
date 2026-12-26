#!/usr/bin/env bash
# Self-contained verifier for plugins/computer (impromptu_computer).
set -euo pipefail
PLUGIN_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
REPO_ROOT="$(cd -- "${PLUGIN_DIR}/../.." && pwd)"
if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then mkdir -p -- "${CARGO_TARGET_DIR}"; CARGO_TARGET_DIR="$(cd -- "${CARGO_TARGET_DIR}" && pwd)"; export CARGO_TARGET_DIR; fi
# shellcheck source=/dev/null
if [[ -f "${REPO_ROOT}/verifiers/_cargo_env.sh" ]]; then source "${REPO_ROOT}/verifiers/_cargo_env.sh"; scope_cargo_target_dir "${REPO_ROOT}"; fi
CARGO_FLAGS=(--manifest-path "${REPO_ROOT}/Cargo.toml")
if [[ "${CARGO_OFFLINE:-0}" == "1" ]]; then CARGO_FLAGS+=(--offline); fi
PYTHONDONTWRITEBYTECODE=1 python3 - "${PLUGIN_DIR}" "computer" "impromptu_computer" <<'PY'
import pathlib, re, sys, tomllib
pdir, expected, pkg = pathlib.Path(sys.argv[1]), sys.argv[2], sys.argv[3]
assert (pdir / "README.md").is_file() and (pdir / "src").is_dir() and any(re.search(r"#\[(?:[\w:]+::)?test\b", p.read_text(encoding="utf-8")) for p in (pdir / "tests").rglob("*.rs"))
cargo = tomllib.loads((pdir / "Cargo.toml").read_text(encoding="utf-8")); assert cargo.get("package", {}).get("name") == pkg
deps = {k for s in ("dependencies", "dev-dependencies", "build-dependencies") for k in cargo.get(s, {})}
assert not (deps & {"impromptu", "impromptu_ui", "impromptu_eval", "impromptu_host"}), f"forbidden deps: {deps}"
m = tomllib.loads((pdir / "plugin.toml").read_text(encoding="utf-8"))
assert m.get("name") == expected and m.get("rpc_version") == 1 and m.get("handshake") is True
assert m.get("distribution") == "external-only" and m.get("default_enabled") is False
assert isinstance(m.get("capabilities"), dict) and "*" not in m["capabilities"].get("emit_allow", [])
assert all(t.get("door") in {"read", "two_way", "one_way"} for t in m.get("tools", []))
groups = {g["name"]: g for g in m.get("groups", [])}
assert groups["computer_host"].get("default_enabled") is False
assert groups["computer_host"].get("requires") == ["computer", "computer_policy"]
tools = {t["name"]: t for t in m.get("tools", [])}
assert tools["computer_host_open"].get("door") == "one_way"
assert not any(c.get("include_state") is True or (m.get("scope") != "store" and c.get("state") == "full") for k in ("callbacks", "events") for c in m.get(k, []))
PY
if [[ -n "${IMP_BIN:-}" ]]; then if [[ "${IMP_BIN}" == */* && "${IMP_BIN}" != /* ]]; then IMP_BIN="${PWD}/${IMP_BIN}"; fi; IMP_CMD=("${IMP_BIN}")
elif [[ -x "${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/debug/imp" ]]; then IMP_CMD=("${CARGO_TARGET_DIR:-${REPO_ROOT}/target}/debug/imp")
else IMP_CMD=(cargo run -q "${CARGO_FLAGS[@]}" -p impromptu --bin imp --); fi
"${IMP_CMD[@]}" --config /dev/null plugin check "${PLUGIN_DIR}"
(cd -- "${REPO_ROOT}"; "${IMP_CMD[@]}" --config /dev/null plugin check --all --strict)
TMP_CFG="$(mktemp "${TMPDIR:-/tmp}/imp-computer-check.XXXXXX.toml")"
trap 'rm -f -- "${TMP_CFG}"' EXIT
printf '[plugins.computer]\nenabled = true\n[plugins.computer_policy]\nenabled = true\n' > "${TMP_CFG}"
(cd -- "${REPO_ROOT}"; "${IMP_CMD[@]}" --config "${TMP_CFG}" plugin check --all --strict)
printf '[plugins.computer]\nenabled = true\n[plugins.computer_policy]\nenabled = true\n[plugins.computer_host]\nenabled = true\n' > "${TMP_CFG}"
(cd -- "${REPO_ROOT}"; "${IMP_CMD[@]}" --config "${TMP_CFG}" plugin check --all --strict)
"${IMP_CMD[@]}" --config /dev/null plugin compat "${PLUGIN_DIR}"
cargo clippy "${CARGO_FLAGS[@]}" --no-deps -p impromptu_computer --all-targets -- -D warnings
cargo test "${CARGO_FLAGS[@]}" -p impromptu_computer
