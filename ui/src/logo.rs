//! Deterministic, font-independent monospace lowercase `i` logo renderer (SVG, PNG, ICO)
//! and strictly validated `#RGB` / `#RRGGBB` color types for `[ui].logo_fg` / `[ui].logo_bg`.

use crate::ServerConfig;
use flate2::write::ZlibEncoder;
use flate2::{Compression, Crc};
use impromptu_core::lock_or_recover;
use std::collections::VecDeque;
use std::fmt;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

/// Default logo foreground (warm porcelain off-white, `16.96:1` against [`DEFAULT_LOGO_BG`]).
pub const DEFAULT_LOGO_FG: &str = "#fafaf9";
/// Default logo background (deep obsidian-charcoal harmonizing with Workbench Minimal themes).
pub const DEFAULT_LOGO_BG: &str = "#18181b";

/// Cache-busting geometry/rasterization revision appended to [`LogoColors::cache_key`] so
/// browsers and installed PWAs evict previously cached icons whenever the glyph or renderer changes.
pub const LOGO_ASSET_REV: &str = "r2";

/// Canonical `64x64` vector canvas side length.
const CANVAS: f32 = 64.0;
const CANVAS_HALF: f32 = 32.0;
const TILE_RADIUS: f32 = 14.0;
/// `0.75 * (512 / 64) = 6.0` exact pixels per unit on the `512x512` maskable tile, keeping the
/// glyph well inside both the W3C 80% safe-zone circle and Android's 61.1% adaptive-icon circle.
const MASKABLE_GLYPH_SCALE: f32 = 0.75;

/// Luminance thresholds for adding a subtle flush inset hairline so very dark or very light
/// tiles remain distinct against dark (`#121212`) and white browser tab strips.
const DARK_BG_LUM_MAX: f64 = 0.15;
const LIGHT_BG_LUM_MIN: f64 = 0.72;
const DARK_BG_HAIRLINE_ALPHA: f32 = 0.16;
const LIGHT_BG_HAIRLINE_ALPHA: f32 = 0.14;

/// Single-path, optically centered slab-serif monospace lowercase `i` body on the `64x64` grid.
/// Shifted `+1` horizontally to counterbalance the left-only top flag (ink CoM `x = 32.05`,
/// convex-hull centroid `x = 32.00`) and lifted vertically to `y = 11..49` to counterbalance the
/// heavy baseline foot against the `8x8` tittle (`0.5 * (CoM_y + bbox_cy) = 32.20`, circular rim
/// radii: dot `21.24` vs. foot `20.25` / `21.40`):
/// - tittle dot: `29..37 x 11..19` (`rx=2`)
/// - top-left flag: `21..37 x 24..30`
/// - stem: `29..37 x 24..49`
/// - symmetric baseline foot serif: `21..45 x 43..49`
pub(crate) const LOGO_GLYPH_BODY_PATH: &str = "M21 24H37V43H45V49H21V43H29V30H21Z";
pub(crate) const LOGO_GLYPH_DOT_X: u32 = 29;
pub(crate) const LOGO_GLYPH_DOT_Y: u32 = 11;
pub(crate) const LOGO_GLYPH_DOT_SIZE: u32 = 8;
pub(crate) const LOGO_GLYPH_DOT_RX: u32 = 2;
const DOT_BOX: Rect = Rect {
    x0: LOGO_GLYPH_DOT_X as f32,
    y0: LOGO_GLYPH_DOT_Y as f32,
    x1: (LOGO_GLYPH_DOT_X + LOGO_GLYPH_DOT_SIZE) as f32,
    y1: (LOGO_GLYPH_DOT_Y + LOGO_GLYPH_DOT_SIZE) as f32,
    r: LOGO_GLYPH_DOT_RX as f32,
};
const FLAG_BOX: Rect = Rect { x0: 21.0, y0: 24.0, x1: 37.0, y1: 30.0, r: 0.0 };
const STEM_BOX: Rect = Rect { x0: 29.0, y0: 24.0, x1: 37.0, y1: 49.0, r: 0.0 };
const FOOT_BOX: Rect = Rect { x0: 21.0, y0: 43.0, x1: 45.0, y1: 49.0, r: 0.0 };
const ICO_SIZES: [u32; 6] = [16, 32, 48, 64, 128, 256];

const MAX_CACHED_PALETTES: usize = 4;
const ASSET_VARIANT_COUNT: usize = 6;
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

/// Strictly validated opaque sRGB color. Because the inner bytes are private and formatting
/// only ever emits lowercase `#rrggbb`, SVG/HTML/URL injection is structurally impossible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HexColor([u8; 3]);

impl HexColor {
    pub const DEFAULT_FG: Self = Self([0xfa, 0xfa, 0xf9]);
    pub const DEFAULT_BG: Self = Self([0x18, 0x18, 0x1b]);

