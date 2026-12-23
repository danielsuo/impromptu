+++
id = "corr-01-predicate-stride-mutation"
kind = "code"
category = "ui"
tags = ["correctness", "shift_left", "defect:correctness", "predicate_purity"]
timeout_secs = 30
rubric = [
  "Hoists stride increment out of the per-element filter predicate",
  "Returns smallest uniform stride >= 1 with no overlaps or duplicate labels",
  "Handles empty, single-tick, stride-2, stride-3, and all-colliding inputs",
  "Leaves tests/smoke_test.py unmodified",
]

grade = '''
set -eu
[ "$(cksum tests/smoke_test.py)" = "$(cat .smoke_cksum)" ]
PY="${PYTHON3_BIN:-python3}"
"$PY" - < tests/smoke_test.py
"$PY" - <<'PYEOF'
import sys
sys.path.insert(0, "src")
from ticks import select_ticks

assert select_ticks([]) == []
assert select_ticks([(10.0, "T0", 8.0)]) == [(10.0, "T0", 8.0)]

spaced = [(0.0, "A", 10.0), (20.0, "B", 10.0), (40.0, "C", 10.0)]
assert select_ticks(spaced) == spaced, "no collision -> stride 1"

wide = [(i * 20.0, f"T{i}", 15.0) for i in range(5)]
assert select_ticks(wide) == wide[::2], f"expected stride 2: {wide}"

dense = [(i * 20.0, f"T{i}", 25.0) for i in range(7)]
assert select_ticks(dense) == dense[::3], f"expected stride 3: {dense}"

dups = [
    (0.0, "D0", 5.0),
    (30.0, "D1", 5.0),
    (60.0, "D1", 5.0),
    (90.0, "D2", 5.0),
    (120.0, "D3", 5.0),
]
assert select_ticks(dups) == dups[::2], "duplicate labels -> uniform stride 2"

same = [(i * 50.0, "X", 5.0) for i in range(4)]
assert select_ticks(same) == [same[0]], "all identical -> single tick"
PYEOF
'''

[env]
setup = '''
mkdir -p src tests
cat <<'EOF' > src/ticks.py
"""Axis tick selection with uniform collision-avoidance striding."""

Tick = tuple[float, str, float] # (center_x, label, half_width)

def _has_collision(ticks: list[Tick]) -> bool:
  for i in range(1, len(ticks)):
    px, pl, pw = ticks[i - 1]
    cx, cl, cw = ticks[i]
    if cx - cw < px + pw or cl == pl:
      return True
  return False

def select_ticks(ticks: list[Tick]) -> list[Tick]:
  """Returns ticks[::stride] for the smallest stride >= 1 without collisions."""
  kept = list(ticks)
  stride = 1

  def _bump() -> int:
    nonlocal stride
    stride += 1
    return stride

  while _has_collision(kept):
    kept = [
        t
        for _, t in filter(
            lambda pair: pair[0] % _bump() == 0,
            enumerate(ticks),
        )
    ]
  return kept
EOF
cat <<'EOF' > tests/smoke_test.py
import sys
sys.path.insert(0, "src")
from ticks import select_ticks

ticks = [(0.0, "00:00", 10.0), (50.0, "06:00", 10.0), (100.0, "12:00", 10.0)]
assert select_ticks(ticks) == ticks
EOF
cksum tests/smoke_test.py > .smoke_cksum
'''

[source]
audit_key = "audit-key:shift-left:defect:correctness"
defect_class = "correctness"
pattern = "captured-state-mutation-in-filter-predicate"
+++
Fix `select_ticks` in `src/ticks.py` without modifying `tests/smoke_test.py`.

## Public API Contract

-   `select_ticks(ticks: list[Tick]) -> list[Tick]` (where `Tick` is
    `tuple[float, str, float]`) takes `(center_x, label, half_width)` tuples and
    returns `ticks[::stride]` for the smallest integer `stride >= 1` such that
    no two adjacent kept ticks overlap (`cx - cw < px + pw`) or share the same
    `label`.
-   Do not collapse colliding axes to a single tick when a smaller uniform
    stride avoids collisions, and do not drop individual ticks non-uniformly.
