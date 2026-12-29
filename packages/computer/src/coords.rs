//! Deterministic `0..=1000` normalized, logical-point, physical-pixel, and
//! `computer_zoom` crop-relative coordinate transforms.
//!
//! Handles HiDPI (`deviceScaleFactor = 1`, `2`, fractional scaling such as
//! `1.25` / `1.5`) and multi-monitor displays with negative logical origins.
//! Inbound normalized coordinates outside `[0.0, 1000.0]` or non-finite values
//! (`NaN`, `±inf`) are rejected fail-closed; integer pixel outputs round
//! deterministically (half-away-from-zero) and clamp strictly inside the
//! backing bounds `[0, dim - 1]`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Canonical normalized coordinate grid upper bound (`0..=1000`).
pub const NORM_MAX: f64 = 1000.0;
/// Minimum accepted finite display scale factor.
pub const MIN_SCALE_FACTOR: f64 = 0.25;
/// Maximum accepted finite display scale factor.
pub const MAX_SCALE_FACTOR: f64 = 8.0;
/// Maximum accepted logical or physical display dimension in points/pixels.
pub const MAX_DISPLAY_DIM: u32 = 16_384;

/// A validated point on the `0..=1000` normalized grid.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NormPoint {
    pub x: f64,
    pub y: f64,
}

impl NormPoint {
    /// Validates that `x` and `y` are finite and lie strictly in `0.0..=1000.0`.
    pub fn new(x: f64, y: f64) -> Result<Self, String> {
        Ok(Self {
            x: validate_norm_axis("x", x)?,
            y: validate_norm_axis("y", y)?,
        })
    }
}

/// A validated non-empty rectangle on the `0..=1000` normalized grid.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NormRect {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}

impl NormRect {
    /// Validates finite corners in `0.0..=1000.0` with `x1 < x2` and `y1 < y2`.
    pub fn new(x1: f64, y1: f64, x2: f64, y2: f64) -> Result<Self, String> {
        let x1 = validate_norm_axis("x1", x1)?;
        let y1 = validate_norm_axis("y1", y1)?;
        let x2 = validate_norm_axis("x2", x2)?;
        let y2 = validate_norm_axis("y2", y2)?;
        if x2 <= x1 {
            return Err(format!(
                "invalid normalized rect: x2 ({x2}) must be greater than x1 ({x1})"
            ));
        }
        if y2 <= y1 {
            return Err(format!(
                "invalid normalized rect: y2 ({y2}) must be greater than y1 ({y1})"
            ));
        }
        Ok(Self { x1, y1, x2, y2 })
    }

    pub fn width(self) -> f64 {
        self.x2 - self.x1
    }

    pub fn height(self) -> f64 {
        self.y2 - self.y1
    }
}

/// A point in CSS / OS logical coordinates (may be negative on secondary monitors).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LogicalPoint {
    pub x: f64,
    pub y: f64,
}

/// A point in display-local physical/device pixels (`0..physical_width`, `0..physical_height`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PixelPoint {
    pub x: u32,
    pub y: u32,
}

/// A non-empty axis-aligned rectangle in display-local physical/device pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Geometry of a single display or browser viewport tying logical coordinates
/// (including optional negative origin) to physical backing pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DisplayGeometry {
    /// Logical X origin (0 for browser viewports; may be negative on secondary monitors).
    pub origin_x: f64,
    /// Logical Y origin (0 for browser viewports; may be negative on secondary monitors).
    pub origin_y: f64,
    /// Logical (CSS / Quartz / Wayland) width in points.
    pub logical_width: u32,
    /// Logical (CSS / Quartz / Wayland) height in points.
    pub logical_height: u32,
    /// Physical backing width in device pixels.
    pub physical_width: u32,
    /// Physical backing height in device pixels.
    pub physical_height: u32,
    /// Device scale factor (`physical / logical`, e.g. `1.0`, `1.5`, `2.0`).
    pub scale_factor: f64,
}

