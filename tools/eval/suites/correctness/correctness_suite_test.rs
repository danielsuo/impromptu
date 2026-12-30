//! Red/naive/green regression tests for `tools/eval/suites/correctness`
//! (`[audit-key:shift-left:defect:correctness]`).

use impromptu_eval::{build_report, load_tasks, run_eval, Candidate, RunConfig};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn find_correctness_suite() -> PathBuf {
    if let Some(dir) = option_env!("CARGO_MANIFEST_DIR") {
        let p = Path::new(dir).join("suites/correctness");
        if p.join("corr-01-predicate-stride-mutation/TASK.md").is_file() {
            return p;
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![(PathBuf::from(srcdir), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 10 {
                continue;
            }
            if dir.file_name().and_then(|s| s.to_str()) == Some("correctness")
                && dir.join("corr-01-predicate-stride-mutation/TASK.md").is_file()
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
    panic!("tools/eval/suites/correctness directory not found");
}

fn resolve_abs_preserving_symlink(raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_relative() && p.components().count() > 1 {
        std::env::current_dir().unwrap().join(p)
    } else {
        p.to_path_buf()
    }
}

const SHIMMED_ENV: &str = "CORRECTNESS_SUITE_PYTHON_SHIMMED";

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
        Some(raw) => resolve_abs_preserving_symlink(raw)
            .to_string_lossy()
            .into_owned(),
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
        eprintln!("skipping correctness_suite_test: {real_py} unavailable in sandbox");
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
    let shim_str = shim.to_string_lossy().into_owned();
    let path_env = format!("{}:{orig_path}", bin_dir.display());
    Some((shim_str, path_env))
}

fn write_driver(path: &Path) {
    let script = r###"#!/bin/sh
set -eu
mode="$1"
case "$mode:$EVAL_TASK_ID" in
  red:*)
    echo "left starter implementation unchanged"
    ;;

  naive:corr-01-*)
    # Greedy non-uniform drop instead of smallest uniform stride.
    cat <<'EOF' > src/ticks.py
Tick = tuple[float, str, float]

def select_ticks(ticks: list[Tick]) -> list[Tick]:
  kept: list[Tick] = []
  for t in ticks:
    if kept:
      px, pl, pw = kept[-1]
      cx, cl, cw = t
      if cx - cw < px + pw or cl == pl:
        continue
    kept.append(t)
  return kept
EOF
    ;;

  naive:corr-02-*)
    # Fixes approval dict & style_required list, but misses singular reviewer and uses substring match.
    cat <<'EOF' > src/adapter.py
import json

def parse_search(raw: str) -> list[dict]:
  out = []
  for row in json.loads(raw):
    ap = row["approval"]
    reviewers = list(row.get("reviewers", []))
    out.append({
        "id": str(row["changeNumber"]),
        "approved": bool(ap["overallApproved"]),
        "unresolved": int(ap.get("unresolvedCount", 0)),
        "reviewers": reviewers,
        "ccs": list(row.get("ccMail", [])),
        "state": "pending" if reviewers else "draft",
    })
  return out

def parse_owners(raw: str, missing_style_languages: list[str]) -> dict:
  data = json.loads(raw)
  req = data["style_required"]
  if not isinstance(req, list):
    raise TypeError("expected list")
  joined = ",".join(missing_style_languages)
  pending = sorted(l for l in req if l in joined)
  satisfied = sorted(l for l in req if l not in joined)
  eligible = {e["language"]: list(e["users"]) for e in data.get("style_owners", [])}
  return {"satisfied": satisfied, "pending": pending, "eligible": eligible}
EOF
    ;;

  naive:corr-03-*)
    # Keeps page:<N> non-incremental, but still commits all digests/source_cursor before slicing.
    cat <<'EOF' > src/sync.py
import hashlib

def sync_page(store, items, *, rev, cursor=None, limit=None, deleted_ids=None):
  digests = store.setdefault("digests", {})
  cur = (cursor or "").strip()
  is_page = cur.startswith("page:")
  is_incremental = bool(cur) and not is_page
  filtered = []
  for item_id, digest in items:
    if digests.get(item_id) != digest:
      digests[item_id] = digest
      filtered.append((item_id, digest))
    elif not is_incremental:
      filtered.append((item_id, digest))
  etag = hashlib.sha256(repr(items).encode("utf-8")).hexdigest()[:12]
  terminal = f"{rev}:{etag}"
  store["source_cursor"] = terminal
  offset = 0
  if is_page:
    try:
      offset = int(cur.removeprefix("page:"))
    except ValueError:
      offset = 0
  page_size = max(1, limit if limit is not None else len(filtered))
  end = min(offset + page_size, len(filtered))
  has_more = end < len(filtered)
  return {
      "upserts": filtered[offset:end],
      "deleted_ids": list(deleted_ids or []),
      "has_more": has_more,
      "next_cursor": f"page:{end}" if has_more else terminal,
  }