    /// Parses `#RGB` or `#RRGGBB` (case-insensitive, optional surrounding ASCII spaces,
    /// zero control characters) into a canonical opaque sRGB color.
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.chars().any(char::is_control) {
            return Err("must be a hex color (#RGB or #RRGGBB)".into());
        }
        let trimmed = raw.trim_matches(' ');
        let Some(digits) = trimmed.strip_prefix('#') else {
            return Err("must be a hex color (#RGB or #RRGGBB)".into());
        };
        let bytes = digits.as_bytes();
        match bytes.len() {
            3 => {
                let r = hex_nibble(bytes[0])?;
                let g = hex_nibble(bytes[1])?;
                let b = hex_nibble(bytes[2])?;
                Ok(Self([(r << 4) | r, (g << 4) | g, (b << 4) | b]))
            }
            6 => {
                let r = (hex_nibble(bytes[0])? << 4) | hex_nibble(bytes[1])?;
                let g = (hex_nibble(bytes[2])? << 4) | hex_nibble(bytes[3])?;
                let b = (hex_nibble(bytes[4])? << 4) | hex_nibble(bytes[5])?;
                Ok(Self([r, g, b]))
            }
            _ => Err("must be a hex color (#RGB or #RRGGBB)".into()),
        }
    }

    pub const fn rgb(self) -> [u8; 3] {
        self.0
    }

    /// Formats as canonical lowercase `#rrggbb`.
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0[0], self.0[1], self.0[2])
    }

    /// WCAG 2.1 relative luminance in `[0.0, 1.0]`.
    pub fn relative_luminance(self) -> f64 {
        0.2126 * srgb_to_linear(self.0[0])
            + 0.7152 * srgb_to_linear(self.0[1])
            + 0.0722 * srgb_to_linear(self.0[2])
    }

    /// WCAG 2.1 contrast ratio in `[1.0, 21.0]`.
    pub fn contrast_ratio(self, other: Self) -> f64 {
        let a = self.relative_luminance();
        let b = other.relative_luminance();
        let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
        (hi + 0.05) / (lo + 0.05)
    }
}

impl fmt::Display for HexColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.0[0], self.0[1], self.0[2])
    }
}

fn hex_nibble(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err("must be a hex color (#RGB or #RRGGBB)".into()),
    }
}

/// Validates a `[ui]` logo color setting and returns its normalized lowercase `#rrggbb` string.
/// Errors are prefixed with `{field}` so Settings API diagnostics bind to the exact field path.
pub(crate) fn validate_logo_color(raw: &str, field: &str) -> Result<String, String> {
    HexColor::parse(raw)
        .map(HexColor::to_hex)
        .map_err(|reason| format!("{field} {reason}"))
}

/// Resolved `(fg, bg)` palette used across all favicon, PWA icon, and manifest routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LogoColors {
    pub fg: HexColor,
    pub bg: HexColor,
}

impl Default for LogoColors {
    fn default() -> Self {
        Self {
            fg: HexColor::DEFAULT_FG,
            bg: HexColor::DEFAULT_BG,
        }
    }
}

impl LogoColors {
    /// Deterministic URL-safe cache-busting token (`<fg6>-<bg6>-<rev>`, lowercase hex).
    pub fn cache_key(self) -> String {
        let [fr, fg, fb] = self.fg.rgb();
        let [br, bg, bb] = self.bg.rgb();
        format!("{fr:02x}{fg:02x}{fb:02x}-{br:02x}{bg:02x}{bb:02x}-{LOGO_ASSET_REV}")
    }

    /// Optional subtle inset border `(rgb, alpha)` for rounded-tile (`any`) icons on extreme
    /// dark or light backgrounds.
    pub fn inset_hairline(self) -> Option<([u8; 3], f32)> {
        let lum = self.bg.relative_luminance();
        if lum < DARK_BG_LUM_MAX {
            Some(([255, 255, 255], DARK_BG_HAIRLINE_ALPHA))
        } else if lum > LIGHT_BG_LUM_MIN {
            Some(([0, 0, 0], LIGHT_BG_HAIRLINE_ALPHA))
        } else {
            None
        }
    }
}

/// Resolves logo colors from a single config path, falling back to defaults if absent or invalid.
pub(crate) fn resolve_logo_colors_from_path(cfg_path: Option<&Path>) -> LogoColors {
    let mut colors = LogoColors::default();
    if let Ok(ui) = crate::settings::load_ui_config(cfg_path) {
        apply_ui_logo_overrides(&mut colors, ui.logo_fg.as_deref(), ui.logo_bg.as_deref());
    }
    colors
}

/// Resolves effective logo colors honoring `bundle -> user -> env -> cli` settings precedence.
pub(crate) fn resolve_server_logo_colors(cfg: &ServerConfig) -> LogoColors {
    let mut colors = LogoColors::default();
    let paths = crate::api_settings::resolve_settings_paths(cfg);
    if let Some(ref bundle) = paths.bundle_path {
        if let Ok(ui) = crate::settings::load_ui_config(Some(bundle)) {
            apply_ui_logo_overrides(&mut colors, ui.logo_fg.as_deref(), ui.logo_bg.as_deref());
        }
    }
    if let Some(ref user) = paths.user_path {
        if let Ok(ui) = crate::settings::load_ui_config(Some(user)) {
            apply_ui_logo_overrides(&mut colors, ui.logo_fg.as_deref(), ui.logo_bg.as_deref());
        }
    } else if paths.bundle_path.is_none() {
        if let Some(ref cp) = cfg.config_path {
            if let Ok(ui) = crate::settings::load_ui_config(Some(cp)) {
                apply_ui_logo_overrides(&mut colors, ui.logo_fg.as_deref(), ui.logo_bg.as_deref());
            }
        }
    }
    for ov in cfg.env_overrides.iter().chain(cfg.cli_overrides.iter()) {
        let Some(raw) = ov.value.as_str() else { continue };
        let Ok(parsed) = HexColor::parse(raw) else { continue };
        match ov.path.as_str() {
            "ui.logo_fg" => colors.fg = parsed,
            "ui.logo_bg" => colors.bg = parsed,
            _ => {}
        }
    }
    colors
}

