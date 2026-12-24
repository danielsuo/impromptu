//! Behavioral tests for bounded raster thumbnail generation, canonical tier clamping,
//! decompression-bomb/corrupt-input safety, store-scoped LRU caching, single-flight dedup,
//! bounded blocking concurrency, and purge-on-delete in `impromptu_services::blobs`.

use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{ExtendedColorType, Frame, ImageEncoder, ImageReader, Rgb, RgbImage, Rgba, RgbaImage};
use impromptu_services::blobs::{
    blob_etag, delete_blob_in_store, fetch_blob_view, generate_thumbnail, global_thumbnail_cache,
    parse_thumbnail_request, probe_raster_dimensions, put_blob_in_store, store_thumbnail_scope,
    BlobViewError, ThumbnailCache, ThumbnailCacheConfig, ThumbnailError, ThumbnailOutcome,
    ThumbnailTier, MAX_THUMB_SOURCE_DIM,
};
use impromptu_store::{human_caller, in_memory_store};
use std::io::Cursor;
use std::sync::Arc;
use std::time::Instant;

const TEST_MAX_BLOB_BYTES: usize = 8 * 1024 * 1024;

/// Builds a deterministic screenshot-like RGB image (UI chrome, gradients, chart stripes, and
/// crisp pseudo-text blocks) so PNG/JPEG sizes reflect realistic captures.
fn make_screenshot_rgb(width: u32, height: u32, seed: u8) -> RgbImage {
    let mut img = RgbImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let px = if y < 48 {
                Rgb([24u8.wrapping_add(seed), 28, 38])
            } else if x < width / 5 {
                let stripe = ((y / 28) % 2) as u8 * 10;
                Rgb([32 + stripe, 36 + stripe, 48 + stripe])
            } else if (y % 24) >= 6 && (y % 24) <= 13 && ((x / 7 + y / 24) % 3 != 0) {
                let glyph = (((x.wrapping_mul(31) ^ y.wrapping_mul(17)) & 0x3f) as u8)
                    .wrapping_add(seed);
                Rgb([40u8.wrapping_add(glyph), 50u8.wrapping_add(glyph / 2), 70])
            } else {
                let r = ((x * 255 / width.max(1)) as u8).wrapping_add(seed);
                let g = ((y * 255 / height.max(1)) as u8).wrapping_add(((x ^ y) & 0x1f) as u8);
                let b = (((x + y) * 191 / (width + height).max(1)) as u8)
                    .wrapping_add(((x.wrapping_mul(13) ^ y.wrapping_mul(7)) & 0x0f) as u8);
                Rgb([r, g, b])
            };
            img.put_pixel(x, y, px);
        }
    }
    img
}

fn encode_png_rgb(img: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(img.as_raw(), img.width(), img.height(), ExtendedColorType::Rgb8)
        .expect("encode png");
    out
}

fn encode_png_rgba(img: &RgbaImage) -> Vec<u8> {
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(img.as_raw(), img.width(), img.height(), ExtendedColorType::Rgba8)
        .expect("encode rgba png");
    out
}

fn encode_jpeg_rgb(img: &RgbImage, quality: u8) -> Vec<u8> {
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .encode(img.as_raw(), img.width(), img.height(), ExtendedColorType::Rgb8)
        .expect("encode jpeg");
    out
}

fn encode_webp_rgb(img: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .encode(img.as_raw(), img.width(), img.height(), ExtendedColorType::Rgb8)
        .expect("encode webp");
    out
}

fn encode_gif_rgba(img: RgbaImage) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = GifEncoder::new(&mut out);
        enc.encode_frame(Frame::new(img)).expect("encode gif");
    }
    out
}

fn decode_dims(bytes: &[u8]) -> (u32, u32) {
    ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .expect("guess format")
        .into_dimensions()
        .expect("read dimensions")
}

/// Inserts a minimal big-endian TIFF EXIF APP1 segment specifying `orientation` right after SOI.
fn inject_jpeg_exif_orientation(jpeg: &[u8], orientation: u16) -> Vec<u8> {
    assert!(jpeg.starts_with(&[0xFF, 0xD8]));
    let [oh, ol] = orientation.to_be_bytes();
    let payload: [u8; 32] = [
        b'E', b'x', b'i', b'f', 0, 0, // EXIF header
        b'M', b'M', 0x00, 0x2A, 0, 0, 0, 8, // Big-endian TIFF header, IFD0 at offset 8
        0, 1, // 1 entry
        0x01, 0x12, // Tag: Orientation
        0x00, 0x03, // Type: SHORT
        0, 0, 0, 1, // Count: 1
        oh, ol, 0, 0, // Value
        0, 0, 0, 0, // Next IFD offset
    ];
    let seg_len = u16::try_from(payload.len() + 2).expect("seg len").to_be_bytes();
    let mut out = Vec::with_capacity(jpeg.len() + 4 + payload.len());
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&[0xFF, 0xE1, seg_len[0], seg_len[1]]);
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn fake_png_ihdr(width: u32, height: u32, bit_depth: u8, color_type: u8) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    out.extend_from_slice(&13u32.to_be_bytes());
    let mut chunk = Vec::new();
    chunk.extend_from_slice(b"IHDR");
    chunk.extend_from_slice(&width.to_be_bytes());
    chunk.extend_from_slice(&height.to_be_bytes());
    chunk.extend_from_slice(&[bit_depth, color_type, 0, 0, 0]);
    let crc = crc32_ieee(&chunk);
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&crc.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(b"IDAT");
    out.extend_from_slice(&crc32_ieee(b"IDAT").to_be_bytes());
    out
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn minimal_tiff_exif_orientation(orientation: u16) -> [u8; 26] {
    let [oh, ol] = orientation.to_be_bytes();
    [
        b'M', b'M', 0x00, 0x2A, 0, 0, 0, 8, // Big-endian TIFF header, IFD0 at offset 8
        0, 1, // 1 entry
        0x01, 0x12, // Tag: Orientation
        0x00, 0x03, // Type: SHORT
        0, 0, 0, 1, // Count: 1
        oh, ol, 0, 0, // Value
        0, 0, 0, 0, // Next IFD offset
    ]
}