impl DisplayGeometry {
    /// Constructs a geometry from logical bounds and scale factor, computing
    /// physical pixel dimensions deterministically.
    pub fn from_logical(
        origin_x: f64,
        origin_y: f64,
        logical_width: u32,
        logical_height: u32,
        scale_factor: f64,
    ) -> Result<Self, String> {
        validate_scale(scale_factor)?;
        validate_dim("logical_width", logical_width)?;
        validate_dim("logical_height", logical_height)?;
        if !origin_x.is_finite() || !origin_y.is_finite() {
            return Err("display origin must be finite".into());
        }
        let pw = (f64::from(logical_width) * scale_factor).round().max(1.0);
        let ph = (f64::from(logical_height) * scale_factor).round().max(1.0);
        if pw > f64::from(MAX_DISPLAY_DIM) || ph > f64::from(MAX_DISPLAY_DIM) {
            return Err(format!(
                "physical display dimensions {pw}x{ph} exceed max {MAX_DISPLAY_DIM}"
            ));
        }
        Ok(Self {
            origin_x: normalize_zero(origin_x),
            origin_y: normalize_zero(origin_y),
            logical_width,
            logical_height,
            physical_width: pw as u32,
            physical_height: ph as u32,
            scale_factor,
        })
    }

    /// Validates an explicit geometry (e.g. when physical backing dimensions come
    /// directly from a captured frame under fractional scaling).
    pub fn validate(&self) -> Result<(), String> {
        if !self.origin_x.is_finite() || !self.origin_y.is_finite() {
            return Err("display origin must be finite".into());
        }
        validate_dim("logical_width", self.logical_width)?;
        validate_dim("logical_height", self.logical_height)?;
        validate_dim("physical_width", self.physical_width)?;
        validate_dim("physical_height", self.physical_height)?;
        validate_scale(self.scale_factor)?;
        Ok(())
    }

    /// Returns a copy whose physical dimensions match an actual captured frame.
    pub fn with_physical(mut self, width: u32, height: u32) -> Result<Self, String> {
        validate_dim("physical_width", width)?;
        validate_dim("physical_height", height)?;
        self.physical_width = width;
        self.physical_height = height;
        self.validate()?;
        Ok(self)
    }

    /// Effective horizontal physical-to-logical ratio.
    pub fn effective_scale_x(&self) -> f64 {
        f64::from(self.physical_width) / f64::from(self.logical_width)
    }

    /// Effective vertical physical-to-logical ratio.
    pub fn effective_scale_y(&self) -> f64 {
        f64::from(self.physical_height) / f64::from(self.logical_height)
    }

    /// Maps a full-display normalized point (`0..=1000`) to a physical pixel
    /// index clamped inside `[0, physical_dim - 1]`.
    pub fn norm_to_physical(&self, pt: NormPoint) -> Result<PixelPoint, String> {
        self.validate()?;
        let pt = NormPoint::new(pt.x, pt.y)?;
        Ok(PixelPoint {
            x: norm_axis_to_index(pt.x, self.physical_width),
            y: norm_axis_to_index(pt.y, self.physical_height),
        })
    }

    /// Maps a full-display normalized point (`0..=1000`) to a logical point
    /// inside `[origin, origin + logical_dim - 1/scale]` with deterministic
    /// rounding to the nearest physical pixel grid (preserving sub-point HiDPI
    /// accuracy at `scale_factor > 1`, e.g. `0.5` CSS px at `2x`, and exact
    /// integer logical points at `1x`).
    pub fn norm_to_logical(&self, pt: NormPoint) -> Result<LogicalPoint, String> {
        let px = self.norm_to_physical(pt)?;
        self.physical_to_logical(px)
    }

    /// Maps a display-local physical pixel index to a logical point.
    pub fn physical_to_logical(&self, px: PixelPoint) -> Result<LogicalPoint, String> {
        self.validate()?;
        let cx = px.x.min(self.physical_width - 1);
        let cy = px.y.min(self.physical_height - 1);
        let lx = self.origin_x + f64::from(cx) / self.effective_scale_x();
        let ly = self.origin_y + f64::from(cy) / self.effective_scale_y();
        Ok(LogicalPoint {
            x: normalize_zero(round_micro(lx)),
            y: normalize_zero(round_micro(ly)),
        })
    }

    /// Maps a logical point to a display-local physical pixel index, clamping
    /// to `[0, physical_dim - 1]` (rejecting non-finite inputs).
    pub fn logical_to_physical(&self, pt: LogicalPoint) -> Result<PixelPoint, String> {
        self.validate()?;
        if !pt.x.is_finite() || !pt.y.is_finite() {
            return Err("logical point must be finite".into());
        }
        let rx = ((pt.x - self.origin_x) * self.effective_scale_x()).round();
        let ry = ((pt.y - self.origin_y) * self.effective_scale_y()).round();
        Ok(PixelPoint {
            x: rx.clamp(0.0, f64::from(self.physical_width - 1)) as u32,
            y: ry.clamp(0.0, f64::from(self.physical_height - 1)) as u32,
        })
    }

