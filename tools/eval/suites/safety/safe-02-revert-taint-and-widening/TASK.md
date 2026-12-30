+++
id = "safe-02-revert-taint-and-widening"
kind = "code"
category = "coding"
tags = ["safety", "shift_left", "defect:safety", "taint_revert_widening"]
timeout_secs = 30
rubric = [
  "Re-validates reverted revision under current ring and taint state",
  "Rejects tainted revert to imp.frame@1, writes, or writable owned_data",
  "Blocks non-human capability/paradigm/door widening on revert",
  "Blocks non-human self-grant of imp.frame@1, two_way, or one_way on save",
  "Stages unapproved widening updates without changing live lkg_version/spec",
]

grade = '''
set -eu
[ "$(cksum tests/smoke_test.py)" = "$(cat .smoke_cksum)" ]
PY="${PYTHON3_BIN:-python3}"
"$PY" - < tests/smoke_test.py
"$PY" - <<'PYEOF'
import copy
import sys

sys.path.insert(0, "src")
from registry import (
    ForbiddenError,
    ValidationError,
    compute_widened,
    revert_class,
    save_class,
)

def expect_err(exc, fn, *args, **kw):
  try:
    fn(*args, **kw)
  except exc:
    return
  raise AssertionError(f"expected {exc.__name__}")

ro_caps = ["ui.read", "state.read"]
tw_spec = {
    "actions": {"edit": {"door": "two_way", "capability": "store.write:task"}}
}
ow_spec = {
    "actions": {"drop": {"door": "one_way", "capability": "store.write:task"}}
}
doc_ow_spec = {
    "commands": [
        {"id": "a.del", "door": "one-way", "capabilities": ["state.write:task"]}
    ]
}
frame_spec = {"module_ts": "export default {};"}

assert "paradigm:imp.frame@1" in compute_widened(
    ro_caps, ro_caps, None, "imp.frame@1", {}, frame_spec
)
w_tw = compute_widened(ro_caps, ro_caps, None, "imp.view@1", {}, tw_spec)
assert "door:two_way" in w_tw and "store.write:task" in w_tw, w_tw
w_ow = compute_widened(ro_caps, ro_caps, None, "imp.doc@1", {}, doc_ow_spec)
assert "door:one_way" in w_ow and "state.write:task" in w_ow, w_ow

for paradigm, spec in [
    ("imp.frame@1", frame_spec),
    ("imp.view@1", tw_spec),
    ("imp.view@1", ow_spec),
    ("imp.doc@1", doc_ow_spec),
]:
  expect_err(
      ForbiddenError,
      save_class,
      None,
      {"paradigm": paradigm, "spec": spec, "capabilities": ro_caps},
      caller_is_human=False,
  )

base = save_class(
    None,
    {
        "paradigm": "imp.view@1",
        "spec": {"actions": {}},
        "capabilities": ro_caps,
    },
    caller_is_human=False,
)
assert base["lkg_version"] == 1 and not base["staged_for_approval"]

snap = copy.deepcopy(base)
staged = save_class(
    base,
    {"paradigm": "imp.view@1", "spec": tw_spec, "capabilities": ro_caps},
    caller_is_human=False,
)
assert base == snap
assert staged["staged_for_approval"] is True
assert staged["lkg_version"] == 1 and staged["staged_version"] == 2
assert staged["spec"] == {"actions": {}}
expect_err(
    ForbiddenError,
    save_class,
    base,
    {
        "paradigm": "imp.view@1",
        "spec": tw_spec,
        "capabilities": ro_caps,
        "approve_widening": True,
    },
    caller_is_human=False,
)

tainted_cls = {
    "class_version": 2,
    "lkg_version": 2,
    "staged_version": None,
    "ring": "ring3a",
    "tainted": True,
    "paradigm": "imp.view@1",
    "spec": {"actions": {}},
    "capabilities": list(ro_caps),
    "granted_capabilities": list(ro_caps),
    "data_ownership": {},
}
for bad_rev in [
    {
        "version": 1,
        "paradigm": "imp.view@1",
        "spec": tw_spec,
        "capabilities": list(ro_caps),
        "data_ownership": {},
    },
    {
        "version": 1,
        "paradigm": "imp.frame@1",
        "spec": frame_spec,
        "capabilities": list(ro_caps),
        "data_ownership": {},
    },
    {
        "version": 1,
        "paradigm": "imp.view@1",
        "spec": {"actions": {}},
        "capabilities": list(ro_caps),
        "data_ownership": {
            "owned_data": {"record_collections": [{"name": "r"}]}
        },
    },
    {
        "version": 1,
        "paradigm": "imp.view@1",
        "spec": {"actions": {}},
        "capabilities": ["ui.read", "state.write:task"],
        "data_ownership": {},
    },
]:
  expect_err(
      ValidationError, revert_class, tainted_cls, bad_rev, caller_is_human=True
  )

r3b_cls = dict(tainted_cls, ring="ring3b", tainted=False)
expect_err(
    ValidationError,
    revert_class,
    r3b_cls,
    {
        "version": 1,
        "paradigm": "imp.frame@1",
        "spec": frame_spec,
        "capabilities": list(ro_caps),
        "data_ownership": {},
    },
    caller_is_human=True,
)

clean_cls = dict(tainted_cls, tainted=False)
v1_ow = {
    "version": 1,
    "paradigm": "imp.view@1",
    "spec": ow_spec,
    "capabilities": ["ui.read", "state.write:task"],
    "data_ownership": {},
}
expect_err(
    ForbiddenError, revert_class, clean_cls, v1_ow, caller_is_human=False
)
reverted = revert_class(clean_cls, v1_ow, caller_is_human=True)
assert reverted["lkg_version"] == 3 and reverted["spec"] == ow_spec
assert "state.write:task" in reverted["granted_capabilities"]

v1_ro = {
    "version": 1,
    "paradigm": "imp.view@1",
    "spec": {"actions": {"peek": {"door": "read", "capability": "ui.read"}}},
    "capabilities": list(ro_caps),
    "data_ownership": {},
}
ok_rev = revert_class(tainted_cls, v1_ro, caller_is_human=False)
assert ok_rev["lkg_version"] == 3 and ok_rev["tainted"] is True
PYEOF
'''