fn make_webp_vp8x_prefix(
    riff_size: u32,
    vp8x_size: u32,
    flags: u8,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBPVP8X");
    out.extend_from_slice(&vp8x_size.to_le_bytes());
    out.extend_from_slice(&[flags, 0, 0, 0]);
    out.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
    out.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
    out
}

fn push_riff_chunk(out: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8], pad_odd: bool) {
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&u32::try_from(payload.len()).expect("chunk len").to_le_bytes());
    out.extend_from_slice(payload);
    if pad_odd && payload.len() % 2 == 1 {
        out.push(0);
    }
}

fn fake_webp_exif_bomb(
    width: u32,
    height: u32,
    flags: u8,
    vp8_payload: &[u8],
    exif_size: u32,
) -> Vec<u8> {
    let mut out = make_webp_vp8x_prefix(0xFFFF_FFFF, 10, flags, width, height);
    push_riff_chunk(&mut out, b"VP8 ", vp8_payload, true);
    out.extend_from_slice(b"EXIF");
    out.extend_from_slice(&exif_size.to_le_bytes());
    out
}

fn fake_vp8_keyframe_header(width: u16, height: u16) -> [u8; 10] {
    let [wl, wh] = width.to_le_bytes();
    let [hl, hh] = height.to_le_bytes();
    [0x00, 0x00, 0x00, 0x9d, 0x01, 0x2a, wl, wh, hl, hh]
}

fn make_webp_anmf_header(width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![0u8; 6]; // frame_x = 0, frame_y = 0
    out.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
    out.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
    out.extend_from_slice(&[10, 0, 0, 0]); // duration = 10ms, flags = 0
    out
}

fn wrap_webp_vp8x_with_exif(
    simple_webp: &[u8],
    width: u32,
    height: u32,
    exif: &[u8],
    pad_exif: bool,
) -> Vec<u8> {
    assert!(simple_webp.len() >= 20 && &simple_webp[12..16] == b"VP8L");
    let vp8l_len = u32::from_le_bytes(simple_webp[16..20].try_into().unwrap()) as usize;
    let vp8l_payload = &simple_webp[20..20 + vp8l_len];
    let mut out = make_webp_vp8x_prefix(0, 10, 0x08, width, height);
    push_riff_chunk(&mut out, b"VP8L", vp8l_payload, true);
    // Odd-length unknown chunk verifies RIFF 1-byte pad advancement before EXIF.
    push_riff_chunk(&mut out, b"JUNK", b"abc", true);
    push_riff_chunk(&mut out, b"EXIF", exif, pad_exif);
    let riff_size = u32::try_from(out.len() - 8).expect("riff size");
    out[4..8].copy_from_slice(&riff_size.to_le_bytes());
    out
}

#[cfg(target_os = "linux")]
fn read_vm_peak_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|line| {
        let rest = line.strip_prefix("VmPeak:")?;
        rest.split_whitespace().next()?.parse::<u64>().ok()
    })
}

