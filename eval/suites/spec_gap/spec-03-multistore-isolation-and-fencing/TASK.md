+++
id = "spec-03-multistore-isolation-and-fencing"
kind = "code"
category = "coding"
tags = ["spec_gap", "shift_left", "defect:spec_gap", "multi_store"]
timeout_secs = 30
rubric = [
  "Enforces disjoint handle grammar forbidding double-hyphen and collisions",
  "Routes omitted store to origin_alias and clamps all remote host-local tools",
  "Partitions prompt cache key by store_alias, trust_tier, and acl_hash",
  "Reserves state:store: to store, keeps wake push zero-content, fences cursor",
]

grade = '''
set -eu
[ "$(cksum tests/smoke_test.py)" = "$(cat .smoke_cksum)" ]
PY="${PYTHON3_BIN:-python3}"
"$PY" - < tests/smoke_test.py
"$PY" - <<'PYEOF'
import sys

sys.path.insert(0, "src")
from multistore import (
    PolicyError,
    advance_cursor_fenced,
    authorize_node_write,
    authorize_turn_tool,
    build_push_envelope,
    prompt_cache_key,
    validate_handle,
)

def expect_err(fn, *a, **kw):
  try:
    fn(*a, **kw)
  except PolicyError:
    return
  raise AssertionError(f"expected PolicyError from {fn.__name__}")

hs, ts = {"alice"}, {"triage"}
def vh(kind, owner, name):
  return validate_handle(
      kind, owner, name, existing_humans=hs, existing_team_agents=ts,
  )

assert vh("human", None, "bob-1") == "human:bob-1"
assert vh("team_agent", None, "ci-bot") == "agent:ci-bot"
assert vh("owned_agent", "alice", "lead") == "agent:alice--lead"
for args in [
    ("human", None, "alice--ops"),
    ("human", None, "all"),
    ("human", None, "owner"),
    ("human", None, "store"),
    ("human", None, "triage"),
    ("human", None, "a" * 25),
    ("team_agent", None, "alice--lead"),
    ("team_agent", None, "alice"),
    ("team_agent", None, "a" * 49),
    ("owned_agent", "alice--x", "lead"),
    ("owned_agent", "alice", "sub--lead"),
    ("owned_agent", "alice", "a" * 25),
    ("owned_agent", None, "lead"),
]:
  expect_err(vh, *args)

remote_spoof = {
    "origin_alias": "team-a",
    "origin_remote": True,
    "allowed_read": ["team-a"],
    "allowed_write": ["team-a"],
    "initiating_principal": "human:alice",
    "provenance": "directive",
}
assert authorize_turn_tool(
    remote_spoof, tool_kind="store", requested_store=None,
    is_write=True, host_owner="human:alice",
) == "team-a"
expect_err(
    authorize_turn_tool, remote_spoof, tool_kind="store",
    requested_store="personal", is_write=False, host_owner="human:alice",
)
for tk in ("fs", "shell", "git", "mcp", "secrets", "plugin_setup"):
  expect_err(
      authorize_turn_tool, remote_spoof, tool_kind=tk,
      requested_store=None, is_write=False, host_owner="human:alice",
  )
assert authorize_turn_tool(
    remote_spoof, tool_kind="shell", requested_store=None,
    is_write=True, host_owner="human:alice", sandboxed=True,
) == "team-a"
assert authorize_turn_tool(
    remote_spoof, tool_kind="fs", requested_store=None,
    is_write=False, host_owner="human:alice", owner_signed=True,
) == "team-a"
ro_scope = dict(remote_spoof, allowed_write=[])
expect_err(
    authorize_turn_tool, ro_scope, tool_kind="store",
    requested_store=None, is_write=True, host_owner="human:alice",
)
local_scope = dict(remote_spoof, origin_alias="personal", origin_remote=False,
                   allowed_read=["personal"], allowed_write=["personal"])
assert authorize_turn_tool(
    local_scope, tool_kind="shell", requested_store=None,
    is_write=True, host_owner="human:alice",
) == "personal"

k1 = prompt_cache_key("s", "agent:lead", "lead", "personal", "owner", "h1")
k2 = prompt_cache_key("s", "agent:lead", "lead", "team-a", "owner", "h1")
k3 = prompt_cache_key("s", "agent:lead", "lead", "team-a", "member", "h1")
k4 = prompt_cache_key("s", "agent:lead", "lead", "team-a", "member", "h2")
assert len({k1, k2, k3, k4}) == 4

prefs = "state:human:alice:ui.prefs"
pause = "policy:swarm.task_dispatch.pause"
for nid, caller, role, want in [
    ("state:store:k", "store", "owner", True),
    ("state:store:k", "human:alice", "owner", False),
    ("state:store:k", "human:carol", "admin", False),
    (prefs, "human:alice", "member", True),
    (prefs, "human:bob", "owner", False),
    (prefs, "store", "owner", True),
    (pause, "human:alice", "owner", True),
    (pause, "human:carol", "admin", True),
    (pause, "human:bob", "member", False),
    (pause, "agent:lead", "owner", False),
]:
  assert authorize_node_write(nid, caller=caller, role=role) is want

route = {"store_id": "team-a", "target_kind": "thread", "target_id": "msg-9"}
wake = build_push_envelope("wake", rid="r1", mid="m1", route=route)
assert wake == {"v": 1, "mode": "wake", "rid": "r1", "mid": "m1"}
e2ee = build_push_envelope(
    "e2ee", rid="r1", mid="m1", route=route,
    encrypt_fn=lambda r: ("ek", "ct:" + r["store_id"]),
)
assert e2ee == {
    "v": 1, "mode": "e2ee", "rid": "r1", "mid": "m1",
    "enc": "ek", "ct": "ct:team-a",
}
expect_err(build_push_envelope, "e2ee", rid="r1", mid="m1", route=route)

st = {"cursor": 10, "lease_holder": "r-2", "fencing_token": 5}
for seq, holder, tok in [(12, "r-1", 5), (12, "r-2", 4), (9, "r-2", 5)]:
  expect_err(
      advance_cursor_fenced, st,
      next_seq=seq, lease_holder=holder, fencing_token=tok,
  )
assert st["cursor"] == 10
got = advance_cursor_fenced(
    st, next_seq=15, lease_holder="r-2", fencing_token=5,
)
assert got == 15 and st["cursor"] == 15
PYEOF
'''