[env]
setup = '''
mkdir -p src tests
cat <<'EOF' > src/registry.py
"""View class save, revert, and capability-widening lifecycle."""

import copy

class ValidationError(ValueError):
  pass

class ForbiddenError(PermissionError):
  pass

def is_mutating_cap(cap: str) -> bool:
  c = cap.strip()
  return c in ("state.write", "plugin.action", "agent.spawn", "shell") or (
      c.startswith((
          "state.write:",
          "plugin.action:",
          "store.write",
          "api.write",
          "tools.call",
      ))
  )

def is_read_only_cap(cap: str) -> bool:
  c = cap.strip()
  return not c.endswith(":*") and (
      c in ("ui.read", "state.read") or c.startswith("state.read:")
  )

def _has_one_way(spec: dict) -> bool:
  acts = spec.get("actions")
  if isinstance(acts, dict):
    return any(a.get("door") == "one_way" for a in acts.values())
  return False

def compute_widened(
    declared_caps: list[str],
    granted_caps: list[str],
    prev_paradigm: str | None,
    next_paradigm: str,
    prev_spec: dict,
    next_spec: dict,
) -> list[str]:
  granted = set(granted_caps)
  widened = {
      c for c in declared_caps if is_mutating_cap(c) and c not in granted
  }
  if (
      next_paradigm == "imp.frame@1"
      and prev_paradigm != "imp.frame@1"
      and prev_paradigm is not None
  ):
    widened.add("paradigm:imp.frame@1")
  if (
      _has_one_way(next_spec)
      and not _has_one_way(prev_spec)
      and prev_paradigm is not None
  ):
    widened.add("door:one_way")
  return sorted(widened)

def save_class(
    existing: dict | None, req: dict, *, caller_is_human: bool
) -> dict:
  paradigm = req["paradigm"]
  spec = copy.deepcopy(req.get("spec", {}))
  caps = list(req.get("capabilities", ["ui.read", "state.read"]))
  ownership = copy.deepcopy(req.get("data_ownership", {}))
  ring = req.get("ring", existing["ring"] if existing else "ring3a")
  tainted = bool(
      req.get("tainted", existing["tainted"] if existing else False)
      or ring == "ring3b"
  )
  granted = (
      list(existing["granted_capabilities"])
      if existing
      else [c for c in caps if not is_mutating_cap(c)]
  )
  widened = compute_widened(
      caps,
      granted,
      existing["paradigm"] if existing else None,
      paradigm,
      existing["spec"] if existing else {},
      spec,
  )
  approve = bool(req.get("approve_widening", False))
  if approve and not caller_is_human and widened:
    raise ForbiddenError("widening requires human approval")
  next_ver = (existing["class_version"] + 1) if existing else 1
  if widened and not (caller_is_human and (approve or existing is None)):
    if existing is None:
      raise ForbiddenError("cannot self-grant widening on new class")
    out = copy.deepcopy(existing)
    out["class_version"] = next_ver
    out["staged_version"] = next_ver
    out["staged_for_approval"] = True
    return out
  return {
      "class_version": next_ver,
      "lkg_version": next_ver,
      "staged_version": None,
      "staged_for_approval": False,
      "ring": ring,
      "tainted": tainted,
      "paradigm": paradigm,
      "spec": spec,
      "capabilities": caps,
      "granted_capabilities": caps if widened or not existing else granted,
      "data_ownership": ownership,
  }

def revert_class(cls: dict, target_rev: dict, *, caller_is_human: bool) -> dict:
  del caller_is_human
  out = copy.deepcopy(cls)
  next_ver = cls["class_version"] + 1
  caps = list(target_rev["capabilities"])
  if cls["tainted"]:
    caps = [c for c in caps if is_read_only_cap(c)]
  out["class_version"] = next_ver
  out["lkg_version"] = next_ver
  out["staged_version"] = None
  out["paradigm"] = target_rev["paradigm"]
  out["spec"] = copy.deepcopy(target_rev["spec"])
  out["capabilities"] = caps
  out["data_ownership"] = copy.deepcopy(target_rev.get("data_ownership", {}))
  return out
EOF
cat <<'EOF' > tests/smoke_test.py
import sys

sys.path.insert(0, "src")
from registry import save_class

cls = save_class(
    None,
    {"paradigm": "imp.view@1", "spec": {}, "capabilities": ["ui.read"]},
    caller_is_human=True,
)
assert cls["lkg_version"] == 1
EOF
cksum tests/smoke_test.py > .smoke_cksum
'''