EOF
    ;;

  naive:corr-04-*)
    # Drops pending_parent_rev from display base_rev instead of separating committed_base_rev.
    cat <<'EOF' > src/snapshots.py
import pathlib

def resolve_base(meta: dict) -> dict[str, str | None]:
  base = meta.get("workspace_base_rev") or meta.get("committed_parent_rev")
  return {"base_rev": base, "committed_base_rev": base}

def read_base_file(meta, rel_path, *, baseline_root, committed_root, read_fn=None):
  reader = read_fn or (lambda p: p.read_bytes())
  try:
    return reader(baseline_root / rel_path)
  except FileNotFoundError:
    base = resolve_base(meta)["committed_base_rev"]
    if base and base != meta.get("change_id"):
      return reader(committed_root / base / rel_path)
    raise
EOF
    ;;

  green:corr-01-*)
    cat <<'EOF' > src/ticks.py
Tick = tuple[float, str, float]

def _has_collision(ticks: list[Tick]) -> bool:
  for i in range(1, len(ticks)):
    px, pl, pw = ticks[i - 1]
    cx, cl, cw = ticks[i]
    if cx - cw < px + pw or cl == pl:
      return True
  return False

def select_ticks(ticks: list[Tick]) -> list[Tick]:
  kept = list(ticks)
  stride = 1
  while _has_collision(kept):
    stride += 1
    kept = [t for _, t in filter(lambda pair: pair[0] % stride == 0, enumerate(ticks))]
  return kept
EOF
    ;;

  green:corr-02-*)
    cat <<'EOF' > src/adapter.py
import json

def parse_search(raw: str) -> list[dict]:
  rows = json.loads(raw)
  if not isinstance(rows, list):
    raise TypeError("expected list of changes")
  out = []
  for row in rows:
    if not isinstance(row, dict):
      raise TypeError("expected change object")
    ap = row.get("approval")
    if not isinstance(ap, dict) or not isinstance(ap.get("overallApproved"), bool):
      raise TypeError("expected approval object with boolean overallApproved")
    reviewers = row.get("reviewer", [])
    ccs = row.get("ccMail", [])
    if not isinstance(reviewers, list) or not all(isinstance(x, str) for x in reviewers):
      raise TypeError("expected reviewer list[str]")
    if not isinstance(ccs, list) or not all(isinstance(x, str) for x in ccs):
      raise TypeError("expected ccMail list[str]")
    out.append({
        "id": str(row["changeNumber"]),
        "approved": ap["overallApproved"],
        "unresolved": int(ap.get("unresolvedCount", 0)),
        "reviewers": list(reviewers),
        "ccs": list(ccs),
        "state": "pending" if reviewers else "draft",
    })
  return out

def parse_owners(raw: str, missing_style_languages: list[str]) -> dict:
  data = json.loads(raw)
  if not isinstance(data, dict):
    raise TypeError("expected owners object")
  req = data.get("style_required")
  if not isinstance(req, list) or not all(isinstance(x, str) for x in req):
    raise TypeError("expected style_required list[str]")
  owners = data.get("style_owners", [])
  if not isinstance(owners, list):
    raise TypeError("expected style_owners list")
  missing = set(missing_style_languages)
  eligible = {e["language"]: list(e.get("users", [])) for e in owners}
  satisfied = sorted(lang for lang in req if lang not in missing)
  pending = sorted(lang for lang in req if lang in missing)
  return {"satisfied": satisfied, "pending": pending, "eligible": eligible}
EOF
    ;;

  green:corr-03-*)
    cat <<'EOF' > src/sync.py
import hashlib

def _parse_ascii_uint(raw: str) -> int:
  if not raw or not raw.isascii() or not raw.isdigit():
    raise ValueError(f"invalid page cursor offset: {raw!r}")
  return int(raw)

