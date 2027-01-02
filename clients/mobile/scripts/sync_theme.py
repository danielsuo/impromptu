#!/usr/bin/env python3
"""Canonical theme & Concept B5 brand-asset sync + drift guard for clients/mobile/ (stdlib-only)."""

from __future__ import annotations

import argparse
import binascii
import json
import math
import pathlib
import re
import struct
import sys
from typing import Any
import zlib

APP_ICON_SIZE = 1024
APP_ICON_AA = 8  # 8x8 linear-light supersampling on rounded cursor corners
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
PNG_MAX_CHUNK_LEN = 0x7FFFFFFF
LAUNCH_BG_REL = (
    "clients/mobile/ios/App/Assets.xcassets/LaunchBackground.colorset/Contents.json"
)
APP_ICON_REL = "clients/mobile/ios/App/Assets.xcassets/AppIcon.appiconset/AppIcon.png"
APP_ICON_META_REL = (
    "clients/mobile/ios/App/Assets.xcassets/AppIcon.appiconset/Contents.json"
)

HEX_RE = re.compile(r"^#([0-9a-fA-F]{3}|[0-9a-fA-F]{6})$")
OKLCH_RE = re.compile(
    r"^oklch\(\s*([0-9]*\.?[0-9]+%?)\s+([0-9]*\.?[0-9]+)\s+([0-9]*\.?[0-9]+)(?:deg)?"
    r"(?:\s*/\s*[0-9]*\.?[0-9]+%?)?\s*\)$"
)
LIGHT_DARK_RE = re.compile(
    r"^light-dark\(\s*((?:[^(),]|\([^()]*\))+)\s*,\s*((?:[^(),]|\([^()]*\))+)\s*\)$"
)
CSS_COMMENT_RE = re.compile(r"/\*.*?\*/", re.DOTALL)
RAW_CSS_COLOR_RE = re.compile(
    r"#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?|oklch|oklab|lch|lab|hwb|color)\s*\(",
    re.IGNORECASE,
)
IOS_SUPPORTS_RE = re.compile(
    r"@supports\b[^{;]*-webkit-touch-callout[^{;]*\{",
    re.IGNORECASE,
)
CSS_TYPOGRAPHY_DECL_RE = re.compile(
    r"(?<![-\w])(font(?:-size|-family|-weight|-style|-stretch|-variant"
    r"|-size-adjust)?|line-height|letter-spacing|word-spacing"
    r"|--imp-(?:fs|font|lh)-[a-z0-9-]+|--imp-text-scale)\s*:",
    re.IGNORECASE,
)
OMNIBOX_RULE_RE = re.compile(
    r"([^{}]*\.imp-omnibox-(?:input|placeholder)\b[^{}]*)\{([^{}]*)\}"
)
RAW_SAFE_AREA_RE = re.compile(
    r"(?<![-\w])env\(\s*safe-area-inset-", re.IGNORECASE
)
OVERSCROLL_NONE_RE = re.compile(
    r"(?<![-\w])overscroll-behavior(?:-[xy]|-block|-inline)?\s*:\s*none\b",
    re.IGNORECASE,
)
LEGACY_OVERFLOW_SCROLLING_RE = re.compile(
    r"-webkit-overflow-scrolling", re.IGNORECASE
)
# Mirrors tools/verify/_path_guards.py IOS_HOOK_ALLOWLIST (kept stdlib-only and
# self-contained for hermetic sync_theme_test runfiles).
IOS_SUPPORTS_CSS_ALLOWLIST: dict[str, str] = {
    "packages/workbench/ui/shell.css": (
        "keeps iOS WebKit root box at 100dvh while preserving base.css 100lvb"
        " for Android dynamic URL bar (layout-only; typography forbidden)"
    ),
}
ZONE_A_MESSAGE_HANDLERS_ALLOWLIST: dict[str, str] = {
    "clients/mobile/src/host_bridge.ts": (
        "trusted Zone A <-> native iOS WKWebView impZoneA bridge"
    ),
}
REM_BASE_PT = 16.0


def _strip_css_comments_keep_lines(css_text: str) -> str:
  return CSS_COMMENT_RE.sub(lambda m: "\n" * m.group(0).count("\n"), css_text)


def _find_ios_supports_typography(css_text: str) -> list[tuple[int, str]]:
  """Returns `(line, prop)` for typography rules inside iOS `@supports`."""
  cleaned = _strip_css_comments_keep_lines(css_text)
  hits: list[tuple[int, str]] = []
  n = len(cleaned)
  for ms in IOS_SUPPORTS_RE.finditer(cleaned):
    start = ms.end()
    depth = 1
    i = start
    quote = ""
    while i < n and depth > 0:
      ch = cleaned[i]
      if quote:
        if ch == "\\":
          i += 2
          continue
        if ch == quote:
          quote = ""
      elif ch in ("'", '"'):
        quote = ch
      elif ch == "{":
        depth += 1
      elif ch == "}":
        depth -= 1
      i += 1
    end = i - 1 if depth == 0 else n
    for md in CSS_TYPOGRAPHY_DECL_RE.finditer(cleaned, start, end):
      hits.append((cleaned.count("\n", 0, md.start()) + 1, md.group(1).lower()))
  return hits


def _parse_scale_rem_pt(scales_css: str, token: str) -> float | None:
  m = re.search(
      re.escape(token) + r"\s*:\s*([0-9]*\.?[0-9]+)rem\s*;", scales_css
  )
  return float(m.group(1)) * REM_BASE_PT if m else None


class ThemeSyncError(RuntimeError):
  """Raised when canonical theme/logo sources cannot be parsed or drift is found."""


def parse_hex_rgb(raw: str) -> tuple[int, int, int]:
  m = HEX_RE.match(raw.strip())
  if not m:
    raise ThemeSyncError(f"invalid hex color: {raw!r}")
  digits = m.group(1)
  if len(digits) == 3:
    digits = "".join(ch * 2 for ch in digits)
  return (int(digits[0:2], 16), int(digits[2:4], 16), int(digits[4:6], 16))


def rgb_to_hex(rgb: tuple[int, int, int]) -> str:
  return f"#{rgb[0]:02x}{rgb[1]:02x}{rgb[2]:02x}"


def srgb_to_linear(channel_u8: int) -> float:
  c = channel_u8 / 255.0
  return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4


def linear_to_srgb_u8(val: float) -> int:
  c = 0.0 if val <= 0.0 else (1.0 if val >= 1.0 else val)
  enc = 12.92 * c if c <= 0.0031308 else 1.055 * (c ** (1.0 / 2.4)) - 0.055
  return int(math.floor(max(0.0, min(1.0, enc)) * 255.0 + 0.5))


def oklch_to_rgb(
    l_val: float, chroma: float, hue_deg: float
) -> tuple[int, int, int]:
  """Converts CSS Color 4 OKLCH (L in 0..1) to 8-bit sRGB."""
  rad = math.radians(hue_deg)
  a = chroma * math.cos(rad)
  b = chroma * math.sin(rad)
  l_ = l_val + 0.3963377774 * a + 0.2158037573 * b
  m_ = l_val - 0.1055613458 * a - 0.0638541728 * b
  s_ = l_val - 0.0894841775 * a - 1.2914855480 * b
  l3, m3, s3 = l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_
  r_lin = +4.0767416621 * l3 - 3.3077115913 * m3 + 0.2309699292 * s3
  g_lin = -1.2684380046 * l3 + 2.6097574011 * m3 - 0.3413193965 * s3
  b_lin = -0.0041960863 * l3 - 0.7034186147 * m3 + 1.7076147010 * s3
  return (
      linear_to_srgb_u8(r_lin),
      linear_to_srgb_u8(g_lin),
      linear_to_srgb_u8(b_lin),
  )


