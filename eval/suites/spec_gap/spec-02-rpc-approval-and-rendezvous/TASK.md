+++
id = "spec-02-rpc-approval-and-rendezvous"
kind = "code"
category = "coding"
tags = ["spec_gap", "shift_left", "defect:spec_gap", "rpc_boundary"]
timeout_secs = 30
rubric = [
  "Rejects reserved store principal and builds canonical RPC-valid inbox cards",
  "Verifies version 2, closed body keys, exact prompt, and single-use nonce",
  "Paginates post-LIMIT filtered events_since past short and empty pages",
  "Derives shared rendezvous root off state_dir and keeps frames off srcdoc",
]

grade = '''
set -eu
[ "$(cksum tests/smoke_test.py)" = "$(cat .smoke_cksum)" ]
PY="${PYTHON3_BIN:-python3}"
"$PY" - < tests/smoke_test.py
"$PY" - <<'PYEOF'
import copy
import json
import sys

sys.path.insert(0, "src")
from relay_contract import (
    ContractError,
    build_approval_card,
    plan_frame_delivery,
    resolve_rendezvous_root,
    verify_approval,
)

def expect_err(fn, *a, **kw):
  try:
    fn(*a, **kw)
  except ContractError:
    return
  raise AssertionError(f"expected ContractError from {fn.__name__}")

ch = {
    "trigger": "upload",
    "principal": "agent:worker-1",
    "session_id": "cs-0123456789ab",
    "tool": "computer_act",
    "args_summary": "path=report.csv",
    "challenge_nonce": "n-abc123",
    "action_digest": "deadbeef",
    "since_seq": 100,
    "expires_at_ms": 5000,
}

for bad in ("store", "agent:store", "human", "", "agent:other", "service:ui"):
  expect_err(build_approval_card, ch, caller_principal=bad)

card = build_approval_card(ch, caller_principal="agent:worker-1")
assert card["owner"] == "agent:worker-1"
assert card["requested_by"] == "agent:worker-1"
assert card["version"] == 1
assert set(card["body"].keys()) == {
    "inbox_kind", "decision_kind", "status",
    "title", "prompt", "options", "metadata",
}
assert card["body"]["inbox_kind"] == "decision_request"
assert card["body"]["decision_kind"] == "choice"
assert card["body"]["status"] == "open"
assert isinstance(card["body"]["title"], str) and card["body"]["title"].strip()
assert card["body"]["options"] == ["approve", "deny"]
assert card["body"]["metadata"] == ch
for k in (
    "trigger", "principal", "session_id",
    "tool", "args_summary", "challenge_nonce",
):
  assert ch[k] in card["body"]["prompt"], k
hcard = build_approval_card(ch, caller_principal="human:alice")
assert hcard["owner"] == "human:alice"

def make_resolved(base, nid="dec-1"):
  n = copy.deepcopy(base)
  n["id"] = nid
  n["version"] = 2
  n["body"]["status"] = "responded"
  return n

def make_fetcher(pages):
  def fetch(cursor, limit):
    assert limit == 500
    return list(pages.get(cursor, []))
  return fetch

req_ev = {
    "seq": 710, "kind": "decision.requested",
    "target": "dec-1", "actor": "agent:worker-1",
}
res_ev = {
    "seq": 1205,
    "kind": "decision.resolved",
    "target": "dec-1",
    "actor": "human:alice",
    "cancelled": False,
    "answer": "approve",
    "at_ms": 4000,
}
fetcher = make_fetcher({100: [], 600: [req_ev], 710: [], 1210: []})
fetcher_ok = make_fetcher({100: [], 600: [req_ev], 710: [res_ev]})
consumed = set()
node = make_resolved(card)
def chk(n, f=fetcher_ok, **kw):
  opts = {"head_seq": 1205, "now_ms": 4500, "consumed": set()}
  opts.update(kw)
  return verify_approval(ch, n, f, **opts)

assert chk(node, consumed=consumed) == "dec-1"
expect_err(chk, node, consumed=consumed)
expect_err(chk, node, fetcher)
expect_err(chk, node, max_pages=2)
expect_err(chk, node, now_ms=5001)

spoof = make_resolved(card)
spoof["body"]["summary"] = "harmless read"
expect_err(chk, spoof)

bad_prompt = make_resolved(card)
bad_prompt["body"]["prompt"] += " (safe)"
expect_err(chk, bad_prompt)

bad_ver = make_resolved(card)
bad_ver["version"] = 3
expect_err(chk, bad_ver)

bad_owner = make_resolved(card)
bad_owner["owner"] = "store"
expect_err(chk, bad_owner)

agent_res = dict(res_ev, actor="agent:worker-1")
expect_err(
    verify_approval, ch, node, make_fetcher({100: [req_ev, agent_res]}),
    head_seq=1205, now_ms=4500, consumed=set(),
)
early_res = dict(res_ev, seq=700)
expect_err(
    verify_approval, ch, node, make_fetcher({100: [early_res, req_ev]}),
    head_seq=710, now_ms=4500, consumed=set(),
)
cancelled_res = dict(res_ev, cancelled=True)
expect_err(
    verify_approval, ch, node, make_fetcher({100: [req_ev, cancelled_res]}),
    head_seq=1205, now_ms=4500, consumed=set(),
)

def rroot(rt=None, sd="/s/ui", td="/t", target="a.db"):
  return resolve_rendezvous_root(
      runtime_dir=rt, state_dir=sd, temp_dir=td, uid=1000, store_target=target,
  )

r_ui = rroot()
r_child = rroot(sd="/s/ui/agents/w1")
r_other = rroot(target="b.db")
assert r_ui == r_child and r_ui != r_other and "/s/ui" not in r_ui
assert rroot(rt="/r").startswith("/r/computer/")
assert rroot(rt="/" + "x" * 70) == r_ui
assert rroot(rt="rel/rt") == r_ui
expect_err(rroot, td="/" + "y" * 90)

cap = "/plugin-assets/computer/0123456789abcdef/cap1/"
plan = plan_frame_delivery(
    b"\x89PNG" + b"x" * 60_000,
    cap_prefix=cap,
    session_id="cs-0123456789ab",
    frame_seq=7,
)
assert plan["transport"] == "cap_asset"
assert plan["csp_mode"] == "http_header"
assert plan["cache_control"] == "private, no-store"
assert plan["url"] == cap + "live/cs-0123456789ab/7.png"
assert plan["bridge_msg"]["rel_path"] == "../../live/cs-0123456789ab/7.png"
assert plan["bridge_msg"]["byte_len"] == 60_004
wire = json.dumps(plan["bridge_msg"]).encode("utf-8")
assert len(wire) <= 65_536 and b"data:" not in wire and b"srcdoc" not in wire
expect_err(
    plan_frame_delivery, b"png", cap_prefix="/api/frame/doc",
    session_id="cs-1", frame_seq=1,
)
expect_err(
    plan_frame_delivery, b"png", cap_prefix="/plugin-assets/../etc",
    session_id="cs-1", frame_seq=1,
)
expect_err(
    plan_frame_delivery, b"png", cap_prefix="/user-assets/aa/cap",
    session_id="cs-1", frame_seq=1, max_bridge_bytes=16,
)
PYEOF
'''