#[test]
fn blob_thumb_query_parsing_clamps_to_canonical_tiers() {
    assert_eq!(parse_thumbnail_request(None, None), Ok(None));
    assert_eq!(parse_thumbnail_request(None, Some("0")), Ok(None));
    assert_eq!(parse_thumbnail_request(None, Some("false")), Ok(None));
    assert_eq!(parse_thumbnail_request(None, Some("1")), Ok(Some(ThumbnailTier::W640)));
    assert_eq!(parse_thumbnail_request(None, Some("TRUE")), Ok(Some(ThumbnailTier::W640)));
    assert_eq!(parse_thumbnail_request(Some("1"), None), Ok(Some(ThumbnailTier::W320)));
    assert_eq!(parse_thumbnail_request(Some("180"), None), Ok(Some(ThumbnailTier::W320)));
    assert_eq!(parse_thumbnail_request(Some("320"), None), Ok(Some(ThumbnailTier::W320)));
    assert_eq!(parse_thumbnail_request(Some("321"), None), Ok(Some(ThumbnailTier::W640)));
    assert_eq!(parse_thumbnail_request(Some("640"), None), Ok(Some(ThumbnailTier::W640)));
    assert_eq!(parse_thumbnail_request(Some("4096"), None), Ok(Some(ThumbnailTier::W640)));
    assert_eq!(
        parse_thumbnail_request(Some("99999999999999999999"), None),
        Ok(Some(ThumbnailTier::W640))
    );
    assert_eq!(parse_thumbnail_request(Some("200"), Some("1")), Ok(Some(ThumbnailTier::W320)));

    for bad_w in ["", "0", "000", "-1", "+320", "abc", "320px", "320.5"] {
        assert!(parse_thumbnail_request(Some(bad_w), None).is_err(), "w={bad_w:?}");
    }
    for bad_t in ["", "2", "yes", "maybe"] {
        assert!(parse_thumbnail_request(None, Some(bad_t)).is_err(), "thumb={bad_t:?}");
    }
    assert!(parse_thumbnail_request(Some("320"), Some("0")).is_err());
}

