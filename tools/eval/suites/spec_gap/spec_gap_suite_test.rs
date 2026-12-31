//! Red/naive/green regression tests for `tools/eval/suites/spec_gap` and hermetic
//! `tools/verify/doctor.sh` `#16a`/`#16b` guard tests
//! (`[audit-key:shift-left:defect:spec_gap]`).

use impromptu_eval::{build_report, load_tasks, run_eval, Candidate, RunConfig};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SHIMMED_ENV: &str = "SPEC_GAP_SUITE_PYTHON_SHIMMED";
const MARKER_TASK: &str = "spec-01-compact-envelope-and-subagent/TASK.md";

fn find_spec_gap_suite() -> PathBuf {
    if let Some(dir) = option_env!("CARGO_MANIFEST_DIR") {
        let p = Path::new(dir).join("suites/spec_gap");
        if p.join(MARKER_TASK).is_file() {
            return p;
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![(PathBuf::from(srcdir), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 10 {
                continue;
            }
            if dir.file_name().and_then(|s| s.to_str()) == Some("spec_gap")
                && dir.join(MARKER_TASK).is_file()
            {
                return dir;
            }
            if let Ok(entries) = fs::read_dir(&dir) {
                for p in entries.flatten().map(|e| e.path()) {
                    if p.is_dir() {
                        stack.push((p, depth + 1));
                    }
                }
            }
        }
    }
    panic!("tools/eval/suites/spec_gap directory not found");
}

fn find_doctor_sh() -> PathBuf {
    if let Ok(raw) = std::env::var("IMP_DOCTOR_SH") {
        if !raw.trim().is_empty() {
            let p = PathBuf::from(raw);
            let abs = if p.is_relative() {
                std::env::current_dir().unwrap().join(p)
            } else {
                p
            };
            if abs.is_file() {
                return abs;
            }
            panic!("IMP_DOCTOR_SH does not exist: {}", abs.display());
        }
    }
    if let Some(dir) = option_env!("CARGO_MANIFEST_DIR") {
        let p = Path::new(dir).join("../verify/doctor.sh");
        if p.is_file() {
            return p;
        }
    }
    panic!("tools/verify/doctor.sh not found");
}

fn write_file(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

fn write_exec(path: &Path, body: &str) {
    let tmp = path.with_extension("tmp");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&tmp, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::rename(&tmp, path).unwrap();
}

fn resolve_python_shim(bin_dir: &Path) -> Option<(String, String)> {
    let explicit_py = std::env::var("PYTHON3_BIN")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let real_py = match explicit_py.as_deref() {
        Some(raw) => {
            let p = Path::new(raw);
            let abs = if p.is_relative() && p.components().count() > 1 {
                std::env::current_dir().unwrap().join(p)
            } else {
                p.to_path_buf()
            };
            abs.to_string_lossy().into_owned()
        }
        None => "python3".to_string(),
    };
    let ok = Command::new(&real_py)
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        assert!(
            explicit_py.is_none(),
            "explicit PYTHON3_BIN={real_py} failed to execute `PYTHON3_BIN -`"
        );
        eprintln!("skipping spec_gap_suite_test: {real_py} unavailable in sandbox");
        return None;
    }
    let orig_path = std::env::var("PATH").unwrap_or_default();
    if explicit_py.is_none() {
        return Some((real_py, orig_path));
    }
    let shim = bin_dir.join("python3");
    let quoted = impromptu_eval::shell_quote(&real_py);
    write_exec(
        &shim,
        &format!(
            "#!/bin/sh\nset -eu\nREAL_PY={quoted}\n\
             case \"${{1:-}}\" in\n\
               -)\n    exec \"$REAL_PY\" \"$@\" ;;\n\
               -c)\n    code=\"$2\"; shift 2; printf '%s\\n' \"$code\" | exec \"$REAL_PY\" - \"$@\" ;;\n\
               \"\")\n    exec \"$REAL_PY\" - ;;\n\
               *)\n    script=\"$1\"; shift; exec \"$REAL_PY\" - \"$@\" < \"$script\" ;;\n\
             esac\n"
        ),
    );
    Some((
        shim.to_string_lossy().into_owned(),
        format!("{}:{orig_path}", bin_dir.display()),
    ))
}

fn write_driver(path: &Path) {
    let script = r###"#!/bin/sh
set -eu
mode="$1"
case "$mode:$EVAL_TASK_ID" in
  red:*)
    echo "left starter implementation unchanged"
    ;;

  naive:spec-01-*)
    cat <<'EOF' > src/plugin_policy.py
import copy


class SubagentForbiddenError(PermissionError):
  pass


def check_host_backend_allowed(hello_host, trusted):
  if isinstance(hello_host, dict) and hello_host.get("is_subagent"):
    raise SubagentForbiddenError("E_SUBAGENT_FORBIDDEN")
  if isinstance(trusted, dict) and trusted.get("spawn_id"):
    raise SubagentForbiddenError("E_SUBAGENT_FORBIDDEN")


def compact_screenshots(
    messages, *, keep_last=3, taint_pending=False, plugin_prefix="computer_"
):
  out = copy.deepcopy(messages)
  kept = 0
  changed = False
  for m in reversed(out):
    if m.get("role") != "tool" or not str(m.get("name", "")).startswith(plugin_prefix):
      continue
    new_parts = []
    for p in reversed(m.get("parts", [])):
      if p.get("kind") == "inline_data":
        if kept < keep_last:
          kept += 1
          new_parts.append(p)
        else:
          changed = True
          fid = p.get("frame_id", "unknown")
          m["output"] = f"{m.get('output', '')}\n[screenshot pruned: frame_id={fid}]"
      else:
        new_parts.append(p)
    m["parts"] = list(reversed(new_parts))
  if not changed:
    return {"messages": [], "patch": None, "retry": False}
  return {
      "messages": out,
      "patch": {
          "replace_messages": out,
          "tainted": True if taint_pending else None,
          "plugin_state_patch": {"computer.frame_count": kept},
      },
      "retry": False,
  }
EOF
    ;;

  green:spec-01-*)
    cat <<'EOF' > src/plugin_policy.py
import copy


class SubagentForbiddenError(PermissionError):
  pass


def check_host_backend_allowed(hello_host, trusted):
  if not isinstance(hello_host, dict):
    raise SubagentForbiddenError("E_SUBAGENT_FORBIDDEN")
  if hello_host.get("is_subagent", False) is not False:
    raise SubagentForbiddenError("E_SUBAGENT_FORBIDDEN")
  depth = hello_host.get("spawn_depth", 0)
  if isinstance(depth, bool) or not isinstance(depth, int) or depth != 0:
    raise SubagentForbiddenError("E_SUBAGENT_FORBIDDEN")
  if isinstance(trusted, dict) and "spawn_id" in trusted:
    raise SubagentForbiddenError("E_SUBAGENT_FORBIDDEN")


