//! Deterministic, font-independent Concept B5 Prompt-Cursor `i` logo renderer (SVG, PNG, ICO)
//! and strictly validated `#RGB` / `#RRGGBB` color types for `[ui].logo_{fg,bg,accent}`.

use crate::ServerConfig;
use flate2::write::ZlibEncoder;
use flate2::{Compression, Crc};
use impromptu_core::lock_or_recover;
use std::collections::VecDeque;
use std::fmt;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

// Static default colorway (Concept B5 · M2 Pure Mono Dark, 17.0:1 WCAG AAA; `DEFAULT_LOGO_ACCENT`
// equals `DEFAULT_LOGO_FG` for solid monochrome cursor, customizable via `[ui].logo_accent`).
pub const DEFAULT_LOGO_FG: &str = "#fafaf9";
pub const DEFAULT_LOGO_BG: &str = "#18181b";
pub const DEFAULT_LOGO_ACCENT: &str = "#fafaf9";

/// Cache-busting geometry/rasterization revision appended to [`LogoColors::cache_key`] so
/// browsers and installed PWAs evict previously cached icons whenever the glyph or renderer changes.
pub const LOGO_ASSET_REV: &str = "r3";

/// Canonical `64x64` vector canvas side length.
const CANVAS: f32 = 64.0;
const CANVAS_HALF: f32 = 32.0;
const TILE_RADIUS: f32 = 14.0;
/// `0.75 * (512 / 64) = 6.0` exact pixels per unit on the `512x512` maskable tile (`26.6% >= 20%`
/// top/bottom safe padding, `> 40%` left/right padding), keeping the glyph well inside both the
/// W3C 80% safe-zone circle and Android's 61.1% (`66/108`) adaptive-icon circle.
const MASKABLE_GLYPH_SCALE: f32 = 0.75;

/// Luminance thresholds for adding a subtle flush inset hairline so very dark or very light
/// tiles remain distinct against dark (`#121212`) and white browser tab strips.
const DARK_BG_LUM_MAX: f64 = 0.15;
const LIGHT_BG_LUM_MIN: f64 = 0.72;
const DARK_BG_HAIRLINE_ALPHA: f32 = 0.16;
const LIGHT_BG_HAIRLINE_ALPHA: f32 = 0.14;

/// Concept B5 Prompt-Cursor `i` geometry on the canonical `64x64` grid (`1 unit = 16px` on the
/// `1024x1024` B5 reference), mod-4 aligned so `16x16` (`/ 4`), `32x32` (`/ 2`), `64x64`,
/// `192x192`, `512x512`, and `512x512` maskable (`6 px/unit`) land on exact integer pixel
/// boundaries with symmetric vertical margins (`12` top, `12` bottom; centered on `y = 32`):
/// - solid block-cursor tittle (`accent`): `28..36 x 12..20` (`rx=1.25`, `r=20` on `1024x1024`)
/// - cursor-to-stem gap: `4` (`y = 20..24`, `64px` on `1024x1024`, exact `1px` at `16x16`)
/// - monospace top-left flag (`fg`): `24..36 x 24..30` (`4`-unit / `64px` left overhang)
/// - clean footless vertical stem (`fg`): `28..36 x 24..52`
pub(crate) const LOGO_GLYPH_BODY_PATH: &str = "M24 24H36V52H28V30H24Z";
pub(crate) const LOGO_GLYPH_DOT_X: u32 = 28;
pub(crate) const LOGO_GLYPH_DOT_Y: u32 = 12;
pub(crate) const LOGO_GLYPH_DOT_SIZE: u32 = 8;
pub(crate) const LOGO_GLYPH_DOT_RX: &str = "1.25";
const DOT_RX_UNITS: f32 = 1.25;
const DOT_BOX: Rect = Rect {
    x0: LOGO_GLYPH_DOT_X as f32,
    y0: LOGO_GLYPH_DOT_Y as f32,
    x1: (LOGO_GLYPH_DOT_X + LOGO_GLYPH_DOT_SIZE) as f32,
    y1: (LOGO_GLYPH_DOT_Y + LOGO_GLYPH_DOT_SIZE) as f32,
    r: DOT_RX_UNITS,
};
const FLAG_BOX: Rect = Rect { x0: 24.0, y0: 24.0, x1: 36.0, y1: 30.0, r: 0.0 };
const STEM_BOX: Rect = Rect { x0: 28.0, y0: 24.0, x1: 36.0, y1: 52.0, r: 0.0 };
const ICO_SIZES: [u32; 6] = [16, 32, 48, 64, 128, 256];