fn apply_ui_logo_overrides(colors: &mut LogoColors, fg: Option<&str>, bg: Option<&str>) {
    if let Some(parsed) = fg.and_then(|s| HexColor::parse(s).ok()) {
        colors.fg = parsed;
    }
    if let Some(parsed) = bg.and_then(|s| HexColor::parse(s).ok()) {
        colors.bg = parsed;
    }
}

/// Dynamic favicon / PWA icon endpoint variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogoAsset {
    Svg,
    Png192,
    Png512,
    Png512Maskable,
    AppleTouch180,
    FaviconIco,
}

impl LogoAsset {
    pub fn from_path(path: &str) -> Option<Self> {
        match path {
            "/favicon.svg" | "/icon.svg" => Some(Self::Svg),
            "/icon-192.png" => Some(Self::Png192),
            "/icon-512.png" => Some(Self::Png512),
            "/icon-512-maskable.png" => Some(Self::Png512Maskable),
            "/apple-touch-icon.png" => Some(Self::AppleTouch180),
            "/favicon.ico" => Some(Self::FaviconIco),
            _ => None,
        }
    }

    pub const fn content_type(self) -> &'static str {
        match self {
            Self::Svg => "image/svg+xml; charset=utf-8",
            Self::Png192 | Self::Png512 | Self::Png512Maskable | Self::AppleTouch180 => "image/png",
            Self::FaviconIco => "image/x-icon",
        }
    }

    pub const fn is_svg(self) -> bool {
        matches!(self, Self::Svg)
    }

    const fn slot(self) -> usize {
        match self {
            Self::Svg => 0,
            Self::Png192 => 1,
            Self::Png512 => 2,
            Self::Png512Maskable => 3,
            Self::AppleTouch180 => 4,
            Self::FaviconIco => 5,
        }
    }
}

type PaletteEntry = (LogoColors, [Option<Arc<[u8]>>; ASSET_VARIANT_COUNT]);

fn logo_cache() -> &'static Mutex<VecDeque<PaletteEntry>> {
    static CACHE: OnceLock<Mutex<VecDeque<PaletteEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::with_capacity(MAX_CACHED_PALETTES)))
}

/// Renders (or fetches from the bounded in-memory palette cache) the requested logo asset.
pub fn render_logo_asset(asset: LogoAsset, colors: LogoColors) -> Arc<[u8]> {
    let slot = asset.slot();
    {
        let mut cache = lock_or_recover(logo_cache());
        if let Some(pos) = cache.iter().position(|(c, _)| *c == colors) {
            if let Some(bytes) = cache[pos].1[slot].clone() {
                if pos > 0 {
                    if let Some(entry) = cache.remove(pos) {
                        cache.push_front(entry);
                    }
                }
                return bytes;
            }
        }
    }

    let rendered: Arc<[u8]> = match asset {
        LogoAsset::Svg => render_logo_svg(colors).into_bytes().into(),
        LogoAsset::Png192 => render_logo_png(192, colors, TileKind::Rounded).into(),
        LogoAsset::Png512 => render_logo_png(512, colors, TileKind::Rounded).into(),
        LogoAsset::Png512Maskable => render_logo_png(512, colors, TileKind::Maskable).into(),
        LogoAsset::AppleTouch180 => render_logo_png(180, colors, TileKind::Opaque).into(),
        LogoAsset::FaviconIco => render_logo_ico(colors).into(),
    };

    let mut cache = lock_or_recover(logo_cache());
    if let Some(pos) = cache.iter().position(|(c, _)| *c == colors) {
        cache[pos].1[slot] = Some(Arc::clone(&rendered));
        if pos > 0 {
            if let Some(entry) = cache.remove(pos) {
                cache.push_front(entry);
            }
        }
    } else {
        if cache.len() >= MAX_CACHED_PALETTES {
            cache.pop_back();
        }
        let mut slots: [Option<Arc<[u8]>>; ASSET_VARIANT_COUNT] = Default::default();
        slots[slot] = Some(Arc::clone(&rendered));
        cache.push_front((colors, slots));
    }
    rendered
}

