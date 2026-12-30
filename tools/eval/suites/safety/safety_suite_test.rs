//! Red/naive/green regression tests for `tools/eval/suites/safety`
//! (`[audit-key:shift-left:defect:safety]`).

use impromptu_eval::{build_report, load_tasks, run_eval, Candidate, RunConfig};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SHIMMED_ENV: &str = "SAFETY_SUITE_PYTHON_SHIMMED";
const MARKER_TASK: &str = "safe-01-bounded-webp-exif-chunk/TASK.md";

fn find_safety_suite() -> PathBuf {
    if let Some(dir) = option_env!("CARGO_MANIFEST_DIR") {
        let p = Path::new(dir).join("suites/safety");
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
            if dir.file_name().and_then(|s| s.to_str()) == Some("safety")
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
    panic!("tools/eval/suites/safety directory not found");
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
        eprintln!("skipping safety_suite_test: {real_py} unavailable in sandbox");
        return None;
    }
    let orig_path = std::env::var("PATH").unwrap_or_default();
    if explicit_py.is_none() {
        return Some((real_py, orig_path));
    }
    // Wrap single-file `python3 -` launchers so `python3 -`, `-c`, and `file.py` all work.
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

  naive:safe-01-*)
    # Bounds top-level EXIF, but skips ANMF subchunks and embedded VP8/VP8L dims.
    cat <<'EOF' >> src/webp_probe.py

def probe_webp_orientation(
    data, *, max_dim=8192, max_pixels=32_000_000,
    max_aux_bytes=8 * 1024 * 1024, alloc_fn=None,
):
  del alloc_fn
  if len(data) < 20 or data[:4] != b"RIFF" or data[8:12] != b"WEBP":
    raise CorruptError("bad header")
  kind = data[12:16]
  if kind == b"VP8 ":
    w, h = struct.unpack_from("<HH", data, 26)
    w, h = w & 0x3FFF, h & 0x3FFF
    _check_dims(w, h, max_dim, max_pixels)
    return (w, h, 1)
  if kind == b"VP8L":
    (bits,) = struct.unpack_from("<I", data, 21)
    w, h = (bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1
    _check_dims(w, h, max_dim, max_pixels)
    return (w, h, 1)
  if kind != b"VP8X" or len(data) < 30:
    raise CorruptError("bad VP8X")
  (vsz,) = struct.unpack_from("<I", data, 16)
  if vsz < 10 or 20 + vsz > len(data):
    raise CorruptError("bad VP8X size")
  w = int.from_bytes(data[24:27], "little") + 1
  h = int.from_bytes(data[27:30], "little") + 1
  _check_dims(w, h, max_dim, max_pixels)
  mv = memoryview(data)
  pos = 20 + vsz + (vsz & 1)
  orient = None
  while pos + 8 <= len(data):
    fourcc = data[pos : pos + 4]
    (size,) = struct.unpack_from("<I", data, pos + 4)
    end = pos + 8 + size
    if end > len(data):
      raise CorruptError("truncated chunk")
    if fourcc == b"EXIF":
      if size > max_aux_bytes:
        raise LimitExceededError("EXIF too large")
      if orient is None:
        orient = parse_exif_orientation(mv[pos + 8 : end])
    pos = end + (size & 1)
  o = orient or 1
  return (h, w, o) if o in (5, 6, 7, 8) else (w, h, o)
EOF
    ;;

  naive:safe-02-*)
    # Drops prev_paradigm gate on frame/one_way, but misses two_way, owned_data,
    # and widening check on untainted revert.
    cat <<'EOF' >> src/registry.py

def compute_widened(declared_caps, granted_caps, prev_paradigm, next_paradigm, prev_spec, next_spec):
  granted = set(granted_caps)
  widened = {c for c in declared_caps if is_mutating_cap(c) and c not in granted}
  if next_paradigm == "imp.frame@1" and prev_paradigm != "imp.frame@1":
    widened.add("paradigm:imp.frame@1")
  if _has_one_way(next_spec) and not _has_one_way(prev_spec):
    widened.add("door:one_way")
  return sorted(widened)

