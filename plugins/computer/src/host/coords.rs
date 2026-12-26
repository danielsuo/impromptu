//! Cross-platform host-desktop coordinate helpers bridging Retina/HiDPI backing
//! pixels, Cocoa bottom-left and Quartz top-left logical points, negative-origin
//! secondary displays, X11/RandR physical root offsets, and stale-zoom checks.

use crate::contract::ERR_STALE_FRAME;
use crate::coords::{
    DisplayGeometry, LogicalPoint, NormPoint, PixelPoint, PixelRect, ZoomRegion, MAX_DISPLAY_DIM,
    MAX_SCALE_FACTOR, MIN_SCALE_FACTOR,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Rectangle in AppKit/Cocoa global screen space (bottom-left origin, `+Y` up).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CocoaRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Rectangle in Quartz/CoreGraphics or global desktop logical space (top-left
/// origin, `+Y` down; `x` and `y` may be negative on secondary displays).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QuartzRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl QuartzRect {
    /// Validates finite origin and strictly positive dimensions.
    pub fn validate(self) -> Result<(), String> {
        if !self.x.is_finite()
            || !self.y.is_finite()
            || !self.width.is_finite()
            || !self.height.is_finite()
        {
            return Err("display/window rect must contain finite coordinates".into());
        }
        if self.width <= 0.0 || self.height <= 0.0 {
            return Err(format!(
                "display/window rect dimensions must be positive (got {}x{})",
                self.width, self.height
            ));
        }
        Ok(())
    }

    /// Returns `true` when `pt` lies inside `[x, x + width) x [y, y + height)`.
    pub fn contains(self, pt: LogicalPoint) -> bool {
        pt.x.is_finite()
            && pt.y.is_finite()
            && pt.x >= self.x
            && pt.x < self.x + self.width
            && pt.y >= self.y
            && pt.y < self.y + self.height
    }

    /// Returns `true` when `self` and `other` share strictly positive area.
    pub fn overlaps(self, other: Self) -> bool {
        (self.x + self.width).min(other.x + other.width) > self.x.max(other.x)
            && (self.y + self.height).min(other.y + other.height) > self.y.max(other.y)
    }
}

/// Converts a Cocoa bottom-left `NSScreen.frame` rectangle into top-left Quartz
/// coordinates via `y_quartz = primary_height - (y_cocoa + height)`.
pub fn cocoa_rect_to_quartz(rect: CocoaRect, primary_height: f64) -> Result<QuartzRect, String> {
    validate_primary_height(primary_height)?;
    let out = QuartzRect {
        x: normalize_zero(rect.x),
        y: normalize_zero(primary_height - (rect.y + rect.height)),
        width: rect.width,
        height: rect.height,
    };
    out.validate()?;
    Ok(out)
}

/// Converts a top-left Quartz rectangle back into Cocoa bottom-left space.
pub fn quartz_rect_to_cocoa(rect: QuartzRect, primary_height: f64) -> Result<CocoaRect, String> {
    validate_primary_height(primary_height)?;
    rect.validate()?;
    let y = primary_height - (rect.y + rect.height);
    if !y.is_finite() {
        return Err("converted Cocoa rect Y coordinate is not finite".into());
    }
    Ok(CocoaRect {
        x: normalize_zero(rect.x),
        y: normalize_zero(y),
        width: rect.width,
        height: rect.height,
    })
}

/// Converts a Cocoa bottom-left point into top-left Quartz logical coordinates.
pub fn cocoa_point_to_quartz(
    pt: LogicalPoint,
    primary_height: f64,
) -> Result<LogicalPoint, String> {
    validate_primary_height(primary_height)?;
    if !pt.x.is_finite() || !pt.y.is_finite() {
        return Err("Cocoa point must be finite".into());
    }
    let y = primary_height - pt.y;
    if !y.is_finite() {
        return Err("converted Quartz point Y coordinate is not finite".into());
    }
    Ok(LogicalPoint {
        x: normalize_zero(pt.x),
        y: normalize_zero(y),
    })
}

/// Converts a top-left Quartz logical point into Cocoa bottom-left coordinates.
pub fn quartz_point_to_cocoa(
    pt: LogicalPoint,
    primary_height: f64,
) -> Result<LogicalPoint, String> {
    cocoa_point_to_quartz(pt, primary_height)
}

/// Input descriptor for building a [`HostDisplayInfo`] from an X11/RandR monitor.
#[derive(Debug, Clone, PartialEq)]
pub struct X11MonitorSpec {
    pub display_id: String,
    pub name: Option<String>,
    pub primary: bool,
    pub root_x: i32,
    pub root_y: i32,
    pub physical_width: u32,
    pub physical_height: u32,
    pub scale_factor: f64,
}

/// Authoritative geometry and root-pixel offset of a single host monitor.
///
/// Each capture targets one display (or one scoped window) so mixed-DPI
/// monitors never share a non-uniform transform.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HostDisplayInfo {
    pub display_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub primary: bool,
    pub geometry: DisplayGeometry,
    /// Physical X origin in the X11/RandR root framebuffer (`0` on Quartz/single display).
    pub physical_origin_x: i32,
    /// Physical Y origin in the X11/RandR root framebuffer (`0` on Quartz/single display).
    pub physical_origin_y: i32,
}