[env]
setup = '''
set -eu
mkdir -p src tests
cat <<'EOF' > src/multistore.py
class PolicyError(ValueError):
  pass

def validate_handle(
    kind, owner, name, *, existing_humans, existing_team_agents
):
  del existing_humans, existing_team_agents
  if kind == "human":
    return f"human:{name}"
  if kind == "owned_agent":
    return f"agent:{owner}--{name}"
  return f"agent:{name}"

def authorize_turn_tool(
    scope, *, tool_kind, requested_store, is_write, host_owner,
    sandboxed=False, owner_signed=False,
):
  del scope, tool_kind, is_write, host_owner, sandboxed, owner_signed
  return requested_store or "personal"

def prompt_cache_key(
    spawn_id, principal, role, store_alias, trust_tier, acl_hash
):
  del store_alias, trust_tier, acl_hash
  return (spawn_id, principal, role)

def authorize_node_write(node_id, *, caller, role):
  del node_id
  return caller == "store" or role in {"owner", "admin"}

def build_push_envelope(mode, *, rid, mid, route, encrypt_fn=None):
  del encrypt_fn
  return {"v": 1, "mode": mode, "rid": rid, "mid": mid, **route}

def advance_cursor_fenced(state, *, next_seq, lease_holder, fencing_token):
  del lease_holder, fencing_token
  state["cursor"] = next_seq
  return next_seq
EOF
cat <<'EOF' > tests/smoke_test.py
import sys

sys.path.insert(0, "src")
from multistore import prompt_cache_key

assert isinstance(prompt_cache_key("s", "p", "r", "a", "t", "h"), tuple)
EOF
cksum tests/smoke_test.py > .smoke_cksum
'''

[source]
audit_key = "audit-key:shift-left:defect:spec_gap"
defect_class = "spec_gap"
pattern = "multistore-isolation-handles-push-and-fencing"
+++
Fix `src/multistore.py` to enforce multi-store isolation, reserved state
namespaces, zero-content wake push envelopes, and fenced cursor advancement
without modifying `tests/smoke_test.py`.

## Public API Contract

-   `PolicyError(ValueError)`.
-   `validate_handle(kind, owner, name, *, existing_humans,
    existing_team_agents) -> str`: match `^[a-z0-9][a-z0-9._-]*$`, forbid
    `"--"`, and reject reserved tokens `{"owner", "human", "all", "store",
    "system", "plugin", "agent", "role", "local", "user", "you", "personal",
    "team"}`. For `"human"` (`1..=24` chars), reject names in
    `existing_team_agents` and return `f"human:{name}"`. For `"team_agent"`
    (`1..=48` chars), reject names in `existing_humans` and return
    `f"agent:{name}"`. For `"owned_agent"`, require valid `owner` and `name`
    (each `1..=24` chars) and return `f"agent:{owner}--{name}"`.
-   `authorize_turn_tool(scope, *, tool_kind, requested_store, is_write,
    host_owner, sandboxed=False, owner_signed=False) -> str`: default
    `requested_store is None` to `scope["origin_alias"]`; require membership in
    `allowed_write` (if `is_write`) else `allowed_read`. When
    `scope["origin_remote"]` is truthy, deny `tool_kind` in
    `{"fs", "shell", "git", "mcp", "secrets", "plugin_setup"}` regardless of
    `initiating_principal` or `provenance` unless `sandboxed` or `owner_signed`
    is `True`.
-   `prompt_cache_key(spawn_id, principal, role, store_alias, trust_tier,
    acl_hash) -> tuple`: return the 6-tuple of all arguments.
-   `authorize_node_write(node_id, *, caller, role) -> bool`: allow
    `state:store:*` strictly for `caller == "store"`; allow
    `state:human:ID:KEY` and `state:agent:ID:KEY` strictly for `caller ==
    "store"` or the exact `human:ID`/`agent:ID` actor; allow
    `policy:swarm.task_dispatch.pause` for `caller == "store"` or a `human:`
    caller with `role in {"owner", "admin"}`; return `False` otherwise.
-   `build_push_envelope(mode, *, rid, mid, route, encrypt_fn=None) -> dict`:
    for `"wake"`, return strictly `{"v": 1, "mode": "wake", "rid": rid,
    "mid": mid}`; for `"e2ee"`, require callable `encrypt_fn(route) ->
    (enc, ct)` and return strictly `{"v": 1, "mode": "e2ee", "rid": rid,
    "mid": mid, "enc": enc, "ct": ct}`; raise `PolicyError` otherwise.
-   `advance_cursor_fenced(state, *, next_seq, lease_holder,
    fencing_token) -> int`: require `lease_holder == state["lease_holder"]`,
    `fencing_token == state["fencing_token"]`, and
    `next_seq >= state["cursor"]`; otherwise raise `PolicyError` without
    mutating `state`.