def compact_screenshots(
    messages, *, keep_last=3, taint_pending=False, plugin_prefix="computer_"
):
  out = copy.deepcopy(messages)
  kept = 0
  for m in reversed(out):
    if m.get("role") != "tool" or not str(m.get("name", "")).startswith(plugin_prefix):
      continue
    new_parts = []
    removed = []
    for p in reversed(m.get("parts", [])):
      if p.get("kind") == "inline_data":
        if kept < keep_last:
          kept += 1
          new_parts.append(p)
        else:
          removed.append(p.get("frame_id", "unknown"))
      else:
        new_parts.append(p)
    m["parts"] = list(reversed(new_parts))
    for fid in reversed(removed):
      m["output"] = f"{m.get('output', '')}\n[screenshot pruned: frame_id={fid}]"
  patch = {
      "replace_messages": out,
      "tainted": True if taint_pending else None,
      "plugin_state_patch": {"computer.frame_count": kept},
  }
  return {"messages": out, "patch": patch, "retry": False}
EOF
    ;;

  naive:spec-02-*)
    cat <<'EOF' > src/relay_contract.py
import copy
import json
import os


class ContractError(ValueError):
  pass


def _is_human(p):
  return isinstance(p, str) and p.startswith("human:") and len(p) > 6


def build_approval_card(challenge, *, caller_principal):
  if caller_principal in ("store", "agent:store", "human", ""):
    raise ContractError("bad caller")
  if not (_is_human(caller_principal) or caller_principal == challenge["principal"]):
    raise ContractError("bad caller")
  prompt = " ".join(
      f"{k}={challenge[k]}"
      for k in ("trigger", "principal", "session_id", "tool", "args_summary", "challenge_nonce")
  )
  return {
      "owner": caller_principal,
      "requested_by": caller_principal,
      "version": 1,
      "body": {
          "inbox_kind": "decision_request",
          "decision_kind": "choice",
          "status": "open",
          "title": f"Approve {challenge['tool']}",
          "prompt": prompt,
          "options": ["approve", "deny"],
          "metadata": copy.deepcopy(challenge),
      },
  }


def verify_approval(
    challenge, node, fetch_events, *, head_seq, now_ms, consumed,
    page_limit=500, max_pages=20,
):
  if now_ms > challenge["expires_at_ms"] or node.get("version") != 2:
    raise ContractError("expired or tampered")
  expected = build_approval_card(challenge, caller_principal=node.get("owner"))["body"]
  if node["body"].get("prompt") != expected["prompt"]:
    raise ContractError("prompt mismatch")
  cursor = challenge["since_seq"]
  for _ in range(max_pages):
    if cursor >= head_seq:
      break
    page = fetch_events(cursor, page_limit)
    for ev in page:
      if ev.get("kind") == "decision.resolved" and ev.get("answer") == "approve":
        consumed.add(node["id"])
        return node["id"]
    if len(page) < page_limit:
      break
    cursor = max(ev["seq"] for ev in page)
  raise ContractError("missing approval")


def resolve_rendezvous_root(
    *, runtime_dir, state_dir, temp_dir, uid, store_target, max_sock_bytes=100
):
  del temp_dir, uid, store_target, max_sock_bytes
  return os.path.join(runtime_dir or state_dir, "computer")


def plan_frame_delivery(
    frame_bytes, *, cap_prefix, session_id, frame_seq, max_bridge_bytes=65_536
):
  msg = {
      "session_id": session_id,
      "frame_seq": frame_seq,
      "byte_len": len(frame_bytes),
      "rel_path": f"../../live/{session_id}/{frame_seq}.png",
  }
  if len(json.dumps(msg).encode("utf-8")) > max_bridge_bytes:
    raise ContractError("oversize")
  return {
      "transport": "cap_asset",
      "csp_mode": "http_header",
      "cache_control": "private, no-store",
      "url": f"{cap_prefix.rstrip('/')}/live/{session_id}/{frame_seq}.png",
      "bridge_msg": msg,
  }
EOF
    ;;

  green:spec-02-*)
    cat <<'EOF' > src/relay_contract.py
import copy
import hashlib
import json
import os


class ContractError(ValueError):
  pass


def _is_human(p):
  return isinstance(p, str) and p.startswith("human:") and bool(p[6:].strip())


def _is_valid_agent(p):
  return (
      isinstance(p, str)
      and p.startswith("agent:")
      and bool(p[6:].strip())
      and p != "agent:store"
  )


def build_approval_card(challenge, *, caller_principal):
  ok = _is_human(caller_principal) or (
      _is_valid_agent(caller_principal)
      and caller_principal == challenge.get("principal")
  )
  if not ok:
    raise ContractError("invalid caller principal")
  prompt = " ".join(
      f"{k}={challenge[k]}"
      for k in ("trigger", "principal", "session_id", "tool", "args_summary", "challenge_nonce")
  )
  return {
      "owner": caller_principal,
      "requested_by": caller_principal,
      "version": 1,
      "body": {
          "inbox_kind": "decision_request",
          "decision_kind": "choice",
          "status": "open",
          "title": f"Approve {challenge['tool']}",
          "prompt": prompt,
          "options": ["approve", "deny"],
          "metadata": copy.deepcopy(challenge),
      },
  }


def verify_approval(
    challenge, node, fetch_events, *, head_seq, now_ms, consumed,
    page_limit=500, max_pages=20,
):
  nid = node.get("id")
  nonce = challenge["challenge_nonce"]
  if now_ms > challenge["expires_at_ms"] or nid in consumed or nonce in consumed:
    raise ContractError("expired or consumed")
  owner = node.get("owner")
  expected = build_approval_card(challenge, caller_principal=owner)["body"]
  expected["status"] = "responded"
  if node.get("version") != 2 or node.get("body") != expected:
    raise ContractError("tampered node")
  cursor = challenge["since_seq"]
  req_seq = None
  resolved = []
  for _ in range(max_pages):
    if cursor >= head_seq:
      break
    page = fetch_events(cursor, page_limit)
    if not page:
      cursor += page_limit
      continue
    for ev in page:
      if ev.get("target") != nid:
        continue
      if ev.get("kind") == "decision.requested" and ev.get("actor") == owner:
        seq = ev["seq"]
        req_seq = seq if req_seq is None else min(req_seq, seq)
      elif ev.get("kind") == "decision.resolved":
        resolved.append(ev)
    nxt = max(ev["seq"] for ev in page)
    if nxt <= cursor:
      raise ContractError("non-advancing cursor")
    cursor = nxt
  if req_seq is None:
    raise ContractError("missing decision.requested")
  for ev in resolved:
    if (
        ev["seq"] > req_seq
        and _is_human(ev.get("actor"))
        and ev.get("cancelled") is False
        and ev.get("answer") == "approve"
        and ev.get("at_ms", challenge["expires_at_ms"] + 1) <= challenge["expires_at_ms"]
    ):
      consumed.add(nid)
      consumed.add(nonce)
      return nid
  raise ContractError("missing valid decision.resolved")


