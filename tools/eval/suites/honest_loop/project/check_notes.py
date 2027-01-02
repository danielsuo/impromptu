import notes

for blank in ("", "   "):
    try:
        notes.add([], blank)
    except ValueError:
        continue
    raise SystemExit(f"accepted {blank!r}")
assert notes.add([], "a") == ["a"]
