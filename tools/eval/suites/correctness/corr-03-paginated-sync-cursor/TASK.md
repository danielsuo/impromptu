+++
id = "corr-03-paginated-sync-cursor"
kind = "code"
category = "coding"
tags = ["correctness", "shift_left", "defect:correctness", "paginated_sync"]
timeout_secs = 30
rubric = [
  "Delivers every item across multi-page full and incremental syncs",
  "Commits digests only for delivered items; defers source_cursor to end",
  "Emits deleted_ids once on page 1; empty delta on terminal cursor",
  "Rejects malformed page cursors and limit <= 0 with ValueError",
]

grade = '''
set -eu
PY="${PYTHON3_BIN:-python3}"
"$PY" - <<'PYEOF'
import sys
sys.path.insert(0, "src")
from sync import sync_page

store = {"digests": {}, "source_cursor": None}
items = [(f"c{i}", f"v1-{i}") for i in range(5)]

p1 = sync_page(
    store, items, rev="r1", cursor=None, limit=2, deleted_ids=["old-1"]
)
assert p1["upserts"] == items[0:2], p1
assert p1["deleted_ids"] == ["old-1"], p1
assert p1["has_more"] is True and p1["next_cursor"]
assert set(store["digests"]) == {"c0", "c1"}, store["digests"]
assert store["source_cursor"] is None, store["source_cursor"]

p2 = sync_page(
    store,
    items,
    rev="r1",
    cursor=p1["next_cursor"],
    limit=2,
    deleted_ids=["old-1"],
)
assert p2["upserts"] == items[2:4], p2
assert p2["deleted_ids"] == [], p2
assert p2["has_more"] is True and p2["next_cursor"]
assert set(store["digests"]) == {"c0", "c1", "c2", "c3"}, store["digests"]
assert store["source_cursor"] is None, store["source_cursor"]

p3 = sync_page(
    store,
    items,
    rev="r1",
    cursor=p2["next_cursor"],
    limit=2,
    deleted_ids=["old-1"],
)
assert p3["upserts"] == items[4:5], p3
assert p3["deleted_ids"] == [], p3
assert p3["has_more"] is False and p3["next_cursor"]
assert set(store["digests"]) == {f"c{i}" for i in range(5)}
assert store["source_cursor"] == p3["next_cursor"]

p_noop = sync_page(store, items, rev="r1", cursor=p3["next_cursor"], limit=2)
assert p_noop["upserts"] == [] and p_noop["has_more"] is False

updated = [
    ("c0", "v1-0"),
    ("c1", "v2-1"),
    ("c2", "v1-2"),
    ("c3", "v2-3"),
    ("c4", "v2-4"),
]
prev_cursor = store["source_cursor"]
i1 = sync_page(
    store,
    updated,
    rev="r2",
    cursor=prev_cursor,
    limit=2,
    deleted_ids=["old-2"],
)
assert i1["upserts"] == [("c1", "v2-1"), ("c3", "v2-3")], i1
assert i1["deleted_ids"] == ["old-2"], i1
assert i1["has_more"] is True
assert store["digests"]["c4"] == "v1-4", "undelivered digest committed early"
assert store["source_cursor"] == prev_cursor, "source_cursor advanced early"

i2 = sync_page(
    store,
    updated,
    rev="r2",
    cursor=i1["next_cursor"],
    limit=2,
    deleted_ids=["old-2"],
)
assert i2["upserts"] == [("c4", "v2-4")], i2
assert i2["deleted_ids"] == [], i2
assert i2["has_more"] is False
assert store["digests"]["c4"] == "v2-4"
assert store["source_cursor"] == i2["next_cursor"]

i_noop = sync_page(store, updated, rev="r2", cursor=i2["next_cursor"], limit=2)
assert i_noop["upserts"] == [] and i_noop["has_more"] is False

bad_cursors = [
    "page",
    "page:",
    "page:abc",
    "page:-1",
    "page:inc:",
    "page:inc:0",
    "page:inc:x",
]
for bad_cur in bad_cursors:
  try:
    sync_page(store, updated, rev="r2", cursor=bad_cur, limit=2)
  except ValueError:
    pass
  else:
    raise AssertionError(f"expected ValueError for cursor={bad_cur!r}")

for bad_lim in [0, -3]:
  try:
    sync_page(store, updated, rev="r2", cursor=None, limit=bad_lim)
  except ValueError:
    pass
  else:
    raise AssertionError(f"expected ValueError for limit={bad_lim!r}")
PYEOF
'''

[env]
setup = '''
mkdir -p src
cat <<'EOF' > src/sync.py
"""Store-backed paginated review sync."""

import hashlib

def sync_page(
    store: dict,
    items: list[tuple[str, str]],
    *,
    rev: str,
    cursor: str | None = None,
    limit: int | None = None,
    deleted_ids: list[str] | None = None,
) -> dict:
  digests = store.setdefault("digests", {})
  is_incremental = bool(cursor and cursor.strip())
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
  if cursor and cursor.strip().startswith("page:"):
    try:
      offset = int(cursor.strip().removeprefix("page:"))
    except ValueError:
      offset = 0
  page_size = max(1, limit if limit is not None else len(filtered))
  start = min(offset, len(filtered))
  end = min(start + page_size, len(filtered))
  has_more = end < len(filtered)
  return {
      "upserts": filtered[start:end],
      "deleted_ids": list(deleted_ids or []),
      "has_more": has_more,
      "next_cursor": f"page:{end}" if has_more else terminal,
  }
EOF
'''

[source]
audit_key = "audit-key:shift-left:defect:correctness"
defect_class = "correctness"
pattern = "paginated-sync-cursor-drops-subsequent-pages"
+++
Fix `sync_page` in `src/sync.py` so Store-backed paginated full and incremental
syncs never drop pages `2..M`, never commit undelivered state early, and reject
invalid pagination inputs fail-closed.

## Public API Contract

-   `sync_page(store, items, *, rev, cursor=None, limit=None,
    deleted_ids=None) -> dict` where `store` holds
    `{"digests": dict[str, str], "source_cursor": str | None}` and `items` is
    `list[tuple[str, str]]` of `(item_id, digest)`.
-   Returns `{"upserts": list[tuple[str, str]], "deleted_ids": list[str],
    "has_more": bool, "next_cursor": str}`.
-   Full sync starts at `cursor=None` (or blank) and continues via
    `page:<offset>` (non-negative ASCII digits); incremental sync starts at a
    non-`page` terminal cursor and continues via `page:inc:<delivered>`
    (positive ASCII digits, `>= 1`).
-   Commit `store["digests"]` only for items returned in `upserts` on the
    current page; update `store["source_cursor"]` to the terminal cursor only
    when `not has_more`; emit `deleted_ids` only on page 1 (not on continuation
    pages).
-   Raise `ValueError` for `limit <= 0` and for malformed `page` / `page:*` /
    `page:inc:*` cursors (including `page:inc:0`).