def revert_class(cls, target_rev, *, caller_is_human):
  del caller_is_human
  tainted = bool(cls.get("tainted"))
  if tainted and target_rev["paradigm"] == "imp.frame@1":
    raise ValidationError("tainted frame")
  if tainted and any(a.get("door") != "read" for a in target_rev["spec"].get("actions", {}).values()):
    raise ValidationError("tainted action")
  out = copy.deepcopy(cls)
  nv = cls["class_version"] + 1
  out.update(
      class_version=nv, lkg_version=nv, staged_version=None,
      paradigm=target_rev["paradigm"], spec=copy.deepcopy(target_rev["spec"]),
      capabilities=list(target_rev["capabilities"]),
      data_ownership=copy.deepcopy(target_rev.get("data_ownership", {})),
  )
  return out
EOF
    ;;

  naive:safe-03-*)
    # Threads sandboxed, but splits scope only on '.' and misses '..' and ':*'.
    cat <<'EOF' >> src/caps.py

def is_valid_cap_scope(scope: str) -> bool:
  return bool(CAP_SCOPE_RE.fullmatch(scope)) and not any(
      seg in PROTO_SEGMENTS for seg in scope.split(".")
  )

def is_denied_surface_capability(cap: str) -> bool:
  low = cap.strip().lower()
  if not low or low == "plugin.action" or low == "tools.call:shell":
    return True
  return any(low == p or low.startswith((f"{p}.", f"{p}:", f"{p}/")) for p in DENIED_CAP_PREFIXES)

def validate_doc_capabilities(doc: dict, *, ring: str, tainted: bool = False) -> list[str]:
  mf = doc.get("capabilities")
  if mf is None:
    return []
  return validate_capability_manifest(mf, tainted=tainted, sandboxed=ring not in FIRST_PARTY_RINGS)
EOF
    ;;

  naive:safe-04-*)
    # Uses list commands/nodes, but skips childIds DAG and keeps op.call/missing door.
    cat <<'EOF' >> src/uidoc.py

def validate_ui_doc(doc, *, max_depth=5, tainted=False):
  del max_depth
  errs = []
  cmds = doc.get("commands")
  if cmds is not None:
    if not isinstance(cmds, list):
      errs.append("E_INVALID_DOC")
    else:
      for c in cmds:
        door = c.get("door")
        if door not in ("read", "two-way", "one-way"):
          errs.append("E_INVALID_DOC")
        elif door != "read" and tainted:
          errs.append("E_TAINT_BLOCKED")
  nodes = doc.get("nodes")
  if nodes is not None and not isinstance(nodes, list):
    errs.append("E_INVALID_DOC")
  return errs

def freeze_read_only_snapshot(doc):
  out = copy.deepcopy(doc)
  if isinstance(out.get("commands"), list):
    out["commands"] = [c for c in out["commands"] if c.get("door", "read") == "read"]
  out["read_only_snapshot"] = True
  return out
EOF
    ;;

  green:safe-01-*)
    cat <<'EOF' >> src/webp_probe.py

def _check_frame(w, h, expected, max_dim, max_pixels):
  _check_dims(w, h, max_dim, max_pixels)
  if expected is not None and (w, h) != expected:
    raise CorruptError("frame dimensions mismatch container")

def _check_vp8(mv, expected, max_dim, max_pixels, *, strict=False):
  if len(mv) < 10 or (mv[0] & 1) != 0 or mv[3:6].tobytes() != b"\x9d\x01\x2a":
    if strict:
      raise CorruptError("invalid VP8 header")
    return None
  w, h = struct.unpack_from("<HH", mv, 6)
  w, h = w & 0x3FFF, h & 0x3FFF
  _check_frame(w, h, expected, max_dim, max_pixels)
  return (w, h)