impl HostDisplayInfo {
    /// Builds a [`HostDisplayInfo`] from top-left Quartz logical bounds and
    /// native physical backing pixel dimensions (e.g. `2880x1800` on `1440x900`).
    pub fn from_quartz_bounds(
        display_id: impl Into<String>,
        name: Option<String>,
        primary: bool,
        bounds: QuartzRect,
        physical_width: u32,
        physical_height: u32,
    ) -> Result<Self, String> {
        let display_id = validate_display_id(display_id.into())?;
        let geometry = geometry_from_bounds_and_physical(bounds, physical_width, physical_height)?;
        Ok(Self {
            display_id,
            name,
            primary,
            geometry,
            physical_origin_x: 0,
            physical_origin_y: 0,
        })
    }

    /// Builds a [`HostDisplayInfo`] from a Cocoa bottom-left `NSScreen.frame`,
    /// primary display logical height, and native physical backing dimensions.
    pub fn from_cocoa_bounds(
        display_id: impl Into<String>,
        name: Option<String>,
        primary: bool,
        bounds: CocoaRect,
        primary_height: f64,
        physical_size: (u32, u32),
    ) -> Result<Self, String> {
        let quartz = cocoa_rect_to_quartz(bounds, primary_height)?;
        Self::from_quartz_bounds(
            display_id,
            name,
            primary,
            quartz,
            physical_size.0,
            physical_size.1,
        )
    }

    /// Builds a [`HostDisplayInfo`] from an X11/RandR monitor rectangle.
    pub fn from_x11_monitor(spec: X11MonitorSpec) -> Result<Self, String> {
        let display_id = validate_display_id(spec.display_id)?;
        if !spec.scale_factor.is_finite()
            || !(MIN_SCALE_FACTOR..=MAX_SCALE_FACTOR).contains(&spec.scale_factor)
        {
            return Err(format!(
                "invalid monitor scale_factor={}: expected {MIN_SCALE_FACTOR}..={MAX_SCALE_FACTOR}",
                spec.scale_factor
            ));
        }
        let lw = round_dim(
            "logical_width",
            f64::from(spec.physical_width) / spec.scale_factor,
        )?;
        let lh = round_dim(
            "logical_height",
            f64::from(spec.physical_height) / spec.scale_factor,
        )?;
        let geometry = DisplayGeometry {
            origin_x: normalize_zero(f64::from(spec.root_x) / spec.scale_factor),
            origin_y: normalize_zero(f64::from(spec.root_y) / spec.scale_factor),
            logical_width: lw,
            logical_height: lh,
            physical_width: spec.physical_width,
            physical_height: spec.physical_height,
            scale_factor: spec.scale_factor,
        };
        geometry.validate()?;
        Ok(Self {
            display_id,
            name: spec.name,
            primary: spec.primary,
            geometry,
            physical_origin_x: spec.root_x,
            physical_origin_y: spec.root_y,
        })
    }

    /// Returns the display's logical bounds rectangle in global top-left space.
    pub fn logical_rect(&self) -> QuartzRect {
        QuartzRect {
            x: self.geometry.origin_x,
            y: self.geometry.origin_y,
            width: f64::from(self.geometry.logical_width),
            height: f64::from(self.geometry.logical_height),
        }
    }