def parse_css_color(expr: str) -> tuple[int, int, int]:
  s = expr.strip()
  if s.startswith("#"):
    return parse_hex_rgb(s)
  m = OKLCH_RE.match(s)
  if m:
    l_raw = m.group(1)
    l_val = float(l_raw[:-1]) / 100.0 if l_raw.endswith("%") else float(l_raw)
    return oklch_to_rgb(l_val, float(m.group(2)), float(m.group(3)))
  raise ThemeSyncError(f"unsupported CSS color expression: {expr!r}")


def parse_light_dark_token(
    css_text: str, selector: str, token: str
) -> tuple[tuple[int, int, int], tuple[int, int, int]]:
  """Parse a CSS `light-dark(light, dark)` custom property into RGB tuples."""
  stripped = CSS_COMMENT_RE.sub("", css_text)
  block_re = re.compile(re.escape(selector) + r"\s*\{([^{}]*)\}", re.MULTILINE)
  m = block_re.search(stripped)
  if not m:
    raise ThemeSyncError(
        f"missing selector `{selector}` while reading `{token}`"
    )
  decl_re = re.compile(re.escape(token) + r"\s*:\s*([^;]+);")
  dm = decl_re.search(m.group(1))
  if not dm:
    raise ThemeSyncError(f"missing token `{token}` in `{selector}`")
  val = " ".join(dm.group(1).split())
  ld = LIGHT_DARK_RE.match(val)
  if ld:
    return (parse_css_color(ld.group(1)), parse_css_color(ld.group(2)))
  single = parse_css_color(val)
  return (single, single)


def read_theme_spec(root: pathlib.Path) -> dict[str, Any]:
  """Read default theme ID, scheme, and canvas tokens from `clients/web/theme/`."""
  theme_ts = root / "clients/web/theme/theme.ts"
  if not theme_ts.is_file():
    raise ThemeSyncError(f"missing canonical theme module: {theme_ts}")
  text = theme_ts.read_text(encoding="utf-8")

  m_id = re.search(
      r"^\s*export\s+const\s+DEFAULT_THEME_ID\s*=\s*'([a-z][a-z0-9-]{1,31})'\s*;",
      text,
      re.M,
  )
  if not m_id:
    raise ThemeSyncError(
        "clients/web/theme/theme.ts missing `export const DEFAULT_THEME_ID = '...'`"
    )
  default_theme_id = m_id.group(1)

  m_sc = re.search(
      r"^\s*export\s+const\s+DEFAULT_COLOR_SCHEME(?:\s*:[^=]+)?\s*=\s*'(system|light|dark)'\s*;",
      text,
      re.M,
  )
  if not m_sc:
    raise ThemeSyncError(
        "clients/web/theme/theme.ts missing `export const DEFAULT_COLOR_SCHEME = '...'`"
    )
  default_scheme = m_sc.group(1)

  m_ids = re.search(
      r"export\s+const\s+BUILTIN_THEME_IDS[^=]*=\s*Object\.freeze\(\s*\[([^\]]+)\]\s*\)",
      text,
      re.S,
  )
  if not m_ids:
    raise ThemeSyncError(
        "clients/web/theme/theme.ts missing `export const BUILTIN_THEME_IDS`"
    )
  builtin_ids = re.findall(r"'([a-z][a-z0-9-]{1,31})'", m_ids.group(1))
  if not builtin_ids or default_theme_id not in builtin_ids:
    raise ThemeSyncError(
        f"DEFAULT_THEME_ID={default_theme_id!r} not listed in"
        f" BUILTIN_THEME_IDS={builtin_ids!r}"
    )

  for tid in builtin_ids:
    preset = root / f"clients/web/theme/themes/{tid}.css"
    if not preset.is_file():
      raise ThemeSyncError(
          f"missing theme stylesheet for built-in theme `{tid}`: {preset}"
      )

  preset_path = root / f"clients/web/theme/themes/{default_theme_id}.css"
  preset_css = preset_path.read_text(encoding="utf-8")
  selector = f"html[data-theme='{default_theme_id}']"
  try:
    surf_light, surf_dark = parse_light_dark_token(
        preset_css, selector, "--imp-surface-1"
    )
  except ThemeSyncError:
    tokens_css = (root / "clients/web/theme/tokens.css").read_text(encoding="utf-8")
    surf_light, surf_dark = parse_light_dark_token(
        tokens_css, ":root", "--imp-surface-1"
    )
  try:
    bg_light, bg_dark = parse_light_dark_token(preset_css, selector, "--imp-bg")
  except ThemeSyncError:
    tokens_css = (root / "clients/web/theme/tokens.css").read_text(encoding="utf-8")
    bg_light, bg_dark = parse_light_dark_token(tokens_css, ":root", "--imp-bg")

  color_scheme_meta = (
      default_scheme if default_scheme in ("light", "dark") else "light dark"
  )
  default_surface = surf_light if default_scheme == "light" else surf_dark

  return {
      "default_theme_id": default_theme_id,
      "default_color_scheme": default_scheme,
      "builtin_theme_ids": builtin_ids,
      "color_scheme_meta": color_scheme_meta,
      "light_surface_1": rgb_to_hex(surf_light),
      "dark_surface_1": rgb_to_hex(surf_dark),
      "light_surface_1_rgb": list(surf_light),
      "dark_surface_1_rgb": list(surf_dark),
      "default_theme_color": rgb_to_hex(default_surface),
      "light_bg": rgb_to_hex(bg_light),
      "dark_bg": rgb_to_hex(bg_dark),
  }


def _extract_rust_const(text: str, pattern: str, label: str) -> str:
  m = re.search(pattern, text, re.M)
  if not m:
    raise ThemeSyncError(f"clients/web/src/logo.rs missing `{label}`")
  return m.group(1)


def _extract_rust_rect(
    text: str, name: str
) -> tuple[float, float, float, float]:
  m = re.search(
      rf"const\s+{re.escape(name)}\s*:\s*Rect\s*=\s*Rect\s*\{{\s*"
      r"x0:\s*([0-9.]+)\s*,\s*y0:\s*([0-9.]+)\s*,\s*x1:\s*([0-9.]+)\s*,\s*y1:\s*([0-9.]+)",
      text,
  )
  if not m:
    raise ThemeSyncError(f"clients/web/src/logo.rs missing `const {name}: Rect`")
  return (
      float(m.group(1)),
      float(m.group(2)),
      float(m.group(3)),
      float(m.group(4)),
  )


