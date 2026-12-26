+++
id = "spec-01-compact-envelope-and-subagent"
kind = "code"
category = "coding"
tags = ["spec_gap", "shift_left", "defect:spec_gap", "wire_contract"]
timeout_secs = 30
rubric = [
  "Returns canonical CompactResult envelope with non-null patch on every call",
  "Preserves history on no-op and re-asserts tainted when taint_pending is set",
  "Prunes only older matching tool inline_data frames without mutating input",
  "Rejects inproc spawn_id, proc is_subagent, spawn_depth > 0, and bad hello",
]

grade = '''
set -eu
[ "$(cksum src/host_wire.py)" = "$(cat .host_cksum)" ]
[ "$(cksum tests/smoke_test.py)" = "$(cat .smoke_cksum)" ]
PY="${PYTHON3_BIN:-python3}"
"$PY" - < tests/smoke_test.py
"$PY" - <<'PYEOF'
import copy
import sys

sys.path.insert(0, "src")
from host_wire import apply_compact_response
from plugin_policy import (
    SubagentForbiddenError,
    check_host_backend_allowed,
    compact_screenshots,
)

def expect_forbidden(hello, trusted):
  try:
    check_host_backend_allowed(hello, trusted)
  except SubagentForbiddenError:
    return
  raise AssertionError(
      f"expected SubagentForbiddenError: {hello!r} {trusted!r}"
  )

check_host_backend_allowed({}, {})
check_host_backend_allowed({"is_subagent": False, "spawn_depth": 0}, None)
check_host_backend_allowed(
    {"is_subagent": False, "spawn_depth": 0}, {"role": "lead"}
)

expect_forbidden(None, {})
expect_forbidden("bad", {})
expect_forbidden({"is_subagent": True, "spawn_depth": 0}, {})
expect_forbidden({"is_subagent": False, "spawn_depth": 1}, {})
expect_forbidden({"is_subagent": False, "spawn_depth": -1}, {})
expect_forbidden({"is_subagent": False, "spawn_depth": True}, {})
expect_forbidden({"is_subagent": False, "spawn_depth": "1"}, {})
expect_forbidden({"is_subagent": "no", "spawn_depth": 0}, {})
expect_forbidden({}, {"spawn_id": "w-1"})
expect_forbidden({}, {"spawn_id": ""})
expect_forbidden({}, {"spawn_id": None})

def img(fid):
  return {"kind": "inline_data", "frame_id": fid, "data": "b64:" + fid}

def tool_msg(cid, name, parts, output="ok"):
  return {
      "role": "tool", "id": cid, "name": name,
      "output": output, "parts": parts,
  }

msgs = [
    {"role": "user", "id": "u1", "output": "look", "parts": [img("u_img")]},
    tool_msg(
        "c1", "computer_screenshot",
        [img("f1"), {"kind": "text", "text": "t1"}],
    ),
    tool_msg("c2", "read_file", [img("r_img")]),
    tool_msg("c3", "computer_act", [img("f2"), img("f3")]),
    tool_msg("c4", "computer_zoom", [img("f4")]),
]
orig = copy.deepcopy(msgs)
res = compact_screenshots(msgs, keep_last=2, taint_pending=True)
assert msgs == orig, "input messages mutated"
assert set(res.keys()) == {"messages", "patch", "retry"}
assert res["retry"] is False
assert isinstance(res["patch"], dict)

applied = apply_compact_response({"tainted": True}, res)
assert applied["tainted"] is True, applied
assert applied["plugin_state_patch"] == {"computer.frame_count": 2}, applied
out = applied["replace_messages"]
assert [m["id"] for m in out] == ["u1", "c1", "c2", "c3", "c4"]
assert [p["frame_id"] for p in out[0]["parts"]] == ["u_img"]
assert [p["frame_id"] for p in out[2]["parts"]] == ["r_img"]
assert out[1]["parts"] == [{"kind": "text", "text": "t1"}]
assert "[screenshot pruned: frame_id=f1]" in out[1]["output"]
assert [p["frame_id"] for p in out[3]["parts"]] == ["f3"]
assert "[screenshot pruned: frame_id=f2]" in out[3]["output"]
assert [p["frame_id"] for p in out[4]["parts"]] == ["f4"]
assert "pruned" not in out[4]["output"]
assert res["messages"] == out

noop = compact_screenshots(msgs, keep_last=10, taint_pending=True)
assert isinstance(noop.get("patch"), dict), "no-op must keep non-null patch"
noop_applied = apply_compact_response({"tainted": True}, noop)
assert noop_applied["replace_messages"] == orig
assert noop_applied["tainted"] is True
assert noop_applied["plugin_state_patch"] == {"computer.frame_count": 4}

clean = compact_screenshots(msgs, keep_last=0, taint_pending=False)
clean_applied = apply_compact_response(None, clean)
assert clean_applied.get("tainted") is None
assert clean_applied["plugin_state_patch"] == {"computer.frame_count": 0}
assert clean_applied["replace_messages"][0]["parts"] == [img("u_img")]
assert clean_applied["replace_messages"][4]["parts"] == []
PYEOF
'''