const MAX_CACHED_PALETTES: usize = 8;
const ASSET_VARIANT_COUNT: usize = 6;
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

/// Strictly validated opaque sRGB color. Because the inner bytes are private and formatting
/// only ever emits lowercase `#rrggbb`, SVG/HTML/URL injection is structurally impossible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HexColor([u8; 3]);

impl HexColor {
    pub const DEFAULT_FG: Self = Self::from_hex_const(DEFAULT_LOGO_FG);
    pub const DEFAULT_BG: Self = Self::from_hex_const(DEFAULT_LOGO_BG);
    pub const DEFAULT_ACCENT: Self = Self::from_hex_const(DEFAULT_LOGO_ACCENT);

    const fn from_hex_const(raw: &str) -> Self {
        let b = raw.as_bytes();
        assert!(b.len() == 7 && b[0] == b'#', "default logo color must be #rrggbb");
        Self([
            (hex_nibble_const(b[1]) << 4) | hex_nibble_const(b[2]),
            (hex_nibble_const(b[3]) << 4) | hex_nibble_const(b[4]),
            (hex_nibble_const(b[5]) << 4) | hex_nibble_const(b[6]),
        ])
    }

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

const fn hex_nibble_const(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        _ => panic!("default logo color must use lowercase hex digits"),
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

/// Resolved `(fg, bg, accent)` palette used across all favicon, PWA icon, and manifest routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LogoColors {
    pub fg: HexColor,
    pub bg: HexColor,
    pub accent: HexColor,
}

impl Default for LogoColors {
    fn default() -> Self {
        Self {
            fg: HexColor::DEFAULT_FG,
            bg: HexColor::DEFAULT_BG,
            accent: HexColor::DEFAULT_ACCENT,
        }
    }
}

impl LogoColors {
    /// Deterministic URL-safe cache-busting token (`<fg6>-<bg6>-<accent6>-<rev>`, lowercase hex).
    pub fn cache_key(self) -> String {
        let [fr, fg, fb] = self.fg.rgb();
        let [br, bg, bb] = self.bg.rgb();
        let [ar, ag, ab] = self.accent.rgb();
        format!("{fr:02x}{fg:02x}{fb:02x}-{br:02x}{bg:02x}{bb:02x}-{ar:02x}{ag:02x}{ab:02x}-{LOGO_ASSET_REV}")
    }

    /// Parses a strict lowercase `<fg6>-<bg6>-<accent6>-<LOGO_ASSET_REV>` `v` query parameter on
    /// `/favicon.svg` so the live theme-reactive browser tab icon updates synchronously across
    /// built-in and custom themes with zero unvalidated string interpolation and zero XSS surface.
    pub(crate) fn from_favicon_query(query: Option<&str>) -> Option<Self> {
        let q = query?;
        let token = q.split('&').find_map(|pair| pair.strip_prefix("v="))?;
        let prefix = token.strip_suffix(LOGO_ASSET_REV)?.strip_suffix('-')?;
        let mut parts = prefix.split('-');
        let (fg_s, bg_s, acc_s) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let parse_lower6 = |s: &str| -> Option<HexColor> {
            let b = s.as_bytes();
            if b.len() != 6 || !b.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
                return None;
            }
            Some(HexColor([
                (hex_nibble(b[0]).ok()? << 4) | hex_nibble(b[1]).ok()?,
                (hex_nibble(b[2]).ok()? << 4) | hex_nibble(b[3]).ok()?,
                (hex_nibble(b[4]).ok()? << 4) | hex_nibble(b[5]).ok()?,
            ]))
        };
        Some(Self {
            fg: parse_lower6(fg_s)?,
            bg: parse_lower6(bg_s)?,
            accent: parse_lower6(acc_s)?,
        })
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

/// Explicit per-channel `[ui].logo_{fg,bg,accent}` user overrides (before falling back to defaults
/// or the active UI theme on the live web surface).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(crate) struct LogoColorOverrides {
    pub fg: Option<HexColor>,
    pub bg: Option<HexColor>,
    pub accent: Option<HexColor>,
}

impl LogoColorOverrides {
    /// Resolves effective logo colors. When `logo_fg` is overridden and `logo_accent` is unset,
    /// the monochrome cursor tracks `fg` (so e.g. `logo_fg = "#18181b", logo_bg = "#fafaf9"` yields
    /// crisp Pure Mono Light instead of stranding a `#fafaf9` cursor on a `#fafaf9` tile).
    pub(crate) fn resolve(self) -> LogoColors {
        let def = LogoColors::default();
        let fg = self.fg.unwrap_or(def.fg);
        let bg = self.bg.unwrap_or(def.bg);
        let accent = self
            .accent
            .unwrap_or(if self.fg.is_some() && def.accent == def.fg { fg } else { def.accent });
        LogoColors { fg, bg, accent }
    }