def read_logo_spec(root: pathlib.Path) -> dict[str, Any]:
  """Read Concept B5 brand mark geometry and palette from `clients/web/src/logo.rs`."""
  logo_rs = root / "clients/web/src/logo.rs"
  if not logo_rs.is_file():
    raise ThemeSyncError(f"missing canonical logo module: {logo_rs}")
  text = logo_rs.read_text(encoding="utf-8")

  fg_hex = rgb_to_hex(
      parse_hex_rgb(
          _extract_rust_const(
              text,
              r'pub const DEFAULT_LOGO_FG:\s*&str\s*=\s*"([^"]+)";',
              "DEFAULT_LOGO_FG",
          )
      )
  )
  bg_hex = rgb_to_hex(
      parse_hex_rgb(
          _extract_rust_const(
              text,
              r'pub const DEFAULT_LOGO_BG:\s*&str\s*=\s*"([^"]+)";',
              "DEFAULT_LOGO_BG",
          )
      )
  )
  accent_hex = rgb_to_hex(
      parse_hex_rgb(
          _extract_rust_const(
              text,
              r'pub const DEFAULT_LOGO_ACCENT:\s*&str\s*=\s*"([^"]+)";',
              "DEFAULT_LOGO_ACCENT",
          )
      )
  )
  canvas = float(
      _extract_rust_const(
          text, r"const CANVAS:\s*f32\s*=\s*([0-9.]+);", "CANVAS"
      )
  )
  tile_rx = float(
      _extract_rust_const(
          text, r"const TILE_RADIUS:\s*f32\s*=\s*([0-9.]+);", "TILE_RADIUS"
      )
  )
  body_path = _extract_rust_const(
      text,
      r'pub\(crate\) const LOGO_GLYPH_BODY_PATH:\s*&str\s*=\s*"([^"]+)";',
      "LOGO_GLYPH_BODY_PATH",
  )
  dot_x = int(
      _extract_rust_const(
          text,
          r"pub\(crate\) const LOGO_GLYPH_DOT_X:\s*u32\s*=\s*(\d+);",
          "LOGO_GLYPH_DOT_X",
      )
  )
  dot_y = int(
      _extract_rust_const(
          text,
          r"pub\(crate\) const LOGO_GLYPH_DOT_Y:\s*u32\s*=\s*(\d+);",
          "LOGO_GLYPH_DOT_Y",
      )
  )
  dot_size = int(
      _extract_rust_const(
          text,
          r"pub\(crate\) const LOGO_GLYPH_DOT_SIZE:\s*u32\s*=\s*(\d+);",
          "LOGO_GLYPH_DOT_SIZE",
      )
  )
  dot_rx = _extract_rust_const(
      text,
      r'pub\(crate\) const LOGO_GLYPH_DOT_RX:\s*&str\s*=\s*"([^"]+)";',
      "LOGO_GLYPH_DOT_RX",
  )
  flag_box = _extract_rust_rect(text, "FLAG_BOX")
  stem_box = _extract_rust_rect(text, "STEM_BOX")

  c_int = int(canvas) if canvas.is_integer() else canvas
  r_int = int(tile_rx) if tile_rx.is_integer() else tile_rx
  svg = (
      f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {c_int} {c_int}"'
      ' width="64" height="64">\n  <title>Impromptu</title>\n  <rect'
      f' width="{c_int}" height="{c_int}" rx="{r_int}" fill="{bg_hex}"/>\n '
      f' <rect x="{dot_x}" y="{dot_y}" width="{dot_size}" height="{dot_size}"'
      f' rx="{dot_rx}" fill="{accent_hex}"/>\n  <path d="{body_path}"'
      f' fill="{fg_hex}"/>\n</svg>\n'
  )

  return {
      "fg": fg_hex,
      "bg": bg_hex,
      "accent": accent_hex,
      "canvas": canvas,
      "tile_radius": tile_rx,
      "body_path": body_path,
      "dot_x": dot_x,
      "dot_y": dot_y,
      "dot_size": dot_size,
      "dot_rx": dot_rx,
      "flag_box": list(flag_box),
      "stem_box": list(stem_box),
      "svg": svg,
  }


def build_launch_background_json(theme: dict[str, Any]) -> bytes:
  """Builds Xcode Assets.xcassets LaunchBackground.colorset/Contents.json from --imp-surface-1."""

  def components(rgb: list[int]) -> dict[str, str]:
    return {
        "alpha": "1.000",
        "blue": f"0x{rgb[2]:02X}",
        "green": f"0x{rgb[1]:02X}",
        "red": f"0x{rgb[0]:02X}",
    }

  payload = {
      "colors": [
          {
              "color": {
                  "color-space": "srgb",
                  "components": components(theme["light_surface_1_rgb"]),
              },
              "idiom": "universal",
          },
          {
              "appearances": [{"appearance": "luminosity", "value": "dark"}],
              "color": {
                  "color-space": "srgb",
                  "components": components(theme["dark_surface_1_rgb"]),
              },
              "idiom": "universal",
          },
      ],
      "info": {"author": "xcode", "version": 1},
  }
  return (json.dumps(payload, indent=2) + "\n").encode("utf-8")


def _png_chunk(tag: bytes, data: bytes) -> bytes:
  crc = binascii.crc32(tag + data) & 0xFFFFFFFF
  return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)


def _rounded_rect_coverage(
    px: int,
    py: int,
    x0: float,
    y0: float,
    x1: float,
    y1: float,
    radius: float,
    samples: int,
) -> float:
  """Return sub-pixel anti-aliased coverage for a rounded rectangle."""
  cx = 0.5 * (x0 + x1)
  cy = 0.5 * (y0 + y1)
  hx = max(0.0, 0.5 * (x1 - x0) - radius)
  hy = max(0.0, 0.5 * (y1 - y0) - radius)
  r2 = radius * radius
  inside = 0
  step = 1.0 / samples
  for sy in range(samples):
    yy = abs((py + (sy + 0.5) * step) - cy) - hy
    oy = yy if yy > 0.0 else 0.0
    oy2 = oy * oy
    for sx in range(samples):
      xx = abs((px + (sx + 0.5) * step) - cx) - hx
      ox = xx if xx > 0.0 else 0.0
      if ox * ox + oy2 <= r2:
        inside += 1
  return inside / (samples * samples)