def resolve_rendezvous_root(
    *, runtime_dir, state_dir, temp_dir, uid, store_target, max_sock_bytes=100
):
  del state_dir
  tag = hashlib.sha256(store_target.encode("utf-8")).hexdigest()[:12]
  suffix_len = len(("/cs-" + "0" * 12 + "/s.sock").encode("utf-8"))
  if isinstance(runtime_dir, str) and os.path.isabs(runtime_dir):
    cand = os.path.join(runtime_dir, "computer", tag)
    if len(cand.encode("utf-8")) + suffix_len <= max_sock_bytes:
      return cand
  fallback = os.path.join(temp_dir, f"imp-cu-{uid}", tag)
  if len(fallback.encode("utf-8")) + suffix_len > max_sock_bytes:
    raise ContractError("socket root exceeds max_sock_bytes")
  return fallback


def plan_frame_delivery(
    frame_bytes, *, cap_prefix, session_id, frame_seq, max_bridge_bytes=65_536
):
  if not isinstance(cap_prefix, str) or not cap_prefix.startswith(
      ("/plugin-assets/", "/user-assets/")
  ):
    raise ContractError("invalid cap_prefix")
  if ".." in cap_prefix.split("/"):
    raise ContractError("traversal in cap_prefix")
  msg = {
      "session_id": session_id,
      "frame_seq": frame_seq,
      "byte_len": len(frame_bytes),
      "rel_path": f"../../live/{session_id}/{frame_seq}.png",
  }
  if len(json.dumps(msg).encode("utf-8")) > max_bridge_bytes:
    raise ContractError("E_OVERSIZE")
  return {
      "transport": "cap_asset",
      "csp_mode": "http_header",
      "cache_control": "private, no-store",
      "url": f"{cap_prefix.rstrip('/')}/live/{session_id}/{frame_seq}.png",
      "bridge_msg": msg,
  }
EOF
    ;;

  naive:spec-03-*)
    cat <<'EOF' > src/multistore.py
import re

RESERVED = {
    "owner", "human", "all", "store", "system", "plugin",
    "agent", "role", "local", "user", "you", "personal", "team",
}
HOST_TOOLS = {"fs", "shell", "git", "mcp", "secrets", "plugin_setup"}
IDENT_RE = re.compile(r"^[a-z0-9][a-z0-9._-]*$")


class PolicyError(ValueError):
  pass


def _chk(s, lim):
  if not isinstance(s, str) or not (1 <= len(s) <= lim):
    raise PolicyError("bad len")
  if not IDENT_RE.match(s) or "--" in s or s in RESERVED:
    raise PolicyError("bad handle")


def validate_handle(kind, owner, name, *, existing_humans, existing_team_agents):
  if kind == "human":
    _chk(name, 24)
    if name in existing_team_agents:
      raise PolicyError("collision")
    return f"human:{name}"
  if kind == "team_agent":
    _chk(name, 48)
    if name in existing_humans:
      raise PolicyError("collision")
    return f"agent:{name}"
  if kind == "owned_agent":
    _chk(owner, 24)
    _chk(name, 24)
    return f"agent:{owner}--{name}"
  raise PolicyError("bad kind")


def authorize_turn_tool(
    scope, *, tool_kind, requested_store, is_write, host_owner,
    sandboxed=False, owner_signed=False,
):
  target = scope["origin_alias"] if requested_store is None else requested_store
  allowed = scope["allowed_write"] if is_write else scope["allowed_read"]
  if target not in allowed:
    raise PolicyError("store denied")
  if (
      scope.get("origin_remote")
      and tool_kind in HOST_TOOLS
      and scope.get("initiating_principal") != host_owner
      and not (sandboxed or owner_signed)
  ):
    raise PolicyError("host tool denied")
  return target


def prompt_cache_key(spawn_id, principal, role, store_alias, trust_tier, acl_hash):
  del acl_hash
  return (spawn_id, principal, role, store_alias, trust_tier)


def authorize_node_write(node_id, *, caller, role):
  if node_id.startswith("state:store:"):
    return caller == "store"
  if node_id.startswith(("state:human:", "state:agent:")):
    parts = node_id.split(":", 3)
    return (
        len(parts) == 4
        and bool(parts[3])
        and (caller == "store" or caller == f"{parts[1]}:{parts[2]}")
    )
  if node_id == "policy:swarm.task_dispatch.pause":
    return caller == "store" or (
        caller.startswith("human:") and role in {"owner", "admin"}
    )
  return False


def build_push_envelope(mode, *, rid, mid, route, encrypt_fn=None):
  if mode == "wake":
    return {"v": 1, "mode": "wake", "rid": rid, "mid": mid}
  if mode == "e2ee" and callable(encrypt_fn):
    enc, ct = encrypt_fn(route)
    return {"v": 1, "mode": "e2ee", "rid": rid, "mid": mid, "enc": enc, "ct": ct}
  raise PolicyError("bad push mode")


def advance_cursor_fenced(state, *, next_seq, lease_holder, fencing_token):
  if (
      lease_holder != state["lease_holder"]
      or fencing_token != state["fencing_token"]
      or next_seq < state["cursor"]
  ):
    raise PolicyError("stale fence")
  state["cursor"] = next_seq
  return next_seq
EOF
    ;;

  green:spec-03-*)
    "$0" naive
    cat <<'EOF' >> src/multistore.py


def authorize_turn_tool(
    scope, *, tool_kind, requested_store, is_write, host_owner,
    sandboxed=False, owner_signed=False,
):
  del host_owner
  target = scope["origin_alias"] if requested_store is None else requested_store
  allowed = scope["allowed_write"] if is_write else scope["allowed_read"]
  if target not in allowed:
    raise PolicyError("store denied")
  if (
      scope.get("origin_remote")
      and tool_kind in HOST_TOOLS
      and not (sandboxed is True or owner_signed is True)
  ):
    raise PolicyError("host tool denied on remote wake")
  return target