    /// Returns `true` when `pt` falls inside this display's logical bounds.
    pub fn contains_logical(&self, pt: LogicalPoint) -> bool {
        self.logical_rect().contains(pt)
    }

    /// Maps a `0..=1000` point on this display to global logical coordinates.
    pub fn norm_to_logical(&self, pt: NormPoint) -> Result<LogicalPoint, String> {
        self.geometry.norm_to_logical(pt)
    }

    /// Maps a `0..=1000` point on this display to display-local backing pixels.
    pub fn norm_to_physical(&self, pt: NormPoint) -> Result<PixelPoint, String> {
        self.geometry.norm_to_physical(pt)
    }

    /// Maps a global logical point into X11/RandR root-window physical pixels,
    /// adding `(physical_origin_x, physical_origin_y)` without silent overflow.
    pub fn logical_to_root_pixel(&self, pt: LogicalPoint) -> Result<(i32, i32), String> {
        let local = self.geometry.logical_to_physical(pt)?;
        self.local_pixel_to_root(local)
    }

    /// Maps a display-local physical pixel index to root-window physical pixels.
    pub fn local_pixel_to_root(&self, px: PixelPoint) -> Result<(i32, i32), String> {
        let rx = i64::from(self.physical_origin_x) + i64::from(px.x);
        let ry = i64::from(self.physical_origin_y) + i64::from(px.y);
        let x = i32::try_from(rx).map_err(|_| "root pixel X overflows i32".to_string())?;
        let y = i32::try_from(ry).map_err(|_| "root pixel Y overflows i32".to_string())?;
        Ok((x, y))
    }

    /// Maps an X11/RandR root-window physical pixel back to global logical space.
    pub fn root_pixel_to_logical(&self, root_x: i32, root_y: i32) -> Result<LogicalPoint, String> {
        self.geometry.validate()?;
        let dx = i64::from(root_x) - i64::from(self.physical_origin_x);
        let dy = i64::from(root_y) - i64::from(self.physical_origin_y);
        let lx = dx.clamp(0, i64::from(self.geometry.physical_width - 1)) as u32;
        let ly = dy.clamp(0, i64::from(self.geometry.physical_height - 1)) as u32;
        self.geometry.physical_to_logical(PixelPoint { x: lx, y: ly })
    }

    /// Maps a `computer_zoom` crop-relative `0..=1000` point to global logical
    /// coordinates after verifying the zoom geometry still matches this display.
    pub fn zoom_norm_to_logical(
        &self,
        zoom: &ZoomRegion,
        pt: NormPoint,
    ) -> Result<LogicalPoint, String> {
        validate_zoom_geometry(zoom, &self.geometry)?;
        zoom.crop_norm_to_logical(pt)
    }

    /// Maps a `computer_zoom` crop-relative `0..=1000` point to root-window
    /// physical pixels after verifying the zoom geometry still matches.
    pub fn zoom_norm_to_root_pixel(
        &self,
        zoom: &ZoomRegion,
        pt: NormPoint,
    ) -> Result<(i32, i32), String> {
        validate_zoom_geometry(zoom, &self.geometry)?;
        let local = zoom.crop_norm_to_physical(pt)?;
        self.local_pixel_to_root(local)
    }
}

/// Verifies that a saved [`ZoomRegion`] still matches live display/window
/// geometry (failing closed with `E_STALE_FRAME` if moved, resized, or rescaled).
pub fn validate_zoom_geometry(zoom: &ZoomRegion, live: &DisplayGeometry) -> Result<(), String> {
    if zoom.geometry != *live {
        return Err(format!(
            "{ERR_STALE_FRAME}: zoom region '{}' geometry no longer matches live display/window \
             bounds; capture a fresh screenshot or zoom crop",
            zoom.zoom_id
        ));
    }
    Ok(())
}