def render_app_icon_png(
    logo: dict[str, Any], size: int = APP_ICON_SIZE
) -> bytes:
  """Renders deterministic opaque 8-bit RGB PNG (no alpha) of Concept B5 from clients/web/src/logo.rs."""
  bg = parse_hex_rgb(logo["bg"])
  fg = parse_hex_rgb(logo["fg"])
  accent = parse_hex_rgb(logo["accent"])
  bg_lin = tuple(srgb_to_linear(c) for c in bg)
  ac_lin = tuple(srgb_to_linear(c) for c in accent)

  scale = size / float(logo["canvas"])
  dx0 = round(logo["dot_x"] * scale)
  dy0 = round(logo["dot_y"] * scale)
  dx1 = round((logo["dot_x"] + logo["dot_size"]) * scale)
  dy1 = round((logo["dot_y"] + logo["dot_size"]) * scale)
  dr = float(logo["dot_rx"]) * scale
  dr_ceil = int(math.ceil(dr))

  fx0, fy0, fx1, fy1 = (round(v * scale) for v in logo["flag_box"])
  sx0, sy0, sx1, sy1 = (round(v * scale) for v in logo["stem_box"])

  bg_px = bytes(bg)
  fg_px = bytes(fg)
  ac_px = bytes(accent)

  bg_row = b"\x00" + bg_px * size
  dot_mid_row = (
      b"\x00" + bg_px * dx0 + ac_px * (dx1 - dx0) + bg_px * (size - dx1)
  )
  f_lo, f_hi = min(fx0, sx0), max(fx1, sx1)
  flag_row = (
      b"\x00" + bg_px * f_lo + fg_px * (f_hi - f_lo) + bg_px * (size - f_hi)
  )
  stem_row = b"\x00" + bg_px * sx0 + fg_px * (sx1 - sx0) + bg_px * (size - sx1)

  def blend_accent(alpha: float) -> bytes:
    if alpha <= 0.0:
      return bg_px
    if alpha >= 1.0:
      return ac_px
    inv = 1.0 - alpha
    return bytes(
        linear_to_srgb_u8(bg_lin[i] * inv + ac_lin[i] * alpha) for i in range(3)
    )

  def build_dot_corner_row(py: int) -> bytes:
    left_end = min(dx0 + dr_ceil, dx1)
    right_start = max(dx1 - dr_ceil, left_end)
    parts = [b"\x00", bg_px * dx0]
    for px in range(dx0, left_end):
      cov = _rounded_rect_coverage(px, py, dx0, dy0, dx1, dy1, dr, APP_ICON_AA)
      parts.append(blend_accent(cov))
    if right_start > left_end:
      parts.append(ac_px * (right_start - left_end))
    for px in range(right_start, dx1):
      cov = _rounded_rect_coverage(px, py, dx0, dy0, dx1, dy1, dr, APP_ICON_AA)
      parts.append(blend_accent(cov))
    parts.append(bg_px * (size - dx1))
    return b"".join(parts)

  rows: list[bytes] = []
  for py in range(size):
    if dy0 <= py < dy1:
      if py < dy0 + dr_ceil or py >= dy1 - dr_ceil:
        rows.append(build_dot_corner_row(py))
      else:
        rows.append(dot_mid_row)
    elif fy0 <= py < fy1:
      rows.append(flag_row)
    elif sy0 <= py < sy1:
      rows.append(stem_row)
    else:
      rows.append(bg_row)

  raw = b"".join(rows)
  ihdr = struct.pack(
      ">IIBBBBB", size, size, 8, 2, 0, 0, 0
  )  # 8-bit truecolor RGB (no alpha)
  idat = zlib.compress(raw, level=9)
  return (
      PNG_SIGNATURE
      + _png_chunk(b"IHDR", ihdr)
      + _png_chunk(b"IDAT", idat)
      + _png_chunk(b"IEND", b"")
  )


def _validate_png_ihdr(payload: bytes, size: int) -> None:
  """Validates a 13-byte IHDR payload as non-interlaced 8-bit opaque RGB."""
  w, h, bit_depth, color_type, comp, filt, interlace = struct.unpack(
      ">IIBBBBB", payload
  )
  if (w, h, bit_depth, color_type) != (size, size, 8, 2):
    raise ThemeSyncError(
        f"must be {size}x{size} 8-bit opaque RGB (color_type=2, no alpha), got"
        f" {(w, h, bit_depth, color_type)}"
    )
  if (comp, filt, interlace) != (0, 0, 0):
    raise ThemeSyncError(
        "must use standard non-interlaced IHDR methods (compression=0,"
        f" filter=0, interlace=0), got {(comp, filt, interlace)}"
    )


def _unfilter_rgb_scanlines(raw: bytearray, size: int) -> bytes:
  """Reconstructs packed 8-bit RGB pixels from PNG scanlines (filters 0..4)."""
  row_bytes = size * 3
  stride = 1 + row_bytes
  rgb = bytearray(size * row_bytes)
  prev: bytes | bytearray = bytes(row_bytes)
  for y in range(size):
    src_off = y * stride
    ftype = raw[src_off]
    src = raw[src_off + 1 : src_off + stride]
    if ftype == 0:
      row: bytes | bytearray = src
    elif ftype == 1:
      for i in range(3, row_bytes):
        src[i] = (src[i] + src[i - 3]) & 0xFF
      row = src
    elif ftype == 2:
      row = bytes((s + b) & 0xFF for s, b in zip(src, prev))
    elif ftype == 3:
      for i in range(row_bytes):
        a = src[i - 3] if i >= 3 else 0
        src[i] = (src[i] + ((a + prev[i]) >> 1)) & 0xFF
      row = src
    elif ftype == 4:
      for i in range(row_bytes):
        a = src[i - 3] if i >= 3 else 0
        b = prev[i]
        c = prev[i - 3] if i >= 3 else 0
        p = a + b - c
        pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
        pred = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
        src[i] = (src[i] + pred) & 0xFF
      row = src
    else:
      raise ThemeSyncError(
          f"unsupported PNG scanline filter {ftype} at row {y}"
      )
    dst_off = y * row_bytes
    rgb[dst_off : dst_off + row_bytes] = row
    prev = row
  return bytes(rgb)


def decode_opaque_rgb_png(data: bytes, size: int = APP_ICON_SIZE) -> bytes:
  """Validates and decodes a `size`x`size` 8-bit opaque RGB PNG to raw RGB.

  Requires exact `IHDR`, one or more `IDAT`, and `IEND` chunks with valid CRCs,
  non-interlaced `color_type=2` (no alpha or ancillary chunks), zero trailing
  bytes, and a zlib stream decompressing to exactly `size * (1 + size * 3)`
  bytes (bounded with a 1-byte overflow probe to prevent zip-bombs).

  Args:
    data: Raw PNG file bytes to validate and decode.
    size: Expected positive square width and height in pixels.

  Returns:
    Packed row-major 8-bit RGB raster bytes of length `size * size * 3`.

  Raises:
    ThemeSyncError: If `size` is invalid or the PNG signature, chunks, CRCs,
      IHDR fields, zlib stream, decompressed length, or scanline filters fail
      validation.
  """
  if size <= 0:
    raise ThemeSyncError(f"invalid expected PNG size: {size}")
  if not data.startswith(PNG_SIGNATURE):
    raise ThemeSyncError("invalid PNG signature")

  expected_raw_len = size * (1 + size * 3)
  view = memoryview(data)
  total = len(data)
  pos = len(PNG_SIGNATURE)
  saw_ihdr = False
  saw_idat = False
  saw_iend = False
  decomp = zlib.decompressobj(zlib.MAX_WBITS)
  raw = bytearray()

  while pos < total:
    if total - pos < 12:
      raise ThemeSyncError(f"truncated PNG chunk header/CRC at byte {pos}")
    (length,) = struct.unpack_from(">I", data, pos)
    tag = data[pos + 4 : pos + 8]
    if length > PNG_MAX_CHUNK_LEN:
      raise ThemeSyncError(f"oversized PNG chunk {tag!r} length {length}")
    if length > total - pos - 12:
      raise ThemeSyncError(
          f"truncated PNG chunk {tag!r} at byte {pos} (need {length} bytes,"
          f" have {total - pos - 12})"
      )
    payload = view[pos + 8 : pos + 8 + length]
    (stored_crc,) = struct.unpack_from(">I", data, pos + 8 + length)
    actual_crc = binascii.crc32(payload, binascii.crc32(tag)) & 0xFFFFFFFF
    if actual_crc != stored_crc:
      raise ThemeSyncError(
          f"corrupt PNG {tag!r} chunk CRC (expected 0x{actual_crc:08x}, got"
          f" 0x{stored_crc:08x})"
      )
    pos += 12 + length

    if not saw_ihdr:
      if tag != b"IHDR":
        raise ThemeSyncError(f"first PNG chunk must be IHDR, got {tag!r}")
      if length != 13:
        raise ThemeSyncError(f"invalid PNG IHDR length {length} (expected 13)")
      _validate_png_ihdr(bytes(payload), size)
      saw_ihdr = True
    elif tag == b"IHDR":
      raise ThemeSyncError("duplicate PNG IHDR chunk")
    elif tag == b"IDAT":
      saw_idat = True
      if decomp.eof:
        if length:
          raise ThemeSyncError(
              f"unexpected trailing data in PNG IDAT ({length} bytes after"
              " zlib stream end)"
          )
        continue
      remaining = expected_raw_len - len(raw)
      try:
        # Request 1 extra byte so zlib can consume EOF/Adler-32 at the exact
        # limit while immediately rejecting any stream longer than expected.
        chunk_out = decomp.decompress(payload, remaining + 1)
      except zlib.error as exc:
        raise ThemeSyncError(f"corrupt PNG IDAT zlib stream: {exc}") from exc
      if len(chunk_out) > remaining or decomp.unconsumed_tail:
        raise ThemeSyncError(
            f"decompressed PNG IDAT exceeds expected {expected_raw_len} bytes"
        )
      raw.extend(chunk_out)
      if decomp.unused_data:
        raise ThemeSyncError(
            "unexpected trailing data in PNG IDAT"
            f" ({len(decomp.unused_data)} bytes after zlib stream end)"
        )
    elif tag == b"IEND":
      if length != 0:
        raise ThemeSyncError(f"invalid PNG IEND length {length} (expected 0)")
      if not saw_idat:
        raise ThemeSyncError("missing PNG IDAT chunk")
      if pos != total:
        raise ThemeSyncError(
            f"unexpected trailing data after PNG IEND ({total - pos} bytes)"
        )
      saw_iend = True
      break
    else:
      raise ThemeSyncError(
          f"unexpected PNG chunk {tag!r} (only IHDR, IDAT, IEND allowed)"
      )

  if not saw_ihdr:
    raise ThemeSyncError("missing PNG IHDR chunk")
  if not saw_idat:
    raise ThemeSyncError("missing PNG IDAT chunk")
  if not saw_iend:
    raise ThemeSyncError("missing PNG IEND chunk")
  if not decomp.eof:
    raise ThemeSyncError(
        "truncated PNG IDAT zlib stream (missing EOF/checksum)"
    )
  if len(raw) != expected_raw_len:
    raise ThemeSyncError(
        f"invalid decompressed PNG IDAT size {len(raw)} (expected"
        f" {expected_raw_len})"
    )
  return _unfilter_rgb_scanlines(raw, size)