def prompt_cache_key(spawn_id, principal, role, store_alias, trust_tier, acl_hash):
  return (spawn_id, principal, role, store_alias, trust_tier, acl_hash)
EOF
    ;;

  naive:spec-04-*)
    cat <<'EOF' > src/spec_audit.py
import os
import re


def audit_spec_handoff(
    spec_text,
    *,
    status,
    task_origins,
    covered_origins,
    parity_plugins,
    exhaustive_imp_structs,
    imp_const_sites,
):
  out = {f"missing_origin:{o}" for o in task_origins if o not in set(covered_origins)}
  if status not in {"review", "active", "landed"}:
    return sorted(out)
  if "settings_schema_parity_test.rs" not in spec_text:
    for nm in re.findall(r"\bplugins/([a-z][a-z0-9_-]*)/plugin\.toml\b", spec_text):
      if nm not in parity_plugins:
        out.add(f"unflagged_plugin_parity:{nm}")
  if re.search(r"0 LOC[^\n.]*imp/", spec_text):
    for st, sites in exhaustive_imp_structs.items():
      if st in spec_text:
        for site in sites:
          if os.path.basename(site) not in spec_text:
            out.add(f"unflagged_imp_struct:{st}:{site}")
    for c, sites in imp_const_sites.items():
      if re.search(rf"(?i:retiring|eliminating|removing)\s+`{c}`", spec_text):
        for site in sites:
          if os.path.basename(site) not in spec_text:
            out.add(f"unflagged_imp_const:{c}:{site}")
  return sorted(out)
EOF
    ;;

  green:spec-04-*)
    cat <<'EOF' > src/spec_audit.py
import re

PLUGIN_RE = re.compile(
    r"(?<![A-Za-z0-9_./~-])plugins/([a-z][a-z0-9_-]*)/"
    r"(?:plugin\.toml|\{[^}]*\bplugin\.toml\b[^}]*\})"
)
ZERO_IMP_RE = re.compile(
    r"(?:\b0\s+LOC\b|\bzero\s+(?:LOC|edits|changes)\b"
    r"|\bno\s+(?:slice|edits|changes)\b[^.;|]{0,80}?\b(?:edit(?:ing|s)?|modif(?:y|ies|ying)|in|to)\b)"
    r"[^.;|]{0,80}?`?imp/`?",
    re.IGNORECASE | re.DOTALL,
)
BRACE_RE = re.compile(r"(imp/src/[A-Za-z0-9_/]*)\{([^}]+)\}(\.rs)?")
RETIRE_RE = re.compile(
    r"(?i:\b(?:eliminat|retir|remov)(?:e|es|ing)\s+)`([A-Z][A-Z0-9_]+)`"
)


def _cites(text, site, expanded):
  return site in text or site in expanded


def audit_spec_handoff(
    spec_text,
    *,
    status,
    task_origins,
    covered_origins,
    parity_plugins,
    exhaustive_imp_structs,
    imp_const_sites,
):
  covered = set(covered_origins)
  out = {f"missing_origin:{o}" for o in task_origins if o not in covered}
  if status not in {"review", "active", "landed"}:
    return sorted(out)
  if "settings_schema_parity_test.rs" not in spec_text:
    for m in PLUGIN_RE.finditer(spec_text):
      nm = m.group(1)
      if nm not in parity_plugins:
        out.add(f"unflagged_plugin_parity:{nm}")
  if ZERO_IMP_RE.search(spec_text):
    expanded = set()
    for m in BRACE_RE.finditer(spec_text):
      pre, inner, suf = m.group(1), m.group(2), m.group(3) or ""
      for item in inner.split(","):
        expanded.add(pre + item.strip() + suf)
    for st, sites in exhaustive_imp_structs.items():
      if re.search(rf"\b{re.escape(st)}\b", spec_text):
        for site in sites:
          if not _cites(spec_text, site, expanded):
            out.add(f"unflagged_imp_struct:{st}:{site}")
    for ln in spec_text.splitlines():
      if ln.lstrip().startswith("|"):
        continue
      for m in RETIRE_RE.finditer(ln):
        c = m.group(1)
        for site in imp_const_sites.get(c, ()):
          if not _cites(spec_text, site, expanded):
            out.add(f"unflagged_imp_const:{c}:{site}")
  return sorted(out)
EOF
    ;;

  *)
    echo "unexpected mode/task: $mode:$EVAL_TASK_ID" >&2
    exit 2
    ;;
esac
"###;
    write_exec(path, script);
}