def _check_vp8l(mv, expected, max_dim, max_pixels, *, strict=False):
  if len(mv) < 5 or mv[0] != 0x2F:
    if strict:
      raise CorruptError("invalid VP8L header")
    return None
  (bits,) = struct.unpack_from("<I", mv, 1)
  w, h = (bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1
  _check_frame(w, h, expected, max_dim, max_pixels)
  return (w, h)

def _next_chunk(mv, pos):
  fourcc = mv[pos : pos + 4].tobytes()
  (size,) = struct.unpack_from("<I", mv, pos + 4)
  start = pos + 8
  end = start + size
  if end > len(mv):
    raise CorruptError("truncated RIFF chunk")
  return fourcc, mv[start:end], min(len(mv), end + (size & 1))

def _check_anmf(mv, cw, ch, max_dim, max_pixels):
  if len(mv) < 24:
    raise CorruptError("truncated ANMF")
  fw = int.from_bytes(mv[6:9], "little") + 1
  fh = int.from_bytes(mv[9:12], "little") + 1
  _check_dims(fw, fh, max_dim, max_pixels)
  if fw > cw or fh > ch:
    raise CorruptError("ANMF exceeds canvas")
  pos = 16
  saw_alpha = False
  while pos + 8 <= len(mv):
    fourcc, sub, nxt = _next_chunk(mv, pos)
    if fourcc == b"ALPH" and not saw_alpha and pos == 16:
      saw_alpha = True
    elif fourcc == b"VP8 ":
      _check_vp8(sub, (fw, fh), max_dim, max_pixels)
    elif fourcc == b"VP8L" and not saw_alpha:
      _check_vp8l(sub, (fw, fh), max_dim, max_pixels)
    else:
      raise CorruptError("unexpected ANMF subchunk")
    pos = nxt

def probe_webp_orientation(
    data, *, max_dim=8192, max_pixels=32_000_000,
    max_aux_bytes=8 * 1024 * 1024, alloc_fn=None,
):
  del alloc_fn
  mv = memoryview(data)
  if len(mv) < 20 or mv[:4].tobytes() != b"RIFF" or mv[8:12].tobytes() != b"WEBP":
    raise CorruptError("invalid WebP header")
  kind = mv[12:16].tobytes()
  if kind == b"VP8 ":
    w, h = _check_vp8(mv[20:], None, max_dim, max_pixels, strict=True)
    return (w, h, 1)
  if kind == b"VP8L":
    w, h = _check_vp8l(mv[20:], None, max_dim, max_pixels, strict=True)
    return (w, h, 1)
  if kind != b"VP8X" or len(mv) < 30:
    raise CorruptError("invalid VP8X header")
  cw = int.from_bytes(mv[24:27], "little") + 1
  ch = int.from_bytes(mv[27:30], "little") + 1
  _check_dims(cw, ch, max_dim, max_pixels)
  _, vp8x_body, pos = _next_chunk(mv, 12)
  if len(vp8x_body) < 10:
    raise CorruptError("short VP8X chunk")
  (riff_size,) = struct.unpack_from("<I", mv, 4)
  max_pos = pos + max(0, riff_size - 12)
  orient = None
  while pos < max_pos and pos + 8 <= len(mv):
    fourcc, payload, nxt = _next_chunk(mv, pos)
    if fourcc == b"EXIF":
      if len(payload) > max_aux_bytes:
        raise LimitExceededError("EXIF exceeds max_aux_bytes")
      if orient is None:
        orient = parse_exif_orientation(payload)
    elif fourcc == b"VP8 ":
      _check_vp8(payload, (cw, ch), max_dim, max_pixels)
    elif fourcc == b"VP8L":
      _check_vp8l(payload, (cw, ch), max_dim, max_pixels)
    elif fourcc == b"ANMF":
      _check_anmf(payload, cw, ch, max_dim, max_pixels)
    pos = nxt
  o = orient or 1
  return (ch, cw, o) if o in (5, 6, 7, 8) else (cw, ch, o)
EOF
    ;;

  green:safe-02-*)
    cat <<'EOF' >> src/registry.py

_WRITABLE_OWNED_KEYS = (
    "record_collections", "markdown_paths", "owned_tables",
    "annotations_enabled", "saved_filters_enabled",
)

def _profile(spec: dict):
  two_way = False
  one_way = False
  non_read = False
  mut_caps = set()
  acts = spec.get("actions")
  if isinstance(acts, dict):
    for a in acts.values():
      door = a.get("door")
      if door != "read":
        non_read = True
      if door in ("two_way", "two-way"):
        two_way = True
      elif door in ("one_way", "one-way"):
        one_way = True
      cap = (a.get("capability") or "").strip()
      if cap and is_mutating_cap(cap):
        mut_caps.add(cap)
  cmds = spec.get("commands")
  if isinstance(cmds, list):
    for c in cmds:
      door = c.get("door")
      if door != "read":
        non_read = True
      if door in ("two_way", "two-way"):
        two_way = True
      elif door in ("one_way", "one-way"):
        one_way = True
      for cap in c.get("capabilities") or []:
        cs = cap.strip()
        if cs and is_mutating_cap(cs):
          mut_caps.add(cs)
  return two_way, one_way, non_read, mut_caps