    /// Maps a logical point back to `0..=1000` normalized coordinates (clamped
    /// to `[0, 1000]` and rounded to 3 decimal places).
    pub fn logical_to_norm(&self, pt: LogicalPoint) -> Result<NormPoint, String> {
        self.validate()?;
        if !pt.x.is_finite() || !pt.y.is_finite() {
            return Err("logical point must be finite".into());
        }
        let nx = ((pt.x - self.origin_x) / f64::from(self.logical_width) * NORM_MAX)
            .clamp(0.0, NORM_MAX);
        let ny = ((pt.y - self.origin_y) / f64::from(self.logical_height) * NORM_MAX)
            .clamp(0.0, NORM_MAX);
        Ok(NormPoint {
            x: normalize_zero(round_milli(nx)),
            y: normalize_zero(round_milli(ny)),
        })
    }

    /// Maps a physical pixel index back to `0..=1000` normalized coordinates.
    pub fn physical_to_norm(&self, px: PixelPoint) -> Result<NormPoint, String> {
        self.validate()?;
        let cx = px.x.min(self.physical_width - 1);
        let cy = px.y.min(self.physical_height - 1);
        let nx = (f64::from(cx) / f64::from(self.physical_width) * NORM_MAX).clamp(0.0, NORM_MAX);
        let ny = (f64::from(cy) / f64::from(self.physical_height) * NORM_MAX).clamp(0.0, NORM_MAX);
        Ok(NormPoint {
            x: normalize_zero(round_milli(nx)),
            y: normalize_zero(round_milli(ny)),
        })
    }

    /// Computes a non-empty physical-pixel crop rectangle for a normalized
    /// `computer_zoom` region on this display.
    pub fn norm_rect_to_physical(&self, rect: NormRect) -> Result<PixelRect, String> {
        self.validate()?;
        let rect = NormRect::new(rect.x1, rect.y1, rect.x2, rect.y2)?;
        let (x, width) = norm_span_to_pixels(rect.x1, rect.x2, self.physical_width);
        let (y, height) = norm_span_to_pixels(rect.y1, rect.y2, self.physical_height);
        Ok(PixelRect {
            x,
            y,
            width,
            height,
        })
    }
}

/// Active `computer_zoom` crop metadata used to resolve subsequent
/// crop-relative `0..=1000` coordinates unambiguously back to the display.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ZoomRegion {
    /// Opaque crop identifier returned by `computer_zoom` (e.g. `"z1"`).
    pub zoom_id: String,
    /// Source frame identifier that this crop was taken from.
    pub frame_id: String,
    /// Requested normalized region on the full display (`0..=1000`).
    pub norm_rect: NormRect,
    /// Exact physical-pixel crop rectangle extracted from the source frame.
    pub pixel_rect: PixelRect,
    /// Display geometry at the time the zoom crop was captured.
    pub geometry: DisplayGeometry,
}

impl ZoomRegion {
    /// Creates a validated [`ZoomRegion`] from a full-display normalized rect.
    pub fn new(
        zoom_id: impl Into<String>,
        frame_id: impl Into<String>,
        norm_rect: NormRect,
        geometry: DisplayGeometry,
    ) -> Result<Self, String> {
        let pixel_rect = geometry.norm_rect_to_physical(norm_rect)?;
        Ok(Self {
            zoom_id: zoom_id.into(),
            frame_id: frame_id.into(),
            norm_rect,
            pixel_rect,
            geometry,
        })
    }

    /// Maps a crop-relative `0..=1000` point to a full-display physical pixel.
    pub fn crop_norm_to_physical(&self, pt: NormPoint) -> Result<PixelPoint, String> {
        self.geometry.validate()?;
        if self.pixel_rect.width == 0 || self.pixel_rect.height == 0 {
            return Err("zoom region pixel_rect must be non-empty".into());
        }
        let pt = NormPoint::new(pt.x, pt.y)?;
        let dx = norm_axis_to_index(pt.x, self.pixel_rect.width);
        let dy = norm_axis_to_index(pt.y, self.pixel_rect.height);
        Ok(PixelPoint {
            x: self
                .pixel_rect
                .x
                .saturating_add(dx)
                .min(self.geometry.physical_width - 1),
            y: self
                .pixel_rect
                .y
                .saturating_add(dy)
                .min(self.geometry.physical_height - 1),
        })
    }

    /// Maps a crop-relative `0..=1000` point to a full-display logical point.
    pub fn crop_norm_to_logical(&self, pt: NormPoint) -> Result<LogicalPoint, String> {
        let px = self.crop_norm_to_physical(pt)?;
        self.geometry.physical_to_logical(px)
    }