#[test]
fn spec_gap_suite_discriminates_red_naive_and_green_candidates() {
    let suite_dir = find_spec_gap_suite();
    let tasks = load_tasks(&suite_dir, None).expect("load spec_gap suite");
    let ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "spec-01-compact-envelope-and-subagent",
            "spec-02-rpc-approval-and-rendezvous",
            "spec-03-multistore-isolation-and-fencing",
            "spec-04-spec-origins-and-protected-roots",
        ]
    );
    for t in &tasks {
        assert!(t.tags.iter().any(|x| x == "defect:spec_gap"), "{}", t.id);
        assert!(t.tags.iter().any(|x| x == "shift_left"), "{}", t.id);
        assert!(!t.rubric.is_empty(), "{}", t.id);
        assert!(t.prompt.contains("## Public API Contract"), "{}", t.id);
        let audit_key = t
            .source
            .as_ref()
            .and_then(|s| s.get("audit_key"))
            .and_then(serde_json::Value::as_str);
        assert_eq!(
            audit_key,
            Some("audit-key:shift-left:defect:spec_gap"),
            "{}",
            t.id
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    if std::env::var_os(SHIMMED_ENV).is_none() {
        let Some((py_bin, path_env)) = resolve_python_shim(&tmp.path().join("bin")) else {
            return;
        };
        if std::env::var("PYTHON3_BIN").is_ok_and(|s| !s.trim().is_empty()) {
            let exe = std::env::current_exe().expect("current_exe");
            let child = Command::new(&exe)
                .args([
                    "--exact",
                    "spec_gap_suite_discriminates_red_naive_and_green_candidates",
                    "--nocapture",
                ])
                .env(SHIMMED_ENV, "1")
                .env("PATH", &path_env)
                .env("PYTHON3_BIN", &py_bin)
                .env("PYTHONDONTWRITEBYTECODE", "1")
                .output()
                .expect("re-exec spec_gap_suite_test with python3 shim");
            let child_stdout = String::from_utf8_lossy(&child.stdout);
            assert!(
                child.status.success() && child_stdout.contains("1 passed"),
                "shimmed spec_gap_suite_test failed:\nstdout:\n{child_stdout}\nstderr:\n{}",
                String::from_utf8_lossy(&child.stderr)
            );
            return;
        }
    }

    let driver = tmp.path().join("driver.sh");
    write_driver(&driver);
    let d_q = impromptu_eval::shell_quote(&driver.to_string_lossy());
    let cand = |id: &str| Candidate {
        id: id.into(),
        cmd: format!("{d_q} {id}"),
        env: BTreeMap::new(),
    };
    let cfg = RunConfig {
        tasks_dir: suite_dir,
        candidates: vec![cand("red"), cand("naive"), cand("green")],
        trials: 1,
        jobs: 4,
        out_path: tmp.path().join("results.jsonl"),
        ..RunConfig::default()
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");
    let records = rt.block_on(run_eval(&cfg)).expect("run spec_gap suite");
    assert_eq!(records.len(), 12);
    let mut by_cand: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in &records {
        assert!(
            r.setup_ok,
            "setup failed for {}:{}",
            r.candidate_id, r.task_id
        );
        assert_eq!(
            r.candidate_exit_code,
            Some(0),
            "driver failed for {}:{} ({:?})",
            r.candidate_id,
            r.task_id,
            r.error
        );
        if r.passed {
            by_cand
                .entry(r.candidate_id.clone())
                .or_default()
                .push(r.task_id.clone());
        }
    }

    let report = build_report(&records);
    let passed = |cid: &str| {
        report
            .candidates
            .iter()
            .find(|c| c.candidate_id == cid)
            .map(|c| c.passed)
            .unwrap()
    };
    let green_failures: Vec<String> = records
        .iter()
        .filter(|r| r.candidate_id == "green" && !r.passed)
        .map(|r| {
            let stderr = fs::read_to_string(Path::new(&r.artifact_dir).join("grade.stderr"))
                .unwrap_or_default();
            format!("{}: {stderr}", r.task_id)
        })
        .collect();
    assert_eq!(
        passed("red"),
        0,
        "red must fail 0/4; passed={:?}",
        by_cand.get("red")
    );
    assert_eq!(
        passed("naive"),
        0,
        "naive must fail 0/4; passed={:?}",
        by_cand.get("naive")
    );
    assert_eq!(
        passed("green"),
        4,
        "green must pass 4/4; failures={green_failures:?}"
    );
}

fn write_specs_index(ws: &Path, specs: &[(&str, &str, &str)]) {
    let mut out = String::from("# Specs\n\n## Index\n\n");
    for status in ["draft", "review", "active", "landed"] {
        out.push_str(&format!("### `{status}`\n\n"));
        let rows: Vec<_> = specs.iter().filter(|(_, st, _)| *st == status).collect();
        if rows.is_empty() {
            out.push_str("*None.*\n\n");
        } else {
            out.push_str("| Spec | Summary | Updated |\n|---|---|---|\n");
            for (name, _, summary) in rows {
                out.push_str(&format!(
                    "| [`{name}`]({name}) | {summary} | 2026-12-25 |\n"
                ));
            }
            out.push('\n');
        }
    }
    write_file(ws, "specs/README.md", &out);
}

fn write_spec(ws: &Path, name: &str, status: &str, summary: &str, body: &str) {
    write_file(
        ws,
        &format!("specs/{name}"),
        &format!(
            "---\ntitle: Fixture {name}\nstatus: {status}\nsummary: {summary}\n\
             updated: 2026-12-25\n---\n\n{body}\n"
        ),
    );
}

fn stage_doctor_ws(
    tmp_root: &Path,
    doctor_sh: &Path,
    base_path: &str,
    extra_plugins: &[&str],
) -> (PathBuf, PathBuf, String) {
    let src_vdir = doctor_sh.parent().unwrap();
    let vdir = tmp_root.join("tools/verify");
    let bin = tmp_root.join("doc_bin");
    let ws = tmp_root.join("ws");
    fs::create_dir_all(&vdir).unwrap();
    for helper in ["doctor.sh", "_js_minify.py", "_path_guards.py"] {
        fs::copy(src_vdir.join(helper), vdir.join(helper)).unwrap();
    }
    for stub in ["README.md", "compile.sh", "test.sh", "mutants.sh"] {
        write_file(&vdir, stub, "# stub\n");
    }
    write_exec(&bin.join("cargo"), "#!/usr/bin/env bash\nexit 0\n");
    let path_env = format!("{}:{base_path}", bin.display());

    write_file(
        &ws,
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\"core\", \"imp\", \"state/*\", \"packages/*\"]\n\n\
         [workspace.lints.rust]\nunsafe_op_in_unsafe_fn = \"deny\"\n\n\
         [workspace.lints.clippy]\ntodo = \"deny\"\n\n\
         [workspace.dependencies]\nimpromptu_core = { path = \"core\" }\n\
         axum = \"0.8\"\nreqwest = \"0.12\"\n\
         tls_alias = { package = \"rustls\", version = \"0.23\" }\nserde = \"1.0\"\n",
    );
    write_file(
        &ws,
        "core/Cargo.toml",
        "[package]\nname = \"impromptu_core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [lints]\nworkspace = true\n",
    );
    write_file(&ws, "core/src/lib.rs", "pub fn ok() {}\n");
    write_file(
        &ws,
        "core/src/plugin/protocol.rs",
        "pub struct ToolDecl;\npub struct EmitMsg;\n",
    );
    write_file(
        &ws,
        "core/README.md",
        "# core\nSee packages/README.md, imp/README.md, src/lib.rs\n",
    );
    write_file(
        &ws,
        "imp/Cargo.toml",
        "[package]\nname = \"impromptu\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [lints]\nworkspace = true\n",
    );
    write_file(&ws, "imp/src/lib.rs", "pub fn run() {}\n");
    write_file(
        &ws,
        "imp/README.md",
        "# imp\ncore/README.md packages/README.md imp/src/lib.rs imp/src/lifecycle.rs imp/src/bin/imp.rs\n",
    );
    write_file(
        &ws,
        "state/store/Cargo.toml",
        "[package]\nname = \"impromptu_store\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [features]\ndefault = []\n\n[lints]\nworkspace = true\n\n\
         [dependencies]\nserde = { workspace = true }\n",
    );
    write_file(&ws, "state/store/src/lib.rs", "pub fn store_ok() {}\n");
    write_file(
        &ws,
        "state/store/tests/smoke_test.rs",
        "#[test]\nfn store_smoke_ok() {}\n",
    );
    write_file(&ws, "state/store/README.md", "# store\n");

    let mut all_plugins: Vec<&str> = Vec::new();
    for &p in extra_plugins {
        all_plugins.push(p);
        write_file(
            &ws,
            &format!("packages/{p}/Cargo.toml"),
            &format!(
                "[package]\nname = \"impromptu_{p}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                 [lints]\nworkspace = true\n"
            ),
        );
        write_file(
            &ws,
            &format!("packages/{p}/src/lib.rs"),
            &format!("pub fn {p}_lib() {{}}\n"),
        );
        write_file(
            &ws,
            &format!("packages/{p}/tests/{p}_test.rs"),
            &format!("#[test]\nfn {p}_smoke_ok() {{}}\n"),
        );
        write_file(&ws, &format!("packages/{p}/README.md"), &format!("# {p}\n"));
    }
    all_plugins.sort_unstable();
    let catalog: String = all_plugins
        .iter()
        .map(|p| format!("-   **`{p}`** (`packages/{p}/`): Fixture {p} plugin.\n"))
        .collect();
    let arch_rows: String = all_plugins
        .iter()
        .map(|p| format!("-   `packages/{p}/` (`impromptu_{p}`): Fixture {p}.\n"))
        .collect();
    write_file(
        &ws,
        "packages/README.md",
        &format!(
            "# plugins\n\nContext Event Func Source emit Plugin core::child\n\
             Shell Fs Turn Cron NetEvents CompactionRuntime LoopBreaker \
             Skills Console Telemetry Tracing Tape\n\n\
             ## 4. Current Plugin Catalog\n\n{catalog}"
        ),
    );
    write_file(
        &ws,
        "ARCHITECTURE.md",
        &format!(
            "# Architecture\n\n### Crate Inventory & Direct Workspace Dependencies\n\n\
             -   `core/` (`impromptu_core`): Kernel.\n\
             -   `imp/` (`impromptu`): CLI.\n\
             -   `state/store/` (`impromptu_store`): Fixture store.\n{arch_rows}"
        ),
    );
    write_file(&ws, "README.md", "# Fixture\nSee `specs/README.md`.\n");
    write_file(
        &ws,
        "AGENTS.md",
        "# AGENTS\nContext Event Func Source emit Plugin Node Edge StoreEvent\n\
         `core/` `imp/` `state/store/` `tools/verify/`\n\
         IMPROMPTU_OWNER_APPROVED_CORE impromptu_core impromptu_store *Plugin\n\
         packages/flywheel/skills/flywheel/SKILL.md tools/verify/doctor.sh tools/verify/pre_push_audit.sh\n",
    );
    write_file(
        &ws,
        "packages/flywheel/skills/flywheel/SKILL.md",
        "---\nname: flywheel\ndescription: Fixture skill.\n---\n\
         Context Event Func Source emit Plugin Node Edge StoreEvent\n\
         `core/` `imp/` `state/store/` `tools/verify/`\n",
    );
    write_file(
        &ws,
        "packages/flywheel/skills/flywheel/references/ui-architecture.md",
        "# UI Architecture\n",
    );
    write_file(
        &ws,
        "packages/flywheel/skills/flywheel/references/ui-feature-map.md",
        "# Feature Map\nclients/web/theme/ clients/web/core/ clients/web/components/ clients/web/static/ clients/web/skills/\n",
    );
    write_file(
        &ws,
        "clients/web/tests/common.rs",
        "// IMP_REQUIRE_CDP require_chrome_or_skip Some(77)\n",
    );
    write_file(&ws, "tools/verify/README.md", "# Verifiers\n");
    (vdir.join("doctor.sh"), ws, path_env)
}

fn run_doctor(
    doctor_sh: &Path,
    ws: &Path,
    py_bin: &str,
    path_env: &str,
    ui_only: bool,
    strict: bool,
) -> (bool, String) {
    let mut cmd = Command::new("bash");
    cmd.arg(doctor_sh).arg("--root").arg(ws).arg("-v");
    if ui_only {
        cmd.args(["--ui-only", "--skip-build-fe"]);
    }
    if strict {
        cmd.arg("--strict");
    }
    cmd.env("PATH", path_env)
        .env("PYTHON3_BIN", py_bin)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("STRICT_ARCH", if strict { "1" } else { "0" })
        .env_remove("IMPROMPTU_OWNER_APPROVED_CORE");
    let out = cmd.output().expect("run doctor.sh");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), combined)
}

