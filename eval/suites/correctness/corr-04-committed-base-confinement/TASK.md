+++
id = "corr-04-committed-base-confinement"
kind = "code"
category = "coding"
tags = [
  "correctness",
  "shift_left",
  "defect:correctness",
  "base_rev_confinement",
]
timeout_secs = 30
rubric = [
  "Preserves pending_parent_rev in display base_rev for stacked changes",
  "Restricts committed_root fallback to verified committed base revisions",
  "Never probes committed_root for change_id or pending_parent_rev",
  "Reads workspace baseline first and falls back cleanly for committed bases",
]

grade = '''
set -eu
PY="${PYTHON3_BIN:-python3}"
"$PY" - <<'PYEOF'
import pathlib
import sys

sys.path.insert(0, "src")
from snapshots import read_base_file, resolve_base

root = pathlib.Path(".").resolve()
ws_base = root / "fs" / "baseline"
committed = root / "fs" / "committed"
(committed / "200").mkdir(parents=True, exist_ok=True)
(committed / "200" / "a.txt").write_bytes(b"TRAP-PENDING-PARENT")
(committed / "300").mkdir(parents=True, exist_ok=True)
(committed / "300" / "a.txt").write_bytes(b"TRAP-SELF")
(committed / "100").mkdir(parents=True, exist_ok=True)
(committed / "100" / "a.txt").write_bytes(b"COMMITTED-100")
ws_base.mkdir(parents=True, exist_ok=True)
(ws_base / "present.txt").write_bytes(b"BASELINE")

stacked = {
    "change_id": "300",
    "workspace_base_rev": None,
    "committed_parent_rev": None,
    "pending_parent_rev": "200",
}
assert resolve_base(stacked) == {"base_rev": "200", "committed_base_rev": None}
probed = []
def record_read(path: pathlib.Path) -> bytes:
  probed.append(pathlib.Path(path).resolve())
  return pathlib.Path(path).read_bytes()

def read_with_log(meta: dict, rel: str) -> bytes:
  return read_base_file(
      meta,
      rel,
      baseline_root=ws_base,
      committed_root=committed,
      read_fn=record_read,
  )

try:
  read_with_log(stacked, "a.txt")
except FileNotFoundError:
  pass
else:
  raise AssertionError("must not read committed_root for pending parent")
assert probed == [(ws_base / "a.txt").resolve()], probed

probed.clear()
assert read_with_log(stacked, "present.txt") == b"BASELINE"
assert probed == [(ws_base / "present.txt").resolve()], probed

with_committed = {
    "change_id": "300",
    "workspace_base_rev": None,
    "committed_parent_rev": "100",
    "pending_parent_rev": "200",
}
assert resolve_base(with_committed) == {
    "base_rev": "100",
    "committed_base_rev": "100",
}
probed.clear()
assert read_with_log(with_committed, "a.txt") == b"COMMITTED-100"
assert probed == [
    (ws_base / "a.txt").resolve(),
    (committed / "100" / "a.txt").resolve(),
], probed

for bad_meta in [
    {
        "change_id": "300",
        "workspace_base_rev": "300",
        "committed_parent_rev": None,
        "pending_parent_rev": None,
    },
    {
        "change_id": "300",
        "workspace_base_rev": "200",
        "committed_parent_rev": None,
        "pending_parent_rev": "200",
    },
    {
        "change_id": "300",
        "workspace_base_rev": None,
        "committed_parent_rev": "200",
        "pending_parent_rev": "200",
    },
]:
  assert resolve_base(bad_meta)["committed_base_rev"] is None, bad_meta
  probed.clear()
  try:
    read_with_log(bad_meta, "a.txt")
  except FileNotFoundError:
    pass
  else:
    raise AssertionError(f"must not read committed_root for {bad_meta}")
  assert probed == [(ws_base / "a.txt").resolve()], probed

mixed = {
    "change_id": "300",
    "workspace_base_rev": "200",
    "committed_parent_rev": "100",
    "pending_parent_rev": "200",
}
assert resolve_base(mixed) == {"base_rev": "200", "committed_base_rev": "100"}
PYEOF
'''

[env]
setup = '''
mkdir -p src
cat <<'EOF' > src/snapshots.py
"""Base-revision resolution and confined baseline file reads."""

from collections.abc import Callable
import pathlib

def resolve_base(meta: dict) -> dict[str, str | None]:
  base_rev = (
      meta.get("workspace_base_rev")
      or meta.get("committed_parent_rev")
      or meta.get("pending_parent_rev")
  )
  return {"base_rev": base_rev, "committed_base_rev": base_rev}

def read_base_file(
    meta: dict,
    rel_path: str,
    *,
    baseline_root: pathlib.Path,
    committed_root: pathlib.Path,
    read_fn: Callable[[pathlib.Path], bytes] | None = None,
) -> bytes:
  reader = read_fn or (lambda p: p.read_bytes())
  try:
    return reader(baseline_root / rel_path)
  except FileNotFoundError:
    base_rev = resolve_base(meta)["base_rev"]
    if base_rev and base_rev != meta.get("change_id"):
      return reader(committed_root / base_rev / rel_path)
    raise
EOF
'''

[source]
audit_key = "audit-key:shift-left:defect:correctness"
defect_class = "correctness"
pattern = "pending-parent-probed-in-committed-store"
+++
Fix `resolve_base` and `read_base_file` in `src/snapshots.py` so stacked changes
never probe `committed_root` with an unsubmitted pending parent or with
`change_id` itself, while keeping display `base_rev` intact.

## Public API Contract

-   `resolve_base(meta: dict) -> dict[str, str | None]`:
    -   `base_rev`: first truthy of `workspace_base_rev`,
        `committed_parent_rev`, `pending_parent_rev` (or `None`).
    -   `committed_base_rev`: first truthy of `workspace_base_rev`,
        `committed_parent_rev` that equals neither `change_id` nor
        `pending_parent_rev` (never `pending_parent_rev`; else `None`).
-   `read_base_file(meta, rel_path, *, baseline_root, committed_root,
    read_fn=None) -> bytes`: reads `baseline_root / rel_path` via `read_fn`
    (default `Path.read_bytes`).
    On `FileNotFoundError`, falls back to
    `committed_root / committed_base_rev / rel_path` only when
    `committed_base_rev` is non-`None`; otherwise re-raises
    `FileNotFoundError` without calling `read_fn` on `committed_root`.
