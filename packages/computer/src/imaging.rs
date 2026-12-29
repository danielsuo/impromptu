//! Bounded screenshot decode, aspect-preserving downscale, subtle cursor
//! overlay, full-resolution `computer_zoom` cropping, and `Part::InlineData`
//! encoding.
//!
//! Decodes PNG captures exclusively through `PngDecoder::with_limits` with
//! strict dimension and allocation ceilings (and never reads ancillary EXIF or
//! WebP metadata chunks) to prevent decompression-bomb OOMs.

use crate::coords::{norm_to_image_pixel, NormPoint, PixelPoint, PixelRect, MAX_DISPLAY_DIM};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngDecoder, PngEncoder};
use image::codecs::webp::WebPEncoder;
use image::imageops::{self, FilterType};
use image::{DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, Limits, Rgba, RgbaImage};
use impromptu_core::agent::Part;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Cursor;

/// Maximum raw encoded PNG payload accepted from a backend (32 MiB).
pub const MAX_RAW_CAPTURE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum decoded pixel count accepted from a single capture (32 MP).
pub const MAX_CAPTURE_PIXELS: u64 = 32 * 1024 * 1024;
/// Maximum decoded RGBA byte allocation for a single capture (128 MiB).
pub const MAX_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
/// Default JPEG quality used when `ImageEncoding::Jpeg` or size fallback runs.
pub const DEFAULT_JPEG_QUALITY: u8 = 82;
/// Minimum fallback JPEG quality when shrinking below `max_inline_bytes`.
const MIN_JPEG_QUALITY: u8 = 55;

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Output raster encoding for inline screenshots.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImageEncoding {
    #[default]
    Png,
    Webp,
    Jpeg,
}

impl ImageEncoding {
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Webp => "image/webp",
            Self::Jpeg => "image/jpeg",
        }
    }
}

/// Rendering options for encoding a captured frame or zoom crop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderOptions {
    pub max_width: u32,
    pub max_height: u32,
    pub max_inline_bytes: usize,
    pub format: ImageEncoding,
    pub cursor_norm: Option<NormPoint>,
    pub draw_cursor: bool,
}

/// Encoded screenshot payload ready to attach via `OutputTurnExt::with_parts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedFrame {
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub byte_len: usize,
    pub sha256: String,
    pub part: Part,
}

/// Decodes a base64-encoded PNG capture with a pre-decode size guard.
pub fn decode_png_base64(data_b64: &str) -> Result<RgbaImage, String> {
    let trimmed = data_b64.trim();
    if trimmed.is_empty() {
        return Err("empty screenshot base64 payload".into());
    }
    let max_b64_len = MAX_RAW_CAPTURE_BYTES.div_ceil(3).saturating_mul(4) + 1024;
    if trimmed.len() > max_b64_len {
        return Err(format!(
            "screenshot base64 length {} exceeds max {max_b64_len}",
            trimmed.len()
        ));
    }
    let raw = B64
        .decode(trimmed)
        .map_err(|e| format!("invalid screenshot base64: {e}"))?;
    decode_png_bytes(&raw)
}

/// Decodes raw PNG bytes into an [`RgbaImage`] with strict header and memory limits.
pub fn decode_png_bytes(data: &[u8]) -> Result<RgbaImage, String> {
    if data.is_empty() {
        return Err("empty PNG capture".into());
    }
    if data.len() > MAX_RAW_CAPTURE_BYTES {
        return Err(format!(
            "PNG capture size {} exceeds max {MAX_RAW_CAPTURE_BYTES} bytes",
            data.len()
        ));
    }
    if !data.starts_with(PNG_MAGIC) {
        return Err("capture payload is missing PNG magic header".into());
    }
    if data.len() >= 24 && &data[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        validate_dimensions(w, h)?;
    }

    let limits = bounded_limits();
    let mut decoder = PngDecoder::with_limits(Cursor::new(data), limits)
        .map_err(|e| format!("PNG decode header error: {e}"))?;
    let (w, h) = decoder.dimensions();
    validate_dimensions(w, h)?;
    let total = decoder.total_bytes();
    if total > MAX_DECODE_ALLOC_BYTES {
        return Err(format!(
            "PNG decoded size {total} exceeds max {MAX_DECODE_ALLOC_BYTES} bytes"
        ));
    }
    decoder
        .set_limits(bounded_limits())
        .map_err(|e| format!("PNG decode limit error: {e}"))?;
    let img = DynamicImage::from_decoder(decoder).map_err(|e| format!("PNG decode error: {e}"))?;
    Ok(img.into_rgba8())
}