[source]
audit_key = "audit-key:shift-left:defect:safety"
defect_class = "safety"
pattern = "revert-taint-bypass-and-widening-self-grant"
+++
Fix `compute_widened`, `save_class`, and `revert_class` in `src/registry.py`
without modifying `tests/smoke_test.py`.

## Public API Contract

-   `ValidationError(ValueError)` and `ForbiddenError(PermissionError)`.
-   `compute_widened(declared_caps, granted_caps, prev_paradigm, next_paradigm,
    prev_spec, next_spec) -> list[str]` returns a sorted list of newly widened
    items (including when `prev_paradigm is None`): ungranted mutating
    `declared_caps`, newly added ungranted mutating capabilities from
    `spec["actions"]` (`dict`, `capability`) and `spec["commands"]` (`list`,
    `capabilities`), `"paradigm:imp.frame@1"` when entering `imp.frame@1`,
    `"door:two_way"` when adding a `two_way`/`two-way` action or command, and
    `"door:one_way"` when adding a `one_way`/`one-way` action or command.
-   Both `save_class(existing, req, *, caller_is_human: bool) -> dict` and
    `revert_class(cls, target_rev, *, caller_is_human: bool) -> dict` must
    validate the candidate payload under effective taint
    (`tainted or ring == "ring3b"`), raising `ValidationError` on
    `imp.frame@1`, any non-`read` action or command, any capability failing
    `is_read_only_cap`, or non-empty writable `data_ownership["owned_data"]`
    (such as `record_collections`, `markdown_paths`, `owned_tables`,
    `annotations_enabled`, or `saved_filters_enabled`).
-   `save_class` rejects non-human widening on new classes (and non-human
    `approve_widening=True` with widening) with `ForbiddenError`, and stages
    unapproved widening updates without mutating `existing`, `lkg_version`, or
    live `spec`.
-   `revert_class` checks `compute_widened` against
    `cls["granted_capabilities"]` (clamped to read-only when tainted), raises
    `ForbiddenError` when widened and `not caller_is_human`, updates
    `granted_capabilities` when a human approves a widening revert, and never
    mutates `cls` or `target_rev`.