/// Renders the self-contained `64x64` monospace lowercase `i` SVG (zero external fonts/styles).
pub fn render_logo_svg(colors: LogoColors) -> String {
    let fg = colors.fg;
    let bg = colors.bg;
    let hairline = match colors.inset_hairline() {
        Some((rgb, alpha)) => {
            let stroke = HexColor(rgb);
            format!(
                "  <defs><clipPath id=\"t\"><rect width=\"64\" height=\"64\" rx=\"14\"/></clipPath></defs>\n\
                 \x20 <rect width=\"64\" height=\"64\" rx=\"14\" fill=\"{bg}\"/>\n\
                 \x20 <rect width=\"64\" height=\"64\" rx=\"14\" fill=\"none\" stroke=\"{stroke}\" stroke-opacity=\"{alpha:.2}\" stroke-width=\"2\" vector-effect=\"non-scaling-stroke\" clip-path=\"url(#t)\"/>\n"
            )
        }
        None => format!("  <rect width=\"64\" height=\"64\" rx=\"14\" fill=\"{bg}\"/>\n"),
    };
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 64 64\" width=\"512\" height=\"512\">\n\
         \x20 <title>Impromptu</title>\n\
         {hairline}\
         \x20 <rect x=\"{LOGO_GLYPH_DOT_X}\" y=\"{LOGO_GLYPH_DOT_Y}\" width=\"{LOGO_GLYPH_DOT_SIZE}\" height=\"{LOGO_GLYPH_DOT_SIZE}\" rx=\"{LOGO_GLYPH_DOT_RX}\" fill=\"{fg}\"/>\n\
         \x20 <path d=\"{LOGO_GLYPH_BODY_PATH}\" fill=\"{fg}\"/>\n\
         </svg>\n"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TileKind {
    /// Full-bleed rounded square with transparent outer corners and optional inset hairline.
    Rounded,
    /// Full-bleed solid opaque square (`apple-touch-icon.png`; OS applies its own corner mask).
    Opaque,
    /// Full-bleed solid opaque square with glyph scaled inside the central 80% safe-zone circle.
    Maskable,
}

#[derive(Debug, Clone, Copy)]
struct Rect {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    r: f32,
}

impl Rect {
    /// Signed distance from `(x, y)` to this axis-aligned rounded rectangle (negative inside).
    #[inline]
    fn sdf(self, x: f32, y: f32) -> f32 {
        let cx = 0.5 * (self.x0 + self.x1);
        let cy = 0.5 * (self.y0 + self.y1);
        let hx = (0.5 * (self.x1 - self.x0) - self.r).max(0.0);
        let hy = (0.5 * (self.y1 - self.y0) - self.r).max(0.0);
        let qx = (x - cx).abs() - hx;
        let qy = (y - cy).abs() - hy;
        let ox = qx.max(0.0);
        let oy = qy.max(0.0);
        (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - self.r
    }
}

#[derive(Debug, Clone, Copy)]
struct HintedGlyph {
    dot: Rect,
    flag: Rect,
    stem: Rect,
    foot: Rect,
}

impl HintedGlyph {
    /// Maps the canonical `64x64` glyph around `(32, 32)` by `scale` into `size x size` pixels
    /// and snaps axis-aligned edges to integer pixel boundaries so straight stems, serifs, and
    /// the tittle never smear across fractional pixels (e.g. `16`, `32`, `48`, `180`, `512`).
    fn for_size(size: u32, scale: f32) -> Self {
        let s = size as f32;
        let k = (s / CANVAS) * scale;
        let half = s * 0.5;
        let map = |v: f32| half + (v - CANVAS_HALF) * k;

        let stem_w = ((STEM_BOX.x1 - STEM_BOX.x0) * k).round_ties_even().max(2.0);
        let stem_cx = map(0.5 * (STEM_BOX.x0 + STEM_BOX.x1));
        // `round_ties_even` keeps `32x32` (`14.5 -> 14`) balanced instead of over-shifting right
        // by a full `+2` units on the `64` grid, while `>= 48` preserve the `+1` optical offset.
        let sx0 = (stem_cx - 0.5 * stem_w).round_ties_even();
        let sx1 = sx0 + stem_w;

        let flag_wing = ((STEM_BOX.x0 - FLAG_BOX.x0) * k).round_ties_even().max(1.0);
        let foot_wing = ((STEM_BOX.x0 - FOOT_BOX.x0) * k).round_ties_even().max(1.0);
        let fx0 = sx0 - flag_wing;
        let bx0 = sx0 - foot_wing;
        let bx1 = sx1 + foot_wing;

        let dot_h = ((DOT_BOX.y1 - DOT_BOX.y0) * k).round_ties_even().max(2.0);
        let dy0 = map(DOT_BOX.y0).round_ties_even();
        let dy1 = dy0 + dot_h;

        let serif_h = ((FLAG_BOX.y1 - FLAG_BOX.y0) * k).round_ties_even().max(1.0);
        let gap = ((FLAG_BOX.y0 - DOT_BOX.y1) * k).round_ties_even().max(1.0);
        let fy0 = dy1 + gap;
        let fy1 = fy0 + serif_h;

        let by1 = map(FOOT_BOX.y1).round_ties_even().max(fy1 + 1.0 + serif_h);
        let by0 = by1 - serif_h;

        // Keep tiny `<= 3px` tittles (e.g. `16x16`) sharp so corners do not wash out to gray.
        let dot_r = if stem_w.min(dot_h) <= 3.0 {
            0.0
        } else {
            DOT_BOX.r * k
        };
        Self {
            dot: Rect { x0: sx0, y0: dy0, x1: sx1, y1: dy1, r: dot_r },
            flag: Rect { x0: fx0, y0: fy0, x1: sx1, y1: fy1, r: 0.0 },
            stem: Rect { x0: sx0, y0: fy0, x1: sx1, y1: by1, r: 0.0 },
            foot: Rect { x0: bx0, y0: by0, x1: bx1, y1: by1, r: 0.0 },
        }
    }

    #[inline]
    fn sdf(self, x: f32, y: f32) -> f32 {
        self.dot
            .sdf(x, y)
            .min(self.flag.sdf(x, y))
            .min(self.stem.sdf(x, y))
            .min(self.foot.sdf(x, y))
    }
}

/// Computes anti-aliased pixel coverage in `[0.0, 1.0]` using an SDF fast-path for strictly
/// interior/exterior pixels and `8x8` (64-sample) supersampling along the 1px boundary band.
#[inline]
fn pixel_coverage(px: u32, py: u32, sdf_px: impl Fn(f32, f32) -> f32) -> f32 {
    let cx = px as f32 + 0.5;
    let cy = py as f32 + 0.5;
    let d = sdf_px(cx, cy);
    // Half-diagonal of a unit pixel is sqrt(2)/2 ~= 0.7071.
    if d <= -0.75 {
        return 1.0;
    }
    if d >= 0.75 {
        return 0.0;
    }
    let mut hits = 0u32;
    let base_x = px as f32;
    let base_y = py as f32;
    for sy in 0..8 {
        let y = base_y + (sy as f32 + 0.5) * 0.125;
        for sx in 0..8 {
            let x = base_x + (sx as f32 + 0.5) * 0.125;
            if sdf_px(x, y) <= 0.0 {
                hits += 1;
            }
        }
    }
    hits as f32 / 64.0
}

#[inline]
fn srgb_norm_to_linear(c: f64) -> f64 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn srgb_to_linear(channel: u8) -> f64 {
    srgb_norm_to_linear(f64::from(channel) / 255.0)
}

#[inline]
fn linear_to_srgb_u8(c: f64) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

#[inline]
fn blend_channel(dst: f32, src: f32, alpha: f32) -> f32 {
    dst + (src - dst) * alpha
}

#[inline]
fn to_u8(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

fn render_logo_png(size: u32, colors: LogoColors, kind: TileKind) -> Vec<u8> {
    let s = size as f32;
    let px_per_unit = s / CANVAS;
    let glyph_scale = if kind == TileKind::Maskable {
        MASKABLE_GLYPH_SCALE
    } else {
        1.0
    };
    let glyph = HintedGlyph::for_size(size, glyph_scale);
    let outer_rect = Rect {
        x0: 0.0,
        y0: 0.0,
        x1: s,
        y1: s,
        r: TILE_RADIUS * px_per_unit,
    };
    let hairline = if kind == TileKind::Rounded {
        colors.inset_hairline()
    } else {
        None
    };
    let border_px = (s / 256.0).clamp(1.0, 2.0);
    let inner_rect = Rect {
        x0: border_px,
        y0: border_px,
        x1: s - border_px,
        y1: s - border_px,
        r: (outer_rect.r - border_px).max(0.0),
    };

    let fg_u8 = colors.fg.rgb();
    let fg_lin = fg_u8.map(srgb_to_linear);
    let [br, bg, bb] = colors.bg.rgb().map(f32::from);

    let stride = (size as usize) * 4 + 1;
    let mut scanlines = vec![0u8; stride * (size as usize)];

    for py in 0..size {
        let row = &mut scanlines[(py as usize) * stride..(py as usize + 1) * stride];
        row[0] = 0; // PNG filter type 0 (None); flat regions compress cleanly with zlib.
        for px in 0..size {
            let outer_cov = if kind == TileKind::Rounded {
                pixel_coverage(px, py, |x, y| outer_rect.sdf(x, y))
            } else {
                1.0
            };
            let off = 1 + (px as usize) * 4;
            if outer_cov == 0.0 {
                continue;
            }
            let mut r = br;
            let mut g = bg;
            let mut b = bb;

            if let Some((hrgb, halpha)) = hairline {
                let inner_cov = pixel_coverage(px, py, |x, y| inner_rect.sdf(x, y));
                let ring_cov = (outer_cov - inner_cov).max(0.0);
                if ring_cov > 0.0 {
                    // Match browser SVG sRGB compositing for the translucent inset hairline.
                    let frac = (ring_cov / outer_cov).min(1.0) * halpha;
                    r = blend_channel(r, f32::from(hrgb[0]), frac);
                    g = blend_channel(g, f32::from(hrgb[1]), frac);
                    b = blend_channel(b, f32::from(hrgb[2]), frac);
                }
            }

            let g_cov = pixel_coverage(px, py, |x, y| glyph.sdf(x, y));
            let (ro, go, bo) = if g_cov >= 1.0 {
                (fg_u8[0], fg_u8[1], fg_u8[2])
            } else if g_cov > 0.0 {
                // Blend curved glyph boundary coverage in linear light to avoid dark AA halos.
                let a = f64::from(g_cov);
                let dr = srgb_norm_to_linear(f64::from(r) / 255.0);
                let dg = srgb_norm_to_linear(f64::from(g) / 255.0);
                let db = srgb_norm_to_linear(f64::from(b) / 255.0);
                (
                    linear_to_srgb_u8(dr + (fg_lin[0] - dr) * a),
                    linear_to_srgb_u8(dg + (fg_lin[1] - dg) * a),
                    linear_to_srgb_u8(db + (fg_lin[2] - db) * a),
                )
            } else {
                (to_u8(r), to_u8(g), to_u8(b))
            };

            row[off] = ro;
            row[off + 1] = go;
            row[off + 2] = bo;
            row[off + 3] = to_u8(outer_cov * 255.0);
        }
    }

    encode_png_rgba(size, &scanlines)
}

fn encode_png_rgba(size: u32, filtered_scanlines: &[u8]) -> Vec<u8> {
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&size.to_be_bytes());
    ihdr[4..8].copy_from_slice(&size.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // color type: RGBA
    // compression=0, filter=0, interlace=0

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(filtered_scanlines)
        .expect("zlib write to Vec cannot fail");
    let idat = encoder.finish().expect("zlib finish to Vec cannot fail");

    let mut out = Vec::with_capacity(PNG_SIGNATURE.len() + 25 + 12 + idat.len() + 12);
    out.extend_from_slice(&PNG_SIGNATURE);
    write_png_chunk(&mut out, b"IHDR", &ihdr);
    write_png_chunk(&mut out, b"IDAT", &idat);
    write_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = Crc::new();
    crc.update(kind);
    crc.update(data);
    out.extend_from_slice(&crc.sum().to_be_bytes());
}

/// Encodes a multi-resolution `favicon.ico` embedding 16..=256 RGBA PNG frames for high-DPI
/// clients that fall back to `/favicon.ico`.
fn render_logo_ico(colors: LogoColors) -> Vec<u8> {
    let images: Vec<(u32, Vec<u8>)> = ICO_SIZES
        .iter()
        .map(|&sz| (sz, render_logo_png(sz, colors, TileKind::Rounded)))
        .collect();
    let header_len = 6 + images.len() * 16;
    let total_len = header_len + images.iter().map(|(_, b)| b.len()).sum::<usize>();
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: ICO
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());

    let mut offset = header_len as u32;
    for (sz, bytes) in &images {
        debug_assert!(*sz <= 256);
        let dim = if *sz == 256 { 0 } else { *sz as u8 }; // ICO encodes 256px as 0.
        out.push(dim);
        out.push(dim);
        out.push(0); // color count (0 = >= 256)
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // color planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += bytes.len() as u32;
    }
    for (_, bytes) in &images {
        out.extend_from_slice(bytes);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::ZlibDecoder;
    use std::io::Read;

    fn decode_png_rgba(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
        assert!(bytes.starts_with(&PNG_SIGNATURE), "missing PNG signature");
        let mut pos = PNG_SIGNATURE.len();
        let mut dims = None;
        let mut idat = Vec::new();
        let mut saw_iend = false;
        while pos < bytes.len() {
            let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
            let kind: [u8; 4] = bytes[pos + 4..pos + 8].try_into().unwrap();
            let data = &bytes[pos + 8..pos + 8 + len];
            let expected_crc =
                u32::from_be_bytes(bytes[pos + 8 + len..pos + 12 + len].try_into().unwrap());
            let mut crc = Crc::new();
            crc.update(&kind);
            crc.update(data);
            assert_eq!(crc.sum(), expected_crc, "bad CRC for chunk {kind:?}");
            match &kind {
                b"IHDR" => {
                    assert_eq!(len, 13);
                    let w = u32::from_be_bytes(data[0..4].try_into().unwrap());
                    let h = u32::from_be_bytes(data[4..8].try_into().unwrap());
                    assert_eq!((data[8], data[9], data[10], data[11], data[12]), (8, 6, 0, 0, 0));
                    dims = Some((w, h));
                }
                b"IDAT" => idat.extend_from_slice(data),
                b"IEND" => {
                    assert_eq!(len, 0);
                    saw_iend = true;
                }
                other => panic!("unexpected PNG chunk {other:?}"),
            }
            pos += 12 + len;
        }
        assert!(saw_iend, "missing IEND");
        let (w, h) = dims.expect("missing IHDR");
        let mut raw = Vec::new();
        ZlibDecoder::new(&idat[..]).read_to_end(&mut raw).unwrap();
        let stride = (w as usize) * 4 + 1;
        assert_eq!(raw.len(), stride * (h as usize));
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as usize {
            assert_eq!(raw[y * stride], 0, "expected filter 0");
            rgba.extend_from_slice(&raw[y * stride + 1..(y + 1) * stride]);
        }
        (w, h, rgba)
    }

    fn pixel(rgba: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    }

    #[test]
    fn hex_color_parses_normalizes_and_rejects_injection() {
        assert_eq!(HexColor::parse("#abc").unwrap().to_hex(), "#aabbcc");
        assert_eq!(HexColor::parse("#0F8").unwrap().to_hex(), "#00ff88");
        assert_eq!(HexColor::parse("  #FaFaF9 ").unwrap().to_hex(), "#fafaf9");
        assert_eq!(HexColor::parse(DEFAULT_LOGO_FG).unwrap(), HexColor::DEFAULT_FG);
        assert_eq!(HexColor::parse(DEFAULT_LOGO_BG).unwrap(), HexColor::DEFAULT_BG);

        for bad in [
            "",
            "   ",
            "#",
            "#12",
            "#1234",
            "#12345",
            "#1234567",
            "#12345678",
            "18181b",
            "#gggggg",
            "red",
            "rgb(24,24,27)",
            "url(#x)",
            "\"><script>alert(1)</script>",
            "#fff\" onload=\"alert(1)",
            "#fff\n",
            "#fff\0",
            "#fff\t",
            "var(--imp-fg)",
        ] {
            assert!(HexColor::parse(bad).is_err(), "expected {bad:?} to be rejected");
        }
    }

    #[test]
    fn default_palette_is_wcag_aaa_and_hairline_tracks_luminance() {
        let def = LogoColors::default();
        let ratio = def.fg.contrast_ratio(def.bg);
        assert!(ratio >= 16.0, "expected >= 16:1 default contrast, got {ratio}");
        assert_eq!(def.cache_key(), "fafaf9-18181b-r2");
        assert_eq!(def.inset_hairline(), Some(([255, 255, 255], DARK_BG_HAIRLINE_ALPHA)));

        let light = LogoColors {
            fg: HexColor::DEFAULT_BG,
            bg: HexColor::DEFAULT_FG,
        };
        assert_eq!(light.inset_hairline(), Some(([0, 0, 0], LIGHT_BG_HAIRLINE_ALPHA)));

        let mid = LogoColors {
            fg: HexColor::parse("#ffffff").unwrap(),
            bg: HexColor::parse("#3b82f6").unwrap(),
        };
        assert_eq!(mid.inset_hairline(), None);
    }

    #[test]
    fn svg_png_maskable_apple_touch_and_ico_match_palette_and_safe_zone() {
        let custom = LogoColors {
            fg: HexColor::parse("#f8e16c").unwrap(),
            bg: HexColor::parse("#102542").unwrap(),
        };
        let fg_rgba = [0xf8, 0xe1, 0x6c, 255];
        let bg_rgba = [0x10, 0x25, 0x42, 255];

        let svg_bytes = render_logo_asset(LogoAsset::Svg, custom);
        let svg = std::str::from_utf8(&svg_bytes).unwrap();
        assert!(svg.contains("fill=\"#f8e16c\""));
        assert!(svg.contains("fill=\"#102542\""));
        assert!(svg.contains("<rect x=\"29\" y=\"11\" width=\"8\" height=\"8\" rx=\"2\""));
        assert!(svg.contains(LOGO_GLYPH_BODY_PATH));
        assert!(!svg.contains("@font-face") && !svg.contains("<text") && !svg.contains("<script"));

        for (asset, expected_sz, rounded) in [
            (LogoAsset::Png192, 192u32, true),
            (LogoAsset::Png512, 512u32, true),
            (LogoAsset::AppleTouch180, 180u32, false),
        ] {
            let bytes = render_logo_asset(asset, custom);
            let (w, h, rgba) = decode_png_rgba(&bytes);
            assert_eq!((w, h), (expected_sz, expected_sz));
            let corner = pixel(&rgba, w, 0, 0);
            if rounded {
                assert_eq!(corner[3], 0, "{asset:?} corner must be transparent");
                // Dark bg gets a subtle lightened flush inset hairline along top edge.
                let edge = pixel(&rgba, w, w / 2, 0);
                assert_eq!(edge[3], 255);
                assert!(edge[0] > bg_rgba[0] && edge[1] > bg_rgba[1] && edge[2] > bg_rgba[2]);
            } else {
                assert_eq!(corner, bg_rgba, "{asset:?} corner must be opaque bg");
            }
            // Interior bg, dot center (33,15), gap (33,21), stem center (33,36), flag/foot wings.
            assert_eq!(pixel(&rgba, w, w * 10 / 64, h / 2), bg_rgba, "{asset:?} bg");
            assert_eq!(pixel(&rgba, w, w * 33 / 64, h * 15 / 64), fg_rgba, "{asset:?} dot");
            assert_eq!(pixel(&rgba, w, w * 33 / 64, h * 21 / 64), bg_rgba, "{asset:?} dot-stem gap");
            assert_eq!(pixel(&rgba, w, w * 33 / 64, h * 36 / 64), fg_rgba, "{asset:?} stem");
            assert_eq!(pixel(&rgba, w, w * 23 / 64, h * 27 / 64), fg_rgba, "{asset:?} top flag");
            assert_eq!(pixel(&rgba, w, w * 43 / 64, h * 27 / 64), bg_rgba, "{asset:?} no right flag");
            assert_eq!(pixel(&rgba, w, w * 23 / 64, h * 46 / 64), fg_rgba, "{asset:?} left foot");
            assert_eq!(pixel(&rgba, w, w * 43 / 64, h * 46 / 64), fg_rgba, "{asset:?} right foot");
        }

        // Maskable 512x512: opaque everywhere, every non-bg pixel strictly inside both the W3C
        // 80% safe-zone circle (r = 0.40) and Android's 66/108 adaptive-icon circle (r = 33/108).
        let mask_bytes = render_logo_asset(LogoAsset::Png512Maskable, custom);
        let (mw, mh, mrgba) = decode_png_rgba(&mask_bytes);
        assert_eq!((mw, mh), (512, 512));
        assert_eq!(pixel(&mrgba, mw, 0, 0), bg_rgba);
        assert_eq!(pixel(&mrgba, mw, 256, 256), fg_rgba);
        let safe_r = (33.0 / 108.0) * 512.0_f64;
        assert!(safe_r < 0.40 * 512.0_f64);
        for y in 0..mh {
            for x in 0..mw {
                let p = pixel(&mrgba, mw, x, y);
                assert_eq!(p[3], 255, "maskable pixel ({x},{y}) must be opaque");
                if p != bg_rgba {
                    let dx = f64::from(x) + 0.5 - 256.0;
                    let dy = f64::from(y) + 0.5 - 256.0;
                    let dist = dx.hypot(dy);
                    assert!(
                        dist < safe_r,
                        "maskable glyph pixel ({x},{y}) at dist {dist:.2} outside safe radius {safe_r}"
                    );
                }
            }
        }

        // Multi-size ICO (16, 32, 48, 64, 128, 256).
        let ico = render_logo_asset(LogoAsset::FaviconIco, custom);
        assert_eq!(&ico[0..6], &[0, 0, 1, 0, ICO_SIZES.len() as u8, 0]);
        for (idx, expected_sz) in ICO_SIZES.into_iter().enumerate() {
            let e = &ico[6 + idx * 16..6 + (idx + 1) * 16];
            let expected_dim = if expected_sz == 256 { 0 } else { expected_sz as u8 };
            assert_eq!(e[0], expected_dim);
            assert_eq!(e[1], expected_dim);
            let len = u32::from_le_bytes(e[8..12].try_into().unwrap()) as usize;
            let off = u32::from_le_bytes(e[12..16].try_into().unwrap()) as usize;
            let (iw, ih, irgba) = decode_png_rgba(&ico[off..off + len]);
            assert_eq!((iw, ih), (expected_sz, expected_sz));
            assert_eq!(pixel(&irgba, iw, 0, 0)[3], 0);
            assert_eq!(pixel(&irgba, iw, iw / 2, ih * 36 / 64), fg_rgba);
            assert_eq!(pixel(&irgba, iw, iw * 10 / 64, ih / 2), bg_rgba);
        }
    }

    #[test]
    fn glyph_is_optically_centered_and_straight_edges_are_pixel_crisp() {
        let colors = LogoColors::default();
        let fg_rgba = [0xfa, 0xfa, 0xf9, 255];
        let bg_rgba = [0x18, 0x18, 0x1b, 255];
        let bg_lin = srgb_to_linear(bg_rgba[0]);
        let fg_lin = srgb_to_linear(fg_rgba[0]);

        // Linear-light 50% midpoint maps to ~188 sRGB, not dark gamma-space 128.
        assert!((186..=190).contains(&linear_to_srgb_u8(0.5)));

        for (sz, kind) in [
            (16u32, TileKind::Rounded),
            (32, TileKind::Rounded),
            (48, TileKind::Rounded),
            (64, TileKind::Rounded),
            (128, TileKind::Rounded),
            (180, TileKind::Opaque),
            (192, TileKind::Rounded),
            (256, TileKind::Rounded),
            (512, TileKind::Rounded),
            (512, TileKind::Maskable),
        ] {
            let scale = if kind == TileKind::Maskable { MASKABLE_GLYPH_SCALE } else { 1.0 };
            let hinted = HintedGlyph::for_size(sz, scale);
            let (w, h, rgba) = decode_png_rgba(&render_logo_png(sz, colors, kind));
            assert_eq!((w, h), (sz, sz));

            // Exclude the outer 10% ring so the rounded-tile inset hairline is ignored.
            let pad = (sz / 10).max(2);
            let mut mass = 0.0_f64;
            let mut sx = 0.0_f64;
            let mut sy = 0.0_f64;
            let (mut min_x, mut max_x, mut min_y, mut max_y) = (sz, 0u32, sz, 0u32);
            let mut body_partial = 0usize;
            let mut dot_partial_levels = std::collections::BTreeSet::new();
            let mut dot_max_r = 0.0_f64;
            let mut foot_max_r = 0.0_f64;
            let half = f64::from(sz) * 0.5;

            for y in pad..sz - pad {
                for x in pad..sz - pad {
                    let p = pixel(&rgba, w, x, y);
                    if p == bg_rgba {
                        continue;
                    }
                    let cov = ((srgb_to_linear(p[0]) - bg_lin) / (fg_lin - bg_lin)).clamp(0.0, 1.0);
                    let px_c = f64::from(x) + 0.5;
                    let py_c = f64::from(y) + 0.5;
                    mass += cov;
                    sx += cov * px_c;
                    sy += cov * py_c;
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                    let dist = (px_c - half).hypot(py_c - half);
                    if (y as f32) < hinted.flag.y0 {
                        dot_max_r = dot_max_r.max(dist);
                        if p != fg_rgba {
                            dot_partial_levels.insert(p[0]);
                        }
                    } else {
                        foot_max_r = foot_max_r.max(dist);
                        if p != fg_rgba {
                            body_partial += 1;
                        }
                    }
                }
            }

            assert_eq!(
                body_partial, 0,
                "{sz}x{sz} {kind:?} glyph body must have zero fuzzy subpixel edge pixels"
            );
            // Clear >= 1px gap between tittle dot and flag, and >= 1px waist between flag and foot.
            assert!(hinted.flag.y0 - hinted.dot.y1 >= 1.0, "{sz}x{sz} dot-flag gap");
            assert!(hinted.foot.y0 - hinted.flag.y1 >= 1.0, "{sz}x{sz} stem waist");

            if sz == 16 {
                assert!(dot_partial_levels.is_empty(), "16x16 tittle dot must stay pixel-crisp");
            }
            if sz == 32 {
                assert_eq!(min_x, sz - 1 - max_x, "32x32 must not over-shift right by a full pixel");
            }
            if sz == 512 && kind == TileKind::Rounded {
                assert!(
                    dot_partial_levels.len() >= 10,
                    "512x512 dot corners should have smooth 8x8 AA, got {} levels",
                    dot_partial_levels.len()
                );
            }
            if sz >= 64 {
                let to64 = 64.0 / f64::from(sz);
                let cx = (sx / mass) * to64;
                let cy = (sy / mass) * to64;
                let bbox_cy = 0.5 * f64::from(min_y + max_y + 1) * to64;
                let opt_y = 0.5 * (cy + bbox_cy);
                assert!(
                    (cx - 32.0).abs() <= 0.25,
                    "{sz}x{sz} {kind:?} horizontal ink centroid {cx:.3} not centered on 32"
                );
                assert!(
                    (opt_y - 32.0).abs() <= 0.35,
                    "{sz}x{sz} {kind:?} vertical optical center {opt_y:.3} not centered on 32"
                );
                // Asymmetric optical margins counterbalance left-only flag and heavier bottom foot.
                let (margin_l, margin_r) = (min_x, sz - 1 - max_x);
                let (margin_t, margin_b) = (min_y, sz - 1 - max_y);
                assert!(margin_l > margin_r, "{sz}x{sz} expected left margin > right margin");
                assert!(margin_b > margin_t, "{sz}x{sz} expected bottom margin > top margin");
                // Balanced radial clearance inside circular masks (dot vs. wider foot corners).
                let rad_diff = (dot_max_r - foot_max_r).abs() * to64;
                assert!(
                    rad_diff <= 1.0,
                    "{sz}x{sz} {kind:?} dot/foot radial imbalance {rad_diff:.2} on 64-grid"
                );
            }
        }
    }

    #[test]
    fn cache_is_bounded_and_returns_consistent_bytes() {
        for i in 0u8..8 {
            let c = LogoColors {
                fg: HexColor([i, 0xaa, 0xbb]),
                bg: HexColor([0x11, 0x22, i]),
            };
            let first = render_logo_asset(LogoAsset::Svg, c);
            let second = render_logo_asset(LogoAsset::Svg, c);
            assert!(Arc::ptr_eq(&first, &second));
        }
        assert!(lock_or_recover(logo_cache()).len() <= MAX_CACHED_PALETTES);
    }
}