/// Encodes an [`RgbaImage`] to PNG bytes (used by tests and lossless storage).
pub fn encode_png_bytes(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, PngFilterType::Adaptive)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(|e| format!("PNG encode error: {e}"))?;
    Ok(out)
}

/// Computes aspect-preserving target dimensions that never upscale `src`.
pub fn fit_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let max_w = max_w.max(1);
    let max_h = max_h.max(1);
    if src_w <= max_w && src_h <= max_h {
        return (src_w.max(1), src_h.max(1));
    }
    let scale_x = f64::from(max_w) / f64::from(src_w.max(1));
    let scale_y = f64::from(max_h) / f64::from(src_h.max(1));
    let scale = scale_x.min(scale_y).min(1.0);
    let w = (f64::from(src_w) * scale)
        .round()
        .clamp(1.0, f64::from(max_w)) as u32;
    let h = (f64::from(src_h) * scale)
        .round()
        .clamp(1.0, f64::from(max_h)) as u32;
    (w, h)
}

/// Extracts an exact full-resolution crop from `src` without resampling.
pub fn crop_rgba(src: &RgbaImage, rect: PixelRect) -> Result<RgbaImage, String> {
    if rect.width == 0 || rect.height == 0 {
        return Err("crop rectangle must be non-empty".into());
    }
    let end_x = rect
        .x
        .checked_add(rect.width)
        .ok_or_else(|| "crop rectangle X overflow".to_string())?;
    let end_y = rect
        .y
        .checked_add(rect.height)
        .ok_or_else(|| "crop rectangle Y overflow".to_string())?;
    if end_x > src.width() || end_y > src.height() {
        return Err(format!(
            "crop rectangle ({},{}) {}x{} exceeds frame {}x{}",
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            src.width(),
            src.height()
        ));
    }
    Ok(imageops::crop_imm(src, rect.x, rect.y, rect.width, rect.height).to_image())
}

/// Draws a compact, high-contrast crosshair + ring cursor marker centered at `pos`.
///
/// Uses a white outer halo and crimson inner ring/ticks so it remains visible
/// on both dark and light UI surfaces while leaving the exact center pixel
/// subtly highlighted.
pub fn draw_cursor_overlay(img: &mut RgbaImage, pos: PixelPoint) {
    let w = img.width() as i32;
    let h = img.height() as i32;
    if w == 0 || h == 0 {
        return;
    }
    let cx = (pos.x as i32).clamp(0, w - 1);
    let cy = (pos.y as i32).clamp(0, h - 1);
    let halo = Rgba([255, 255, 255, 220]);
    let accent = Rgba([220, 38, 38, 235]);
    let dark = Rgba([17, 24, 39, 200]);

    for dy in -10..=10 {
        for dx in -10..=10 {
            let x = cx + dx;
            let y = cy + dy;
            if x < 0 || y < 0 || x >= w || y >= h {
                continue;
            }
            let d2 = dx * dx + dy * dy;
            let on_axis = (dx == 0 && (3..=9).contains(&dy.abs()))
                || (dy == 0 && (3..=9).contains(&dx.abs()));
            let on_axis_halo = (dx.abs() == 1 && (4..=9).contains(&dy.abs()))
                || (dy.abs() == 1 && (4..=9).contains(&dx.abs()));
            let color = if d2 <= 1 || (20..=32).contains(&d2) || on_axis {
                Some(accent)
            } else if (33..=45).contains(&d2) || on_axis_halo {
                Some(halo)
            } else if (46..=56).contains(&d2) {
                Some(dark)
            } else {
                None
            };
            if let Some(src) = color {
                let dst = img.get_pixel_mut(x as u32, y as u32);
                *dst = alpha_blend(*dst, src);
            }
        }
    }
}

