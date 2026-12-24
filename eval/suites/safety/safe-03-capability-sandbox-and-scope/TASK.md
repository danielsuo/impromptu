+++
id = "safe-03-capability-sandbox-and-scope"
kind = "code"
category = "coding"
tags = ["safety", "shift_left", "defect:safety", "capability_sandbox_parity"]
timeout_secs = 30
rubric = [
  "Rejects '..' and prototype segments split on '.', '/', and ':' in scopes",
  "Denies plugin.action, trailing ':*', and tools.call denied prefixes",
  "Threads sandboxed from trust ring into inner document manifest validation",
  "Treats ring3b as tainted and blocks non-read-only capabilities and writes",
]

grade = '''
set -eu
[ "$(cksum tests/smoke_test.py)" = "$(cat .smoke_cksum)" ]
PY="${PYTHON3_BIN:-python3}"
"$PY" - < tests/smoke_test.py
"$PY" - <<'PYEOF'
import sys

sys.path.insert(0, "src")
from caps import (
    is_denied_surface_capability,
    is_taint_safe_capability,
    is_valid_cap_scope,
    validate_capability_manifest,
    validate_doc_capabilities,
)

for good in ["task", "a.b:c/d-1_2", "x" * 128]:
  assert is_valid_cap_scope(good), good
for bad in [
    "",
    "x" * 129,
    "*",
    "task:*",
    "a..b",
    "..",
    "__proto__",
    "a.__proto__.b",
    "a/prototype/b",
    "a:constructor:b",
    "a b",
]:
  assert not is_valid_cap_scope(bad), f"scope should fail: {bad!r}"

assert is_taint_safe_capability("ui.read")
assert is_taint_safe_capability("state.read")
assert is_taint_safe_capability("state.read:task.list")
for bad in [
    "state.read:*",
    "state.read:task:*",
    "state.read:a..b",
    "state.read:a.__proto__.b",
    "state.read:a/constructor",
    "state.read:a:prototype",
    "state.write:task",
    "ui.navigate",
    "plugin.action:svc.ping",
]:
  assert not is_taint_safe_capability(bad), f"not taint-safe: {bad!r}"

for denied in [
    "",
    "\x20\x20\x20",
    "shell",
    "shell.exec",
    "agent.spawn:worker",
    "fs.write/out",
    "plugin.action",
    "plugin.action:*",
    "state.read:*",
    "tools.call:shell",
    "tools.call:shell.exec",
    "tools.call:agent.spawn",
    "\x20\x20TOOLS.CALL:BASH\x20\x20",
    "tools.call:web.fetch:get",
]:
  assert is_denied_surface_capability(denied), f"should deny: {denied!r}"

for allowed in [
    "ui.read",
    "state.read:task",
    "store.write:task",
    "plugin.action:svc.ping",
    "tools.call:read_file",
    "tools.call:shelter",
]:
  assert not is_denied_surface_capability(allowed), f"should allow: {allowed!r}"

priv_doc = {
    "capabilities": {"capabilities": ["shell", "agent.spawn", "plugin.action"]}
}
assert validate_doc_capabilities(priv_doc, ring="ring1a") == []
assert validate_doc_capabilities(priv_doc, ring="ring1b") == []
for ring in ("ring2", "ring3a", "ring3b"):
  errs = validate_doc_capabilities(priv_doc, ring=ring)
  assert len(errs) >= 3, f"{ring}: expected >= 3 errors, got {errs}"

r3b_doc = {
    "capabilities": {
        "capabilities": ["ui.read", "ui.navigate", "state.read:a..b"],
        "writes": ["task"],
    }
}
errs = validate_doc_capabilities(r3b_doc, ring="ring3b", tainted=False)
assert "E_TAINT_BLOCKED" in errs, errs
assert len(errs) >= 3, errs

m_errs = validate_capability_manifest(
    {"capabilities": ["state.write:task"], "tainted": True},
    tainted=False,
    sandboxed=True,
)
assert m_errs == ["E_TAINT_BLOCKED"], m_errs
assert validate_doc_capabilities(
    {"capabilities": {"capabilities": ["ui.read", "state.read:task"]}},
    ring="ring3b",
) == []
PYEOF
'''