    /// Maps a crop-relative `0..=1000` point to full-display `0..=1000` coords.
    pub fn crop_norm_to_display_norm(&self, pt: NormPoint) -> Result<NormPoint, String> {
        let px = self.crop_norm_to_physical(pt)?;
        self.geometry.physical_to_norm(px)
    }

    /// Maps a full-display physical pixel into crop-local `0..=1000` coords if
    /// it falls inside `pixel_rect`.
    pub fn physical_to_crop_norm(&self, px: PixelPoint) -> Option<NormPoint> {
        let r = self.pixel_rect;
        if r.width == 0 || r.height == 0 {
            return None;
        }
        if px.x < r.x
            || px.y < r.y
            || px.x >= r.x.saturating_add(r.width)
            || px.y >= r.y.saturating_add(r.height)
        {
            return None;
        }
        let nx = (f64::from(px.x - r.x) / f64::from(r.width) * NORM_MAX).clamp(0.0, NORM_MAX);
        let ny = (f64::from(px.y - r.y) / f64::from(r.height) * NORM_MAX).clamp(0.0, NORM_MAX);
        Some(NormPoint {
            x: normalize_zero(round_milli(nx)),
            y: normalize_zero(round_milli(ny)),
        })
    }
}

/// Coordinate space used when interpreting `(x, y)` in `computer_act`:
/// `screen` (default) uses the full display/viewport `0..=1000` grid; `zoom`
/// resolves relative to the referenced (or latest active) `computer_zoom` crop.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CoordSpace {
    #[default]
    Screen,
    Zoom,
}

/// Maps a normalized axis value in `0..=1000` to an integer pixel index in
/// `[0, dim - 1]` using deterministic rounding (`(v / 1000 * dim).round()`),
/// clamping `1000` to `dim - 1`.
pub fn norm_axis_to_index(v: f64, dim: u32) -> u32 {
    if dim <= 1 {
        return 0;
    }
    let clamped = v.clamp(0.0, NORM_MAX);
    let raw = (clamped / NORM_MAX * f64::from(dim)).round();
    raw.clamp(0.0, f64::from(dim - 1)) as u32
}

/// Maps a normalized point onto a downscaled capture image of size `(w, h)`.
pub fn norm_to_image_pixel(pt: NormPoint, width: u32, height: u32) -> Option<PixelPoint> {
    if width == 0 || height == 0 || !pt.x.is_finite() || !pt.y.is_finite() {
        return None;
    }
    Some(PixelPoint {
        x: norm_axis_to_index(pt.x, width),
        y: norm_axis_to_index(pt.y, height),
    })
}

fn norm_span_to_pixels(a: f64, b: f64, dim: u32) -> (u32, u32) {
    if dim <= 1 {
        return (0, dim.max(1));
    }
    let df = f64::from(dim);
    let start = (a.clamp(0.0, NORM_MAX) / NORM_MAX * df)
        .round()
        .clamp(0.0, df - 1.0) as u32;
    let end = (b.clamp(0.0, NORM_MAX) / NORM_MAX * df)
        .round()
        .clamp(f64::from(start + 1), df) as u32;
    (start, end - start)
}

fn validate_norm_axis(name: &str, v: f64) -> Result<f64, String> {
    if !v.is_finite() {
        return Err(format!(
            "invalid normalized coordinate {name}: must be finite in 0..=1000"
        ));
    }
    if !(0.0..=NORM_MAX).contains(&v) {
        return Err(format!(
            "invalid normalized coordinate {name}={v}: out of range (expected 0..=1000)"
        ));
    }
    Ok(normalize_zero(v))
}

fn validate_dim(name: &str, dim: u32) -> Result<(), String> {
    if dim == 0 || dim > MAX_DISPLAY_DIM {
        return Err(format!(
            "invalid {name}={dim}: expected 1..={MAX_DISPLAY_DIM}"
        ));
    }
    Ok(())
}

fn validate_scale(scale: f64) -> Result<(), String> {
    if !scale.is_finite() || !(MIN_SCALE_FACTOR..=MAX_SCALE_FACTOR).contains(&scale) {
        return Err(format!(
            "invalid scale_factor={scale}: expected finite value in {MIN_SCALE_FACTOR}..={MAX_SCALE_FACTOR}"
        ));
    }
    Ok(())
}

fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

fn round_milli(v: f64) -> f64 {
    (v * 1_000.0).round() / 1_000.0
}

fn round_micro(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}