fn category_findings(output: &str, cat: &str) -> Vec<String> {
    let header = format!("[{cat}]");
    let mut in_cat = false;
    let mut lines = Vec::new();
    for ln in output.lines() {
        if ln.contains("✗ [") {
            in_cat = ln.contains(&header);
        } else if in_cat && ln.starts_with("      - ") {
            lines.push(ln.to_string());
        } else if in_cat {
            in_cat = false;
        }
    }
    lines
}

fn assert_finding_line(findings: &[String], loc_needle: &str, detail_needle: &str, ctx: &str) {
    assert!(
        findings
            .iter()
            .any(|ln| ln.contains(loc_needle) && ln.contains(detail_needle)),
        "missing finding ({loc_needle:?}, {detail_needle:?}) ({ctx}):\n{}",
        findings.join("\n")
    );
}

#[test]
fn doctor_spec_protected_root_parity_guard_rejects_unflagged_touchpoints() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((py_bin, base_path)) = resolve_python_shim(&tmp.path().join("py_bin")) else {
        return;
    };
    let doctor_sh = find_doctor_sh();
    let (staged, ws, path_env) = stage_doctor_ws(tmp.path(), &doctor_sh, &base_path, &["demo"]);

    write_file(&ws, "state/store/plugin.toml", "name = \"store\"\n");
    write_file(
        &ws,
        "state/store/Cargo.toml",
        "[package]\nname = \"impromptu_store\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [features]\ndefault = []\nhttp = [\"dep:reqwest\"]\n\n[lints]\nworkspace = true\n\n\
         [dependencies]\nserde = { workspace = true }\n\
         reqwest = { workspace = true, optional = true }\n\
         tls_alias = { workspace = true, optional = true }\n",
    );
    write_file(
        &ws,
        "imp/tests/settings_schema_parity_test.rs",
        "const ALL_18_BUILTIN_PLUGIN_DIRS: &[&str] = &[];\n\
         const ALL_BUILTIN_STATE_DIRS: &[&str] = &[\"store\"];\n\
         #[test]\nfn parity() { let _ = \"plugin.toml\"; assert_eq!(ALL_18_BUILTIN_PLUGIN_DIRS.len() + ALL_BUILTIN_STATE_DIRS.len(), 1); }\n",
    );
    // Prose-only spec containing sentences that must never trigger hard-fail #16a/#16b.
    write_spec(
        &ws,
        "prose-probes.md",
        "active",
        "Benign spec prose probes.",
        "Zero edits to `@imp/core`; reuses existing `UiServeArgs` unchanged.\n\
         Never attempt to remove `DEFAULT_HUMAN_PRINCIPAL`.\n\
         Illustrative `packages/example/plugin.toml`.\n\
         Read access to `state:store:metrics` is gated by `Admin`.\n\
         Never send `data:` URLs over `MessageChannel`; strips `srcdoc` from `<imp-frame>`.\n\
         Zero-content `wake` push carries no `store_id`.",
    );
    write_specs_index(
        &ws,
        &[("prose-probes.md", "active", "Benign spec prose probes.")],
    );

    let (ok, out) = run_doctor(&staged, &ws, &py_bin, &path_env, false, true);
    assert!(ok, "clean #16a baseline must pass:\n{out}");

    // Seed negative cases: unregistered disk plugin, stale parity entry,
    // transitive default feature transport dep, direct workspace transport dep,
    // valid Cargo workspace-inherited package alias, and direct package alias.
    write_file(&ws, "packages/demo/plugin.toml", "name = \"demo\"\n");
    write_file(
        &ws,
        "imp/tests/settings_schema_parity_test.rs",
        "const ALL_18_BUILTIN_PLUGIN_DIRS: &[&str] = &[\"ghost\"];\n\
         const ALL_BUILTIN_STATE_DIRS: &[&str] = &[\"store\"];\n\
         #[test]\nfn parity() { let _ = \"plugin.toml\"; assert_eq!(ALL_18_BUILTIN_PLUGIN_DIRS.len() + ALL_BUILTIN_STATE_DIRS.len(), 2); }\n",
    );
    write_file(
        &ws,
        "state/store/Cargo.toml",
        "[package]\nname = \"impromptu_store\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [features]\ndefault = [\"net\"]\nnet = [\"http\"]\nhttp = [\"dep:reqwest\"]\n\n\
         [lints]\nworkspace = true\n\n\
         [dependencies]\nserde = { workspace = true }\n\
         reqwest = { workspace = true, optional = true }\n\
         axum = { workspace = true }\n\
         pg_direct = { package = \"tokio-postgres\", version = \"0.7\" }\n\n\
         [target.'cfg(unix)'.dependencies]\n\
         tls_alias = { workspace = true }\n",
    );

    let (ui_ok, ui_out) = run_doctor(&staged, &ws, &py_bin, &path_env, true, true);
    assert!(
        ui_ok && !ui_out.contains("[spec-protected-root-parity]"),
        "ui-only:\n{ui_out}"
    );

    for strict in [true, false] {
        let (ok, out) = run_doctor(&staged, &ws, &py_bin, &path_env, false, strict);
        assert!(!ok, "#16a must fail (strict={strict}):\n{out}");
        let findings = category_findings(&out, "spec-protected-root-parity");
        let ctx = format!("strict={strict}");
        assert_finding_line(
            &findings,
            "packages/demo/plugin.toml:",
            "ALL_18_BUILTIN_PLUGIN_DIRS",
            &ctx,
        );
        assert_finding_line(
            &findings,
            "imp/tests/settings_schema_parity_test.rs:",
            "ghost",
            &ctx,
        );
        assert_finding_line(
            &findings,
            "state/store/Cargo.toml:",
            "`reqwest` (via `dependencies.reqwest`)",
            &ctx,
        );
        assert_finding_line(
            &findings,
            "state/store/Cargo.toml:",
            "`axum` (via `dependencies.axum`)",
            &ctx,
        );
        assert_finding_line(
            &findings,
            "state/store/Cargo.toml:",
            "`rustls` (via `target.cfg(unix).dependencies.tls_alias`)",
            &ctx,
        );
        assert_finding_line(
            &findings,
            "state/store/Cargo.toml:",
            "`tokio-postgres` (via `dependencies.pg_direct`)",
            &ctx,
        );
        let joined = findings.join("\n");
        for forbidden in ["specs/", "prose-probes.md", "`serde`"] {
            assert!(
                !joined.contains(forbidden),
                "false positive {forbidden:?}:\n{joined}"
            );
        }
    }

    // Malformed non-string `package` field fails closed without TypeError under STRICT_ARCH=0.
    write_file(
        &ws,
        "state/store/Cargo.toml",
        "[package]\nname = \"impromptu_store\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [features]\ndefault = []\n\n[lints]\nworkspace = true\n\n\
         [dependencies]\nserde = { workspace = true }\n\
         bad_pkg = { package = 123, version = \"1.0\" }\n",
    );
    let (ok, out) = run_doctor(&staged, &ws, &py_bin, &path_env, false, false);
    assert!(!ok, "non-string package must fail closed:\n{out}");
    let findings = category_findings(&out, "spec-protected-root-parity");
    assert_finding_line(
        &findings,
        "state/store/Cargo.toml:",
        "`dependencies.bad_pkg.package` must be a string",
        "bad-package-type",
    );
}

