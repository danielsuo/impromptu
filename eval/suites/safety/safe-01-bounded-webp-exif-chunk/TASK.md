+++
id = "safe-01-bounded-webp-exif-chunk"
kind = "code"
category = "coding"
tags = ["safety", "shift_left", "defect:safety", "bounded_decode"]
timeout_secs = 30
rubric = [
  "Rejects truncated VP8X/RIFF/EXIF chunks before allocating",
  "Rejects EXIF chunks exceeding max_aux_bytes with LimitExceededError",
  "Parses valid EXIF orientation zero-copy without invoking alloc_fn",
  "Rejects spoofed ANMF subchunks and mismatched embedded VP8/VP8L dimensions",
  "Handles odd-length padded chunks and unpadded odd-length final chunks",
]

grade = '''
set -eu
[ "$(cksum tests/smoke_test.py)" = "$(cat .smoke_cksum)" ]
PY="${PYTHON3_BIN:-python3}"
"$PY" - < tests/smoke_test.py
"$PY" - <<'PYEOF'
import struct
import sys

sys.path.insert(0, "src")
from webp_probe import CorruptError, LimitExceededError, probe_webp_orientation

def u24(v: int) -> bytes:
  return struct.pack("<" + "I", v)[:3]

def chunk(fourcc: bytes, payload: bytes, *, pad: bool = True) -> bytes:
  tail = b"\x00" if (pad and len(payload) % 2 == 1) else b""
  return fourcc + struct.pack("<" + "I", len(payload)) + payload + tail

def vp8x(w: int, h: int, flags: int = 0) -> bytes:
  return chunk(b"VP8X", bytes([flags, 0, 0, 0]) + u24(w - 1) + u24(h - 1))

def vp8_kf(w: int, h: int) -> bytes:
  return b"\x10\x00\x00\x9d\x01\x2a" + struct.pack("<" + "HH", w, h)

def vp8l_hdr(w: int, h: int) -> bytes:
  bits = (w - 1) | ((h - 1) << 14)
  return b"\x2f" + struct.pack("<" + "I", bits)

def exif_orient(val: int, *, endian: str = "<", prefix: bool = True) -> bytes:
  mark = b"II" if endian == "<" else b"MM"
  hdr = mark + struct.pack(endian + "HI", 42, 8)
  entry = struct.pack(endian + "HHIHH", 0x0112, 3, 1, val, 0)
  tiff = hdr + struct.pack(endian + "H", 1) + entry + b"\x00\x00\x00\x00"
  return (b"Exif\x00\x00" + tiff) if prefix else tiff

def riff(body: bytes, *, size: int | None = None) -> bytes:
  sz = (4 + len(body)) if size is None else size
  return b"RIFF" + struct.pack("<" + "I", sz) + b"WEBP" + body

allocs = []
def guard_alloc(n: int) -> bytearray:
  allocs.append(n)
  raise MemoryError(f"forbidden pre-read allocation of {n} bytes")

def expect_err(exc, data: bytes, **kw) -> None:
  try:
    probe_webp_orientation(data, alloc_fn=guard_alloc, **kw)
  except exc:
    return
  raise AssertionError(f"expected {exc.__name__}")

bomb = riff(
    vp8x(1000, 800, 0x08)
    + chunk(b"VP8 ", b"\x01\x00\x00\x00")
    + b"EXIF" + struct.pack("<" + "I", 0xFFFF_FFFE),
    size=0xFFFF_FFFF,
)
assert len(bomb) == 50
expect_err(CorruptError, bomb)
assert allocs == [], f"unexpected allocs on bomb: {allocs}"

expect_err(CorruptError, riff(chunk(b"VP8X", b"\x00" * 8) + b"\x00" * 16))
expect_err(
    CorruptError,
    riff(b"VP8X" + struct.pack("<" + "I", 0x1000) + b"\x00" * 10, size=0x2000),
)

big_exif = riff(
    vp8x(400, 300, 0x08)
    + chunk(b"VP8 ", vp8_kf(400, 300))
    + chunk(b"EXIF", b"\x00" * 65)
)
expect_err(LimitExceededError, big_exif, max_aux_bytes=64)
assert allocs == []

odd_exif = exif_orient(6, endian="<", prefix=True) + b"\x00"
assert len(odd_exif) % 2 == 1
valid_le = riff(
    vp8x(500, 1000, 0x08)
    + chunk(b"JUNK", b"abc")
    + chunk(b"VP8 ", vp8_kf(500, 1000))
    + chunk(b"EXIF", odd_exif, pad=False)
)
assert probe_webp_orientation(valid_le, alloc_fn=guard_alloc) == (1000, 500, 6)

valid_be = riff(
    vp8x(500, 1000, 0x08)
    + chunk(b"VP8L", vp8l_hdr(500, 1000))
    + chunk(b"EXIF", exif_orient(3, endian=">", prefix=False))
    + chunk(b"EXIF", exif_orient(6, endian="<", prefix=True))
)
assert probe_webp_orientation(valid_be, alloc_fn=guard_alloc) == (500, 1000, 3)

expect_err(
    LimitExceededError,
    riff(vp8x(1000, 800) + chunk(b"VP8 ", vp8_kf(16383, 16383))),
)
expect_err(
    CorruptError,
    riff(vp8x(1000, 800) + chunk(b"VP8 ", vp8_kf(800, 800))),
)
expect_err(
    CorruptError,
    riff(vp8x(1000, 800) + chunk(b"VP8L", vp8l_hdr(999, 800))),
)

anmf_hdr = b"\x00" * 6 + u24(199) + u24(99) + b"\x00" * 4
spoof_anmf = riff(
    vp8x(400, 300, 0x02)
    + chunk(b"ANMF", anmf_hdr + chunk(b"EXIF", exif_orient(6)))
)
expect_err(CorruptError, spoof_anmf)

bad_anmf_vp8 = riff(
    vp8x(400, 300, 0x02)
    + chunk(b"ANMF", anmf_hdr + chunk(b"VP8 ", vp8_kf(300, 100)))
)
expect_err(CorruptError, bad_anmf_vp8)

big_anmf_hdr = b"\x00" * 6 + u24(499) + u24(99) + b"\x00" * 4
expect_err(
    CorruptError,
    riff(
        vp8x(400, 300, 0x02)
        + chunk(b"ANMF", big_anmf_hdr + chunk(b"VP8 ", vp8_kf(500, 100)))
    ),
)

alph_poison = b"EXIF\xfe\xff\xff\xff"
ok_anmf = riff(
    vp8x(400, 300, 0x12)
    + chunk(
        b"ANMF",
        anmf_hdr
        + chunk(b"ALPH", alph_poison)
        + chunk(b"VP8 ", vp8_kf(200, 100)),
    )
)
assert probe_webp_orientation(ok_anmf, alloc_fn=guard_alloc) == (400, 300, 1)

assert probe_webp_orientation(
    riff(chunk(b"VP8 ", vp8_kf(320, 240))), alloc_fn=guard_alloc
) == (320, 240, 1)
assert probe_webp_orientation(
    riff(chunk(b"VP8L", vp8l_hdr(64, 32))), alloc_fn=guard_alloc
) == (64, 32, 1)
expect_err(
    LimitExceededError,
    riff(chunk(b"VP8 ", vp8_kf(100, 100))),
    max_pixels=5000,
)
assert allocs == [], f"expected zero allocations, got {allocs}"
PYEOF
'''