def _app_icon_drift(
    actual_png: bytes, expected_png: bytes, size: int = APP_ICON_SIZE
) -> str | None:
  """Returns a drift message when `actual_png` is invalid or differs in RGB."""
  try:
    actual_rgb = decode_opaque_rgb_png(actual_png, size=size)
  except ThemeSyncError as exc:
    return f"{exc} (run `python3 clients/mobile/scripts/sync_theme.py`)"
  expected_rgb = decode_opaque_rgb_png(expected_png, size=size)
  if actual_rgb != expected_rgb:
    return (
        "out of sync with canonical Concept B5 logo in clients/web/src/logo.rs (run"
        " `python3 clients/mobile/scripts/sync_theme.py`)"
    )
  return None


def _write_if_changed(path: pathlib.Path, data: bytes) -> bool:
  if path.is_file() and path.read_bytes() == data:
    return False
  path.parent.mkdir(parents=True, exist_ok=True)
  tmp = path.with_name(f".{path.name}.tmp")
  tmp.write_bytes(data)
  tmp.replace(path)
  return True


def sync_assets(root: pathlib.Path) -> list[str]:
  """Writes drifted mobile theme & icon assets atomically and returns paths."""
  theme = read_theme_spec(root)
  logo = read_logo_spec(root)
  changed: list[str] = []
  if _write_if_changed(
      root / LAUNCH_BG_REL, build_launch_background_json(theme)
  ):
    changed.append(LAUNCH_BG_REL)
  icon_path = root / APP_ICON_REL
  expected_icon = render_app_icon_png(logo)
  if (
      not icon_path.is_file()
      or _app_icon_drift(icon_path.read_bytes(), expected_icon) is not None
  ) and _write_if_changed(icon_path, expected_icon):
    changed.append(APP_ICON_REL)
  return changed


