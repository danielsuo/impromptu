#!/usr/bin/env bash
# Deterministic verifier for packages/codex/ (`impromptu_codex` / `impromptu-codex`).
set -euo pipefail

PLUGIN_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO_ROOT="$(cd "${PLUGIN_DIR}/../.." && pwd)"

cd "${REPO_ROOT}"
cargo clippy -p impromptu_codex --all-targets -- -D warnings
cargo test -p impromptu_codex
bash "${REPO_ROOT}/tools/verify/doctor.sh" --strict