    /// Emits strictly validated ` data-logo-override-{fg,bg,accent}="#rrggbb"` attributes for
    /// frame-0 client hydration (empty string when no explicit overrides are configured).
    pub(crate) fn html_data_attrs(self) -> String {
        let mut out = String::new();
        if let Some(fg) = self.fg {
            out.push_str(&format!(" data-logo-override-fg=\"{fg}\""));
        }
        if let Some(bg) = self.bg {
            out.push_str(&format!(" data-logo-override-bg=\"{bg}\""));
        }
        if let Some(accent) = self.accent {
            out.push_str(&format!(" data-logo-override-accent=\"{accent}\""));
        }
        out
    }

    /// Resolves live theme-reactive monochrome web mark and tab-favicon colors for a built-in UI
    /// theme, matching `@imp/theme`'s `resolveThemeLogoColors` bit-for-bit so SSR frame 0 never
    /// flickers. `default` dark is exact M2 Pure Mono Dark (`#18181b` / `#fafaf9`); `default`
    /// light is its exact M1 Pure Mono Light inverse (`#fafaf9` / `#18181b`); other themes use
    /// their active `--imp-bg` + `--imp-fg`; explicit `ui.logo_{fg,bg,accent}` overrides win per
    /// channel.
    pub(crate) fn resolve_for_theme(self, theme: &str, scheme: &str, contrast: &str) -> LogoColors {
        let (base_fg, base_bg) = match (theme, scheme, contrast) {
            (_, "dark", "more") => {
                (HexColor::from_hex_const("#ffffff"), HexColor::from_hex_const("#000000"))
            }
            (_, "light", "more") => {
                (HexColor::from_hex_const("#000000"), HexColor::from_hex_const("#f2f2f2"))
            }
            ("default", "light", _) => (HexColor::DEFAULT_BG, HexColor::DEFAULT_FG),
            ("default", _, _) => (HexColor::DEFAULT_FG, HexColor::DEFAULT_BG),
            ("warm-paper", "light", _) => {
                (HexColor::from_hex_const("#1f1610"), HexColor::from_hex_const("#efe9e0"))
            }
            ("warm-paper", _, _) => {
                (HexColor::from_hex_const("#efeae2"), HexColor::from_hex_const("#0e0a07"))
            }
            ("terminal", "light", _) => {
                (HexColor::from_hex_const("#0d1715"), HexColor::from_hex_const("#e7ecea"))
            }
            ("terminal", _, _) => {
                (HexColor::from_hex_const("#e5edea"), HexColor::from_hex_const("#050907"))
            }
            ("terminal-one-dark", "light", _) => {
                (HexColor::from_hex_const("#14171e"), HexColor::from_hex_const("#e9eaed"))
            }
            ("terminal-one-dark", _, _) => {
                (HexColor::from_hex_const("#f1f3f8"), HexColor::from_hex_const("#21252b"))
            }
            (_, "light", _) => (HexColor::DEFAULT_BG, HexColor::DEFAULT_FG),
            _ => (HexColor::DEFAULT_FG, HexColor::DEFAULT_BG),
        };
        let fg = self.fg.unwrap_or(base_fg);
        let bg = self.bg.unwrap_or(base_bg);
        let accent = self.accent.unwrap_or(fg);
        LogoColors { fg, bg, accent }
    }