def audit_parity(root: pathlib.Path, check_bundle: bool = False) -> list[str]:
  """Audit mobile theme, brand mark, native chrome, and CI tethering parity."""
  findings: list[str] = []
  try:
    theme = read_theme_spec(root)
    logo = read_logo_spec(root)
  except ThemeSyncError as exc:
    return [str(exc)]

  default_id: str = theme["default_theme_id"]
  default_scheme: str = theme["default_color_scheme"]
  builtin_ids: list[str] = theme["builtin_theme_ids"]

  # 1. Server SSR settings.rs <-> clients/web/theme/theme.ts default parity.
  settings_rs = root / "clients/web/src/settings.rs"
  if settings_rs.is_file():
    st = settings_rs.read_text(encoding="utf-8")
    m_tid = re.search(
        r'pub const DEFAULT_UI_THEME_ID:\s*&str\s*=\s*"([^"]+)";', st
    )
    m_tsc = re.search(
        r'pub const DEFAULT_UI_COLOR_SCHEME:\s*&str\s*=\s*"([^"]+)";', st
    )
    if m_tid and m_tid.group(1) != default_id:
      findings.append(
          f"clients/web/src/settings.rs DEFAULT_UI_THEME_ID={m_tid.group(1)!r} !="
          f" clients/web/theme/theme.ts {default_id!r}"
      )
    if m_tsc and m_tsc.group(1) != default_scheme:
      findings.append(
          f"clients/web/src/settings.rs DEFAULT_UI_COLOR_SCHEME={m_tsc.group(1)!r} !="
          f" clients/web/theme/theme.ts {default_scheme!r}"
      )

  # 2. Generated iOS Assets.xcassets drift (LaunchBackground + AppIcon.png).
  launch_path = root / LAUNCH_BG_REL
  expected_launch = build_launch_background_json(theme)
  if not launch_path.is_file():
    findings.append(
        f"{LAUNCH_BG_REL}: missing (run `python3 clients/mobile/scripts/sync_theme.py`)"
    )
  elif launch_path.read_bytes() != expected_launch:
    findings.append(
        f"{LAUNCH_BG_REL}: out of sync with `{default_id}` --imp-surface-1"
        f" (expected light={theme['light_surface_1']},"
        f" dark={theme['dark_surface_1']}; run `python3"
        " clients/mobile/scripts/sync_theme.py`)"
    )

  icon_path = root / APP_ICON_REL
  expected_icon = render_app_icon_png(logo)
  if not icon_path.is_file():
    findings.append(
        f"{APP_ICON_REL}: missing (run `python3 clients/mobile/scripts/sync_theme.py`)"
    )
  else:
    icon_drift = _app_icon_drift(icon_path.read_bytes(), expected_icon)
    if icon_drift is not None:
      findings.append(f"{APP_ICON_REL}: {icon_drift}")

  icon_meta = root / APP_ICON_META_REL
  if icon_meta.is_file():
    try:
      imgs = json.loads(icon_meta.read_text(encoding="utf-8")).get("images", [])
      if not any(
          i.get("filename") == "AppIcon.png"
          and i.get("size") == "1024x1024"
          and i.get("platform") == "ios"
          for i in imgs
      ):
        findings.append(
            f"{APP_ICON_META_REL}: missing 1024x1024 ios AppIcon.png entry"
        )
    except (ValueError, AttributeError) as exc:
      findings.append(f"{APP_ICON_META_REL}: invalid JSON ({exc})")
  else:
    findings.append(f"{APP_ICON_META_REL}: missing")

  # 3. Zone A CSS hygiene: zero raw colors, non-token fonts/radii, !important,
  #    or iOS-only / omnibox font-size overrides diverging from PWA tokens.
  for css_path in sorted((root / "clients/mobile/src").glob("*.css")):
    rel = css_path.relative_to(root).as_posix()
    raw_css = _strip_css_comments_keep_lines(
        css_path.read_text(encoding="utf-8")
    )
    if "@layer widgets" not in raw_css:
      findings.append(f"{rel}: must wrap all rules in `@layer widgets`")
    for idx, line in enumerate(raw_css.splitlines(), 1):
      if RAW_CSS_COLOR_RE.search(line):
        findings.append(
            f"{rel}:{idx}: hardcoded color forbidden (use `var(--imp-*)`):"
            f" {line.strip()}"
        )
      if "!important" in line:
        findings.append(f"{rel}:{idx}: `!important` forbidden: {line.strip()}")
      fm = re.search(r"font-family\s*:\s*([^;]+);", line)
      if fm:
        fv = fm.group(1).strip()
        if fv != "inherit" and not re.fullmatch(
            r"var\(--imp-font-[a-z0-9-]+\)", fv
        ):
          findings.append(
              f"{rel}:{idx}: non-token font-family `{fv}` (use"
              " `var(--imp-font-*)`)"
          )
      fsm = re.search(r"(?<![-\w])font-size\s*:\s*([^;]+);", line)
      if fsm:
        fsv = fsm.group(1).strip()
        if fsv != "inherit" and not re.fullmatch(
            r"var\(--imp-fs-[a-z0-9-]+\)", fsv
        ):
          findings.append(
              f"{rel}:{idx}: non-token font-size `{fsv}` (use"
              " `var(--imp-fs-*)` to match PWA typography)"
          )
      rm = re.search(r"border-radius\s*:\s*([^;]+);", line)
      if rm:
        rv = rm.group(1).strip()
        if rv not in ("0", "inherit") and not re.fullmatch(
            r"var\(--imp-radius-[a-z0-9-]+\)", rv
        ):
          findings.append(
              f"{rel}:{idx}: non-token border-radius `{rv}` (use"
              " `var(--imp-radius-*)`)"
          )
      if RAW_SAFE_AREA_RE.search(line):
        findings.append(
            f"{rel}:{idx}: raw `env(safe-area-inset-*)` forbidden (use"
            " canonical `var(--imp-inset-*)` tokens / `<imp-shell>`)"
        )
      if OVERSCROLL_NONE_RE.search(line):
        findings.append(
            f"{rel}:{idx}: `overscroll-behavior: none` forbidden in Zone A"
            " (use `contain` to match PWA)"
        )
      if LEGACY_OVERFLOW_SCROLLING_RE.search(line):
        findings.append(
            f"{rel}:{idx}: deprecated `-webkit-overflow-scrolling` forbidden"
            " (native momentum scrolling since iOS 13)"
        )
      if "data-imp-host" in line.lower():
        findings.append(
            f"{rel}:{idx}: `data-imp-host` host-layout fork forbidden"
        )
    for om in OMNIBOX_RULE_RE.finditer(raw_css):
      if re.search(r"(?<![-\w])font(?:-size)?\s*:", om.group(2), re.I):
        sel_offset = len(om.group(1)) - len(om.group(1).lstrip())
        ln = raw_css.count("\n", 0, om.start() + sel_offset) + 1
        findings.append(
            f"{rel}:{ln}: omnibox font-size override forbidden (inherit"
            " canonical `var(--imp-fs-base)` from"
            " `clients/web/components/omnibox.css`)"
        )
    cleaned_za_css = _strip_css_comments_keep_lines(raw_css)
    for ms in IOS_SUPPORTS_RE.finditer(cleaned_za_css):
      ln = cleaned_za_css.count("\n", 0, ms.start()) + 1
      findings.append(
          f"{rel}:{ln}: unapproved `@supports (-webkit-touch-callout)` fork"
          " forbidden in Zone A CSS"
      )
    for ln, prop in _find_ios_supports_typography(raw_css):
      findings.append(
          f"{rel}:{ln}: iOS-only `{prop}` override inside"
          " `@supports (-webkit-touch-callout)` forbidden"
      )

  # 4. Zone A TS & sync_web.sh: zero hardcoded themes/hex; logo & defaults live.
  non_generic_theme_ids = [tid for tid in builtin_ids if tid != "default"]
  theme_lit_re: re.Pattern[str] | None = None
  if non_generic_theme_ids:
    joined = "|".join(re.escape(t) for t in non_generic_theme_ids)
    theme_lit_re = re.compile(r"""['"](?:""" + joined + r""")['"]""")
  hex_lit_re = re.compile(r"""['"]#[0-9a-fA-F]{3,8}['"]""")

  guarded_sources = sorted((root / "clients/mobile/src").glob("*.ts"))
  sync_web = root / "clients/mobile/scripts/sync_web.sh"
  if sync_web.is_file():
    guarded_sources.append(sync_web)
  for src_path in guarded_sources:
    rel = src_path.relative_to(root).as_posix()
    for idx, line in enumerate(
        src_path.read_text(encoding="utf-8").splitlines(), 1
    ):
      stripped = line.lstrip()
      if stripped.startswith(("//", "#", "*")):
        continue
      if theme_lit_re and theme_lit_re.search(line):
        findings.append(
            f"{rel}:{idx}: hardcoded theme preset ID forbidden (derive from"
            " `@imp/theme` / `sync_theme.py`)"
        )
      if hex_lit_re.search(line):
        findings.append(
            f"{rel}:{idx}: hardcoded hex color forbidden (derive from"
            " `@imp/theme` / `sync_theme.py`)"
        )
      if (
          src_path.suffix == ".ts"
          and rel not in ZONE_A_MESSAGE_HANDLERS_ALLOWLIST
          and re.search(r"\bmessageHandlers\b", line)
      ):
        findings.append(
            f"{rel}:{idx}: unapproved `webkit.messageHandlers` outside"
            " `clients/mobile/src/host_bridge.ts`"
        )

  app_ts = root / "clients/mobile/src/app.ts"
  if app_ts.is_file():
    at = app_ts.read_text(encoding="utf-8")
    for needle, desc in (
        (
            "DEFAULT_THEME_ID",
            "canonical DEFAULT_THEME_ID import from @imp/theme",
        ),
        (
            "DEFAULT_COLOR_SCHEME",
            "canonical DEFAULT_COLOR_SCHEME import from @imp/theme",
        ),
        ("listThemes", "dynamic listThemes() preset selector from @imp/theme"),
    ):
      if needle not in at:
        findings.append(f"clients/mobile/src/app.ts: missing {desc}")
    m_bp = re.search(r"const\s+LOGO_GLYPH_BODY_PATH\s*=\s*'([^']+)'", at)
    if not m_bp or m_bp.group(1) != logo["body_path"]:
      findings.append(
          "clients/mobile/src/app.ts: LOGO_GLYPH_BODY_PATH must match clients/web/src/logo.rs"
          f" ({logo['body_path']!r})"
      )
    for const_name, key in (
        ("LOGO_GLYPH_DOT_X", "dot_x"),
        ("LOGO_GLYPH_DOT_Y", "dot_y"),
        ("LOGO_GLYPH_DOT_SIZE", "dot_size"),
        ("LOGO_GLYPH_DOT_RX", "dot_rx"),
    ):
      mc = re.search(rf"const\s+{const_name}\s*=\s*'([^']+)'", at)
      if not mc or mc.group(1) != str(logo[key]):
        findings.append(
            f"clients/mobile/src/app.ts: {const_name} must match clients/web/src/logo.rs"
            f" ({str(logo[key])!r})"
        )

  reg_ts = root / "clients/mobile/src/registry.ts"
  if reg_ts.is_file():
    rt = reg_ts.read_text(encoding="utf-8")
    if "theme: DEFAULT_COLOR_SCHEME" not in rt:
      findings.append(
          "clients/mobile/src/registry.ts: DEFAULT_PREFS.theme must bind to"
          " DEFAULT_COLOR_SCHEME"
      )

  # 5. Native iOS default preference, launch screen, and container background.
  reg_swift = (
      root / "clients/mobile/ios/Sources/ImpromptuIOSCore/InstanceRegistry.swift"
  )
  if reg_swift.is_file():
    rs = reg_swift.read_text(encoding="utf-8")
    if f"theme: ThemePreference = .{default_scheme}" not in rs:
      findings.append(
          "clients/mobile/ios/Sources/ImpromptuIOSCore/InstanceRegistry.swift:"
          f" RegistryPrefs default theme must be `.{default_scheme}` to match"
          " clients/web/theme/theme.ts DEFAULT_COLOR_SCHEME"
      )

  info_plist = root / "clients/mobile/ios/Info.plist"
  if info_plist.is_file():
    ip = info_plist.read_text(encoding="utf-8")
    if "<string>LaunchBackground</string>" not in ip:
      findings.append(
          "clients/mobile/ios/Info.plist: UILaunchScreen must reference"
          " LaunchBackground"
      )

  for swift_rel in (
      "clients/mobile/ios/App/RootViewController.swift",
      "clients/mobile/ios/App/InstanceViewManager.swift",
      "clients/mobile/ios/App/SSOAuthController.swift",
  ):
    sp = root / swift_rel
    if not sp.is_file():
      continue
    st = sp.read_text(encoding="utf-8")
    if 'UIColor(named: "LaunchBackground")' not in st:
      findings.append(
          f"{swift_rel}: must bind container background to `UIColor(named:"
          ' "LaunchBackground")`'
      )
    for idx, line in enumerate(st.splitlines(), 1):
      if re.search(r"backgroundColor\s*=\s*\.systemBackground\b", line):
        findings.append(
            f"{swift_rel}:{idx}: bare `.systemBackground` causes dark/light"
            " flash; use LaunchBackground"
        )

  # 5b. iOS <-> PWA typography parity & focus-zoom/pinch-zoom contract.
  css_roots = [
      root / "clients/web/theme",
      root / "clients/web/components",
      root / "agent/ui",
  ]
  pkg_dir = root / "packages"
  if pkg_dir.is_dir():
    css_roots.extend(
        p
        for p in sorted(pkg_dir.rglob("ui"))
        if p.is_dir()
        and not {"dist", "tests", "Tests"}.intersection(
            p.relative_to(pkg_dir).parts
        )
    )
  for css_root in css_roots:
    if not css_root.is_dir():
      continue
    for css_file in sorted(css_root.rglob("*.css")):
      rel_parts = css_file.relative_to(css_root).parts
      if "dist" in rel_parts or "tests" in rel_parts:
        continue
      css_rel = css_file.relative_to(root).as_posix()
      css_text = css_file.read_text(encoding="utf-8")
      css_low = css_text.lower()
      has_callout = "-webkit-touch-callout" in css_low
      has_overflow_scroll = "-webkit-overflow-scrolling" in css_low
      if not has_callout and not has_overflow_scroll:
        continue
      cleaned_css = _strip_css_comments_keep_lines(css_text)
      if has_overflow_scroll:
        for mo in LEGACY_OVERFLOW_SCROLLING_RE.finditer(cleaned_css):
          ln = cleaned_css.count("\n", 0, mo.start()) + 1
          findings.append(
              f"{css_rel}:{ln}: deprecated `-webkit-overflow-scrolling`"
              " forbidden (native momentum scrolling since iOS 13)"
          )
      if not has_callout:
        continue
      if css_rel not in IOS_SUPPORTS_CSS_ALLOWLIST:
        for ms in IOS_SUPPORTS_RE.finditer(cleaned_css):
          ln = cleaned_css.count("\n", 0, ms.start()) + 1
          findings.append(
              f"{css_rel}:{ln}: unapproved `@supports (-webkit-touch-callout)`"
              " fork outside IOS_SUPPORTS_CSS_ALLOWLIST"
          )
      for ln, prop in _find_ios_supports_typography(css_text):
        findings.append(
            f"{css_rel}:{ln}: iOS-only `{prop}` override inside"
            " `@supports (-webkit-touch-callout)` forbidden (keep canonical PWA"
            " `--imp-fs-*` tokens)"
        )

  omnibox_css = root / "clients/web/components/omnibox.css"
  if omnibox_css.is_file():
    oc = _strip_css_comments_keep_lines(omnibox_css.read_text(encoding="utf-8"))
    om_match = re.search(
        r"\.imp-omnibox-input\s*,\s*\.imp-omnibox-placeholder\s*\{([^{}]*)\}",
        oc,
    )
    if not om_match or not re.search(
        r"(?<![-\w])font-size\s*:\s*var\(--imp-fs-base\)\s*;", om_match.group(1)
    ):
      findings.append(
          "clients/web/components/omnibox.css: `.imp-omnibox-input,"
          " .imp-omnibox-placeholder` must set `font-size: var(--imp-fs-base);`"
      )

  wv_shell = root / "clients/mobile/ios/App/WebViewShell.swift"
  if wv_shell.is_file():
    wv_code = "\n".join(
        ln
        for ln in wv_shell.read_text(encoding="utf-8").splitlines()
        if not ln.lstrip().startswith("//")
    )
    if not re.search(
        r"\bconfig\.ignoresViewportScaleLimits\s*=\s*true\b", wv_code
    ):
      findings.append(
          "clients/mobile/ios/App/WebViewShell.swift: must set"
          " `config.ignoresViewportScaleLimits = true` so user pinch-zoom stays"
          " enabled alongside iOS `maximum-scale=1` focus-zoom suppression"
      )

  shell_ts = root / "clients/web/components/shell.ts"
  if shell_ts.is_file():
    sh_text = shell_ts.read_text(encoding="utf-8")
    if not (
        "syncIosViewportFocusZoom" in sh_text
        and "-webkit-touch-callout" in sh_text
        and "maximum-scale=1" in sh_text
    ):
      findings.append(
          "clients/web/components/shell.ts: missing iOS WebKit"
          " `syncIosViewportFocusZoom` (`maximum-scale=1` gated on"
          " `-webkit-touch-callout`)"
      )
    elif "syncIosViewportFocusZoom(doc, win)" not in sh_text:
      findings.append(
          "clients/web/components/shell.ts: `<imp-shell>` must invoke"
          " `syncIosViewportFocusZoom` on connect"
      )

  scales_css = root / "clients/web/theme/scales.css"
  rvc_swift = root / "clients/mobile/ios/App/RootViewController.swift"
  if scales_css.is_file() and rvc_swift.is_file():
    sc_text = _strip_css_comments_keep_lines(
        scales_css.read_text(encoding="utf-8")
    )
    rvc_text = rvc_swift.read_text(encoding="utf-8")
    fs_sm = _parse_scale_rem_pt(sc_text, "--_scale-fs-sm")
    fs_2xs = _parse_scale_rem_pt(sc_text, "--_scale-fs-2xs")
    bm = re.search(
        r"uiBundleBannerLabel\.font\s*=[\s\S]{0,160}?\.systemFont\(\s*ofSize:\s*([0-9]*\.?[0-9]+)",
        rvc_text,
    )
    if fs_sm is None:
      findings.append(
          "clients/web/theme/scales.css: missing `--_scale-fs-sm` rem token"
      )
    elif not bm or abs(float(bm.group(1)) - fs_sm) > 0.01:
      got = bm.group(1) if bm else "missing"
      findings.append(
          "clients/mobile/ios/App/RootViewController.swift:"
          f" uiBundleBannerLabel font size ({got}pt) must match"
          f" `--_scale-fs-sm` ({fs_sm:g}pt) in clients/web/theme/scales.css"
      )
    dm = re.search(
        r"dismissConfig\.image\s*=[\s\S]{0,160}?pointSize:\s*([0-9]*\.?[0-9]+)",
        rvc_text,
    )
    if fs_2xs is None:
      findings.append(
          "clients/web/theme/scales.css: missing `--_scale-fs-2xs` rem token"
      )
    elif not dm or abs(float(dm.group(1)) - fs_2xs) > 0.01:
      got = dm.group(1) if dm else "missing"
      findings.append(
          "clients/mobile/ios/App/RootViewController.swift:"
          f" uiBundleDismissButton symbol size ({got}pt) must match"
          f" `--_scale-fs-2xs` ({fs_2xs:g}pt) in clients/web/theme/scales.css"
      )
    if re.search(r"\bUIVisualEffectView\b|systemChromeMaterial", rvc_text):
      findings.append(
          "clients/mobile/ios/App/RootViewController.swift:"
          " uiBundleBannerView must use an opaque LaunchBackground UIView"
          " matching `<imp-toast>` (no frosted UIVisualEffectView)"
      )
    tokens_css = root / "clients/web/theme/tokens.css"
    if tokens_css.is_file():
      tk_text = _strip_css_comments_keep_lines(
          tokens_css.read_text(encoding="utf-8")
      )
      rlg = re.search(r"--imp-radius-lg\s*:\s*([0-9]*\.?[0-9]+)px\b", tk_text)
      rm_rad = re.search(
          r"uiBundleBannerView\.layer\.cornerRadius\s*=\s*([0-9]*\.?[0-9]+)",
          rvc_text,
      )
      if rlg is not None and (
          not rm_rad or abs(float(rm_rad.group(1)) - float(rlg.group(1))) > 0.01
      ):
        got = rm_rad.group(1) if rm_rad else "missing"
        want = float(rlg.group(1))
        findings.append(
            "clients/mobile/ios/App/RootViewController.swift:"
            f" uiBundleBannerView cornerRadius ({got}pt) must match"
            f" `--imp-radius-lg` ({want:g}pt) in clients/web/theme/tokens.css"
        )

  # 6. Auto-release tethering: clients/web/{theme,components,core} triggers mobile CI.
  rm_py = root / "clients/mobile/scripts/release_meta.py"
  if rm_py.is_file():
    rmt = rm_py.read_text(encoding="utf-8")
    for req_path in (
        "clients/web/theme/",
        "clients/web/components/",
        "clients/web/core/",
        "clients/web/scripts/build_frontend.sh",
    ):
      if f'"{req_path}"' not in rmt:
        findings.append(
            f"clients/mobile/scripts/release_meta.py: must include `{req_path}` in"
            " shared mobile change triggers"
        )

  # 7. Optional synced Zone A bundle (`clients/mobile/www/`) parity check.
  index_html = root / "clients/mobile/www/index.html"
  if check_bundle:
    if not index_html.is_file():
      findings.append(
          "clients/mobile/www/index.html: missing (run `bash"
          " clients/mobile/scripts/sync_web.sh`)"
      )
    else:
      html = index_html.read_text(encoding="utf-8")
      expected_html_tag = f'<html lang="en" data-theme="{default_id}">'
      if default_scheme in ("light", "dark"):
        expected_html_tag = (
            f'<html lang="en" data-theme="{default_id}"'
            f' data-scheme="{default_scheme}">'
        )
      if expected_html_tag not in html:
        findings.append(
            f"clients/mobile/www/index.html: expected `{expected_html_tag}`"
        )
      if (
          f'<meta name="color-scheme" content="{theme["color_scheme_meta"]}">'
          not in html
      ):
        findings.append(
            "clients/mobile/www/index.html: expected color-scheme"
            f" `{theme['color_scheme_meta']}`"
        )
      if (
          f'<meta name="theme-color" content="{theme["default_theme_color"]}">'
          not in html
      ):
        findings.append(
            "clients/mobile/www/index.html: expected theme-color"
            f" `{theme['default_theme_color']}`"
        )
      for req_css in ["ui/theme.css", "ui/boot.css"] + [
          f"ui/theme/themes/{tid}.css"
          for tid in builtin_ids
          if tid != "default"
      ]:
        if f'/{req_css}"' not in html:
          findings.append(
              f"clients/mobile/www/index.html: missing stylesheet link for `{req_css}`"
          )
      icon_svg = root / "clients/mobile/www/icon.svg"
      if (
          not icon_svg.is_file()
          or icon_svg.read_text(encoding="utf-8") != logo["svg"]
      ):
        findings.append(
            "clients/mobile/www/icon.svg: missing or out of sync with clients/web/src/logo.rs"
        )

  return findings