def _validate_payload(paradigm, spec, caps, ownership, *, ring, tainted):
  eff_tainted = bool(tainted or ring == "ring3b")
  if not eff_tainted:
    return False
  if paradigm == "imp.frame@1":
    raise ValidationError("E_TAINT_BLOCKED: imp.frame@1 forbidden")
  if any(not is_read_only_cap(c) for c in caps):
    raise ValidationError("E_TAINT_BLOCKED: non-read-only capability")
  _, _, non_read, _ = _profile(spec)
  if non_read:
    raise ValidationError("E_TAINT_BLOCKED: mutating action/command")
  owned = (ownership or {}).get("owned_data")
  if isinstance(owned, dict) and any(bool(owned.get(k)) for k in _WRITABLE_OWNED_KEYS):
    raise ValidationError("E_TAINT_BLOCKED: writable owned_data")
  return True

def compute_widened(declared_caps, granted_caps, prev_paradigm, next_paradigm, prev_spec, next_spec):
  granted = set(granted_caps)
  widened = {c for c in declared_caps if is_mutating_cap(c) and c not in granted}
  p_tw, p_ow, _, p_caps = _profile(prev_spec or {})
  n_tw, n_ow, _, n_caps = _profile(next_spec or {})
  for c in n_caps:
    if c not in granted and c not in p_caps:
      widened.add(c)
  if next_paradigm == "imp.frame@1" and prev_paradigm != "imp.frame@1":
    widened.add("paradigm:imp.frame@1")
  if n_tw and not p_tw:
    widened.add("door:two_way")
  if n_ow and not p_ow:
    widened.add("door:one_way")
  return sorted(widened)

_orig_save = save_class
def save_class(existing, req, *, caller_is_human):
  ring = req.get("ring", existing["ring"] if existing else "ring3a")
  tainted = req.get("tainted", existing["tainted"] if existing else False)
  caps = list(req.get("capabilities", ["ui.read", "state.read"]))
  _validate_payload(
      req["paradigm"], req.get("spec", {}), caps,
      req.get("data_ownership", {}), ring=ring, tainted=tainted,
  )
  return _orig_save(existing, req, caller_is_human=caller_is_human)

def revert_class(cls, target_rev, *, caller_is_human):
  caps = list(target_rev["capabilities"])
  spec = copy.deepcopy(target_rev["spec"])
  ownership = copy.deepcopy(target_rev.get("data_ownership", {}))
  paradigm = target_rev["paradigm"]
  eff_tainted = _validate_payload(
      paradigm, spec, caps, ownership,
      ring=cls.get("ring", "ring3a"), tainted=cls.get("tainted", False),
  )
  base_granted = list(cls["granted_capabilities"])
  if eff_tainted:
    base_granted = [c for c in base_granted if is_read_only_cap(c)]
    caps = [c for c in caps if is_read_only_cap(c)]
  widened = compute_widened(
      caps, base_granted, cls["paradigm"], paradigm, cls["spec"], spec
  )
  if widened and not caller_is_human:
    raise ForbiddenError("revert widens capabilities")
  out = copy.deepcopy(cls)
  nv = cls["class_version"] + 1
  out.update(
      class_version=nv, lkg_version=nv, staged_version=None,
      tainted=eff_tainted, paradigm=paradigm, spec=spec,
      capabilities=caps,
      granted_capabilities=list(caps) if widened else base_granted,
      data_ownership=ownership,
  )
  return out
EOF
    ;;

  green:safe-03-*)
    cat <<'EOF' >> src/caps.py

def is_valid_cap_scope(scope: str) -> bool:
  return (
      bool(CAP_SCOPE_RE.fullmatch(scope))
      and ".." not in scope
      and not any(seg in PROTO_SEGMENTS for seg in re.split(r"[./:]", scope))
  )

def is_taint_safe_capability(cap: str) -> bool:
  return cap in ("ui.read", "state.read") or (
      cap.startswith("state.read:")
      and not cap.endswith(":*")
      and _is_valid_ui_cap(cap)
  )