#[test]
fn blob_thumb_resizes_png_jpeg_webp_gif_and_preserves_aspect_and_alpha() {
    let shot = make_screenshot_rgb(1440, 900, 7);
    let png = encode_png_rgb(&shot);
    let jpg = encode_jpeg_rgb(&shot, 90);
    let webp = encode_webp_rgb(&shot);

    assert_eq!(probe_raster_dimensions("image/png", &png), Some((1440, 900)));
    assert_eq!(probe_raster_dimensions("image/jpeg", &jpg), Some((1440, 900)));
    assert_eq!(probe_raster_dimensions("image/webp", &webp), Some((1440, 900)));

    for (mime, raw, label) in [
        ("image/png", &png, "png"),
        ("image/jpeg", &jpg, "jpeg"),
        ("image/webp", &webp, "webp"),
    ] {
        let t640 = match generate_thumbnail(mime, raw, ThumbnailTier::W640).expect(label) {
            ThumbnailOutcome::Resized(t) => t,
            ThumbnailOutcome::Original => panic!("{label} 1440x900 should resize at 640"),
        };
        assert_eq!((t640.width, t640.height), (640, 400), "{label}");
        assert_eq!(decode_dims(&t640.data), (640, 400), "{label}");
        assert!(
            matches!(t640.mime_type, "image/jpeg" | "image/webp"),
            "{label}: {}",
            t640.mime_type
        );
        assert!(
            raw.len() >= t640.data.len() * 4,
            "{label} expected >= 4x reduction: raw={} thumb640={}",
            raw.len(),
            t640.data.len()
        );
        assert!(t640.etag.starts_with('"') && t640.etag.ends_with('"'));
        assert_ne!(t640.etag, blob_etag(&impromptu_services::blobs::sha256_hex(raw)));

        let t320 = match generate_thumbnail(mime, raw, ThumbnailTier::W320).expect(label) {
            ThumbnailOutcome::Resized(t) => t,
            ThumbnailOutcome::Original => panic!("{label} 1440x900 should resize at 320"),
        };
        assert_eq!((t320.width, t320.height), (320, 200), "{label}");
        assert_eq!(decode_dims(&t320.data), (320, 200), "{label}");
        assert_ne!(t320.etag, t640.etag);
        println!(
            "RECEIPT {label} 1440x900: raw={}B w640={}B ({:.2}x, {}) w320={}B ({:.2}x, {})",
            raw.len(),
            t640.data.len(),
            raw.len() as f64 / t640.data.len() as f64,
            t640.mime_type,
            t320.data.len(),
            raw.len() as f64 / t320.data.len() as f64,
            t320.mime_type,
        );
    }

    // Transparent RGBA PNG keeps alpha via lossless WebP.
    let mut alpha_img = RgbaImage::new(1200, 600);
    for y in 0..600 {
        for x in 0..1200 {
            let a = if x < 300 { 0 } else { 255 };
            alpha_img.put_pixel(x, y, Rgba([(x & 255) as u8, (y & 255) as u8, ((x ^ y) & 255) as u8, a]));
        }
    }
    let alpha_png = encode_png_rgba(&alpha_img);
    let alpha_thumb = match generate_thumbnail("image/png", &alpha_png, ThumbnailTier::W320).unwrap() {
        ThumbnailOutcome::Resized(t) => t,
        ThumbnailOutcome::Original => panic!("transparent PNG should resize"),
    };
    assert_eq!(alpha_thumb.mime_type, "image/webp");
    assert_eq!((alpha_thumb.width, alpha_thumb.height), (320, 160));
    let decoded_alpha = ImageReader::new(Cursor::new(&*alpha_thumb.data))
        .with_guessed_format()
        .unwrap()
        .decode()
        .unwrap()
        .to_rgba8();
    assert_eq!(decoded_alpha.get_pixel(0, 80).0[3], 0);
    assert_eq!(decoded_alpha.get_pixel(300, 80).0[3], 255);

    // GIF resizes cleanly (first frame).
    let mut gif_img = RgbaImage::new(960, 480);
    for y in 0..480 {
        for x in 0..960 {
            gif_img.put_pixel(
                x,
                y,
                Rgba([((x * 3) & 255) as u8, ((y * 5) & 255) as u8, ((x ^ y) & 255) as u8, 255]),
            );
        }
    }
    let gif = encode_gif_rgba(gif_img);
    let gif_thumb = match generate_thumbnail("image/gif", &gif, ThumbnailTier::W320).unwrap() {
        ThumbnailOutcome::Resized(t) => t,
        ThumbnailOutcome::Original => panic!("GIF should resize"),
    };
    assert_eq!((gif_thumb.width, gif_thumb.height), (320, 160));
    assert!(gif_thumb.data.len() < gif.len());

    // EXIF orientation 6 (Rotate90) swaps 500x1000 raw into 1000x500 display dimensions.
    let portrait_rgb = make_screenshot_rgb(500, 1000, 19);
    let raw_portrait = encode_jpeg_rgb(&portrait_rgb, 90);
    let rotated = inject_jpeg_exif_orientation(&raw_portrait, 6);
    assert_eq!(probe_raster_dimensions("image/jpeg", &rotated), Some((1000, 500)));
    let rot_thumb = match generate_thumbnail("image/jpeg", &rotated, ThumbnailTier::W640).unwrap() {
        ThumbnailOutcome::Resized(t) => t,
        ThumbnailOutcome::Original => panic!("rotated 1000x500 JPEG should resize at 640"),
    };
    assert_eq!((rot_thumb.width, rot_thumb.height), (640, 320));
    assert_eq!(decode_dims(&rot_thumb.data), (640, 320));

    // WebP VP8X EXIF orientation 6 works zero-copy with odd-sized chunks (padded or unpadded tail).
    let raw_portrait_webp = encode_webp_rgb(&portrait_rgb);
    let mut odd_exif = minimal_tiff_exif_orientation(6).to_vec();
    odd_exif.push(0);
    for pad_exif in [true, false] {
        let rotated_webp =
            wrap_webp_vp8x_with_exif(&raw_portrait_webp, 500, 1000, &odd_exif, pad_exif);
        assert_eq!(
            probe_raster_dimensions("image/webp", &rotated_webp),
            Some((1000, 500)),
            "pad_exif={pad_exif}"
        );
        let rot_webp_thumb =
            match generate_thumbnail("image/webp", &rotated_webp, ThumbnailTier::W640).unwrap() {
                ThumbnailOutcome::Resized(t) => t,
                ThumbnailOutcome::Original => panic!("rotated 1000x500 WebP should resize at 640"),
            };
        assert_eq!((rot_webp_thumb.width, rot_webp_thumb.height), (640, 320));
        assert_eq!(decode_dims(&rot_webp_thumb.data), (640, 320));
    }

    // Small images and exact-tier widths never upscale; 1-px-tall wide image clamps height to 1.
    let small = encode_png_rgb(&make_screenshot_rgb(320, 200, 1));
    assert!(matches!(
        generate_thumbnail("image/png", &small, ThumbnailTier::W320),
        Ok(ThumbnailOutcome::Original)
    ));
    assert!(matches!(
        generate_thumbnail("image/png", &small, ThumbnailTier::W640),
        Ok(ThumbnailOutcome::Original)
    ));
    let exact_640 = encode_png_rgb(&make_screenshot_rgb(640, 400, 2));
    assert!(matches!(
        generate_thumbnail("image/png", &exact_640, ThumbnailTier::W640),
        Ok(ThumbnailOutcome::Original)
    ));
    assert!(matches!(
        generate_thumbnail("image/png", &exact_640, ThumbnailTier::W320),
        Ok(ThumbnailOutcome::Resized(_))
    ));
    let strip = encode_png_rgb(&make_screenshot_rgb(2000, 1, 3));
    if let ThumbnailOutcome::Resized(t) =
        generate_thumbnail("image/png", &strip, ThumbnailTier::W320).unwrap()
    {
        assert_eq!((t.width, t.height), (320, 1));
    }
}