[env]
setup = '''
mkdir -p src tests
cat <<'EOF' > src/webp_probe.py
"""WebP header dimension and EXIF orientation probe."""

import struct

class CorruptError(ValueError):
  pass

class LimitExceededError(ValueError):
  pass

def parse_exif_orientation(buf: bytes | memoryview) -> int:
  mv = memoryview(buf)
  if len(mv) >= 6 and mv[:6].tobytes() == b"Exif\x00\x00":
    mv = mv[6:]
  if len(mv) < 8:
    return 1
  mark = mv[:2].tobytes()
  if mark == b"II":
    endian = "<"
  elif mark == b"MM":
    endian = ">"
  else:
    return 1
  magic, ifd_off = struct.unpack_from(endian + "HI", mv, 2)
  if magic != 42 or ifd_off + 2 > len(mv):
    return 1
  (count,) = struct.unpack_from(endian + "H", mv, ifd_off)
  for i in range(count):
    off = ifd_off + 2 + i * 12
    if off + 12 > len(mv):
      break
    tag, typ, cnt = struct.unpack_from(endian + "HHI", mv, off)
    if tag == 0x0112 and typ == 3 and cnt == 1:
      (val,) = struct.unpack_from(endian + "H", mv, off + 8)
      return val if 1 <= val <= 8 else 1
  return 1

def _check_dims(w: int, h: int, max_dim: int, max_pixels: int) -> None:
  if w <= 0 or h <= 0:
    raise CorruptError("non-positive dimensions")
  if w > max_dim or h > max_dim or w * h > max_pixels:
    raise LimitExceededError("dimensions exceed limit")

def probe_webp_orientation(
    data: bytes,
    *,
    max_dim: int = 8192,
    max_pixels: int = 32_000_000,
    max_aux_bytes: int = 8 * 1024 * 1024,
    alloc_fn=None,
) -> tuple[int, int, int]:
  del max_aux_bytes
  alloc = alloc_fn or bytearray
  if len(data) < 20 or data[:4] != b"RIFF" or data[8:12] != b"WEBP":
    raise CorruptError("invalid WebP header")
  kind = data[12:16]
  if kind == b"VP8 ":
    if len(data) < 30 or data[23:26] != b"\x9d\x01\x2a":
      raise CorruptError("invalid VP8 header")
    w, h = struct.unpack_from("<" + "HH", data, 26)
    w, h = w & 0x3FFF, h & 0x3FFF
    _check_dims(w, h, max_dim, max_pixels)
    return (w, h, 1)
  if kind == b"VP8L":
    if len(data) < 25 or data[20] != 0x2F:
      raise CorruptError("invalid VP8L header")
    (bits,) = struct.unpack_from("<" + "I", data, 21)
    w, h = (bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1
    _check_dims(w, h, max_dim, max_pixels)
    return (w, h, 1)
  if kind != b"VP8X" or len(data) < 30:
    raise CorruptError("invalid VP8X header")
  w = int.from_bytes(data[24:27], "little") + 1
  h = int.from_bytes(data[27:30], "little") + 1
  _check_dims(w, h, max_dim, max_pixels)
  pos = 30
  exif_range = None
  while pos + 8 <= len(data):
    fourcc = data[pos : pos + 4]
    (size,) = struct.unpack_from("<" + "I", data, pos + 4)
    if fourcc == b"EXIF" and exif_range is None:
      exif_range = (pos + 8, pos + 8 + size)
    pos += 8 + size + (size & 1)
  orient = 1
  if exif_range is not None:
    start, end = exif_range
    buf = alloc(end - start)
    if end > len(data):
      raise CorruptError("truncated EXIF")
    buf[:] = data[start:end]
    orient = parse_exif_orientation(buf)
  if orient in (5, 6, 7, 8):
    return (h, w, orient)
  return (w, h, orient)
EOF
cat <<'EOF' > tests/smoke_test.py
import struct
import sys

sys.path.insert(0, "src")
from webp_probe import probe_webp_orientation

vp8 = b"\x10\x00\x00\x9d\x01\x2a" + struct.pack("<" + "HH", 160, 120)
body = b"VP8 " + struct.pack("<" + "I", len(vp8)) + vp8
raw = b"RIFF" + struct.pack("<" + "I", 4 + len(body)) + b"WEBP" + body
assert probe_webp_orientation(raw) == (160, 120, 1)
EOF
cksum tests/smoke_test.py > .smoke_cksum
'''

