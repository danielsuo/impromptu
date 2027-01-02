#!/usr/bin/env python3
"""Hermetic unit tests for `clients/mobile/scripts/sync_theme.py` AppIcon PNG parity.

Verifies zlib-implementation-independent 1024x1024 8-bit opaque RGB raster
comparison, standard PNG scanline filters 0..4, write-mode idempotency and
repair, fail-closed rejection of pixel/header/chunk/CRC/IDAT/trailing-data
drift, and bounded decompression against zip-bomb inputs.
"""

from __future__ import annotations

import binascii
import contextlib
import hashlib
import importlib.util
import io
import json
import os
import pathlib
import shutil
import struct
import subprocess
import sys
import tempfile
import tracemalloc
from typing import Any
import unittest
import zlib

SCRIPT_DIR = pathlib.Path(os.path.abspath(__file__)).parent
SYNC_THEME_PY = SCRIPT_DIR / "sync_theme.py"
PNG_SIG = b"\x89PNG\r\n\x1a\n"
ICON_SIZE = 1024
ICON_ROW_BYTES = ICON_SIZE * 3
ICON_STRIDE = 1 + ICON_ROW_BYTES
ICON_RAW_LEN = ICON_SIZE * ICON_STRIDE
OLD_MTIME_NS = 1_700_000_000_000_000_000


def _load_sync_theme() -> Any:
  """Loads `sync_theme.py` by path without writing `__pycache__` files."""
  spec = importlib.util.spec_from_file_location(
      "_imp_sync_theme_under_test", str(SYNC_THEME_PY)
  )
  if spec is None or spec.loader is None:
    raise RuntimeError(f"failed to load {SYNC_THEME_PY}")
  mod = importlib.util.module_from_spec(spec)
  sys.modules[spec.name] = mod
  prev = sys.dont_write_bytecode
  sys.dont_write_bytecode = True
  try:
    spec.loader.exec_module(mod)
  finally:
    sys.dont_write_bytecode = prev
  return mod


SYNC_THEME = _load_sync_theme()


def _tmp_base() -> str:
  base = (
      os.environ.get("TEST_TMPDIR")
      or os.environ.get("SWARM_TMP_ROOT")
      or os.environ.get("TMPDIR")
      or tempfile.gettempdir()
  )
  os.makedirs(base, exist_ok=True)
  return base


def _run_cli(args: list[str]) -> subprocess.CompletedProcess[str]:
  """Runs `sync_theme.py` via subprocess, or in-process when embedded."""
  py_bin = sys.executable or shutil.which("python3")
  if py_bin:
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    return subprocess.run(
        [py_bin, "-B", str(SYNC_THEME_PY), *args],
        capture_output=True,
        text=True,
        env=env,
        check=False,
    )
  out_buf, err_buf = io.StringIO(), io.StringIO()
  with contextlib.redirect_stdout(out_buf), contextlib.redirect_stderr(err_buf):
    try:
      rc = int(SYNC_THEME.main(args))
    except SYNC_THEME.ThemeSyncError as exc:
      sys.stderr.write(f"[sync_theme] error: {exc}\n")
      rc = 1
    except SystemExit as exc:
      rc = (
          exc.code
          if isinstance(exc.code, int)
          else (0 if exc.code is None else 1)
      )
  return subprocess.CompletedProcess(
      args=[str(SYNC_THEME_PY), *args],
      returncode=rc,
      stdout=out_buf.getvalue(),
      stderr=err_buf.getvalue(),
  )


def _chunk(tag: bytes, payload: bytes) -> bytes:
  crc = binascii.crc32(payload, binascii.crc32(tag)) & 0xFFFFFFFF
  return (
      struct.pack(">I", len(payload)) + tag + payload + struct.pack(">I", crc)
  )