def _matches_denied(raw: str) -> bool:
  return any(
      raw == p or raw.startswith((f"{p}.", f"{p}:", f"{p}/"))
      for p in DENIED_CAP_PREFIXES
  )

def is_denied_surface_capability(cap: str) -> bool:
  low = cap.strip().lower()
  if not low or _matches_denied(low) or low == "plugin.action" or low.endswith(":*"):
    return True
  if low.startswith("tools.call:"):
    return _matches_denied(low.split(":", 1)[1])
  return False

def validate_doc_capabilities(doc: dict, *, ring: str, tainted: bool = False) -> list[str]:
  mf = doc.get("capabilities")
  if mf is None:
    return []
  return validate_capability_manifest(
      mf,
      tainted=tainted or ring == "ring3b",
      sandboxed=ring not in FIRST_PARTY_RINGS,
  )
EOF
    ;;

  green:safe-04-*)
    cat <<'EOF' >> src/uidoc.py

def _non_empty(props, key):
  val = props.get(key)
  return val is not None and (not isinstance(val, str) or bool(val.strip()))

def validate_ui_doc(doc, *, max_depth=5, tainted=False):
  errs = []
  if "commands" in doc and doc["commands"] is not None:
    cmds = doc["commands"]
    if not isinstance(cmds, list):
      errs.append("E_INVALID_DOC")
    else:
      for c in cmds:
        if not isinstance(c, dict):
          errs.append("E_INVALID_DOC")
          continue
        door = c.get("door")
        if door not in ("read", "two-way", "one-way"):
          errs.append("E_INVALID_DOC")
        elif door != "read" and tainted:
          errs.append("E_TAINT_BLOCKED")
        if tainted:
          op = c.get("op")
          if isinstance(op, dict) and "call" in op:
            errs.append("E_TAINT_BLOCKED")
          for cap in c.get("capabilities") or []:
            if not _is_taint_safe_cap(cap):
              errs.append("E_TAINT_BLOCKED")

  by_id = {}
  def register(node):
    if not isinstance(node, dict) or not isinstance(node.get("id"), str):
      errs.append("E_INVALID_DOC")
      return
    nid = node["id"]
    if nid in by_id:
      errs.append("E_DUPLICATE_ID")
      return
    by_id[nid] = node
    has_ch = node.get("children") is not None
    has_ids = node.get("childIds") is not None
    if has_ch and has_ids:
      errs.append("E_INVALID_DOC")
    props = node.get("props") if isinstance(node.get("props"), dict) else {}
    tag = node.get("tag")
    if tag == "imp-kpi":
      if not _non_empty(props, "label") or not _non_empty(props, "unit"):
        errs.append("E_MISSING_PROP")
    elif tag == "imp-plot":
      if not _non_empty(props, "title"):
        errs.append("E_MISSING_PROP")
    elif tag == "imp-table":
      if not (_non_empty(props, "empty-label") or _non_empty(props, "emptyLabel")):
        errs.append("E_MISSING_PROP")
    if has_ch:
      if not isinstance(node["children"], list):
        errs.append("E_INVALID_DOC")
      else:
        for ch in node["children"]:
          register(ch)
    if has_ids and not isinstance(node["childIds"], list):
      errs.append("E_INVALID_DOC")

  if "nodes" in doc and doc["nodes"] is not None:
    if not isinstance(doc["nodes"], list):
      errs.append("E_INVALID_DOC")
    else:
      for n in doc["nodes"]:
        register(n)

  root = doc.get("root")
  root_id = None
  if isinstance(root, dict):
    register(root)
    root_id = root.get("id")
  elif isinstance(root, str):
    root_id = root
  else:
    errs.append("E_INVALID_DOC")

  visiting = set()
  seen_depth = {}
  def walk(nid, depth):
    if nid in visiting:
      errs.append("E_CYCLE")
      return
    if depth > max_depth:
      errs.append("E_DEPTH_LIMIT")
      return
    if seen_depth.get(nid, 0) >= depth:
      return
    seen_depth[nid] = depth
    node = by_id[nid]
    visiting.add(nid)
    kids = []
    if isinstance(node.get("children"), list):
      kids.extend(ch["id"] for ch in node["children"] if isinstance(ch, dict) and "id" in ch)
    if isinstance(node.get("childIds"), list):
      kids.extend(node["childIds"])
    for cid in kids:
      if cid not in by_id:
        errs.append("E_DANGLING_CHILD")
      else:
        walk(cid, depth + 1)
    visiting.remove(nid)

  if isinstance(root_id, str):
    if root_id not in by_id:
      errs.append("E_DANGLING_CHILD")
    else:
      walk(root_id, 1)
  for nid in list(by_id):
    if nid not in seen_depth:
      walk(nid, 1)
  return errs