def _parse_cursor(cursor: str | None) -> tuple[bool, bool, int, int]:
  cur = (cursor or "").strip()
  if not cur:
    return (False, False, 0, 0)
  if cur == "page":
    raise ValueError("invalid page cursor: 'page'")
  if cur.startswith("page:"):
    rest = cur.removeprefix("page:")
    if rest.startswith("inc:"):
      delivered = _parse_ascii_uint(rest.removeprefix("inc:"))
      if delivered < 1:
        raise ValueError("incremental page cursor offset must be >= 1")
      return (True, True, 0, delivered)
    return (False, True, _parse_ascii_uint(rest), 0)
  return (True, False, 0, 0)

def sync_page(store, items, *, rev, cursor=None, limit=None, deleted_ids=None):
  if limit is not None and limit <= 0:
    raise ValueError(f"limit must be >= 1, got {limit}")
  is_inc, is_cont, offset, prior_delivered = _parse_cursor(cursor)
  digests = store.setdefault("digests", {})
  candidates = [
      (item_id, digest)
      for item_id, digest in items
      if not is_inc or digests.get(item_id) != digest
  ]
  page_size = limit if limit is not None else max(1, len(candidates))
  start = min(offset, len(candidates))
  end = min(start + page_size, len(candidates))
  page = candidates[start:end]
  for item_id, digest in page:
    digests[item_id] = digest
  has_more = end < len(candidates)
  etag = hashlib.sha256(repr(items).encode("utf-8")).hexdigest()[:12]
  terminal = f"{rev}:{etag}"
  if has_more:
    next_cursor = f"page:inc:{prior_delivered + len(page)}" if is_inc else f"page:{end}"
  else:
    store["source_cursor"] = terminal
    next_cursor = terminal
  return {
      "upserts": page,
      "deleted_ids": [] if is_cont else list(deleted_ids or []),
      "has_more": has_more,
      "next_cursor": next_cursor,
  }
EOF
    ;;

  green:corr-04-*)
    cat <<'EOF' > src/snapshots.py
import pathlib

def resolve_base(meta: dict) -> dict[str, str | None]:
  change_id = meta.get("change_id")
  ws_base = meta.get("workspace_base_rev")
  committed_parent = meta.get("committed_parent_rev")
  pending_parent = meta.get("pending_parent_rev")
  base_rev = ws_base or committed_parent or pending_parent or None
  forbidden = {v for v in (change_id, pending_parent) if v}
  committed_base_rev = next(
      (cand for cand in (ws_base, committed_parent) if cand and cand not in forbidden),
      None,
  )
  return {"base_rev": base_rev, "committed_base_rev": committed_base_rev}

def read_base_file(meta, rel_path, *, baseline_root, committed_root, read_fn=None):
  reader = read_fn or (lambda p: p.read_bytes())
  try:
    return reader(baseline_root / rel_path)
  except FileNotFoundError:
    committed_base = resolve_base(meta)["committed_base_rev"]
    if committed_base is not None:
      return reader(committed_root / committed_base / rel_path)
    raise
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
fn correctness_suite_discriminates_red_naive_and_green_candidates() {
    let suite_dir = find_correctness_suite();
    let tasks = load_tasks(&suite_dir, None).expect("load correctness suite");
    let ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "corr-01-predicate-stride-mutation",
            "corr-02-cli-json-schema-parity",
            "corr-03-paginated-sync-cursor",
            "corr-04-committed-base-confinement",
        ]
    );
    for t in &tasks {
        assert!(t.tags.iter().any(|x| x == "defect:correctness"), "{}", t.id);
        assert!(t.tags.iter().any(|x| x == "shift_left"), "{}", t.id);
        assert!(!t.rubric.is_empty(), "{}", t.id);
        assert!(t.prompt.contains("## Public API Contract"), "{}", t.id);
        let audit_key = t
            .source
            .as_ref()
            .and_then(|s| s.get("audit_key"))
            .and_then(serde_json::Value::as_str);
        assert_eq!(audit_key, Some("audit-key:shift-left:defect:correctness"), "{}", t.id);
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
                    "correctness_suite_discriminates_red_naive_and_green_candidates",
                    "--nocapture",
                ])
                .env(SHIMMED_ENV, "1")
                .env("PATH", &path_env)
                .env("PYTHON3_BIN", &py_bin)
                .env("PYTHONDONTWRITEBYTECODE", "1")
                .output()
                .expect("re-exec correctness_suite_test with python3 shim");
            let child_stdout = String::from_utf8_lossy(&child.stdout);
            assert!(
                child.status.success() && child_stdout.contains("1 passed"),
                "shimmed correctness_suite_test failed:\nstdout:\n{child_stdout}\nstderr:\n{}",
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
    let records = rt.block_on(run_eval(&cfg)).expect("run correctness suite");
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