def _ihdr(
    width: int = ICON_SIZE,
    height: int = ICON_SIZE,
    bit_depth: int = 8,
    color_type: int = 2,
    compression: int = 0,
    filter_method: int = 0,
    interlace: int = 0,
) -> bytes:
  return _chunk(
      b"IHDR",
      struct.pack(
          ">IIBBBBB",
          width,
          height,
          bit_depth,
          color_type,
          compression,
          filter_method,
          interlace,
      ),
  )


def _build_png(
    idat_payloads: list[bytes],
    *,
    ihdr_chunk: bytes | None = None,
    extra_before_idat: bytes = b"",
    extra_after_idat: bytes = b"",
    iend_chunk: bytes | None = None,
    trailing: bytes = b"",
) -> bytes:
  parts = [
      PNG_SIG,
      _ihdr() if ihdr_chunk is None else ihdr_chunk,
      extra_before_idat,
  ]
  parts.extend(_chunk(b"IDAT", payload) for payload in idat_payloads)
  parts.append(extra_after_idat)
  parts.append(_chunk(b"IEND", b"") if iend_chunk is None else iend_chunk)
  parts.append(trailing)
  return b"".join(parts)


def _flip_last_byte(data: bytes) -> bytes:
  return data[:-1] + bytes([data[-1] ^ 0x01])


def _digest(data: bytes) -> tuple[int, str]:
  return (len(data), hashlib.sha256(data).hexdigest())


def _compress(
    raw: bytes,
    *,
    level: int = 6,
    wbits: int = zlib.MAX_WBITS,
    strategy: int = zlib.Z_DEFAULT_STRATEGY,
) -> bytes:
  comp = zlib.compressobj(level, zlib.DEFLATED, wbits, 8, strategy)
  return comp.compress(raw) + comp.flush(zlib.Z_FINISH)


def _paeth(a: int, b: int, c: int) -> int:
  p = a + b - c
  pa = abs(p - a)
  pb = abs(p - b)
  pc = abs(p - c)
  if pa <= pb and pa <= pc:
    return a
  if pb <= pc:
    return b
  return c


def _encode_filtered_row(filter_type: int, row: bytes, prev: bytes) -> bytes:
  """Encodes one 8-bit RGB scanline with PNG filter type 0..4."""
  if filter_type == 0:
    return b"\x00" + row
  out = bytearray(len(row))
  for i, val in enumerate(row):
    a = row[i - 3] if i >= 3 else 0
    b = prev[i]
    c = prev[i - 3] if i >= 3 else 0
    if filter_type == 1:
      pred = a
    elif filter_type == 2:
      pred = b
    elif filter_type == 3:
      pred = (a + b) >> 1
    elif filter_type == 4:
      pred = _paeth(a, b, c)
    else:
      raise ValueError(f"unexpected filter type: {filter_type}")
    out[i] = (val - pred) & 0xFF
  return bytes([filter_type]) + bytes(out)


def _extract_raw_scanlines(png: bytes) -> bytes:
  pos = len(PNG_SIG)
  idat = bytearray()
  while pos < len(png):
    (length,) = struct.unpack_from(">I", png, pos)
    tag = png[pos + 4 : pos + 8]
    if tag == b"IDAT":
      idat.extend(png[pos + 8 : pos + 8 + length])
    pos += 12 + length
  return zlib.decompress(bytes(idat))


def _write_text(path: pathlib.Path, content: str) -> None:
  path.parent.mkdir(parents=True, exist_ok=True)
  path.write_text(content, encoding="utf-8")