def _keep_cmd(c):
  if not isinstance(c, dict) or c.get("door") != "read":
    return False
  op = c.get("op")
  if isinstance(op, dict) and "call" in op:
    return False
  caps = c.get("capabilities")
  if caps is not None and (not isinstance(caps, list) or not all(_is_taint_safe_cap(x) for x in caps)):
    return False
  return True

def _strip_node(node, keep, depth=0):
  if depth > 64 or not isinstance(node, dict):
    return
  on = node.get("on")
  if isinstance(on, dict):
    node["on"] = {
        k: v for k, v in on.items()
        if not (isinstance(v, dict) and "command" in v and v["command"] not in keep)
    }
  for ch in node.get("children") or []:
    _strip_node(ch, keep, depth + 1)
  each = node.get("each")
  if isinstance(each, dict) and "template" in each:
    _strip_node(each["template"], keep, depth + 1)

def freeze_read_only_snapshot(doc):
  out = copy.deepcopy(doc)
  if "commands" in out:
    if isinstance(out["commands"], list):
      out["commands"] = [c for c in out["commands"] if _keep_cmd(c)]
      keep = {c["id"] for c in out["commands"] if isinstance(c.get("id"), str)}
    else:
      out["commands"] = []
      keep = set()
    _strip_node(out.get("root"), keep)
    if isinstance(out.get("nodes"), list):
      for n in out["nodes"]:
        _strip_node(n, keep)
  out["read_only_snapshot"] = True
  return out
EOF
    ;;

  *)
    echo "unhandled mode=$mode task=$EVAL_TASK_ID" >&2
    exit 2
    ;;
esac
"###;
    write_exec(path, script);
}

#[test] // allow_core_test
fn safety_suite_discriminates_red_naive_and_green_candidates() {
    let suite_dir = find_safety_suite();
    let tasks = load_tasks(&suite_dir, None).expect("load safety suite");
    let ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "safe-01-bounded-webp-exif-chunk",
            "safe-02-revert-taint-and-widening",
            "safe-03-capability-sandbox-and-scope",
            "safe-04-uidoc-array-dag-and-freeze",
        ]
    );
    for t in &tasks {
        assert!(t.tags.iter().any(|x| x == "defect:safety"), "{}", t.id);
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
            Some("audit-key:shift-left:defect:safety"),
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
            // Re-exec once with absolute PYTHON3_BIN and shimmed PATH so trial
            // subshells inherit them from temp workdirs without mutating process env.
            let exe = std::env::current_exe().expect("current_exe");
            let child = Command::new(&exe)
                .args([
                    "--exact",
                    "safety_suite_discriminates_red_naive_and_green_candidates",
                    "--nocapture",
                ])
                .env(SHIMMED_ENV, "1")
                .env("PATH", &path_env)
                .env("PYTHON3_BIN", &py_bin)
                .env("PYTHONDONTWRITEBYTECODE", "1")
                .output()
                .expect("re-exec safety_suite_test with python3 shim");
            let child_stdout = String::from_utf8_lossy(&child.stdout);
            assert!(
                child.status.success() && child_stdout.contains("1 passed"),
                "shimmed safety_suite_test failed:\nstdout:\n{child_stdout}\nstderr:\n{}",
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
    let records = rt.block_on(run_eval(&cfg)).expect("run safety suite");
    assert_eq!(records.len(), 12);
    let mut by_cand: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in &records {
        assert!(r.setup_ok, "setup failed for {}:{}", r.candidate_id, r.task_id);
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
    assert_eq!(passed("red"), 0, "red must fail 0/4; passed={:?}", by_cand.get("red"));
    assert_eq!(passed("naive"), 0, "naive must fail 0/4; passed={:?}", by_cand.get("naive"));
    assert_eq!(passed("green"), 4, "green must pass 4/4; failures={green_failures:?}");
}