#[test]
fn blob_thumb_rejects_bombs_corrupt_streams_and_non_raster_mimes() {
    // Side > 8192 (even when width <= tier).
    let wide_bomb = fake_png_ihdr(MAX_THUMB_SOURCE_DIM + 1, 10, 8, 2);
    assert!(matches!(
        generate_thumbnail("image/png", &wide_bomb, ThumbnailTier::W320),
        Err(ThumbnailError::LimitExceeded(_))
    ));
    let tall_bomb = fake_png_ihdr(100, MAX_THUMB_SOURCE_DIM + 1, 8, 2);
    assert!(matches!(
        generate_thumbnail("image/png", &tall_bomb, ThumbnailTier::W640),
        Err(ThumbnailError::LimitExceeded(_))
    ));
    assert_eq!(probe_raster_dimensions("image/png", &wide_bomb), None);

    // Both sides <= 8192, total pixels > 32_000_000 (6000 * 6000 = 36 MP).
    let mp_bomb = fake_png_ihdr(6000, 6000, 8, 2);
    assert!(matches!(
        generate_thumbnail("image/png", &mp_bomb, ThumbnailTier::W640),
        Err(ThumbnailError::LimitExceeded(_))
    ));
    assert_eq!(probe_raster_dimensions("image/png", &mp_bomb), None);

    // 32 MP RGBA16 exceeds 128 MiB decoded buffer budget (8000 * 4000 * 8 = 256 MB).
    let rgba16_bomb = fake_png_ihdr(8000, 4000, 16, 6);
    assert!(matches!(
        generate_thumbnail("image/png", &rgba16_bomb, ThumbnailTier::W640),
        Err(ThumbnailError::LimitExceeded(_))
    ));
    assert_eq!(probe_raster_dimensions("image/png", &rgba16_bomb), None);

    // Oversized GIF logical screen (10000 x 10000).
    let mut gif_bomb = Vec::from(&b"GIF89a"[..]);
    gif_bomb.extend_from_slice(&10_000u16.to_le_bytes());
    gif_bomb.extend_from_slice(&10_000u16.to_le_bytes());
    gif_bomb.extend_from_slice(&[0, 0, 0, 0x3B]);
    assert!(matches!(
        generate_thumbnail("image/gif", &gif_bomb, ThumbnailTier::W320),
        Err(ThumbnailError::LimitExceeded(_))
    ));
    assert_eq!(probe_raster_dimensions("image/gif", &gif_bomb), None);

    // Oversized WebP VP8X (10000 x 10000) and VP8L (16384 x 10).
    let mut vp8x_bomb = Vec::from(&b"RIFF\x16\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x00\x00\x00\x00"[..]);
    let w_minus_1 = 9_999u32.to_le_bytes();
    vp8x_bomb.extend_from_slice(&w_minus_1[..3]);
    vp8x_bomb.extend_from_slice(&w_minus_1[..3]);
    assert!(matches!(
        generate_thumbnail("image/webp", &vp8x_bomb, ThumbnailTier::W320),
        Err(ThumbnailError::LimitExceeded(_))
    ));
    let mut vp8l_bomb = Vec::from(&b"RIFF\x11\x00\x00\x00WEBPVP8L\x05\x00\x00\x00\x2f"[..]);
    let vp8l_hdr: u32 = 0x3FFF | (9 << 14);
    vp8l_bomb.extend_from_slice(&vp8l_hdr.to_le_bytes());
    assert!(matches!(
        generate_thumbnail("image/webp", &vp8l_bomb, ThumbnailTier::W320),
        Err(ThumbnailError::LimitExceeded(_))
    ));

    // Oversized JPEG SOF0 header (10000 x 10000) patched onto a valid JPEG.
    let mut jpg_bomb = encode_jpeg_rgb(&make_screenshot_rgb(16, 16, 0), 80);
    let sof0 = jpg_bomb
        .windows(2)
        .position(|w| w == [0xFF, 0xC0])
        .expect("SOF0 marker");
    jpg_bomb[sof0 + 5..sof0 + 7].copy_from_slice(&10_000u16.to_be_bytes());
    jpg_bomb[sof0 + 7..sof0 + 9].copy_from_slice(&10_000u16.to_be_bytes());
    assert!(matches!(
        generate_thumbnail("image/jpeg", &jpg_bomb, ThumbnailTier::W320),
        Err(ThumbnailError::LimitExceeded(_))
    ));

    // Zero dimensions, truncated/corrupt streams, and SVG/BMP masquerading as PNG.
    let zero_png = fake_png_ihdr(0, 100, 8, 2);
    assert!(matches!(
        generate_thumbnail("image/png", &zero_png, ThumbnailTier::W320),
        Err(ThumbnailError::Corrupt(_))
    ));
    let truncated_png = fake_png_ihdr(1000, 800, 8, 2);
    assert!(matches!(
        generate_thumbnail("image/png", &truncated_png, ThumbnailTier::W320),
        Err(ThumbnailError::Corrupt(_))
    ));
    assert!(matches!(
        generate_thumbnail("image/png", b"<svg onload=alert(1)/>", ThumbnailTier::W320),
        Err(ThumbnailError::Corrupt(_))
    ));
    assert!(matches!(
        generate_thumbnail("image/png", b"BM\x00\x00\x00\x00", ThumbnailTier::W320),
        Err(ThumbnailError::Corrupt(_))
    ));
    assert!(matches!(
        generate_thumbnail("image/jpeg", b"\xFF\xD8\xFF\x00corrupt", ThumbnailTier::W320),
        Err(ThumbnailError::Corrupt(_))
    ));

    // Non-raster MIME types are rejected without raster decoding.
    for mime in ["image/svg+xml", "application/pdf", "application/octet-stream", "image/bmp"] {
        assert!(matches!(
            generate_thumbnail(mime, b"<svg/>", ThumbnailTier::W320),
            Err(ThumbnailError::UnsupportedMime(_))
        ));
        assert_eq!(probe_raster_dimensions(mime, b"<svg/>"), None);
    }
}