/// Selects the requested display by exact `display_id`, or defaults to the
/// primary display (falling back to the first reported display).
pub fn select_display<'a>(
    displays: &'a [HostDisplayInfo],
    requested_id: Option<&str>,
) -> Result<&'a HostDisplayInfo, String> {
    if displays.is_empty() {
        return Err("no active host displays available".into());
    }
    if let Some(id) = requested_id {
        return displays
            .iter()
            .find(|d| d.display_id == id)
            .ok_or_else(|| format!("host display '{id}' not found"));
    }
    Ok(displays
        .iter()
        .find(|d| d.primary)
        .unwrap_or(&displays[0]))
}

/// Finds the display whose logical bounds contain `pt`.
pub fn display_for_logical_point(
    displays: &[HostDisplayInfo],
    pt: LogicalPoint,
) -> Option<&HostDisplayInfo> {
    displays.iter().find(|d| d.contains_logical(pt))
}

/// Finds the display with the largest overlap area against `rect` (or the
/// primary/first display when `rect` lies outside all monitors).
pub fn display_for_rect(displays: &[HostDisplayInfo], rect: QuartzRect) -> Option<&HostDisplayInfo> {
    let mut best: Option<(&HostDisplayInfo, f64)> = None;
    for d in displays {
        let dr = d.logical_rect();
        let ox = (rect.x + rect.width).min(dr.x + dr.width) - rect.x.max(dr.x);
        let oy = (rect.y + rect.height).min(dr.y + dr.height) - rect.y.max(dr.y);
        if ox > 0.0 && oy > 0.0 {
            let area = ox * oy;
            if best.is_none_or(|(_, prev)| area > prev) {
                best = Some((d, area));
            }
        }
    }
    best.map(|(d, _)| d)
        .or_else(|| displays.iter().find(|d| d.primary))
        .or_else(|| displays.first())
}

/// Builds a [`DisplayGeometry`] for a single-window capture anchored at
/// `window_bounds` on `display`, preserving Retina/fractional backing scale and
/// negative multi-monitor origins.
pub fn window_geometry_on_display(
    window_bounds: QuartzRect,
    display: &HostDisplayInfo,
    captured_physical: Option<(u32, u32)>,
) -> Result<DisplayGeometry, String> {
    window_bounds.validate()?;
    display.geometry.validate()?;
    let (pw, ph) = match captured_physical {
        Some(pair) => pair,
        None => {
            let sx = display.geometry.effective_scale_x();
            let sy = display.geometry.effective_scale_y();
            (
                round_dim("physical_width", window_bounds.width * sx)?,
                round_dim("physical_height", window_bounds.height * sy)?,
            )
        }
    };
    geometry_from_bounds_and_physical(window_bounds, pw, ph)
}