/// Downscales `src` to fit `opts`, optionally draws the cursor marker, and
/// encodes the image within `opts.max_inline_bytes` as a [`Part::InlineData`].
pub fn render_frame(src: &RgbaImage, opts: RenderOptions) -> Result<EncodedFrame, String> {
    validate_dimensions(src.width(), src.height())?;
    if opts.max_inline_bytes == 0 {
        return Err("max_inline_bytes must be >= 1".into());
    }
    let (tw, th) = fit_dimensions(src.width(), src.height(), opts.max_width, opts.max_height);
    let mut canvas = if tw == src.width() && th == src.height() {
        src.clone()
    } else {
        imageops::resize(src, tw, th, FilterType::Triangle)
    };
    if opts.draw_cursor {
        if let Some(norm) = opts.cursor_norm {
            if let Some(px) = norm_to_image_pixel(norm, canvas.width(), canvas.height()) {
                draw_cursor_overlay(&mut canvas, px);
            }
        }
    }

    let (mime, bytes) = encode_within_budget(&canvas, opts.format, opts.max_inline_bytes)?;
    let sha256 = hex::encode(Sha256::digest(&bytes));
    let byte_len = bytes.len();
    let data_base64 = B64.encode(&bytes);
    Ok(EncodedFrame {
        mime_type: mime.to_string(),
        width: canvas.width(),
        height: canvas.height(),
        byte_len,
        sha256,
        part: Part::InlineData {
            mime_type: mime.to_string(),
            data_base64,
        },
    })
}

fn encode_within_budget(
    img: &RgbaImage,
    preferred: ImageEncoding,
    max_bytes: usize,
) -> Result<(&'static str, Vec<u8>), String> {
    let first = encode_once(img, preferred, DEFAULT_JPEG_QUALITY)?;
    if first.len() <= max_bytes {
        return Ok((preferred.mime_type(), first));
    }
    if preferred == ImageEncoding::Png {
        let webp = encode_once(img, ImageEncoding::Webp, DEFAULT_JPEG_QUALITY)?;
        if webp.len() <= max_bytes {
            return Ok((ImageEncoding::Webp.mime_type(), webp));
        }
    }
    for quality in [DEFAULT_JPEG_QUALITY, 70, MIN_JPEG_QUALITY] {
        if preferred == ImageEncoding::Jpeg && quality == DEFAULT_JPEG_QUALITY {
            continue;
        }
        let jpg = encode_once(img, ImageEncoding::Jpeg, quality)?;
        if jpg.len() <= max_bytes {
            return Ok((ImageEncoding::Jpeg.mime_type(), jpg));
        }
    }
    Err(format!(
        "encoded screenshot ({}x{}) exceeds max_inline_bytes ({max_bytes})",
        img.width(),
        img.height()
    ))
}

fn encode_once(img: &RgbaImage, fmt: ImageEncoding, jpeg_quality: u8) -> Result<Vec<u8>, String> {
    match fmt {
        ImageEncoding::Png => encode_png_bytes(img),
        ImageEncoding::Webp => {
            let mut out = Vec::new();
            WebPEncoder::new_lossless(&mut out)
                .encode(
                    img.as_raw(),
                    img.width(),
                    img.height(),
                    ExtendedColorType::Rgba8,
                )
                .map_err(|e| format!("WebP encode error: {e}"))?;
            Ok(out)
        }
        ImageEncoding::Jpeg => {
            let rgb = DynamicImage::ImageRgba8(img.clone()).into_rgb8();
            let mut out = Vec::new();
            JpegEncoder::new_with_quality(&mut out, jpeg_quality)
                .encode(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                    ExtendedColorType::Rgb8,
                )
                .map_err(|e| format!("JPEG encode error: {e}"))?;
            Ok(out)
        }
    }
}

fn alpha_blend(dst: Rgba<u8>, src: Rgba<u8>) -> Rgba<u8> {
    let sa = u32::from(src.0[3]);
    let inv = 255 - sa;
    let r = ((u32::from(src.0[0]) * sa + u32::from(dst.0[0]) * inv + 127) / 255) as u8;
    let g = ((u32::from(src.0[1]) * sa + u32::from(dst.0[1]) * inv + 127) / 255) as u8;
    let b = ((u32::from(src.0[2]) * sa + u32::from(dst.0[2]) * inv + 127) / 255) as u8;
    let a = dst.0[3].max(src.0[3]);
    Rgba([r, g, b, a])
}

fn bounded_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DISPLAY_DIM);
    limits.max_image_height = Some(MAX_DISPLAY_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    limits
}

fn validate_dimensions(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 || w > MAX_DISPLAY_DIM || h > MAX_DISPLAY_DIM {
        return Err(format!(
            "invalid capture dimensions {w}x{h} (expected 1..={MAX_DISPLAY_DIM})"
        ));
    }
    let pixels = u64::from(w).saturating_mul(u64::from(h));
    if pixels > MAX_CAPTURE_PIXELS {
        return Err(format!(
            "capture pixel count {pixels} exceeds max {MAX_CAPTURE_PIXELS}"
        ));
    }
    Ok(())
}
