#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
cd "$ROOT"
cargo clippy -p impromptu_gemini --all-targets -- -D warnings
cargo test -p impromptu_gemini