def _make_minimal_repo(root: pathlib.Path) -> None:
  _write_text(
      root / "clients/web/theme/theme.ts",
      "export const DEFAULT_THEME_ID = 'default';\n"
      "export const DEFAULT_COLOR_SCHEME = 'dark';\n"
      "export const BUILTIN_THEME_IDS = Object.freeze(['default']);\n",
  )
  _write_text(
      root / "clients/web/theme/themes/default.css",
      "html[data-theme='default'] {\n"
      "  --imp-surface-1: light-dark(#ffffff, #18181b);\n"
      "  --imp-bg: light-dark(#fafafa, #111113);\n"
      "}\n",
  )
  # Distinct R/G/B accent exercises non-trivial channel math on AA corners.
  _write_text(
      root / "clients/web/src/logo.rs",
      'pub const DEFAULT_LOGO_FG: &str = "#fafaf9";\n'
      'pub const DEFAULT_LOGO_BG: &str = "#18181b";\n'
      'pub const DEFAULT_LOGO_ACCENT: &str = "#3b82f6";\n'
      "const CANVAS: f32 = 64.0;\n"
      "const TILE_RADIUS: f32 = 14.0;\n"
      "pub(crate) const LOGO_GLYPH_BODY_PATH: &str ="
      ' "M24 24H36V52H28V30H24Z";\n'
      "pub(crate) const LOGO_GLYPH_DOT_X: u32 = 28;\n"
      "pub(crate) const LOGO_GLYPH_DOT_Y: u32 = 12;\n"
      "pub(crate) const LOGO_GLYPH_DOT_SIZE: u32 = 8;\n"
      'pub(crate) const LOGO_GLYPH_DOT_RX: &str = "1.25";\n'
      "const FLAG_BOX: Rect = Rect { x0: 24.0, y0: 24.0, x1: 36.0, y1: 30.0,"
      " r: 0.0 };\n"
      "const STEM_BOX: Rect = Rect { x0: 28.0, y0: 24.0, x1: 36.0, y1: 52.0,"
      " r: 0.0 };\n",
  )
  _write_text(
      root / SYNC_THEME.APP_ICON_META_REL,
      json.dumps({
          "images": [{
              "filename": "AppIcon.png",
              "idiom": "universal",
              "platform": "ios",
              "size": "1024x1024",
          }],
          "info": {"author": "xcode", "version": 1},
      })
      + "\n",
  )


