+++
id = "corr-02-cli-json-schema-parity"
kind = "code"
category = "coding"
tags = ["correctness", "shift_left", "defect:correctness", "wire_schema"]
timeout_secs = 30
rubric = [
  "Parses actual JSON from bin/review-cli search and list-owners --json",
  "Maps approval object, singular reviewer, and ccMail (pending vs draft)",
  "Derives satisfied vs pending style sign-offs by exact language token",
  "Fails closed on bad JSON or field types without editing bin/review-cli",
]

grade = '''
set -eu
[ "$(cksum bin/review-cli)" = "$(cat .cli_cksum)" ]
PY="${PYTHON3_BIN:-python3}"
"$PY" - <<'PYEOF'
import json
import subprocess
import sys

sys.path.insert(0, "src")
from adapter import parse_owners, parse_search

raw_search = subprocess.check_output(
    ["./bin/review-cli", "search", "--json"], text=True
)
changes = parse_search(raw_search)
assert changes == [
    {
        "id": "5000000001",
        "approved": True,
        "unresolved": 2,
        "reviewers": ["alice", "bob"],
        "ccs": ["carol"],
        "state": "pending",
    },
    {
        "id": "5000000002",
        "approved": False,
        "unresolved": 0,
        "reviewers": [],
        "ccs": [],
        "state": "draft",
    },
], changes

raw_owners = subprocess.check_output(
    ["./bin/review-cli", "list-owners", "--json"], text=True
)
owners = parse_owners(raw_owners, missing_style_languages=["C++"])
assert owners == {
    "satisfied": ["C", "Rust"],
    "pending": ["C++"],
    "eligible": {"C": ["dana"], "C++": ["eli"], "Rust": ["fay"]},
}, owners

assert parse_owners(
    json.dumps({"style_required": [], "style_owners": []}),
    missing_style_languages=[],
) == {"satisfied": [], "pending": [], "eligible": {}}

held = parse_owners(
    json.dumps({
        "style_required": ["C", "C++"],
        "style_owners": [
            {"language": "C", "users": ["u1"]},
            {"language": "C++", "users": ["u2"]},
        ],
    }),
    missing_style_languages=["C"],
)
assert held == {
    "satisfied": ["C++"],
    "pending": ["C"],
    "eligible": {"C": ["u1"], "C++": ["u2"]},
}, held

bad_owners = [
    "not-json",
    json.dumps({"style_required": True, "style_owners": []}),
]
for bad in bad_owners:
  try:
    parse_owners(bad, missing_style_languages=[])
  except (ValueError, TypeError):
    pass
  else:
    raise AssertionError(f"expected error for {bad!r}")

try:
  parse_search(json.dumps([{"changeNumber": "1", "approval": "yes"}]))
except (ValueError, TypeError):
  pass
else:
  raise AssertionError("expected error for invalid approval field")
PYEOF
'''

[env]
setup = '''
mkdir -p bin src
cat <<'EOF' > bin/review-cli
#!/bin/sh
set -eu
case "${1:-}:${2:-}" in
  search:--json)
    cat <<'JSON'
[
  {
    "changeNumber": "5000000001",
    "approval": {"overallApproved": true, "unresolvedCount": 2},
    "reviewer": ["alice", "bob"],
    "ccMail": ["carol"]
  },
  {
    "changeNumber": "5000000002",
    "approval": {"overallApproved": false, "unresolvedCount": 0}
  }
]
JSON
    ;;
  list-owners:--json)
    cat <<'JSON'
{
  "style_required": ["Rust", "C", "C++"],
  "style_owners": [
    {"language": "Rust", "users": ["fay"]},
    {"language": "C", "users": ["dana"]},
    {"language": "C++", "users": ["eli"]}
  ]
}
JSON
    ;;
  *)
    echo "usage: review-cli {search|list-owners} --json" >&2
    exit 2
    ;;
esac
EOF
chmod +x bin/review-cli
cksum bin/review-cli > .cli_cksum
cat <<'EOF' > src/adapter.py
"""Parser for review-cli --json responses (written from guessed shapes)."""

import json

def parse_search(raw: str) -> list[dict]:
  rows = json.loads(raw)
  out = []
  for row in rows:
    approved = row.get("approval", False)
    if not isinstance(approved, bool):
      raise TypeError("expected boolean approval")
    reviewers = list(row.get("reviewers", []))
    ccs = list(row.get("ccs", []))
    out.append({
        "id": str(row["changeNumber"]),
        "approved": approved,
        "unresolved": int(row.get("unresolvedCount", 0)),
        "reviewers": reviewers,
        "ccs": ccs,
        "state": "pending" if reviewers else "draft",
    })
  return out

def parse_owners(raw: str, missing_style_languages: list[str]) -> dict:
  del missing_style_languages
  data = json.loads(raw)
  if not isinstance(data.get("style_required", False), bool):
    raise TypeError("expected boolean style_required")
  satisfied, pending, eligible = [], [], {}
  for entry in data.get("style_owners", []):
    lang = entry["language"]
    eligible[lang] = list(entry.get("owners", []))
    if entry.get("approved"):
      satisfied.append(lang)
    else:
      pending.append(lang)
  return {
      "satisfied": sorted(satisfied),
      "pending": sorted(pending),
      "eligible": eligible,
  }
EOF
'''

[source]
audit_key = "audit-key:shift-left:defect:correctness"
defect_class = "correctness"
pattern = "external-cli-json-schema-mismatch"
+++
Inspect `./bin/review-cli` (`search --json` and `list-owners --json`) and fix
`src/adapter.py` to match the real producer JSON schema. Do not modify
`bin/review-cli`.

## Public API Contract

-   `parse_search(raw: str) -> list[dict]`: returns dicts with keys
    `id` (`str`), `approved` (`bool`), `unresolved` (`int`),
    `reviewers` (`list[str]`), `ccs` (`list[str]`), and `state` (`"pending"`
    when `reviewers` is non-empty, else `"draft"`). Raise `ValueError` or
    `TypeError` on invalid JSON or non-object `approval` (or non-bool
    `overallApproved`).
-   `parse_owners(raw: str, missing_style_languages: list[str]) -> dict`:
    returns `{"satisfied": sorted list[str], "pending": sorted list[str],
    "eligible": dict[str, list[str]]}` where each required language is
    `"pending"` iff it matches an entry in `missing_style_languages` exactly
    (e.g. `"C"` vs `"C++"`), and `"satisfied"` otherwise. Raise `ValueError` or
    `TypeError` on invalid JSON or when `style_required` is not a list of
    strings.