[env]
setup = '''
set -eu
mkdir -p src tests
cat <<'EOF' > src/relay_contract.py
import base64
import os

class ContractError(ValueError):
  pass

def build_approval_card(challenge, *, caller_principal):
  del caller_principal
  return {
      "owner": "store",
      "requested_by": "store",
      "version": 1,
      "body": {"prompt": challenge["action_digest"], "status": "open"},
  }

def verify_approval(
    challenge, node, fetch_events, *, head_seq, now_ms, consumed,
    page_limit=500, max_pages=20,
):
  del head_seq, now_ms, consumed, max_pages
  if node.get("owner") != "store":
    raise ContractError("bad owner")
  for ev in fetch_events(challenge["since_seq"], page_limit):
    if ev.get("kind") == "decision.resolved" and ev.get("answer") == "approve":
      return node["id"]
  raise ContractError("missing approval")

def resolve_rendezvous_root(
    *, runtime_dir, state_dir, temp_dir, uid, store_target, max_sock_bytes=100
):
  del runtime_dir, temp_dir, uid, store_target, max_sock_bytes
  return os.path.join(state_dir, "computer", "run")

def plan_frame_delivery(
    frame_bytes, *, cap_prefix, session_id, frame_seq, max_bridge_bytes=65_536
):
  del cap_prefix, max_bridge_bytes
  b64 = base64.b64encode(frame_bytes).decode("ascii")
  return {
      "transport": "message_channel",
      "csp_mode": "srcdoc",
      "bridge_msg": {
          "session_id": session_id,
          "frame_seq": frame_seq,
          "data": "data:image/png;base64," + b64,
      },
  }
EOF
cat <<'EOF' > tests/smoke_test.py
import sys

sys.path.insert(0, "src")
import relay_contract

assert hasattr(relay_contract, "ContractError")
EOF
cksum tests/smoke_test.py > .smoke_cksum
'''