    fn apply_ui(&mut self, ui: &crate::settings::UiConfig) {
        if let Some(parsed) = ui.logo_fg.as_deref().and_then(|s| HexColor::parse(s).ok()) {
            self.fg = Some(parsed);
        }
        if let Some(parsed) = ui.logo_bg.as_deref().and_then(|s| HexColor::parse(s).ok()) {
            self.bg = Some(parsed);
        }
        if let Some(parsed) = ui.logo_accent.as_deref().and_then(|s| HexColor::parse(s).ok()) {
            self.accent = Some(parsed);
        }
    }
}

/// Resolves explicit logo overrides from a single config path.
pub(crate) fn resolve_logo_overrides_from_path(cfg_path: Option<&Path>) -> LogoColorOverrides {
    let mut ov = LogoColorOverrides::default();
    if let Ok(ui) = crate::settings::load_ui_config(cfg_path) {
        ov.apply_ui(&ui);
    }
    ov
}

/// Resolves explicit logo overrides honoring `bundle -> user -> env -> cli` settings precedence.
pub(crate) fn resolve_server_logo_overrides(cfg: &ServerConfig) -> LogoColorOverrides {
    let mut out = LogoColorOverrides::default();
    let paths = crate::api_settings::resolve_settings_paths(cfg);
    if let Some(ref bundle) = paths.bundle_path {
        if let Ok(ui) = crate::settings::load_ui_config(Some(bundle)) {
            out.apply_ui(&ui);
        }
    }
    if let Some(ref user) = paths.user_path {
        if let Ok(ui) = crate::settings::load_ui_config(Some(user)) {
            out.apply_ui(&ui);
        }
    } else if paths.bundle_path.is_none() {
        if let Some(ref cp) = cfg.config_path {
            if let Ok(ui) = crate::settings::load_ui_config(Some(cp)) {
                out.apply_ui(&ui);
            }
        }
    }
    for ov in cfg.env_overrides.iter().chain(cfg.cli_overrides.iter()) {
        let Some(raw) = ov.value.as_str() else { continue };
        let Ok(parsed) = HexColor::parse(raw) else { continue };
        match ov.path.as_str() {
            "ui.logo_fg" => out.fg = Some(parsed),
            "ui.logo_bg" => out.bg = Some(parsed),
            "ui.logo_accent" => out.accent = Some(parsed),
            _ => {}
        }
    }
    out
}

/// Resolves effective logo colors honoring `bundle -> user -> env -> cli` settings precedence.
pub(crate) fn resolve_server_logo_colors(cfg: &ServerConfig) -> LogoColors {
    resolve_server_logo_overrides(cfg).resolve()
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

/// Renders the self-contained `64x64` Concept B5 Prompt-Cursor `i` SVG (zero external fonts/styles).
pub fn render_logo_svg(colors: LogoColors) -> String {
    let fg = colors.fg;
    let bg = colors.bg;
    let accent = colors.accent;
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
         \x20 <rect x=\"{LOGO_GLYPH_DOT_X}\" y=\"{LOGO_GLYPH_DOT_Y}\" width=\"{LOGO_GLYPH_DOT_SIZE}\" height=\"{LOGO_GLYPH_DOT_SIZE}\" rx=\"{LOGO_GLYPH_DOT_RX}\" fill=\"{accent}\"/>\n\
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
}

impl HintedGlyph {
    /// Maps the canonical `64x64` B5 glyph around `(32, 32)` by `scale` into `size x size` pixels
    /// and snaps axis-aligned edges to integer pixel boundaries so the cursor block, top-left flag,
    /// and vertical stem never smear across fractional pixels (`16`, `32`, `48`, `180`, `192`, `512`).
    fn for_size(size: u32, scale: f32) -> Self {
        let s = size as f32;
        let k = (s / CANVAS) * scale;
        let half = s * 0.5;
        let map = |v: f32| half + (v - CANVAS_HALF) * k;

        let stem_w = ((STEM_BOX.x1 - STEM_BOX.x0) * k).round_ties_even().max(2.0);
        let stem_cx = map(0.5 * (STEM_BOX.x0 + STEM_BOX.x1));
        let sx0 = (stem_cx - 0.5 * stem_w).round_ties_even();
        let sx1 = sx0 + stem_w;

        let flag_wing = ((STEM_BOX.x0 - FLAG_BOX.x0) * k).round_ties_even().max(1.0);
        let fx0 = sx0 - flag_wing;

        let dot_h = ((DOT_BOX.y1 - DOT_BOX.y0) * k).round_ties_even().max(2.0);
        let dy0 = map(DOT_BOX.y0).round_ties_even();
        let dy1 = dy0 + dot_h;

        let flag_h = if flag_wing <= 1.0 {
            1.0
        } else {
            ((FLAG_BOX.y1 - FLAG_BOX.y0) * k).round_ties_even().max(1.0)
        };
        let gap = ((FLAG_BOX.y0 - DOT_BOX.y1) * k).round_ties_even().max(1.0);
        let fy0 = dy1 + gap;
        let fy1 = fy0 + flag_h;

        let by1 = map(STEM_BOX.y1).round_ties_even().max(fy1 + 2.0);

        // Keep tiny `<= 3px` cursor blocks (e.g. `16x16`) sharp so corners never wash out.
        let dot_r = if stem_w.min(dot_h) <= 3.0 {
            0.0
        } else {
            DOT_BOX.r * k
        };
        Self {
            dot: Rect { x0: sx0, y0: dy0, x1: sx1, y1: dy1, r: dot_r },
            flag: Rect { x0: fx0, y0: fy0, x1: sx1, y1: fy1, r: 0.0 },
            stem: Rect { x0: sx0, y0: fy0, x1: sx1, y1: by1, r: 0.0 },
        }
    }

    #[inline]
    fn body_sdf(self, x: f32, y: f32) -> f32 {
        self.flag.sdf(x, y).min(self.stem.sdf(x, y))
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
    let accent_u8 = colors.accent.rgb();
    let accent_lin = accent_u8.map(srgb_to_linear);
    let [br, bg, bb] = colors.bg.rgb().map(f32::from);

    let blend_ink = |r: f32, g: f32, b: f32, cov: f32, ink_u8: [u8; 3], ink_lin: [f64; 3]| -> (u8, u8, u8) {
        if cov >= 1.0 {
            (ink_u8[0], ink_u8[1], ink_u8[2])
        } else {
            // Blend curved glyph boundary coverage in linear light to avoid dark AA halos.
            let a = f64::from(cov);
            let dr = srgb_norm_to_linear(f64::from(r) / 255.0);
            let dg = srgb_norm_to_linear(f64::from(g) / 255.0);
            let db = srgb_norm_to_linear(f64::from(b) / 255.0);
            (
                linear_to_srgb_u8(dr + (ink_lin[0] - dr) * a),
                linear_to_srgb_u8(dg + (ink_lin[1] - dg) * a),
                linear_to_srgb_u8(db + (ink_lin[2] - db) * a),
            )
        }
    };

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

            // Cursor block (`accent`) and stem body (`fg`) are always separated by `>= 1px`.
            let dot_cov = pixel_coverage(px, py, |x, y| glyph.dot.sdf(x, y));
            let (ro, go, bo) = if dot_cov > 0.0 {
                blend_ink(r, g, b, dot_cov, accent_u8, accent_lin)
            } else {
                let body_cov = pixel_coverage(px, py, |x, y| glyph.body_sdf(x, y));
                if body_cov > 0.0 {
                    blend_ink(r, g, b, body_cov, fg_u8, fg_lin)
                } else {
                    (to_u8(r), to_u8(g), to_u8(b))
                }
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
        assert_eq!(HexColor::parse(DEFAULT_LOGO_ACCENT).unwrap(), HexColor::DEFAULT_ACCENT);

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
        assert_eq!(def.fg.to_hex(), "#fafaf9");
        assert_eq!(def.bg.to_hex(), "#18181b");
        assert_eq!(def.accent.to_hex(), "#fafaf9");
        let ratio = def.fg.contrast_ratio(def.bg);
        assert!(ratio >= 16.0, "expected >= 16:1 M2 Pure Mono Dark contrast, got {ratio}");
        assert_eq!(def.accent, def.fg, "M2 Pure Mono Dark cursor matches stem");
        assert_eq!(def.cache_key(), "fafaf9-18181b-fafaf9-r3");
        assert_eq!(def.inset_hairline(), Some(([255, 255, 255], DARK_BG_HAIRLINE_ALPHA)));

        let light = LogoColors {
            fg: HexColor::DEFAULT_BG,
            bg: HexColor::DEFAULT_FG,
            accent: HexColor::DEFAULT_BG,
        };
        assert_eq!(light.inset_hairline(), Some(([0, 0, 0], LIGHT_BG_HAIRLINE_ALPHA)));

        let mid = LogoColors {
            fg: HexColor::parse("#ffffff").unwrap(),
            bg: HexColor::parse("#3b82f6").unwrap(),
            accent: HexColor::parse("#fde047").unwrap(),
        };
        assert_eq!(mid.inset_hairline(), None);

        // Per-channel override resolution & zero-injection frame-0 HTML data attributes.
        let empty = LogoColorOverrides::default();
        assert_eq!(empty.resolve(), def);
        assert_eq!(empty.html_data_attrs(), "");
        // Setting `fg` + `bg` without `accent` keeps monochrome cursor paired to `fg` (M1 Light).
        let mono_light = LogoColorOverrides {
            fg: Some(HexColor::parse("#18181b").unwrap()),
            bg: Some(HexColor::parse("#fafaf9").unwrap()),
            accent: None,
        };
        assert_eq!(mono_light.resolve().accent.to_hex(), "#18181b");
        assert_eq!(
            mono_light.html_data_attrs(),
            " data-logo-override-fg=\"#18181b\" data-logo-override-bg=\"#fafaf9\""
        );
        // Explicit `accent` independently tints the cursor block.
        let partial = LogoColorOverrides {
            fg: None,
            bg: None,
            accent: Some(HexColor::parse("#F50").unwrap()),
        };
        assert_eq!(partial.resolve().fg, def.fg);
        assert_eq!(partial.resolve().bg, def.bg);
        assert_eq!(partial.resolve().accent.to_hex(), "#ff5500");
        assert_eq!(partial.html_data_attrs(), " data-logo-override-accent=\"#ff5500\"");

        // Live theme resolution: default dark == M2, default light == M1, explicit overrides win.
        assert_eq!(empty.resolve_for_theme("default", "dark", "normal"), def);
        let m1 = empty.resolve_for_theme("default", "light", "normal");
        assert_eq!((m1.fg.to_hex(), m1.bg.to_hex(), m1.accent.to_hex()), ("#18181b".into(), "#fafaf9".into(), "#18181b".into()));
        let wp = partial.resolve_for_theme("warm-paper", "light", "normal");
        assert_eq!((wp.fg.to_hex(), wp.bg.to_hex(), wp.accent.to_hex()), ("#1f1610".into(), "#efe9e0".into(), "#ff5500".into()));
        let hc = empty.resolve_for_theme("terminal", "dark", "more");
        assert_eq!((hc.fg.to_hex(), hc.bg.to_hex(), hc.accent.to_hex()), ("#ffffff".into(), "#000000".into(), "#ffffff".into()));

        // Strict `/favicon.svg?v=` parser accepts canonical lowercase tokens and rejects injection.
        assert_eq!(LogoColors::from_favicon_query(Some(&format!("v={}", wp.cache_key()))), Some(wp));
        for bad_q in [
            "",
            "v=fafaf9-18181b-r2",
            "v=FAFAF9-18181b-fafaf9-r3",
            "v=fafaf9-18181b-fafaf9-r2",
            "v=fafaf9-18181b-fafaf9-extra-r3",
            "v=zzzzzz-18181b-fafaf9-r3",
            "v=\"><script>-18181b-fafaf9-r3",
        ] {
            assert_eq!(LogoColors::from_favicon_query(Some(bad_q)), None, "accepted {bad_q:?}");
        }
    }

    #[test]
    fn svg_png_maskable_apple_touch_and_ico_match_palette_and_safe_zone() {
        let custom = LogoColors {
            fg: HexColor::parse("#f8e16c").unwrap(),
            bg: HexColor::parse("#102542").unwrap(),
            accent: HexColor::parse("#2dd4bf").unwrap(),
        };
        let fg_rgba = [0xf8, 0xe1, 0x6c, 255];
        let bg_rgba = [0x10, 0x25, 0x42, 255];
        let accent_rgba = [0x2d, 0xd4, 0xbf, 255];

        let svg_bytes = render_logo_asset(LogoAsset::Svg, custom);
        let svg = std::str::from_utf8(&svg_bytes).unwrap();
        assert!(svg.contains("fill=\"#102542\""));
        assert!(svg.contains(
            "<rect x=\"28\" y=\"12\" width=\"8\" height=\"8\" rx=\"1.25\" fill=\"#2dd4bf\"/>"
        ));
        assert!(svg.contains(&format!("<path d=\"{LOGO_GLYPH_BODY_PATH}\" fill=\"#f8e16c\"/>")));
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
            // B5 Prompt-Cursor `i`: interior bg, accent cursor (32,16), gap (32,22), fg stem (32,38),
            // top-left flag (26,27), no right flag, and clean footless stem base (no left/right foot).
            assert_eq!(pixel(&rgba, w, w * 10 / 64, h / 2), bg_rgba, "{asset:?} bg");
            assert_eq!(pixel(&rgba, w, w / 2, h * 16 / 64), accent_rgba, "{asset:?} cursor block");
            assert_eq!(pixel(&rgba, w, w / 2, h * 22 / 64), bg_rgba, "{asset:?} cursor-stem gap");
            assert_eq!(pixel(&rgba, w, w / 2, h * 38 / 64), fg_rgba, "{asset:?} stem");
            assert_eq!(pixel(&rgba, w, w * 26 / 64, h * 27 / 64), fg_rgba, "{asset:?} top-left flag");
            assert_eq!(pixel(&rgba, w, w * 39 / 64, h * 27 / 64), bg_rgba, "{asset:?} no right flag");
            assert_eq!(pixel(&rgba, w, w * 25 / 64, h * 49 / 64), bg_rgba, "{asset:?} no left foot");
            assert_eq!(pixel(&rgba, w, w * 39 / 64, h * 49 / 64), bg_rgba, "{asset:?} no right foot");
        }

        // Maskable 512x512: opaque everywhere, >= 20% safe-zone edge margin on all 4 sides, and
        // every non-bg pixel strictly inside both the W3C 80% safe-zone circle (r = 0.40) and
        // Android's 66/108 adaptive-icon circle (r = 33/108).
        let mask_bytes = render_logo_asset(LogoAsset::Png512Maskable, custom);
        let (mw, mh, mrgba) = decode_png_rgba(&mask_bytes);
        assert_eq!((mw, mh), (512, 512));
        assert_eq!(pixel(&mrgba, mw, 0, 0), bg_rgba);
        assert_eq!(pixel(&mrgba, mw, 256, 160), accent_rgba, "maskable cursor block");
        assert_eq!(pixel(&mrgba, mw, 256, 256), fg_rgba, "maskable stem");
        let safe_r = (33.0 / 108.0) * 512.0_f64;
        assert!(safe_r < 0.40 * 512.0_f64);
        let min_safe_pad = (0.20 * 512.0_f64).ceil() as u32;
        for y in 0..mh {
            for x in 0..mw {
                let p = pixel(&mrgba, mw, x, y);
                assert_eq!(p[3], 255, "maskable pixel ({x},{y}) must be opaque");
                if p != bg_rgba {
                    assert!(
                        x >= min_safe_pad
                            && x < mw - min_safe_pad
                            && y >= min_safe_pad
                            && y < mh - min_safe_pad,
                        "maskable glyph pixel ({x},{y}) violates >=20% safe-zone margin ({min_safe_pad}px)"
                    );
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

        // Multi-size ICO (16, 32, 48, 64, 128, 256) preserves distinct cursor accent & fg stem.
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
            assert_eq!(pixel(&irgba, iw, iw / 2, ih * 16 / 64), accent_rgba, "ico {iw} cursor");
            assert_eq!(pixel(&irgba, iw, iw / 2, ih * 21 / 64), bg_rgba, "ico {iw} gap");
            assert_eq!(pixel(&irgba, iw, iw / 2, ih * 38 / 64), fg_rgba, "ico {iw} stem");
            assert_eq!(pixel(&irgba, iw, iw * 10 / 64, ih / 2), bg_rgba, "ico {iw} bg");
        }

        // Monochrome colorway (`accent == fg`) renders cursor and stem in the identical ink color.
        let mono = LogoColors { accent: custom.fg, ..custom };
        let mono_svg = render_logo_svg(mono);
        assert!(!mono_svg.contains("#2dd4bf") && mono_svg.matches("fill=\"#f8e16c\"").count() == 2);
        let (mw, mh, mpx) = decode_png_rgba(&render_logo_png(64, mono, TileKind::Rounded));
        assert_eq!(pixel(&mpx, mw, mw / 2, mh * 16 / 64), fg_rgba);
        assert_eq!(pixel(&mpx, mw, mw / 2, mh * 38 / 64), fg_rgba);
    }

    #[test]
    fn glyph_is_optically_centered_and_straight_edges_are_pixel_crisp() {
        let colors = LogoColors::default();
        let [fr, fg, fb] = colors.fg.rgb();
        let [br, bg, bb] = colors.bg.rgb();
        let [ar, ag, ab] = colors.accent.rgb();
        let fg_rgba = [fr, fg, fb, 255];
        let bg_rgba = [br, bg, bb, 255];
        let accent_rgba = [ar, ag, ab, 255];

        // Linear-light 50% midpoint maps to ~188 sRGB, not dark gamma-space 128.
        assert!((186..=190).contains(&linear_to_srgb_u8(0.5)));

        // Exact 16x16 pixel-grid check: cursor `7..9 x 3..5`, gap `y=5`, flag `(6,6)`, stem `7..9 x 6..13`.
        let (_, _, px16) = decode_png_rgba(&render_logo_png(16, colors, TileKind::Rounded));
        for y in 3..5 {
            for x in 7..9 {
                assert_eq!(pixel(&px16, 16, x, y), accent_rgba, "16x16 cursor ({x},{y})");
            }
        }
        assert_eq!(pixel(&px16, 16, 7, 5), bg_rgba, "16x16 crisp 1px gap");
        assert_eq!(pixel(&px16, 16, 8, 5), bg_rgba, "16x16 crisp 1px gap");
        assert_eq!(pixel(&px16, 16, 6, 6), fg_rgba, "16x16 top-left flag");
        assert_eq!(pixel(&px16, 16, 6, 7), bg_rgba, "16x16 below flag");
        assert_eq!(pixel(&px16, 16, 6, 12), bg_rgba, "16x16 no left foot");
        assert_eq!(pixel(&px16, 16, 9, 12), bg_rgba, "16x16 no right foot");
        for y in 6..13 {
            for x in 7..9 {
                assert_eq!(pixel(&px16, 16, x, y), fg_rgba, "16x16 stem ({x},{y})");
            }
        }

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
            let (mut min_y, mut max_y) = (sz, 0u32);
            let (mut stem_min_x, mut stem_max_x) = (sz, 0u32);
            let mut body_partial = 0usize;
            let mut dot_partial_levels = std::collections::BTreeSet::new();
            let mut dot_max_r = 0.0_f64;
            let mut stem_max_r = 0.0_f64;
            let half = f64::from(sz) * 0.5;

            for y in pad..sz - pad {
                for x in pad..sz - pad {
                    let p = pixel(&rgba, w, x, y);
                    if p == bg_rgba {
                        continue;
                    }
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                    let px_c = f64::from(x) + 0.5;
                    let py_c = f64::from(y) + 0.5;
                    let dist = (px_c - half).hypot(py_c - half);
                    if (y as f32) < hinted.flag.y0 {
                        dot_max_r = dot_max_r.max(dist);
                        if p != accent_rgba {
                            dot_partial_levels.insert((p[0], p[1], p[2]));
                        }
                    } else {
                        stem_max_r = stem_max_r.max(dist);
                        if (y as f32) >= hinted.flag.y1 {
                            stem_min_x = stem_min_x.min(x);
                            stem_max_x = stem_max_x.max(x);
                        }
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
            // Clear >= 1px gap between cursor block and flag, and clean stem tail below flag.
            assert!(hinted.flag.y0 - hinted.dot.y1 >= 1.0, "{sz}x{sz} cursor-flag gap");
            assert!(hinted.stem.y1 - hinted.flag.y1 >= 2.0, "{sz}x{sz} stem height below flag");
            // Cursor block and vertical stem align dead-center on the horizontal canvas axis.
            assert_eq!(stem_min_x, sz - 1 - stem_max_x, "{sz}x{sz} stem centered on x = size/2");
            assert_eq!(min_y, sz - 1 - max_y, "{sz}x{sz} symmetric top/bottom padding");

            if sz == 16 {
                assert!(dot_partial_levels.is_empty(), "16x16 cursor block must stay pixel-crisp");
            }
            if sz == 512 && kind == TileKind::Rounded {
                assert!(
                    dot_partial_levels.len() >= 6,
                    "512x512 cursor corners should have smooth 8x8 AA, got {} levels",
                    dot_partial_levels.len()
                );
            }
            if sz >= 64 {
                let to64 = 64.0 / f64::from(sz);
                // Balanced radial clearance inside circular/squircle masks (cursor top vs stem base).
                let rad_diff = (dot_max_r - stem_max_r).abs() * to64;
                assert!(
                    rad_diff <= 1.0,
                    "{sz}x{sz} {kind:?} cursor/stem radial imbalance {rad_diff:.2} on 64-grid"
                );
            }
        }
    }

    #[test]
    fn cache_is_bounded_and_returns_consistent_bytes() {
        let a = LogoColors {
            fg: HexColor([0x11, 0x11, 0x11]),
            bg: HexColor([0xfa, 0xfa, 0xf9]),
            accent: HexColor([0x17, 0xa3, 0xa2]),
        };
        let b = LogoColors {
            accent: HexColor([0xe1, 0x1d, 0x48]),
            ..a
        };
        assert_ne!(
            &*render_logo_asset(LogoAsset::Svg, a),
            &*render_logo_asset(LogoAsset::Svg, b),
            "distinct cursor accents must not collide in palette cache"
        );
        for i in 0u8..12 {
            let c = LogoColors {
                fg: HexColor([i, 0xaa, 0xbb]),
                bg: HexColor([0x11, 0x22, i]),
                accent: HexColor([0x33, i, 0x99]),
            };
            let first = render_logo_asset(LogoAsset::Svg, c);
            let second = render_logo_asset(LogoAsset::Svg, c);
            assert!(Arc::ptr_eq(&first, &second));
        }
        assert!(lock_or_recover(logo_cache()).len() <= MAX_CACHED_PALETTES);
    }
}