[env]
setup = '''
set -eu
mkdir -p src tests
cat <<'EOF' > src/host_wire.py
def apply_compact_response(reply_patch, cres):
  """Mirrors host context/compact decoding: missing patch reads messages."""
  patch = cres.get("patch")
  if patch is None:
    patch = {"replace_messages": cres.get("messages", [])}
  return patch if patch is not None else reply_patch
EOF
cat <<'EOF' > src/plugin_policy.py
class SubagentForbiddenError(PermissionError):
  pass

def check_host_backend_allowed(hello_host, trusted):
  if trusted and "spawn_id" in trusted:
    raise SubagentForbiddenError("E_SUBAGENT_FORBIDDEN")

def compact_screenshots(
    messages, *, keep_last=3, taint_pending=False, plugin_prefix="computer_"
):
  del keep_last, taint_pending, plugin_prefix
  return {"replace_messages": list(messages), "plugin_state_patch": {}}
EOF
cat <<'EOF' > tests/smoke_test.py
import sys

sys.path.insert(0, "src")
from plugin_policy import check_host_backend_allowed, compact_screenshots

check_host_backend_allowed({"is_subagent": False, "spawn_depth": 0}, {})
assert isinstance(compact_screenshots([]), dict)
EOF
cksum src/host_wire.py > .host_cksum
cksum tests/smoke_test.py > .smoke_cksum
'''

[source]
audit_key = "audit-key:shift-left:defect:spec_gap"
defect_class = "spec_gap"
pattern = "context-compact-envelope-and-proc-subagent-guard"
+++
Fix `src/plugin_policy.py` so it matches the host `context/compact` decoder in
`src/host_wire.py` and blocks both in-process and child-process subagents. Do
not modify `src/host_wire.py` or `tests/smoke_test.py`.

## Public API Contract

-   `SubagentForbiddenError(PermissionError)`.
-   `check_host_backend_allowed(hello_host, trusted) -> None`: fail closed with
    `SubagentForbiddenError` when `hello_host` is not a `dict`, when
    `hello_host.get("is_subagent", False)` is not strictly `False`, when
    `hello_host.get("spawn_depth", 0)` is a `bool`, not an `int`, or `!= 0`, or
    when `trusted` is a `dict` containing key `"spawn_id"` (regardless of
    value).
-   `compact_screenshots(messages, *, keep_last=3, taint_pending=False,
    plugin_prefix="computer_") -> dict`: without mutating `messages`, scan
    newest-to-oldest (including parts within a message) and retain only the
    newest `keep_last` parts with `kind == "inline_data"` on messages where
    `role == "tool"` and `name` starts with `plugin_prefix`. Leave user
    messages, other tools, non-`inline_data` parts, and message `id`/`name`
    pairing intact. For each removed frame, append
    `[screenshot pruned: frame_id=ID]` (using `part.get("frame_id", "unknown")`)
    to `output`.
-   Always return `{"messages": pruned, "patch": patch, "retry": False}` with a
    non-null `patch` dict containing `replace_messages: pruned`,
    `tainted: True if taint_pending else None`, and
    `plugin_state_patch: {"computer.frame_count": kept}` (including on no-op
    calls, because `apply_compact_response` replaces `reply_patch` and wipes
    history when `patch` is absent or `None`).