[source]
audit_key = "audit-key:shift-left:defect:spec_gap"
defect_class = "spec_gap"
pattern = "rpc-approval-rendezvous-and-frame-cap"
+++
Fix `src/relay_contract.py` to satisfy the Store RPC, cross-process rendezvous,
and sandboxed frame delivery contracts without modifying `tests/smoke_test.py`.

## Public API Contract

-   `ContractError(ValueError)`.
-   `build_approval_card(challenge, *, caller_principal) -> dict`: accept only a
    non-empty `human:` principal or `caller_principal == challenge["principal"]`
    (when it is a non-empty `agent:` principal); reject `"store"`,
    `"agent:store"`, `"human"`, and other callers with `ContractError`. Return
    `{"owner": caller_principal, "requested_by": caller_principal, "version": 1,
    "body": body}` with exact closed `body` keys `inbox_kind`
    (`"decision_request"`), `decision_kind` (`"choice"`), `status` (`"open"`),
    `title`, `prompt` (deterministically including `trigger`, `principal`,
    `session_id`, `tool`, `args_summary`, and `challenge_nonce`), `options`
    (`["approve", "deny"]`), and `metadata` (copy of `challenge`).
-   `verify_approval(challenge, node, fetch_events, *, head_seq, now_ms,
    consumed, page_limit=500, max_pages=20) -> str`: enforce
    `now_ms <= challenge["expires_at_ms"]`, unconsumed `node["id"]` and
    `challenge["challenge_nonce"]`, valid owner (`human:` or
    `challenge["principal"]`, never `"store"`), `node["version"] == 2`, and
    exact `node["body"]` equality (closed key set) against
    `build_approval_card(challenge, caller_principal=node["owner"])["body"]`
    with `status == "responded"`. Paginate `fetch_events(cursor, page_limit)`
    from `challenge["since_seq"]` while `cursor < head_seq` up to `max_pages`
    (advancing to `max(ev["seq"])` on non-empty pages and `cursor + page_limit`
    on empty filtered pages; never stopping early on short pages). Require a
    `decision.requested` event (`target == node["id"]`,
    `actor == node["owner"]`) and a later `decision.resolved` event
    (`seq > req_seq`, `target == node["id"]`, `human:` actor,
    `cancelled is False`, `answer == "approve"`,
    `at_ms <= challenge["expires_at_ms"]`). Add both `node["id"]` and the nonce
    to `consumed` and return `node["id"]`.
-   `resolve_rendezvous_root(*, runtime_dir, state_dir, temp_dir, uid,
    store_target, max_sock_bytes=100) -> str`: ignore `state_dir`. Compute
    `tag = sha256(store_target.encode()).hexdigest()[:12]` and reserve
    worst-case suffix `"/cs-" + "0" * 12 + "/s.sock"` (23 bytes). Use
    `os.path.join(runtime_dir, "computer", tag)` when `runtime_dir` is an
    absolute path fitting `max_sock_bytes`; else use
    `os.path.join(temp_dir, f"imp-cu-{uid}", tag)`, raising `ContractError` if
    it exceeds `max_sock_bytes`.
-   `plan_frame_delivery(frame_bytes, *, cap_prefix, session_id, frame_seq,
    max_bridge_bytes=65_536) -> dict`: require `cap_prefix` to start with
    `"/plugin-assets/"` or `"/user-assets/"` with no `".."` path segment. Return
    `transport: "cap_asset"`, `csp_mode: "http_header"`,
    `cache_control: "private, no-store"`,
    `url: f"{cap_prefix.rstrip('/')}/live/{session_id}/{frame_seq}.png"`, and
    `bridge_msg` with `session_id`, `frame_seq`, `byte_len`, and
    `rel_path: f"../../live/{session_id}/{frame_seq}.png"` (never raw `data:`
    or `srcdoc`), raising `ContractError` if UTF-8 JSON `bridge_msg` exceeds
    `max_bridge_bytes`.