/// Clips `window_bounds` to the captured backing pixels of `base` (using inward
/// `ceil`/`floor` rounding so fractional-scale crops never bleed outside
/// `window_bounds` or map `x = 0` outside `window_bounds`), returning the pixel
/// crop rectangle and matching [`DisplayGeometry`].
pub fn clip_window_to_output(
    window_bounds: QuartzRect,
    display: &HostDisplayInfo,
    base: DisplayGeometry,
) -> Result<(PixelRect, DisplayGeometry), String> {
    window_bounds.validate()?;
    base.validate()?;
    let fw = f64::from(base.physical_width);
    let fh = f64::from(base.physical_height);
    let sx = base.effective_scale_x();
    let sy = base.effective_scale_y();
    let mut x1 = ((window_bounds.x - base.origin_x) * sx).ceil().clamp(0.0, fw) as u32;
    let mut y1 = ((window_bounds.y - base.origin_y) * sy).ceil().clamp(0.0, fh) as u32;
    let mut x2 = ((window_bounds.x + window_bounds.width - base.origin_x) * sx)
        .floor()
        .clamp(0.0, fw) as u32;
    let mut y2 = ((window_bounds.y + window_bounds.height - base.origin_y) * sy)
        .floor()
        .clamp(0.0, fh) as u32;
    if x2 <= x1 || y2 <= y1 {
        // Sub-pixel overlap fallback (e.g. 1 px window at scale < 1.0).
        x1 = ((window_bounds.x - base.origin_x) * sx).round().clamp(0.0, fw) as u32;
        y1 = ((window_bounds.y - base.origin_y) * sy).round().clamp(0.0, fh) as u32;
        x2 = ((window_bounds.x + window_bounds.width - base.origin_x) * sx)
            .round()
            .clamp(0.0, fw) as u32;
        y2 = ((window_bounds.y + window_bounds.height - base.origin_y) * sy)
            .round()
            .clamp(0.0, fh) as u32;
    }
    if x2 <= x1 || y2 <= y1 {
        return Err("focused window is outside captured output bounds".into());
    }
    let (w, h) = (x2 - x1, y2 - y1);
    let cx = (base.origin_x + f64::from(x1) / sx).max(window_bounds.x);
    let cy = (base.origin_y + f64::from(y1) / sy).max(window_bounds.y);
    let max_x = (window_bounds.x + window_bounds.width)
        .min(base.origin_x + f64::from(base.logical_width));
    let max_y = (window_bounds.y + window_bounds.height)
        .min(base.origin_y + f64::from(base.logical_height));
    let mut cw = (f64::from(w) / sx).min(max_x - cx);
    let mut ch = (f64::from(h) / sy).min(max_y - cy);
    // Keep integer-rounded logical dimensions from stepping past the right or
    // bottom edge of `window_bounds` or `base` at normalized `1000`.
    if cw >= 1.0 && cx + cw.round() > max_x {
        cw = cw.floor();
    }
    if ch >= 1.0 && cy + ch.round() > max_y {
        ch = ch.floor();
    }
    let clipped = QuartzRect {
        x: cx,
        y: cy,
        width: cw,
        height: ch,
    };
    let geom = window_geometry_on_display(clipped, display, Some((w, h)))?;
    Ok((
        PixelRect {
            x: x1,
            y: y1,
            width: w,
            height: h,
        },
        geom,
    ))
}

fn geometry_from_bounds_and_physical(
    bounds: QuartzRect,
    physical_width: u32,
    physical_height: u32,
) -> Result<DisplayGeometry, String> {
    bounds.validate()?;
    let lw = round_dim("logical_width", bounds.width)?;
    let lh = round_dim("logical_height", bounds.height)?;
    if physical_width == 0
        || physical_width > MAX_DISPLAY_DIM
        || physical_height == 0
        || physical_height > MAX_DISPLAY_DIM
    {
        return Err(format!(
            "invalid physical dimensions {physical_width}x{physical_height}: expected 1..={MAX_DISPLAY_DIM}"
        ));
    }
    let sx = f64::from(physical_width) / f64::from(lw);
    let sy = f64::from(physical_height) / f64::from(lh);
    if !sx.is_finite()
        || !sy.is_finite()
        || !(MIN_SCALE_FACTOR..=MAX_SCALE_FACTOR).contains(&sx)
        || !(MIN_SCALE_FACTOR..=MAX_SCALE_FACTOR).contains(&sy)
    {
        return Err(format!(
            "effective display scale ({sx:.4}, {sy:.4}) outside {MIN_SCALE_FACTOR}..={MAX_SCALE_FACTOR}"
        ));
    }
    let geom = DisplayGeometry {
        origin_x: normalize_zero(bounds.x),
        origin_y: normalize_zero(bounds.y),
        logical_width: lw,
        logical_height: lh,
        physical_width,
        physical_height,
        scale_factor: sx,
    };
    geom.validate()?;
    Ok(geom)
}

fn validate_primary_height(primary_height: f64) -> Result<(), String> {
    if !primary_height.is_finite() || primary_height <= 0.0 {
        return Err("primary display height must be finite and > 0".into());
    }
    Ok(())
}

fn validate_display_id(id: String) -> Result<String, String> {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err("display_id must be non-empty without control chars".into());
    }
    Ok(trimmed.to_string())
}

fn round_dim(name: &str, raw: f64) -> Result<u32, String> {
    if !raw.is_finite() || raw <= 0.0 {
        return Err(format!("invalid {name}: must be finite and > 0"));
    }
    let rounded = raw.round().max(1.0);
    if rounded > f64::from(MAX_DISPLAY_DIM) {
        return Err(format!(
            "invalid {name}={rounded}: exceeds max {MAX_DISPLAY_DIM}"
        ));
    }
    Ok(rounded as u32)
}

fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 {
        0.0
    } else {
        v
    }
}
