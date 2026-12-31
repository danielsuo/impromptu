#!/usr/bin/env bash
# Unified, release-decoupled visual check runner for Web/Desktop/Mobile PWA
# headless Chrome CDP suites and iOS Simulator WKWebView report generation.
#
# Usage:
#   ./tools/verify/visual_checks.sh [run] [OPTIONS]
#   ./tools/verify/visual_checks.sh ios-report [OPTIONS]
#   ./tools/verify/visual_checks.sh emit-plugins [OPTIONS]
#
# Delegates to tools/verify/_visual_checks.py (Python 3.11+ stdlib only, zero
# Rust/Cargo compilation required).
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PYTHON_CMD="${PYTHON3_BIN:-python3}"

if [[ "${1:-}" == "run" || "${1:-}" == "ios-report" || "${1:-}" == "emit-plugins" ]]; then
  exec "${PYTHON_CMD}" "${SCRIPT_DIR}/_visual_checks.py" "$@"
fi
exec "${PYTHON_CMD}" "${SCRIPT_DIR}/_visual_checks.py" run "$@"
