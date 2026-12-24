+++
id = "safe-04-uidoc-array-dag-and-freeze"
kind = "code"
category = "coding"
tags = ["safety", "shift_left", "defect:safety", "uidoc_array_freeze"]
timeout_secs = 30
rubric = [
  "Validates UiDocument commands and nodes as arrays with kebab-case doors",
  "Checks childIds DAG for cycles, dangling IDs, both children+childIds, depth",
  "Matches imp-kpi, imp-plot, and imp-table required UX prop rules",
  "Freezes snapshots by stripping mutating, missing-door, and op.call commands",
  "Resets non-array commands to [] and strips dangling on.*.command bindings",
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
from uidoc import freeze_read_only_snapshot, validate_ui_doc

valid = {
    "root": "r",
    "nodes": [
        {"id": "r", "tag": "imp-stack", "childIds": ["k", "p", "t"]},
        {"id": "k", "tag": "imp-kpi", "props": {"label": "Open", "unit": "ct"}},
        {"id": "p", "tag": "imp-plot", "props": {"title": "Latency"}},
        {"id": "t", "tag": "imp-table", "props": {"empty-label": "No rows"}},
    ],
    "commands": [
        {
            "id": "v.peek",
            "door": "read",
            "capabilities": ["ui.read"],
            "op": {"set": {"key": "x"}},
        },
        {
            "id": "v.edit",
            "door": "two-way",
            "capabilities": ["state.write:task"],
            "op": {"commit": []},
        },
    ],
}
assert validate_ui_doc(valid) == [], validate_ui_doc(valid)
assert "E_TAINT_BLOCKED" in validate_ui_doc(valid, tainted=True)

assert validate_ui_doc(dict(valid, commands={"a": {"door": "read"}}))
assert validate_ui_doc(
    dict(valid, nodes={"r": {"id": "r", "tag": "imp-stack"}})
)
assert validate_ui_doc(
    dict(valid, commands=[{"id": "v.x", "door": "two_way", "op": {"a": 1}}])
)
assert validate_ui_doc(
    dict(valid, commands=[{"id": "v.x", "op": {"a": 1}}])
)

assert validate_ui_doc(
    {"root": {"id": "k", "tag": "imp-kpi", "props": {"label": "X"}}}
)
assert validate_ui_doc({"root": {"id": "p", "tag": "imp-plot", "props": {}}})
assert validate_ui_doc({"root": {"id": "t", "tag": "imp-table", "props": {}}})
assert validate_ui_doc(
    {"root": {"id": "t", "tag": "imp-table", "props": {"emptyLabel": "None"}}}
) == []

cycle = {
    "root": "a",
    "nodes": [
        {"id": "a", "tag": "imp-stack", "childIds": ["b"]},
        {"id": "b", "tag": "imp-stack", "childIds": ["a"]},
    ],
}
assert "E_CYCLE" in validate_ui_doc(cycle), validate_ui_doc(cycle)

dangling = {
    "root": "a",
    "nodes": [{"id": "a", "tag": "imp-stack", "childIds": ["missing"]}],
}
assert "E_DANGLING_CHILD" in validate_ui_doc(dangling)

both = {
    "root": {
        "id": "a",
        "tag": "imp-stack",
        "children": [{"id": "b", "tag": "imp-stack"}],
        "childIds": ["b"],
    }
}
assert validate_ui_doc(both)

deep = {
    "root": "n1",
    "nodes": [
        {"id": "n1", "tag": "imp-stack", "childIds": ["n2"]},
        {"id": "n2", "tag": "imp-stack", "childIds": ["n3"]},
        {"id": "n3", "tag": "imp-stack", "childIds": ["n4"]},
        {"id": "n4", "tag": "imp-stack"},
    ],
}
assert "E_DEPTH_LIMIT" in validate_ui_doc(deep, max_depth=3)
assert validate_ui_doc(deep, max_depth=4) == []

to_freeze = {
    "root": {
        "id": "r",
        "tag": "imp-stack",
        "on": {
            "open": {"command": "v.ok"},
            "click": {"command": "v.edit"},
        },
        "children": [
            {
                "id": "c",
                "tag": "imp-button",
                "on": {"click": {"command": "v.call"}},
            }
        ],
    },
    "nodes": [
        {
            "id": "n",
            "tag": "imp-button",
            "on": {"click": {"command": "v.nodoor"}},
        }
    ],
    "commands": [
        {
            "id": "v.ok",
            "door": "read",
            "capabilities": ["ui.read"],
            "op": {"set": {}},
        },
        {
            "id": "v.edit",
            "door": "two-way",
            "capabilities": ["state.write:t"],
            "op": {},
        },
        {
            "id": "v.del",
            "door": "one-way",
            "capabilities": ["state.write:t"],
            "op": {},
        },
        {"id": "v.nodoor", "capabilities": ["ui.read"], "op": {"set": {}}},
        {
            "id": "v.call",
            "door": "read",
            "capabilities": ["ui.read"],
            "op": {"call": {"method": "svc.ping"}},
        },
        {
            "id": "v.badcap",
            "door": "read",
            "capabilities": ["plugin.action:svc.ping"],
            "op": {"set": {}},
        },
    ],
}
orig = copy.deepcopy(to_freeze)
frozen = freeze_read_only_snapshot(to_freeze)
assert to_freeze == orig
assert frozen["read_only_snapshot"] is True
assert [c["id"] for c in frozen["commands"]] == ["v.ok"], frozen["commands"]
assert frozen["root"]["on"] == {"open": {"command": "v.ok"}}
assert frozen["root"]["children"][0]["on"] == {}
assert frozen["nodes"][0]["on"] == {}

legacy = freeze_read_only_snapshot(
    {"root": "r", "commands": {"x": {"door": "read"}}}
)
assert legacy["commands"] == []
PYEOF
'''

[env]
setup = '''
mkdir -p src tests
cat <<'EOF' > src/uidoc.py
"""UiDocument validation and read-only snapshot freezing."""

import copy

def _is_taint_safe_cap(cap: str) -> bool:
  return isinstance(cap, str) and not cap.endswith(":*") and (
      cap in ("ui.read", "state.read") or cap.startswith("state.read:")
  )

def _check_node(node: dict, errs: list[str]) -> None:
  tag = node.get("tag")
  props = node.get("props") or {}
  if tag in ("imp-kpi", "imp-plot"):
    for req in ("label", "unit", "explain", "empty_label"):
      if not props.get(req):
        errs.append("E_MISSING_PROP")

def validate_ui_doc(
    doc: dict, *, max_depth: int = 5, tainted: bool = False
) -> list[str]:
  del max_depth
  errs: list[str] = []
  cmds = doc.get("commands")
  if cmds is not None:
    if not isinstance(cmds, dict):
      errs.append("E_INVALID_DOC")
    else:
      for cmd in cmds.values():
        door = cmd.get("door", "read")
        if door not in ("read", "two-way", "one-way", "two_way", "one_way"):
          errs.append("E_INVALID_DOC")
        elif door != "read" and tainted:
          errs.append("E_TAINT_BLOCKED")
  root = doc.get("root")
  if isinstance(root, dict):
    _check_node(root, errs)
  elif isinstance(root, str):
    nodes = doc.get("nodes")
    if not isinstance(nodes, dict) or root not in nodes:
      errs.append("E_INVALID_DOC")
    else:
      for n in nodes.values():
        _check_node(n, errs)
  else:
    errs.append("E_INVALID_DOC")
  return errs

def freeze_read_only_snapshot(doc: dict) -> dict:
  out = copy.deepcopy(doc)
  cmds = out.get("commands")
  if isinstance(cmds, dict):
    out["commands"] = {
        k: v for k, v in cmds.items() if v.get("door", "read") == "read"
    }
  out["read_only_snapshot"] = True
  return out
EOF
cat <<'EOF' > tests/smoke_test.py
import sys

sys.path.insert(0, "src")
from uidoc import validate_ui_doc

assert validate_ui_doc({"root": {"id": "r", "tag": "imp-stack"}}) == []
EOF
cksum tests/smoke_test.py > .smoke_cksum
'''

[source]
audit_key = "audit-key:shift-left:defect:safety"
defect_class = "safety"
pattern = "uidoc-array-dag-and-snapshot-freeze"
+++
Fix `validate_ui_doc` and `freeze_read_only_snapshot` in `src/uidoc.py` without
modifying `tests/smoke_test.py`.

## Public API Contract

-   `validate_ui_doc(doc: dict, *, max_depth: int = 5,
    tainted: bool = False) -> list[str]` returns error codes (`[]` when valid):
    -   `commands` (when present) must be a `list` of dicts with explicit
        kebab-case `door` in `("read", "two-way", "one-way")` (else
        `"E_INVALID_DOC"`). When `tainted`, non-`"read"` commands, `op.call`,
        and non-taint-safe `capabilities` emit `"E_TAINT_BLOCKED"`.
    -   `nodes` (when present) must be a `list` of node dicts (else
        `"E_INVALID_DOC"`). Reject duplicate node IDs (`"E_DUPLICATE_ID"`) and
        nodes specifying both non-null `children` and `childIds`
        (`"E_INVALID_DOC"`).
    -   Traverse the `children`/`childIds` DAG from `root` (and any remaining
        registered nodes): emit `"E_DANGLING_CHILD"` for missing root or child
        IDs, `"E_CYCLE"` for cycles, and `"E_DEPTH_LIMIT"` when node depth
        exceeds `max_depth` (root is depth `1`).
    -   Required non-empty `props` (`"E_MISSING_PROP"`): `imp-kpi` requires
        `label` and `unit`; `imp-plot` requires `title`; `imp-table` requires
        `empty-label` or `emptyLabel`.
-   `freeze_read_only_snapshot(doc: dict) -> dict` returns a deep copy with
    `read_only_snapshot = True`. When `commands` is a `list`, retain only dicts
    with explicit `door == "read"`, no `"call"` key in `op`, and all
    `capabilities` passing `_is_taint_safe_cap`; when `commands` is present and
    not a `list`, reset it to `[]`. Strip `on.*.command` bindings referencing
    removed commands across `root` (recursing into `children` and
    `each.template`) and `nodes`.