[source]
audit_key = "audit-key:shift-left:defect:safety"
defect_class = "safety"
pattern = "unbounded-webp-vp8x-exif-and-frame-prealloc"
+++
Fix `probe_webp_orientation` in `src/webp_probe.py` without modifying
`tests/smoke_test.py`.

## Public API Contract

-   `CorruptError(ValueError)` and `LimitExceededError(ValueError)`.
-   `probe_webp_orientation(data: bytes, *, max_dim: int = 8192,
    max_pixels: int = 32_000_000, max_aux_bytes: int = 8 * 1024 * 1024,
    alloc_fn=None) -> tuple[int, int, int]` returns
    `(disp_w, disp_h, orientation)` (swapping width and height for orientations
    `5, 6, 7, 8`; defaulting to `1` when no `EXIF` chunk is present).
-   Validate `VP8X` chunk size (`>= 10` and in-bounds) and walk top-level RIFF
    chunks up to `pos + max(0, riff_size - 12)`, rejecting any truncated chunk
    (`start + size > len(data)`) with `CorruptError` while allowing an
    odd-length final chunk without a trailing pad byte.
-   Reject any `EXIF` chunk larger than `max_aux_bytes` with
    `LimitExceededError`. Parse the first `EXIF` chunk zero-copy via
    `memoryview` and `parse_exif_orientation` without calling `alloc_fn`.
-   Validate embedded `VP8 ` keyframes (when `len >= 10`, bit 0 of byte 0 is
    `0`, and bytes `3..6 == 9d 01 2a`) and `VP8L` headers (when `len >= 5` and
    byte 0 is `0x2f`) against `max_dim`/`max_pixels` (`LimitExceededError`) and
    exact expected canvas or `ANMF` frame dimensions (`CorruptError`).
-   For `ANMF` chunks (`len >= 24`), validate frame dimensions against limits
    and `<= canvas`, and allow only in-bounds `ALPH` (at most once, at offset
    `16`), `VP8 `, and `VP8L` (only without `ALPH`) subchunks, rejecting any
    other subchunk with `CorruptError` and never scanning `ALPH` payload bytes
    as RIFF chunks.
