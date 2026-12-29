#!/usr/bin/env bash
# Deterministic verifier for packages/claude (Claude Code peer agent runtime).
set -euo pipefail

PLUGIN_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO_ROOT="$(cd "${PLUGIN_DIR}/../.." && pwd)"

for required in \
  "${PLUGIN_DIR}/plugin.toml" \
  "${PLUGIN_DIR}/Cargo.toml" \
  "${PLUGIN_DIR}/README.md" \
  "${PLUGIN_DIR}/src/lib.rs" \
  "${PLUGIN_DIR}/src/bin/impromptu_claude.rs" \
  "${PLUGIN_DIR}/tests/claude_test.rs"; do
  [[ -f "${required}" ]] || { echo "FAIL: missing ${required}" >&2; exit 1; }
done

# Enforce manifest contract, external-only distribution, and zero hardcoded secrets.
grep -Eq '^name = "claude"$' "${PLUGIN_DIR}/plugin.toml"
grep -Eq '^distribution = "external-only"$' "${PLUGIN_DIR}/plugin.toml"
grep -Eq '^agent_runtime = 1$' "${PLUGIN_DIR}/plugin.toml"
if grep -Eq 'sk-ant-[A-Za-z0-9_-]{8,}' "${PLUGIN_DIR}/plugin.toml" "${PLUGIN_DIR}/src/"*.rs; then
  echo "FAIL: hardcoded Anthropic secret literal detected" >&2
  exit 1
fi

# Enforce zero forbidden direct HTTP/SQLite/L2 sibling deps in Cargo.toml.
if grep -Eq '^\s*(reqwest|rusqlite|hyper|curl|impromptu_(swarm|services|ui|mcp|skills|cron|fs|shell|git|github|diff|tasks|flywheel|workbench|feedback|knowledge|codemode|compaction|tape|telemetry|net|speech2text|postgres_store))\b' \
  "${PLUGIN_DIR}/Cargo.toml"; then
  echo "FAIL: forbidden dependency in packages/claude/Cargo.toml" >&2
  exit 1
fi

# Enforce <= 80-col README hygiene.
if awk 'length($0) > 80 { print NR ": " $0; bad=1 } END { exit bad+0 }' \
  "${PLUGIN_DIR}/README.md"; then
  :
else
  echo "FAIL: packages/claude/README.md exceeds 80 columns" >&2
  exit 1
fi

cd "${REPO_ROOT}"
cargo fmt -p impromptu_claude -- --check
cargo clippy -p impromptu_claude --all-targets -- -D warnings
cargo test -p impromptu_claude -- --nocapture
echo "PASS: packages/claude verified"