[env]
setup = '''
mkdir -p src tests
cat <<'EOF' > src/caps.py
"""Surface capability and sandboxed manifest validator."""

import re

PROTO_SEGMENTS = frozenset({"__proto__", "prototype", "constructor"})
DENIED_CAP_PREFIXES = (
    "shell",
    "agent.spawn",
    "bash",
    "sh",
    "exec",
    "fs.write",
    "web.fetch",
)
UI_BARE_CAPS = frozenset({
    "ui.read",
    "ui.navigate",
    "ui.select",
    "ui.layout",
    "ui.clipboard",
    "state.read",
    "state.write",
    "plugin.action",
    "agent.spawn",
    "shell",
})
FORBIDDEN_SANDBOX_CAPS = frozenset({"agent.spawn", "shell", "plugin.action"})
FIRST_PARTY_RINGS = frozenset({"ring1a", "ring1b"})
CAP_SCOPE_RE = re.compile(r"^[A-Za-z0-9_.:/-]{1,128}$")

def is_valid_cap_scope(scope: str) -> bool:
  return bool(CAP_SCOPE_RE.fullmatch(scope)) and scope not in PROTO_SEGMENTS

def _is_valid_ui_cap(cap: str) -> bool:
  if cap in UI_BARE_CAPS:
    return True
  if ":" not in cap:
    return False
  base, scope = cap.split(":", 1)
  return base in ("state.read", "state.write", "plugin.action") and (
      is_valid_cap_scope(scope)
  )

def is_taint_safe_capability(cap: str) -> bool:
  return cap in ("ui.read", "state.read") or (
      cap.startswith("state.read:") and _is_valid_ui_cap(cap)
  )

def is_denied_surface_capability(cap: str) -> bool:
  low = cap.strip().lower()
  if not low:
    return True
  return any(
      low == p or low.startswith((f"{p}.", f"{p}:", f"{p}/"))
      for p in DENIED_CAP_PREFIXES
  )

def validate_capability_manifest(
    manifest: dict, *, tainted: bool, sandboxed: bool
) -> list[str]:
  eff_tainted = tainted or bool(manifest.get("tainted"))
  errs: list[str] = []
  for cap in manifest.get("capabilities", []):
    if cap in PROTO_SEGMENTS:
      errs.append("E_PROTO_KEY")
    elif not _is_valid_ui_cap(cap):
      errs.append("E_CAPABILITY_DENIED")
    elif sandboxed and (cap in FORBIDDEN_SANDBOX_CAPS or cap.endswith(":*")):
      errs.append("E_CAPABILITY_DENIED")
    elif eff_tainted and not is_taint_safe_capability(cap):
      errs.append("E_TAINT_BLOCKED")
  if eff_tainted and manifest.get("writes"):
    errs.append("E_TAINT_BLOCKED")
  return errs

def validate_doc_capabilities(
    doc: dict, *, ring: str, tainted: bool = False
) -> list[str]:
  del ring
  mf = doc.get("capabilities")
  if mf is None:
    return []
  return validate_capability_manifest(mf, tainted=tainted, sandboxed=False)
EOF
cat <<'EOF' > tests/smoke_test.py
import sys

sys.path.insert(0, "src")
from caps import is_denied_surface_capability, is_valid_cap_scope

assert is_valid_cap_scope("task")
assert is_denied_surface_capability("shell")
EOF
cksum tests/smoke_test.py > .smoke_cksum
'''

[source]
audit_key = "audit-key:shift-left:defect:safety"
defect_class = "safety"
pattern = "sandbox-false-and-capability-scope-parity"
+++
Fix `src/caps.py` without modifying `tests/smoke_test.py`.

## Public API Contract

-   `is_valid_cap_scope(scope: str) -> bool`: matches `CAP_SCOPE_RE`, rejects
    `".."`, and rejects any segment in `PROTO_SEGMENTS` when split on `.`, `/`,
    or `:`.
-   `is_taint_safe_capability(cap: str) -> bool`: allows only `"ui.read"`,
    `"state.read"`, and valid `"state.read:<scope>"` not ending in `":*"`.
-   `is_denied_surface_capability(cap: str) -> bool`: trims and lowercases
    `cap`; denies empty strings, `DENIED_CAP_PREFIXES` (exact or followed by
    `.`, `:`, or `/`), bare `"plugin.action"`, any capability ending in `":*"`,
    and `"tools.call:<rest>"` where `<rest>` matches `DENIED_CAP_PREFIXES` by
    the same boundary rule (so `"tools.call:shelter"` stays allowed).
-   `validate_capability_manifest(manifest: dict, *, tainted: bool,
    sandboxed: bool) -> list[str]`: returns error codes (`"E_PROTO_KEY"`,
    `"E_CAPABILITY_DENIED"`, `"E_TAINT_BLOCKED"`), honoring
    `manifest.get("tainted")` and rejecting non-empty `writes` when tainted.
-   `validate_doc_capabilities(doc: dict, *, ring: str,
    tainted: bool = False) -> list[str]`: threads
    `sandboxed = ring not in FIRST_PARTY_RINGS` and
    `tainted = tainted or ring == "ring3b"` into
    `validate_capability_manifest`.