def main(argv: list[str] | None = None) -> int:
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument(
      "--root",
      type=pathlib.Path,
      default=pathlib.Path(__file__).resolve().parents[3],
      help="Repository root directory.",
  )
  mode = parser.add_mutually_exclusive_group()
  mode.add_argument(
      "--sync",
      action="store_true",
      help="Regenerate mobile theme & icon assets (default).",
  )
  mode.add_argument(
      "--check",
      action="store_true",
      help="Verify zero drift without modifying files.",
  )
  mode.add_argument(
      "--json",
      action="store_true",
      help="Print canonical theme + logo metadata JSON.",
  )
  parser.add_argument(
      "--check-bundle",
      action="store_true",
      help=(
          "With --check, also verify synced clients/mobile/www/index.html & icon.svg"
          " match canonical defaults."
      ),
  )
  args = parser.parse_args(argv)
  root = args.root.resolve()

  if args.json:
    out = read_theme_spec(root)
    out["logo"] = read_logo_spec(root)
    json.dump(out, sys.stdout, indent=2, sort_keys=True)
    sys.stdout.write("\n")
    return 0

  if args.check:
    findings = audit_parity(root, check_bundle=args.check_bundle)
    if findings:
      for item in findings:
        sys.stderr.write(f"[sync_theme] drift: {item}\n")
      return 1
    return 0

  changed = sync_assets(root)
  if changed:
    sys.stdout.write(f"[sync_theme] updated {', '.join(changed)}\n")
  else:
    sys.stdout.write(
        "[sync_theme] mobile theme and Concept B5 icon assets already up to"
        " date\n"
    )
  return 0


if __name__ == "__main__":
  try:
    raise SystemExit(main())
  except ThemeSyncError as err:
    sys.stderr.write(f"[sync_theme] error: {err}\n")
    raise SystemExit(1) from err