#[test]
fn blob_thumb_rejects_webp_vp8x_exif_and_frame_bombs_without_large_alloc() {
    // Isolate VmPeak measurement in a single-threaded child on Linux so parallel test threads
    // cannot perturb allocator peak virtual memory.
    #[cfg(target_os = "linux")]
    if std::env::var_os("IMP_TEST_WEBP_BOMB_CHILD").is_none() {
        let exe = std::env::current_exe().expect("current test binary");
        let output = std::process::Command::new(exe)
            .env("IMP_TEST_WEBP_BOMB_CHILD", "1")
            .env_remove("XML_OUTPUT_FILE")
            .env_remove("TESTBRIDGE_TEST_ONLY")
            .env_remove("TEST_SHARD_INDEX")
            .env_remove("TEST_TOTAL_SHARDS")
            .args([
                "--exact",
                "blob_thumb_rejects_webp_vp8x_exif_and_frame_bombs_without_large_alloc",
                "--test-threads=1",
                "--nocapture",
            ])
            .output()
            .expect("spawn webp bomb child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "webp bomb child failed ({:?}):\nstdout:\n{stdout}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
        );
        print!("{stdout}");
        return;
    }

    // Warm allocator/decoder structures before sampling VmPeak.
    let tiny_webp = encode_webp_rgb(&make_screenshot_rgb(8, 8, 0));
    assert_eq!(probe_raster_dimensions("image/webp", &tiny_webp), Some((8, 8)));
    #[cfg(target_os = "linux")]
    let vm_peak_before = read_vm_peak_kib().expect("read VmPeak before");

    // 50-byte VP8X EXIF size bomb (0xFFFF_FFFE), plus small-canvas/unset-flag/u32::MAX,
    // odd-padded VP8, and valid-VP8L-plus-truncated-EXIF variants.
    let exif_bomb_50 = fake_webp_exif_bomb(1_000, 800, 0x08, &[0; 4], 0xFFFF_FFFE);
    assert_eq!(exif_bomb_50.len(), 50);
    let exif_bomb_small = fake_webp_exif_bomb(100, 100, 0x00, &[0; 4], u32::MAX);
    let exif_bomb_odd_pad = fake_webp_exif_bomb(1_000, 800, 0x08, &[0; 3], 0xFFFF_FFFE);
    let mut exif_bomb_valid_vp8l = wrap_webp_vp8x_with_exif(&tiny_webp, 8, 8, &[], false);
    let exif_len_off = exif_bomb_valid_vp8l.len() - 4;
    exif_bomb_valid_vp8l[exif_len_off..].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());

    // Invalid/truncated VP8X header chunk sizes.
    let mut vp8x_short_size = make_webp_vp8x_prefix(0xFFFF_FFFF, 9, 0x00, 1_000, 800);
    push_riff_chunk(&mut vp8x_short_size, b"VP8 ", &[0; 4], true);
    let vp8x_huge_size = make_webp_vp8x_prefix(0xFFFF_FFFF, 0xFFFF_FFFE, 0x00, 1_000, 800);

    // Animated VP8X with a spoofed EXIF subchunk inside ANMF.
    let mut anmf_exif_payload = make_webp_anmf_header(1_000, 800);
    anmf_exif_payload.extend_from_slice(b"EXIF");
    anmf_exif_payload.extend_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
    let mut anmf_exif_bomb = make_webp_vp8x_prefix(0xFFFF_FFFF, 10, 0x02, 1_000, 800);
    push_riff_chunk(&mut anmf_exif_bomb, b"ANIM", &[0; 6], true);
    push_riff_chunk(&mut anmf_exif_bomb, b"ANMF", &anmf_exif_payload, true);

    for (label, bomb, expected_substr) in [
        ("exif_bomb_50", &exif_bomb_50, "truncated"),
        ("exif_bomb_small", &exif_bomb_small, "truncated"),
        ("exif_bomb_odd_pad", &exif_bomb_odd_pad, "truncated"),
        ("exif_bomb_valid_vp8l", &exif_bomb_valid_vp8l, "truncated"),
        ("vp8x_short_size", &vp8x_short_size, "VP8X chunk size"),
        ("vp8x_huge_size", &vp8x_huge_size, "VP8X chunk size"),
        ("anmf_exif_bomb", &anmf_exif_bomb, "truncated"),
    ] {
        assert_eq!(probe_raster_dimensions("image/webp", bomb), None, "{label}");
        let res = generate_thumbnail("image/webp", bomb, ThumbnailTier::W640);
        assert!(
            matches!(&res, Err(ThumbnailError::Corrupt(msg)) if msg.contains(expected_substr)),
            "{label}: unexpected {res:?}"
        );
    }

    // Animated VP8X whose first ANMF ALPH payload starts with "EXIF" + 0xFFFF_FFFE (which
    // image-webp 0.2.4 records into its chunk map on an unseeked second subchunk read).
    let mut anmf_alph_payload = make_webp_anmf_header(641, 1);
    push_riff_chunk(&mut anmf_alph_payload, b"ALPH", b"EXIF\xfe\xff\xff\xff", true);
    push_riff_chunk(&mut anmf_alph_payload, b"VP8 ", &fake_vp8_keyframe_header(641, 1), true);
    let mut anmf_alph_exif = make_webp_vp8x_prefix(0xFFFF_FFFF, 10, 0x02, 641, 1);
    push_riff_chunk(&mut anmf_alph_exif, b"ANIM", &[0; 6], true);
    push_riff_chunk(&mut anmf_alph_exif, b"ANMF", &anmf_alph_payload, true);
    assert_eq!(probe_raster_dimensions("image/webp", &anmf_alph_exif), Some((641, 1)));
    assert!(matches!(
        generate_thumbnail("image/webp", &anmf_alph_exif, ThumbnailTier::W640),
        Err(ThumbnailError::Corrupt(_))
    ));

    // VP8X claiming 1000x800 while embedding a 16383x16383 VP8 keyframe (top-level and in ANMF).
    let huge_vp8 = fake_vp8_keyframe_header(16_383, 16_383);
    let mut vp8x_inner_vp8_bomb = make_webp_vp8x_prefix(0xFFFF_FFFF, 10, 0x00, 1_000, 800);
    push_riff_chunk(&mut vp8x_inner_vp8_bomb, b"VP8 ", &huge_vp8, true);
    let mut anmf_vp8_payload = make_webp_anmf_header(1_000, 800);
    push_riff_chunk(&mut anmf_vp8_payload, b"VP8 ", &huge_vp8, true);
    let mut anmf_inner_vp8_bomb = make_webp_vp8x_prefix(0xFFFF_FFFF, 10, 0x02, 1_000, 800);
    push_riff_chunk(&mut anmf_inner_vp8_bomb, b"ANIM", &[0; 6], true);
    push_riff_chunk(&mut anmf_inner_vp8_bomb, b"ANMF", &anmf_vp8_payload, true);
    for (label, bomb) in [
        ("vp8x_inner_vp8_bomb", &vp8x_inner_vp8_bomb),
        ("anmf_inner_vp8_bomb", &anmf_inner_vp8_bomb),
    ] {
        assert_eq!(probe_raster_dimensions("image/webp", bomb), None, "{label}");
        assert!(
            matches!(
                generate_thumbnail("image/webp", bomb, ThumbnailTier::W640),
                Err(ThumbnailError::LimitExceeded(_))
            ),
            "{label}"
        );
    }

    #[cfg(target_os = "linux")]
    {
        let vm_peak_after = read_vm_peak_kib().expect("read VmPeak after");
        let delta_kib = vm_peak_after.saturating_sub(vm_peak_before);
        assert!(
            delta_kib < 64 * 1024,
            "WebP bomb checks grew VmPeak by {delta_kib} KiB (before={vm_peak_before}, after={vm_peak_after})"
        );
        println!("RECEIPT webp_bomb_vm_peak_delta_kib={delta_kib}");
    }

    // Complete (non-truncated) WebP EXIF chunk above the 8 MiB auxiliary cap is rejected.
    let oversized_exif = vec![0u8; 8 * 1024 * 1024 + 1];
    let oversized_exif_webp = wrap_webp_vp8x_with_exif(&tiny_webp, 8, 8, &oversized_exif, false);
    assert_eq!(probe_raster_dimensions("image/webp", &oversized_exif_webp), None);
    let oversized_res = generate_thumbnail("image/webp", &oversized_exif_webp, ThumbnailTier::W320);
    assert!(
        matches!(&oversized_res, Err(ThumbnailError::LimitExceeded(msg)) if msg.contains("EXIF")),
        "unexpected {oversized_res:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blob_thumb_cache_single_flight_concurrency_eviction_and_purge() {
    let store_a = in_memory_store();
    let store_b = in_memory_store();
    let caller = human_caller();
    let scope_a = store_thumbnail_scope(&store_a);
    let scope_b = store_thumbnail_scope(&store_b);
    assert_ne!(scope_a, scope_b);

    let png = encode_png_rgb(&make_screenshot_rgb(1440, 900, 42));
    let (meta, created) = put_blob_in_store(
        &store_a,
        &caller,
        Some("image/png"),
        Some("shot.png"),
        &png,
        TEST_MAX_BLOB_BYTES,
    )
    .unwrap();
    assert!(created);
    assert_eq!((meta.width, meta.height), (Some(1440), Some(900)));

    let cache = Arc::new(ThumbnailCache::new(ThumbnailCacheConfig {
        max_bytes: 8 * 1024 * 1024,
        max_entries: 3,
        max_concurrency: 2,
        max_in_flight: 16,
    }));

    // 8 concurrent callers for the same (store, blob, tier) coalesce into 1 generation.
    let t0 = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..8 {
        let c = Arc::clone(&cache);
        let st = store_a.clone();
        let id = meta.id.clone();
        handles.push(tokio::spawn(async move {
            c.fetch_blob_view(st, id, Some(ThumbnailTier::W640), true, |_| false).await.unwrap()
        }));
    }
    let mut first_etag = None;
    for h in handles {
        let v = h.await.unwrap();
        assert!(!v.not_modified);
        assert!(v.data.is_some());
        if let Some(ref e) = first_etag {
            assert_eq!(&v.etag, e);
        } else {
            first_etag = Some(v.etag);
        }
    }
    let cold_us = t0.elapsed().as_micros();
    let etag = first_etag.unwrap();
    assert_eq!(cache.stats().generated, 1);
    assert!(cache.contains(&scope_a, &meta.id, ThumbnailTier::W640));

    // Warm hit and 304 skip generation and 304 omits body.
    let tw = Instant::now();
    let warm = cache
        .fetch_blob_view(store_a.clone(), meta.id.clone(), Some(ThumbnailTier::W640), true, |_| false)
        .await
        .unwrap();
    let warm_us = tw.elapsed().as_micros();
    assert_eq!(warm.etag, etag);
    assert_eq!(cache.stats().generated, 1);

    let t304 = Instant::now();
    let want = etag.clone();
    let nm = cache
        .fetch_blob_view(store_a.clone(), meta.id.clone(), Some(ThumbnailTier::W640), true, move |e| {
            e == want
        })
        .await
        .unwrap();
    let nm_us = t304.elapsed().as_micros();
    assert!(nm.not_modified);
    assert!(nm.data.is_none());
    println!("RECEIPT cache: cold_8x={cold_us}us warm_200={warm_us}us warm_304={nm_us}us");

    // Store B cannot read store A's cached thumbnail and does not purge store A's entry.
    let miss_b = cache
        .fetch_blob_view(store_b.clone(), meta.id.clone(), Some(ThumbnailTier::W640), true, |_| false)
        .await;
    assert!(matches!(miss_b, Err(BlobViewError::NotFound(_))));
    assert!(cache.contains(&scope_a, &meta.id, ThumbnailTier::W640));
    assert!(!cache.contains(&scope_b, &meta.id, ThumbnailTier::W640));

    // Deleting backing file directly purges cache entry on next lookup.
    assert!(store_a.file_delete(&meta.path).unwrap());
    let gone = cache
        .fetch_blob_view(store_a.clone(), meta.id.clone(), Some(ThumbnailTier::W640), true, |_| false)
        .await;
    assert!(matches!(gone, Err(BlobViewError::NotFound(_))));
    assert!(!cache.contains(&scope_a, &meta.id, ThumbnailTier::W640));

    // 6 distinct blobs concurrently respect max_concurrency=2 and max_entries=3 LRU bound.
    let mut ids = Vec::new();
    for seed in 10u8..16 {
        let bytes = encode_png_rgb(&make_screenshot_rgb(1280, 800, seed));
        let (m, _) = put_blob_in_store(
            &store_a,
            &caller,
            Some("image/png"),
            Some("s.png"),
            &bytes,
            TEST_MAX_BLOB_BYTES,
        )
        .unwrap();
        ids.push(m.id);
    }
    let mut batch = Vec::new();
    for id in ids {
        let c = Arc::clone(&cache);
        let st = store_a.clone();
        batch.push(tokio::spawn(async move {
            c.fetch_blob_view(st, id, Some(ThumbnailTier::W320), true, |_| false).await.unwrap()
        }));
    }
    for h in batch {
        let _ = h.await.unwrap();
    }
    let stats = cache.stats();
    assert!(stats.peak_active <= 2, "peak_active={} > 2", stats.peak_active);
    assert!(stats.entries <= 3, "entries={} > 3", stats.entries);
    assert!(stats.evictions >= 3, "evictions={}", stats.evictions);

    // Byte-budget bound: entries larger than max_bytes still serve without being retained.
    let tiny_cache = ThumbnailCache::new(ThumbnailCacheConfig {
        max_bytes: 1024,
        max_entries: 16,
        max_concurrency: 2,
        max_in_flight: 8,
    });
    let (m_global, _) = put_blob_in_store(
        &store_b,
        &caller,
        Some("image/png"),
        Some("g.png"),
        &png,
        TEST_MAX_BLOB_BYTES,
    )
    .unwrap();
    let served = tiny_cache
        .fetch_blob_view(store_b.clone(), m_global.id.clone(), Some(ThumbnailTier::W640), true, |_| false)
        .await
        .unwrap();
    assert!(served.data.unwrap().len() > 1024);
    assert_eq!(tiny_cache.stats().entries, 0);
    assert_eq!(tiny_cache.stats().bytes, 0);

    // Global cache is purged immediately by delete_blob_in_store.
    let _ = fetch_blob_view(store_b.clone(), m_global.id.clone(), Some(ThumbnailTier::W640), true, |_| false)
        .await
        .unwrap();
    assert!(global_thumbnail_cache().contains(&scope_b, &m_global.id, ThumbnailTier::W640));
    assert!(delete_blob_in_store(&store_b, &caller, &m_global.id).unwrap());
    assert!(!global_thumbnail_cache().contains(&scope_b, &m_global.id, ThumbnailTier::W640));
}