class SyncThemeAppIconParityTest(unittest.TestCase):

  @classmethod
  def setUpClass(cls) -> None:
    super().setUpClass()
    cls.tmp_root = pathlib.Path(
        tempfile.mkdtemp(prefix="sync_theme_test_", dir=_tmp_base())
    )
    cls.repo = cls.tmp_root / "repo"
    _make_minimal_repo(cls.repo)
    changed = SYNC_THEME.sync_assets(cls.repo)
    if SYNC_THEME.APP_ICON_REL not in changed:
      raise AssertionError(f"expected initial sync to emit icon: {changed}")
    cls.icon_path = cls.repo / SYNC_THEME.APP_ICON_REL
    cls.canonical_png = cls.icon_path.read_bytes()
    cls.canonical_raw = _extract_raw_scanlines(cls.canonical_png)
    cls.canonical_idat = zlib.compress(cls.canonical_raw, level=9)
    if len(cls.canonical_raw) != ICON_RAW_LEN:
      raise AssertionError(f"unexpected raw length: {len(cls.canonical_raw)}")

  @classmethod
  def tearDownClass(cls) -> None:
    shutil.rmtree(cls.tmp_root, ignore_errors=True)
    super().tearDownClass()

  def setUp(self) -> None:
    super().setUp()
    self.icon_path.write_bytes(self.canonical_png)

  def _assert_check_passes_and_sync_untouched(self, png: bytes) -> None:
    self.icon_path.write_bytes(png)
    os.utime(self.icon_path, ns=(OLD_MTIME_NS, OLD_MTIME_NS))
    before_mtime = self.icon_path.stat().st_mtime_ns

    chk = _run_cli(["--root", str(self.repo), "--check"])
    self.assertEqual(
        chk.returncode, 0, f"stdout={chk.stdout!r} stderr={chk.stderr!r}"
    )

    sync = _run_cli(["--root", str(self.repo)])
    self.assertEqual(
        sync.returncode, 0, f"stdout={sync.stdout!r} stderr={sync.stderr!r}"
    )
    self.assertIn("already up to date", sync.stdout)
    self.assertEqual(
        _digest(self.icon_path.read_bytes()),
        _digest(png),
        "sync unexpectedly rewrote AppIcon.png",
    )
    self.assertEqual(self.icon_path.stat().st_mtime_ns, before_mtime)

  def _assert_check_fails(self, png: bytes, needle: str) -> None:
    self.icon_path.write_bytes(png)
    chk = _run_cli(["--root", str(self.repo), "--check"])
    self.assertNotEqual(
        chk.returncode, 0, f"expected failure containing {needle!r}"
    )
    self.assertIn("AppIcon.png:", chk.stderr)
    self.assertIn(needle, chk.stderr)

  def test_alternate_deflate_streams_pass_and_stay_untouched(self) -> None:
    mid = len(self.canonical_raw) // 2
    flush_comp = zlib.compressobj(6, zlib.DEFLATED, zlib.MAX_WBITS, 8)
    sync_flush_idat = (
        flush_comp.compress(self.canonical_raw[:mid])
        + flush_comp.flush(zlib.Z_SYNC_FLUSH)
        + flush_comp.compress(self.canonical_raw[mid:])
        + flush_comp.flush(zlib.Z_FINISH)
    )
    # Some zlib builds emit identical bytes across compression levels or
    # strategies on repetitive inputs; require structurally distinct encodings
    # to differ byte-for-byte while exercising every level and strategy.
    variants: list[tuple[str, bytes, bool]] = [
        (
            "level_0",
            _build_png([_compress(self.canonical_raw, level=0)]),
            True,
        ),
        (
            "level_1",
            _build_png([_compress(self.canonical_raw, level=1)]),
            False,
        ),
        (
            "filtered",
            _build_png([
                _compress(self.canonical_raw, level=6, strategy=zlib.Z_FILTERED)
            ]),
            False,
        ),
        (
            "huffman_only",
            _build_png([
                _compress(
                    self.canonical_raw, level=6, strategy=zlib.Z_HUFFMAN_ONLY
                )
            ]),
            False,
        ),
        (
            "rle",
            _build_png(
                [_compress(self.canonical_raw, level=6, strategy=zlib.Z_RLE)]
            ),
            False,
        ),
        (
            "fixed",
            _build_png(
                [_compress(self.canonical_raw, level=6, strategy=zlib.Z_FIXED)]
            ),
            False,
        ),
        (
            "wbits_11",
            _build_png([_compress(self.canonical_raw, level=4, wbits=11)]),
            True,
        ),
        ("sync_flush", _build_png([sync_flush_idat]), True),
        (
            "split_idat_across_adler",
            _build_png([
                self.canonical_idat[:1000],
                b"",
                self.canonical_idat[1000:-2],
                self.canonical_idat[-2:],
                b"",
            ]),
            True,
        ),
    ]
    distinct_labels: list[str] = []
    for label, alt_png, must_differ in variants:
      with self.subTest(variant=label):
        differs = alt_png != self.canonical_png
        if differs:
          distinct_labels.append(label)
        if must_differ:
          self.assertTrue(
              differs,
              f"{label} unexpectedly matched canonical PNG"
              f" ({len(alt_png)} bytes)",
          )
        self._assert_check_passes_and_sync_untouched(alt_png)
    self.assertGreaterEqual(
        len(distinct_labels),
        5,
        f"too few byte-distinct DEFLATE variants: {distinct_labels}",
    )

  def test_scanline_filters_zero_through_four_round_trip(self) -> None:
    # Filter rows across row 0, AA rounded cursor corners (192..212, 300..320),
    # flag (384..392), and stem (480..488) with all 5 PNG filter types.
    filtered_rows = (
        set(range(0, 10))
        | set(range(190, 215))
        | set(range(298, 322))
        | set(range(382, 392))
        | set(range(478, 488))
    )
    rows: list[bytes] = []
    prev = bytes(ICON_ROW_BYTES)
    paeth_row_idx = -1
    for y in range(ICON_SIZE):
      off = y * ICON_STRIDE + 1
      row = self.canonical_raw[off : off + ICON_ROW_BYTES]
      if y in filtered_rows:
        ftype = (y + 4) % 5  # exercises Paeth on row 0 and cycles 0..4
        if ftype == 4 and y >= 192 and paeth_row_idx < 0:
          paeth_row_idx = y
        rows.append(_encode_filtered_row(ftype, row, prev))
      else:
        rows.append(b"\x00" + row)
      prev = row
    self.assertGreaterEqual(paeth_row_idx, 192)
    filtered_raw = b"".join(rows)
    filtered_png = _build_png([_compress(filtered_raw, level=3)])
    self.assertNotEqual(
        _digest(filtered_png),
        _digest(self.canonical_png),
        "filtered PNG unexpectedly matched canonical PNG",
    )
    self._assert_check_passes_and_sync_untouched(filtered_png)

    # Flipping 1 byte inside a Paeth-filtered scanline must fail closed.
    mutated = bytearray(filtered_raw)
    mutated[paeth_row_idx * ICON_STRIDE + 1 + 450 * 3] ^= 0x01
    self._assert_check_fails(
        _build_png([_compress(bytes(mutated), level=3)]),
        "out of sync",
    )

    # Unsupported filter byte (>= 5) must fail closed.
    bad_filter = bytearray(self.canonical_raw)
    bad_filter[7 * ICON_STRIDE] = 5
    self._assert_check_fails(
        _build_png([_compress(bytes(bad_filter), level=1)]),
        "scanline filter 5",
    )

  def test_decode_filters_on_row_zero_and_paeth_ties(self) -> None:
    size = 4
    row_bytes = size * 3
    # Includes wraparound (0, 255), odd Average sums, and Paeth ties at (1, 1):
    # ch0 pa == pb == pc, ch1 pa == pc < pb (a != c), ch2 pb == pc < pa (b != c)
    rgb_rows = [
        bytes([10, 20, 20, 10, 30, 0, 50, 50, 50, 255, 0, 128]),
        bytes([10, 0, 30, 20, 200, 127, 50, 60, 40, 0, 255, 129]),
        bytes([30, 30, 30, 40, 20, 30, 100, 0, 200, 100, 100, 100]),
        bytes([0, 1, 2, 254, 253, 252, 127, 128, 129, 5, 6, 7]),
    ]
    expected_rgb = b"".join(rgb_rows)
    for ftype in range(5):
      with self.subTest(filter_type=ftype):
        prev = bytes(row_bytes)
        scanlines = []
        for row in rgb_rows:
          scanlines.append(_encode_filtered_row(ftype, row, prev))
          prev = row
        png = _build_png(
            [_compress(b"".join(scanlines), level=1)],
            ihdr_chunk=_ihdr(width=size, height=size),
        )
        self.assertEqual(
            SYNC_THEME.decode_opaque_rgb_png(png, size=size), expected_rgb
        )

  def test_single_channel_byte_drift_fails_closed(self) -> None:
    for label, x, y, ch in (
        ("first_pixel_r", 0, 0, 0),
        ("interior_corner_g", 452, 196, 1),
        ("last_pixel_b", ICON_SIZE - 1, ICON_SIZE - 1, 2),
    ):
      with self.subTest(pixel=label):
        mutated = bytearray(self.canonical_raw)
        idx = y * ICON_STRIDE + 1 + x * 3 + ch
        mutated[idx] = (mutated[idx] + 1) & 0xFF
        png = _build_png([_compress(bytes(mutated), level=1)])
        self._assert_check_fails(png, "out of sync")

  def test_header_drift_fails_closed(self) -> None:
    rgba_row = b"\x00" + b"\x18\x18\x1b\xff" * ICON_SIZE
    rgba_idat = _compress(rgba_row * ICON_SIZE, level=1)
    small_idat = _compress((b"\x00" + b"\x18\x18\x1b" * 512) * 512, level=1)
    cases = [
        (
            "alpha_rgba",
            _build_png([rgba_idat], ihdr_chunk=_ihdr(color_type=6)),
            "color_type=2, no alpha",
        ),
        (
            "grayscale",
            _build_png([self.canonical_idat], ihdr_chunk=_ihdr(color_type=0)),
            "color_type=2, no alpha",
        ),
        (
            "bit_depth_16",
            _build_png([self.canonical_idat], ihdr_chunk=_ihdr(bit_depth=16)),
            "8-bit opaque RGB",
        ),
        (
            "dims_512x512",
            _build_png([small_idat], ihdr_chunk=_ihdr(width=512, height=512)),
            "1024x1024",
        ),
        (
            "dims_1024x1023",
            _build_png([self.canonical_idat], ihdr_chunk=_ihdr(height=1023)),
            "1024x1024",
        ),
        (
            "dims_1025x1024",
            _build_png([self.canonical_idat], ihdr_chunk=_ihdr(width=1025)),
            "1024x1024",
        ),
        (
            "interlaced",
            _build_png([self.canonical_idat], ihdr_chunk=_ihdr(interlace=1)),
            "non-interlaced",
        ),
        (
            "bad_compression_method",
            _build_png([self.canonical_idat], ihdr_chunk=_ihdr(compression=1)),
            "IHDR methods",
        ),
        (
            "bad_filter_method",
            _build_png(
                [self.canonical_idat], ihdr_chunk=_ihdr(filter_method=1)
            ),
            "IHDR methods",
        ),
        (
            "short_ihdr",
            _build_png(
                [self.canonical_idat], ihdr_chunk=_chunk(b"IHDR", b"\x00" * 12)
            ),
            "IHDR length",
        ),
        (
            "long_ihdr",
            _build_png(
                [self.canonical_idat], ihdr_chunk=_chunk(b"IHDR", b"\x00" * 14)
            ),
            "IHDR length",
        ),
    ]
    for label, png, needle in cases:
      with self.subTest(case=label):
        self._assert_check_fails(png, needle)

  def test_corrupt_chunks_crc_idat_and_trailing_data_fail_closed(self) -> None:
    mid = len(self.canonical_idat) // 2
    bad_idat_body = (
        self.canonical_idat[:mid]
        + bytes([self.canonical_idat[mid] ^ 0xFF])
        + self.canonical_idat[mid + 1 :]
    )
    gzip_idat = _compress(
        self.canonical_raw, level=1, wbits=zlib.MAX_WBITS + 16
    )
    short_raw_idat = _compress(self.canonical_raw[:-1], level=1)
    bad_idat_crc_png = (
        PNG_SIG
        + _ihdr()
        + _flip_last_byte(_chunk(b"IDAT", self.canonical_idat))
        + _chunk(b"IEND", b"")
    )
    cases = [
        ("empty", b"", "signature"),
        ("bad_signature", b"\x00" + self.canonical_png[1:], "signature"),
        ("signature_only", PNG_SIG, "missing PNG IHDR"),
        ("truncated_header", PNG_SIG + b"\x00\x00\x00", "truncated"),
        ("truncated_payload", self.canonical_png[:-5], "truncated"),
        (
            "oversized_chunk_len",
            PNG_SIG + struct.pack(">I", 0xFFFFFFFF) + b"IHDR" + b"\x00" * 4,
            "oversized",
        ),
        (
            "idat_before_ihdr",
            PNG_SIG
            + _chunk(b"IDAT", self.canonical_idat)
            + _ihdr()
            + _chunk(b"IEND", b""),
            "first PNG chunk must be IHDR",
        ),
        (
            "duplicate_ihdr",
            _build_png([self.canonical_idat], extra_before_idat=_ihdr()),
            "duplicate PNG IHDR",
        ),
        ("missing_idat", _build_png([]), "missing PNG IDAT"),
        ("empty_idat_only", _build_png([b""]), "truncated PNG IDAT"),
        (
            "missing_iend",
            _build_png([self.canonical_idat], iend_chunk=b""),
            "missing PNG IEND",
        ),
        (
            "non_empty_iend",
            _build_png(
                [self.canonical_idat], iend_chunk=_chunk(b"IEND", b"\x00")
            ),
            "IEND length",
        ),
        (
            "trns_chunk",
            _build_png(
                [self.canonical_idat],
                extra_before_idat=_chunk(b"tRNS", b"\x00" * 6),
            ),
            "unexpected PNG chunk",
        ),
        (
            "text_chunk",
            _build_png(
                [self.canonical_idat],
                extra_after_idat=_chunk(b"tEXt", b"k\x00v"),
            ),
            "unexpected PNG chunk",
        ),
        (
            "bad_ihdr_crc",
            _build_png(
                [self.canonical_idat], ihdr_chunk=_flip_last_byte(_ihdr())
            ),
            "CRC",
        ),
        ("bad_idat_crc", bad_idat_crc_png, "CRC"),
        (
            "bad_iend_crc",
            _build_png(
                [self.canonical_idat],
                iend_chunk=_flip_last_byte(_chunk(b"IEND", b"")),
            ),
            "CRC",
        ),
        ("corrupt_idat_stream", _build_png([bad_idat_body]), "IDAT"),
        (
            "bad_adler32",
            _build_png([_flip_last_byte(self.canonical_idat)]),
            "IDAT",
        ),
        ("gzip_wrapped_idat", _build_png([gzip_idat]), "IDAT"),
        (
            "truncated_adler32",
            _build_png([self.canonical_idat[:-1]]),
            "truncated PNG IDAT",
        ),
        ("short_decompressed", _build_png([short_raw_idat]), "IDAT size"),
        (
            "trailing_after_iend",
            _build_png([self.canonical_idat], trailing=b"\x00"),
            "trailing",
        ),
        (
            "trailing_inside_idat",
            _build_png([self.canonical_idat + b"\x00"]),
            "trailing",
        ),
        (
            "trailing_idat_chunk",
            _build_png([self.canonical_idat, b"\x00"]),
            "trailing",
        ),
    ]
    for label, png, needle in cases:
      with self.subTest(case=label):
        self._assert_check_fails(png, needle)

  def test_oversized_idat_and_zip_bomb_rejected_with_bounded_memory(
      self,
  ) -> None:
    plus_one = _build_png([_compress(self.canonical_raw + b"\x00", level=1)])
    self._assert_check_fails(plus_one, f"exceeds expected {ICON_RAW_LEN}")

    # Compress 64 MiB of zeros incrementally with Z_RLE (~64 KiB payload,
    # invariant to deflate compression-level tuning across zlib runtimes).
    comp = zlib.compressobj(level=9, strategy=zlib.Z_RLE)
    one_mib = bytes(1024 * 1024)
    parts = [comp.compress(one_mib) for _ in range(64)]
    parts.append(comp.flush(zlib.Z_FINISH))
    bomb_png = _build_png([b"".join(parts)])
    self.assertLess(len(bomb_png), 256 * 1024)

    self._assert_check_fails(bomb_png, f"exceeds expected {ICON_RAW_LEN}")

    tracemalloc.start()
    try:
      with self.assertRaises(SYNC_THEME.ThemeSyncError) as ctx:
        SYNC_THEME.decode_opaque_rgb_png(bomb_png)
      _, peak_bytes = tracemalloc.get_traced_memory()
    finally:
      tracemalloc.stop()
    self.assertIn(f"exceeds expected {ICON_RAW_LEN}", str(ctx.exception))
    self.assertLess(peak_bytes, 16 * 1024 * 1024)

  def test_sync_repairs_drifted_and_corrupt_icons(self) -> None:
    mutated = bytearray(self.canonical_raw)
    mutated[1] ^= 0x01
    cases = [
        ("pixel_drift", _build_png([_compress(bytes(mutated), level=1)])),
        (
            "alpha_header",
            _build_png([self.canonical_idat], ihdr_chunk=_ihdr(color_type=6)),
        ),
        (
            "bad_iend_crc",
            _build_png(
                [self.canonical_idat],
                iend_chunk=_flip_last_byte(_chunk(b"IEND", b"")),
            ),
        ),
        (
            "trailing_byte",
            _build_png([self.canonical_idat], trailing=b"\x00"),
        ),
    ]
    for label, bad_png in cases:
      with self.subTest(case=label):
        self.icon_path.write_bytes(bad_png)
        sync = _run_cli(["--root", str(self.repo)])
        self.assertEqual(sync.returncode, 0, sync.stderr)
        self.assertIn(f"updated {SYNC_THEME.APP_ICON_REL}", sync.stdout)
        self.assertEqual(
            _digest(self.icon_path.read_bytes()),
            _digest(self.canonical_png),
        )
        chk = _run_cli(["--root", str(self.repo), "--check"])
        self.assertEqual(chk.returncode, 0, chk.stderr)

  def test_rejects_legacy_overflow_scrolling_and_frosted_banner(self) -> None:
    for rel in (
        "clients/mobile/src/zone_a.css",
        "packages/demo/ui/demo.css",
    ):
      with self.subTest(rel=rel):
        target = self.repo / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        prior = target.read_text(encoding="utf-8") if target.is_file() else None
        try:
          target.write_text(
              ".s { overflow-y: auto; -webkit-overflow-scrolling: touch; }\n",
              encoding="utf-8",
          )
          chk = _run_cli(["--root", str(self.repo), "--check"])
          self.assertNotEqual(chk.returncode, 0)
          self.assertIn("-webkit-overflow-scrolling", chk.stdout + chk.stderr)
        finally:
          if prior is None:
            target.unlink()
          else:
            target.write_text(prior, encoding="utf-8")

    scales = self.repo / "clients/web/theme/scales.css"
    scales.write_text(
        ":root { --_scale-fs-sm: 0.8125rem; --_scale-fs-2xs: 0.6875rem; }\n",
        encoding="utf-8",
    )
    tokens = self.repo / "clients/web/theme/tokens.css"
    prior_tokens = (
        tokens.read_text(encoding="utf-8") if tokens.is_file() else ""
    )
    tokens.write_text(
        prior_tokens + "\n:root { --imp-radius-lg: 12px; }\n",
        encoding="utf-8",
    )
    rvc = self.repo / "clients/mobile/ios/App/RootViewController.swift"
    rvc.parent.mkdir(parents=True, exist_ok=True)
    rvc.write_text(
        'let bg = UIColor(named: "LaunchBackground")\n'
        "let uiBundleBannerView = UIVisualEffectView("
        "effect: UIBlurEffect(style: .systemChromeMaterial))\n"
        "uiBundleBannerView.layer.cornerRadius = 18\n"
        "uiBundleBannerLabel.font = .systemFont(ofSize: 13, weight: .medium)\n"
        "dismissConfig.image = UIImage(systemName: \"xmark\", "
        "withConfiguration: .init(pointSize: 11))\n",
        encoding="utf-8",
    )
    chk = _run_cli(["--root", str(self.repo), "--check"])
    self.assertNotEqual(chk.returncode, 0)
    out = chk.stdout + chk.stderr
    self.assertIn("UIVisualEffectView", out)
    self.assertIn(
        "cornerRadius (18pt) must match `--imp-radius-lg` (12pt)", out
    )

    rvc.write_text(
        'let bg = UIColor(named: "LaunchBackground")\n'
        "let uiBundleBannerView = UIView(frame: .zero)\n"
        "uiBundleBannerView.layer.cornerRadius = 12\n"
        "uiBundleBannerLabel.font = .systemFont(ofSize: 13, weight: .medium)\n"
        "dismissConfig.image = UIImage(systemName: \"xmark\", "
        "withConfiguration: .init(pointSize: 11))\n",
        encoding="utf-8",
    )
    chk_ok = _run_cli(["--root", str(self.repo), "--check"])
    self.assertEqual(chk_ok.returncode, 0, chk_ok.stdout + chk_ok.stderr)


if __name__ == "__main__":
  unittest.main()