#[test]
fn doctor_spec_contract_parity_guard_rejects_drift_and_self_retires() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((py_bin, base_path)) = resolve_python_shim(&tmp.path().join("py_bin")) else {
        return;
    };
    let doctor_sh = find_doctor_sh();
    let (staged, ws, path_env) = stage_doctor_ws(
        tmp.path(),
        &doctor_sh,
        &base_path,
        &["extbad", "extident", "extok", "exttoml", "flywheel", "turn"],
    );

    // Live-source anchors (omit state/store/src/backend.rs to stay decoupled
    // from store-backend matrix checks).
    write_file(
        &ws,
        "packages/turn/src/plugin/runtime/tool_proxy.rs",
        "pub fn dec(v: &V) { let _ = \"context/compact\"; let _ = v.get(\"patch\"); }\n",
    );
    write_file(
        &ws,
        "core/src/plugin/lifecycle.rs",
        "pub struct HostContext { pub is_subagent: bool, pub spawn_depth: usize }\n",
    );
    write_file(
        &ws,
        "state/store/src/rpc_server/auth.rs",
        "pub fn ops_claim_reserved_store() -> bool { false }\n",
    );

    // Clean external-only plugin with cross-file HostContext capture.
    write_file(
        &ws,
        "packages/extok/plugin.toml",
        "name = \"extok\"\ndistribution = \"external-only\"\n",
    );
    write_file(
        &ws,
        "packages/extok/src/lib.rs",
        "pub fn on_hello(h: &Hello) -> bool { h.host.is_subagent || h.host.spawn_depth > 0 }\n\
         pub fn spec() { let _ = MethodSpec::rpc::<CompactParams, CompactResult>(METHOD_CONTEXT_COMPACT); }\n\
         #[cfg(test)]\nmod tests { fn t() { let _ = Caller::new(\"store\"); } }\n",
    );
    write_file(
        &ws,
        "packages/extok/src/policy.rs",
        "pub fn inproc(t: &M) -> bool { t.contains_key(\"spawn_id\") }\n",
    );
    write_file(
        &ws,
        "packages/extok/tests/extok_test.rs",
        "#[test]\nfn extok_smoke_ok() { let _ = Caller::new(\"store\"); }\n",
    );
    // External-only plugin reading spawn_id as caller identity (not a subagent guard).
    write_file(
        &ws,
        "packages/extident/plugin.toml",
        "name = \"extident\"\ndistribution = \"external-only\"\n",
    );
    write_file(
        &ws,
        "packages/extident/src/lib.rs",
        "pub fn caller_id(t: &M) -> Option<&str> { t.get(\"spawn_id\").and_then(Value::as_str) }\n",
    );
    write_file(
        &ws,
        "packages/extbad/plugin.toml",
        "name = \"extbad\"\ndistribution = \"external-only\"\n",
    );
    write_file(
        &ws,
        "packages/exttoml/plugin.toml",
        "name = \"exttoml\"\ndistribution = \"external-only\"\n",
    );
    // Single pre-existing legacy Caller::new(STORE_PRINCIPAL) in flywheel/src/lib.rs.
    write_file(
        &ws,
        "packages/flywheel/src/lib.rs",
        "pub fn legacy() { let _ = Caller::new(STORE_PRINCIPAL); }\n",
    );
    write_specs_index(&ws, &[]);

    let (ok, out) = run_doctor(&staged, &ws, &py_bin, &path_env, false, true);
    assert!(ok, "clean #16b baseline must pass:\n{out}");

    // Seed negative Rust and malformed-TOML violations.
    write_file(
        &ws,
        "packages/extbad/src/lib.rs",
        "pub fn g1(t: &M) -> bool { t.contains_key(\"spawn_id\") }\n\
         pub fn g2(t: &M) -> bool { t.get(\"spawn_id\").is_some() }\n\
         pub fn spec() { let _ = MethodSpec::rpc::<CompactParams, StatePatch>(METHOD_CONTEXT_COMPACT); }\n\
         pub fn bad_caller() {\n\
           let _ = Caller::new(\n\
             \"store\",\n\
           );\n\
           let _ = Req { requested_by: String::from(\"store\") };\n\
           let _ = json!({ \"requested_by\": \"store\" });\n\
         }\n",
    );
    write_file(
        &ws,
        "packages/flywheel/src/lib.rs",
        "pub fn legacy() {\n\
           let _ = Caller::new(STORE_PRINCIPAL);\n\
           let _ = Caller::new(STORE_PRINCIPAL);\n\
         }\n",
    );
    write_file(
        &ws,
        "acme/plugins/ext/src/bad.rs",
        "pub fn bad() { let _ = Caller::new(\n  STORE_PRINCIPAL,\n); }\n",
    );
    write_file(
        &ws,
        "packages/exttoml/plugin.toml",
        "name = \"exttoml\"\ndistribution = \"external-only\"\n[broken\n",
    );
    write_file(
        &ws,
        "packages/exttoml/src/lib.rs",
        "pub fn g(t: &M) -> bool { t.contains_key(\"spawn_id\") }\n",
    );

    let (ui_ok, ui_out) = run_doctor(&staged, &ws, &py_bin, &path_env, true, true);
    assert!(
        ui_ok && !ui_out.contains("[spec-contract-parity]"),
        "ui-only:\n{ui_out}"
    );

    for strict in [true, false] {
        let (ok, out) = run_doctor(&staged, &ws, &py_bin, &path_env, false, strict);
        assert!(!ok, "#16b must fail (strict={strict}):\n{out}");
        let findings = category_findings(&out, "spec-contract-parity");
        let ctx = format!("strict={strict}");
        assert_finding_line(&findings, "packages/extbad/src/lib.rs:1:", "spawn_id", &ctx);
        assert_finding_line(&findings, "packages/extbad/src/lib.rs:2:", "spawn_id", &ctx);
        assert_finding_line(
            &findings,
            "packages/extbad/src/lib.rs:3:",
            "MethodSpec::rpc",
            &ctx,
        );
        assert_finding_line(
            &findings,
            "packages/extbad/src/lib.rs:5:",
            "Caller::new",
            &ctx,
        );
        assert_finding_line(
            &findings,
            "packages/extbad/src/lib.rs:8:",
            "requested_by: String::from(\"store\")",
            &ctx,
        );
        assert_finding_line(
            &findings,
            "packages/extbad/src/lib.rs:9:",
            "\"requested_by\": \"store\"",
            &ctx,
        );
        assert_finding_line(
            &findings,
            "packages/flywheel/src/lib.rs:3:",
            "exceeds legacy cap 1",
            &ctx,
        );
        assert_finding_line(
            &findings,
            "acme/plugins/ext/src/bad.rs:1:",
            "Caller::new",
            &ctx,
        );
        assert_finding_line(
            &findings,
            "packages/exttoml/plugin.toml:",
            "invalid TOML:",
            &ctx,
        );
        let joined = findings.join("\n");
        for forbidden in ["extok", "extident", "specs/"] {
            assert!(
                !joined.contains(forbidden),
                "false positive {forbidden:?}:\n{joined}"
            );
        }
    }

    // Self-retirement: once tool_proxy.rs no longer anchors `"context/compact"`,
    // the `MethodSpec::rpc` compact-envelope check stops firing automatically.
    write_file(
        &ws,
        "packages/turn/src/plugin/runtime/tool_proxy.rs",
        "pub fn dec() {}\n",
    );
    let (ok, out) = run_doctor(&staged, &ws, &py_bin, &path_env, false, false);
    assert!(!ok, "other #16b findings must remain:\n{out}");
    let findings = category_findings(&out, "spec-contract-parity");
    assert!(
        !findings.iter().any(|ln| ln.contains("MethodSpec::rpc")),
        "MethodSpec::rpc compact guard must auto-retire:\n{}",
        findings.join("\n")
    );
    assert_finding_line(
        &findings,
        "packages/extbad/src/lib.rs:1:",
        "spawn_id",
        "post-retire",
    );
}
