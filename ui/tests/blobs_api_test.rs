//! End-to-end HTTP tests for `GET`/`HEAD`/`POST /api/blobs/{id}` content-addressed thumbnails,
//! strong `ETag`/`304 Not Modified`, canonical tier clamping, auth/device-scope/multistore
//! isolation, SVG/non-raster sandboxing, decompression-bomb/corrupt-input safety, and purge.

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder, ImageReader, Rgb, RgbImage};
use impromptu_services::blobs::{
    delete_blob_in_store, global_thumbnail_cache, store_thumbnail_scope, ThumbnailTier,
};
use impromptu_store::human_caller;
use impromptu_ui::{start_server, ServerConfig};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::io::Cursor;
use std::time::Instant;

fn make_screenshot_rgb(width: u32, height: u32, seed: u8) -> RgbImage {
    let mut img = RgbImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let px = if y < 48 {
                Rgb([22u8.wrapping_add(seed), 26, 36])
            } else if x < width / 5 {
                let stripe = ((y / 28) % 2) as u8 * 10;
                Rgb([30 + stripe, 34 + stripe, 46 + stripe])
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

fn encode_png(img: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(img.as_raw(), img.width(), img.height(), ExtendedColorType::Rgb8)
        .expect("encode png");
    out
}

fn encode_jpeg(img: &RgbImage, quality: u8) -> Vec<u8> {
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .encode(img.as_raw(), img.width(), img.height(), ExtendedColorType::Rgb8)
        .expect("encode jpeg");
    out
}

fn decode_dims(bytes: &[u8]) -> (u32, u32) {
    ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .expect("guess format")
        .into_dimensions()
        .expect("read dimensions")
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

fn fake_png_ihdr(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    out.extend_from_slice(&13u32.to_be_bytes());
    let mut chunk = Vec::new();
    chunk.extend_from_slice(b"IHDR");
    chunk.extend_from_slice(&width.to_be_bytes());
    chunk.extend_from_slice(&height.to_be_bytes());
    chunk.extend_from_slice(&[8, 2, 0, 0, 0]);
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&crc32_ieee(&chunk).to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(b"IDAT");
    out.extend_from_slice(&crc32_ieee(b"IDAT").to_be_bytes());
    out
}

fn fake_webp_exif_bomb(width: u32, height: u32, exif_size: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(50);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    out.extend_from_slice(b"WEBPVP8X");
    out.extend_from_slice(&10u32.to_le_bytes());
    out.extend_from_slice(&[0x08, 0, 0, 0]);
    out.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
    out.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
    out.extend_from_slice(b"VP8 ");
    out.extend_from_slice(&4u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(b"EXIF");
    out.extend_from_slice(&exif_size.to_le_bytes());
    out
}

fn hdr(resp: &reqwest::Response, name: &str) -> Option<String> {
    resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string)
}

async fn upload_blob(
    client: &Client,
    base: &str,
    token: &str,
    query: &str,
    mime: &str,
    body: Vec<u8>,
) -> Value {
    let resp = client
        .post(format!("{base}/api/blobs?{query}"))
        .bearer_auth(token)
        .header("Content-Type", mime)
        .body(body)
        .send()
        .await
        .expect("post blob");
    let status = resp.status();
    let text = resp.text().await.expect("read body");
    assert_eq!(status, StatusCode::CREATED, "POST {query}: {text}");
    serde_json::from_str(&text).expect("parse json")
}

#[tokio::test]
async fn blobs_api_thumbnails_etag_304_clamping_safety_auth_and_multistore() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let tmp = tempfile::tempdir().expect("tempdir");
    let primary_dir = tmp.path().join("primary");
    let other_dir = tmp.path().join("other");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&primary_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();
    std::fs::create_dir_all(&auth_dir).unwrap();
    let db_primary = primary_dir.join("store.db");
    let db_other = other_dir.join("store.db");
    let store_primary = impromptu_store::open_store_path(&db_primary).expect("open primary");
    let store_other = impromptu_store::open_store_path(&db_other).expect("open other");
    let scope_primary = store_thumbnail_scope(&store_primary);
    let scope_other = store_thumbnail_scope(&store_other);

    let token = "test-blobs-auth-fixture-0123456789";
    let mut cfg = ServerConfig::new(&db_primary).with_store("other", &db_other);
    cfg.port = 0;
    cfg.auth_token = Some(token.to_string());
    cfg.device_auth = true;
    cfg.auth_dir = Some(auth_dir);
    let srv = start_server(cfg).await.expect("start server");
    let base = format!("http://{}", srv.addr());
    let client = Client::builder().no_proxy().build().expect("http client");

    // 1. Upload 1440x900 PNG screenshot: metadata emits width, height, and thumb_url.
    let shot = make_screenshot_rgb(1440, 900, 11);
    let png_bytes = encode_png(&shot);
    let png_meta =
        upload_blob(&client, &base, token, "filename=shot.png", "image/png", png_bytes.clone())
            .await;
    let png_id = png_meta["id"].as_str().unwrap().to_string();
    assert_eq!(png_meta["width"], 1440);
    assert_eq!(png_meta["height"], 900);
    assert_eq!(png_meta["url"], format!("/api/blobs/{png_id}"));
    assert_eq!(png_meta["thumb_url"], format!("/api/blobs/{png_id}?w=640"));

    // Recent-attachments endpoint requires auth and advertises canonical compact ?w=320 thumb_url.
    let unauth_recent = client.get(format!("{base}/api/attachments/recent")).send().await.unwrap();
    assert_eq!(unauth_recent.status(), StatusCode::UNAUTHORIZED);
    let auth_recent = client
        .get(format!("{base}/api/attachments/recent"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(auth_recent.status(), StatusCode::OK);
    assert_eq!(
        auth_recent.headers().get("vary").and_then(|v| v.to_str().ok()),
        Some("Accept-Encoding, Cookie, Authorization")
    );
    let recent_etag = auth_recent
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .expect("recent etag")
        .to_string();
    let recent_json: serde_json::Value = auth_recent.json().await.unwrap();
    assert_eq!(recent_json["items"][0]["blobId"], png_id);
    assert_eq!(recent_json["items"][0]["url"], format!("/api/blobs/{png_id}"));
    assert_eq!(recent_json["items"][0]["thumb_url"], format!("/api/blobs/{png_id}?w=320"));
    assert_eq!(recent_json["items"][0]["size_bytes"], png_bytes.len());
    let unauth_recent_inm = client
        .get(format!("{base}/api/attachments/recent"))
        .header("If-None-Match", &recent_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_recent_inm.status(), StatusCode::UNAUTHORIZED);

    // 2. Unauthenticated GET/HEAD return 401 before touching or populating thumbnail cache.
    let stats_before = global_thumbnail_cache().stats();
    for suffix in ["", "?w=640", "?thumb=1", "?w=320"] {
        let r = client.get(format!("{base}/api/blobs/{png_id}{suffix}")).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "GET {suffix}");
        let h = client.head(format!("{base}/api/blobs/{png_id}{suffix}")).send().await.unwrap();
        assert_eq!(h.status(), StatusCode::UNAUTHORIZED, "HEAD {suffix}");
    }
    assert!(!global_thumbnail_cache().contains(&scope_primary, &png_id, ThumbnailTier::W640));
    assert!(!global_thumbnail_cache().contains(&scope_primary, &png_id, ThumbnailTier::W320));
    assert_eq!(global_thumbnail_cache().stats().generated, stats_before.generated);
    assert_eq!(global_thumbnail_cache().stats().hits, stats_before.hits);

    // 3. Bare GET/HEAD preserve exact original bytes, MIME, Cache-Control, and strong ETag + 304.
    let full_resp = client
        .get(format!("{base}/api/blobs/{png_id}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(full_resp.status(), StatusCode::OK);
    assert_eq!(hdr(&full_resp, "content-type").as_deref(), Some("image/png"));
    assert_eq!(hdr(&full_resp, "x-content-type-options").as_deref(), Some("nosniff"));
    assert_eq!(
        hdr(&full_resp, "cache-control").as_deref(),
        Some("private, max-age=31536000, immutable")
    );
    let full_etag = hdr(&full_resp, "etag").expect("full etag");
    assert_eq!(full_etag, format!("\"{png_id}\""));
    let full_body = full_resp.bytes().await.unwrap();
    assert_eq!(full_body.as_ref(), png_bytes.as_slice());

    let full_304 = client
        .get(format!("{base}/api/blobs/{png_id}"))
        .bearer_auth(token)
        .header("If-None-Match", &full_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(full_304.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(hdr(&full_304, "etag").as_deref(), Some(full_etag.as_str()));
    assert!(full_304.bytes().await.unwrap().is_empty());

    // 4. Cold thumbnail (?w=640), warm repeat, HEAD, canonical clamping, and distinct ETag/304.
    let t_cold = Instant::now();
    let r640 = client
        .get(format!("{base}/api/blobs/{png_id}?w=640"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(r640.status(), StatusCode::OK);
    assert_eq!(
        hdr(&r640, "cache-control").as_deref(),
        Some("private, max-age=31536000, immutable")
    );
    assert_eq!(hdr(&r640, "x-content-type-options").as_deref(), Some("nosniff"));
    let etag_640 = hdr(&r640, "etag").expect("thumb 640 etag");
    assert!(etag_640.starts_with('"') && etag_640.ends_with('"'));
    assert_ne!(etag_640, full_etag);
    let body_640 = r640.bytes().await.unwrap();
    let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(decode_dims(&body_640), (640, 400));
    assert!(
        png_bytes.len() >= body_640.len() * 4,
        "expected >= 4x reduction: full={} thumb={}",
        png_bytes.len(),
        body_640.len()
    );

    // Full-res ETag must NOT trigger 304 on the thumbnail.
    let t_warm = Instant::now();
    let r640_warm = client
        .get(format!("{base}/api/blobs/{png_id}?w=640"))
        .bearer_auth(token)
        .header("If-None-Match", &full_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(r640_warm.status(), StatusCode::OK);
    assert_eq!(hdr(&r640_warm, "etag").as_deref(), Some(etag_640.as_str()));
    assert_eq!(r640_warm.bytes().await.unwrap(), body_640);
    let warm_ms = t_warm.elapsed().as_secs_f64() * 1000.0;

    // Matching If-None-Match returns 304 on GET and HEAD (including weak ETag with gzip header).
    let t_304 = Instant::now();
    let r640_304 = client
        .get(format!("{base}/api/blobs/{png_id}?w=640"))
        .bearer_auth(token)
        .header("If-None-Match", &etag_640)
        .send()
        .await
        .unwrap();
    assert_eq!(r640_304.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(hdr(&r640_304, "etag").as_deref(), Some(etag_640.as_str()));
    assert!(r640_304.bytes().await.unwrap().is_empty());
    let nm_ms = t_304.elapsed().as_secs_f64() * 1000.0;

    let r640_gz_304 = client
        .get(format!("{base}/api/blobs/{png_id}?w=640"))
        .bearer_auth(token)
        .header("Accept-Encoding", "gzip")
        .header("If-None-Match", format!("W/{etag_640}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r640_gz_304.status(), StatusCode::NOT_MODIFIED);

    let h640 = client
        .head(format!("{base}/api/blobs/{png_id}?w=640"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(h640.status(), StatusCode::OK);
    assert_eq!(hdr(&h640, "etag").as_deref(), Some(etag_640.as_str()));
    assert_eq!(hdr(&h640, "content-length"), Some(body_640.len().to_string()));
    assert!(h640.bytes().await.unwrap().is_empty());

    let h640_304 = client
        .head(format!("{base}/api/blobs/{png_id}?w=640"))
        .bearer_auth(token)
        .header("If-None-Match", &etag_640)
        .send()
        .await
        .unwrap();
    assert_eq!(h640_304.status(), StatusCode::NOT_MODIFIED);

    // Unauthenticated request with valid cached ETag still gets 401 (never 304) and 0 cache hits.
    let hits_before_unauth = global_thumbnail_cache().stats().hits;
    let unauth_inm = client
        .get(format!("{base}/api/blobs/{png_id}?w=640"))
        .header("If-None-Match", &etag_640)
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_inm.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(global_thumbnail_cache().stats().hits, hits_before_unauth);

    // Arbitrary widths clamp to 320 / 640 without extra generations.
    let gen_after_640 = global_thumbnail_cache().stats().generated;
    for q in ["thumb=1", "w=321", "w=500", "w=9999"] {
        let r = client
            .get(format!("{base}/api/blobs/{png_id}?{q}"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{q}");
        assert_eq!(hdr(&r, "etag").as_deref(), Some(etag_640.as_str()), "{q}");
    }
    assert_eq!(global_thumbnail_cache().stats().generated, gen_after_640);

    let r320 = client
        .get(format!("{base}/api/blobs/{png_id}?w=150"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(r320.status(), StatusCode::OK);
    let etag_320 = hdr(&r320, "etag").expect("etag 320");
    assert_ne!(etag_320, etag_640);
    let body_320 = r320.bytes().await.unwrap();
    assert_eq!(decode_dims(&body_320), (320, 200));

    let r320_exact = client
        .get(format!("{base}/api/blobs/{png_id}?w=320"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(hdr(&r320_exact, "etag").as_deref(), Some(etag_320.as_str()));
    assert_eq!(global_thumbnail_cache().stats().generated, gen_after_640 + 1);

    // ?thumb=0 serves full original; invalid ?w= / ?thumb= return 400.
    let r_off = client
        .get(format!("{base}/api/blobs/{png_id}?thumb=0"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(hdr(&r_off, "etag").as_deref(), Some(full_etag.as_str()));
    for bad in ["w=0", "w=-5", "w=abc", "thumb=2", "w=320&thumb=0", "store_id=default&store=other"] {
        let r = client
            .get(format!("{base}/api/blobs/{png_id}?{bad}"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "{bad}");
    }

    // Sample 5 steady-state warm 200 and 304 requests for median latency receipts.
    let mut warm_samples = Vec::with_capacity(5);
    let mut nm_samples = Vec::with_capacity(5);
    for _ in 0..5 {
        let t0 = Instant::now();
        let rw = client
            .get(format!("{base}/api/blobs/{png_id}?w=640"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(rw.status(), StatusCode::OK);
        let _ = rw.bytes().await.unwrap();
        warm_samples.push(t0.elapsed().as_secs_f64() * 1000.0);

        let t1 = Instant::now();
        let rn = client
            .get(format!("{base}/api/blobs/{png_id}?w=640"))
            .bearer_auth(token)
            .header("If-None-Match", &etag_640)
            .send()
            .await
            .unwrap();
        assert_eq!(rn.status(), StatusCode::NOT_MODIFIED);
        let _ = rn.bytes().await.unwrap();
        nm_samples.push(t1.elapsed().as_secs_f64() * 1000.0);
    }
    warm_samples.sort_by(f64::total_cmp);
    nm_samples.sort_by(f64::total_cmp);
    println!(
        "HTTP_RECEIPT png 1440x900: full={}B w640={}B ({:.2}x) w320={}B ({:.2}x) cold={cold_ms:.2}ms warm_200_first={warm_ms:.2}ms warm_200_p50={:.2}ms warm_304_first={nm_ms:.2}ms warm_304_p50={:.2}ms",
        png_bytes.len(),
        body_640.len(),
        png_bytes.len() as f64 / body_640.len() as f64,
        body_320.len(),
        png_bytes.len() as f64 / body_320.len() as f64,
        warm_samples[2],
        nm_samples[2],
    );

    // 5. JPEG resize + aspect ratio, and small image no-upscale (no thumb_url in metadata).
    let jpg_bytes = encode_jpeg(&shot, 90);
    let jpg_meta =
        upload_blob(&client, &base, token, "filename=shot.jpg", "image/jpeg", jpg_bytes.clone())
            .await;
    let jpg_id = jpg_meta["id"].as_str().unwrap();
    assert_eq!(jpg_meta["thumb_url"], format!("/api/blobs/{jpg_id}?w=640"));
    let jpg_640 = client
        .get(format!("{base}/api/blobs/{jpg_id}?w=640"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(jpg_640.status(), StatusCode::OK);
    assert_eq!(hdr(&jpg_640, "content-type").as_deref(), Some("image/jpeg"));
    let jpg_640_bytes = jpg_640.bytes().await.unwrap();
    assert_eq!(decode_dims(&jpg_640_bytes), (640, 400));
    assert!(jpg_bytes.len() >= jpg_640_bytes.len() * 4);
    println!(
        "HTTP_RECEIPT jpeg 1440x900: full={}B w640={}B ({:.2}x)",
        jpg_bytes.len(),
        jpg_640_bytes.len(),
        jpg_bytes.len() as f64 / jpg_640_bytes.len() as f64,
    );

    let small_bytes = encode_png(&make_screenshot_rgb(240, 120, 3));
    let small_meta =
        upload_blob(&client, &base, token, "filename=tiny.png", "image/png", small_bytes.clone())
            .await;
    let small_id = small_meta["id"].as_str().unwrap();
    assert_eq!(small_meta["width"], 240);
    assert_eq!(small_meta["height"], 120);
    assert!(small_meta.get("thumb_url").is_none());
    let small_resp = client
        .get(format!("{base}/api/blobs/{small_id}?w=320"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(small_resp.status(), StatusCode::OK);
    assert_eq!(hdr(&small_resp, "etag"), Some(format!("\"{small_id}\"")));
    assert_eq!(small_resp.bytes().await.unwrap().as_ref(), small_bytes.as_slice());

    // 6. Multistore isolation: neither ?store_id=other nor ?store=other can read primary blobs
    //    or cached thumbnails, and primary cannot read blobs stored only in other.
    for q in ["store=other", "store_id=other", "store=other&w=640", "store_id=other&w=640"] {
        let r = client
            .get(format!("{base}/api/blobs/{png_id}?{q}"))
            .bearer_auth(token)
            .header("If-None-Match", &etag_640)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "{q}");
    }
    assert!(global_thumbnail_cache().contains(&scope_primary, &png_id, ThumbnailTier::W640));

    let other_png = encode_png(&make_screenshot_rgb(1000, 500, 77));
    let other_meta = upload_blob(
        &client,
        &base,
        token,
        "filename=other.png&store_id=other",
        "image/png",
        other_png,
    )
    .await;
    let other_id = other_meta["id"].as_str().unwrap().to_string();
    let other_ok = client
        .get(format!("{base}/api/blobs/{other_id}?store=other&w=320"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(other_ok.status(), StatusCode::OK);
    assert_eq!(decode_dims(&other_ok.bytes().await.unwrap()), (320, 160));
    assert!(global_thumbnail_cache().contains(&scope_other, &other_id, ThumbnailTier::W320));
    let other_from_primary = client
        .get(format!("{base}/api/blobs/{other_id}?w=320"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(other_from_primary.status(), StatusCode::NOT_FOUND);
    assert!(global_thumbnail_cache().contains(&scope_other, &other_id, ThumbnailTier::W320));

    // 7. Read-only paired device scope can GET thumbnails (200), cannot POST blobs (403),
    //    and loses access immediately (401) once revoked.
    let pair_start_resp = client
        .post(format!("{base}/api/auth/pair/start"))
        .bearer_auth(token)
        .json(&json!({ "scope": "read_only", "label": "ro-phone", "ttl_secs": 300 }))
        .send()
        .await
        .unwrap();
    let pair_start_status = pair_start_resp.status();
    let pair_start_text = pair_start_resp.text().await.unwrap();
    assert_eq!(pair_start_status, StatusCode::OK, "pair/start: {pair_start_text}");
    let pair_start: Value = serde_json::from_str(&pair_start_text).unwrap();
    let code = pair_start["code"].as_str().expect("pair code");
    let pair_ex_resp = client
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": code, "device_label": "ro-phone", "platform": "ios" }))
        .send()
        .await
        .unwrap();
    let pair_ex_status = pair_ex_resp.status();
    let pair_ex_text = pair_ex_resp.text().await.unwrap();
    assert_eq!(pair_ex_status, StatusCode::OK, "pair/exchange: {pair_ex_text}");
    let pair_ex: Value = serde_json::from_str(&pair_ex_text).unwrap();
    let ro_token = pair_ex["access_token"].as_str().expect("ro access_token");
    let ro_device_id = pair_ex["device_id"].as_str().expect("ro device_id");
    let ro_get = client
        .get(format!("{base}/api/blobs/{png_id}?w=640"))
        .bearer_auth(ro_token)
        .send()
        .await
        .unwrap();
    assert_eq!(ro_get.status(), StatusCode::OK);
    assert_eq!(hdr(&ro_get, "etag").as_deref(), Some(etag_640.as_str()));
    let ro_post = client
        .post(format!("{base}/api/blobs?filename=nope.png"))
        .bearer_auth(ro_token)
        .header("Content-Type", "image/png")
        .body(b"nope".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(ro_post.status(), StatusCode::FORBIDDEN);
    let ro_rev = client
        .delete(format!("{base}/api/auth/devices/{ro_device_id}"))
        .bearer_auth(ro_token)
        .send()
        .await
        .unwrap();
    assert_eq!(ro_rev.status(), StatusCode::OK);
    let ro_after_rev = client
        .get(format!("{base}/api/blobs/{png_id}?w=640"))
        .bearer_auth(ro_token)
        .header("If-None-Match", &etag_640)
        .send()
        .await
        .unwrap();
    assert_eq!(ro_after_rev.status(), StatusCode::UNAUTHORIZED);

    // 8. SVG and PDF are never rasterized and retain sandboxed attachment + nosniff headers.
    let gen_before_non_raster = global_thumbnail_cache().stats().generated;
    for (name, mime, payload) in [
        ("evil.svg", "image/svg+xml", b"<svg onload=alert(1)/>".as_slice()),
        ("doc.pdf", "application/pdf", b"%PDF-1.4\n%fake\n".as_slice()),
    ] {
        let m = upload_blob(&client, &base, token, &format!("filename={name}"), mime, payload.to_vec())
            .await;
        assert!(m.get("thumb_url").is_none());
        assert!(m.get("width").is_none());
        let id = m["id"].as_str().unwrap();
        let r = client
            .get(format!("{base}/api/blobs/{id}?w=320"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{name}");
        assert_eq!(hdr(&r, "content-type").as_deref(), Some("application/octet-stream"));
        assert_eq!(hdr(&r, "x-content-type-options").as_deref(), Some("nosniff"));
        assert_eq!(hdr(&r, "content-security-policy").as_deref(), Some("sandbox"));
        assert_eq!(
            hdr(&r, "content-disposition"),
            Some(format!("attachment; filename=\"{name}\""))
        );
        assert_eq!(r.bytes().await.unwrap().as_ref(), payload);
    }
    assert_eq!(global_thumbnail_cache().stats().generated, gen_before_non_raster);

    // 9. Decompression bombs, spoofed WebP EXIF chunks, and corrupt raster bytes return typed 422
    //    on GET/HEAD ?w=, omit probed dimensions/thumb_url on POST, and keep bare GET 200.
    let webp_exif_bomb = fake_webp_exif_bomb(1_000, 800, 0xFFFF_FFFE);
    assert_eq!(webp_exif_bomb.len(), 50);
    for (name, mime, payload) in [
        ("wide.png", "image/png", fake_png_ihdr(10_000, 100)),
        ("huge_mp.png", "image/png", fake_png_ihdr(6_000, 6_000)),
        ("corrupt.png", "image/png", b"\x89PNG\r\n\x1a\nnot-a-real-png".to_vec()),
        ("exif_bomb.webp", "image/webp", webp_exif_bomb),
    ] {
        let m = upload_blob(
            &client,
            &base,
            token,
            &format!("filename={name}"),
            mime,
            payload.clone(),
        )
        .await;
        assert!(m.get("thumb_url").is_none(), "{name}");
        assert!(m.get("width").is_none(), "{name}");
        assert!(m.get("height").is_none(), "{name}");
        let id = m["id"].as_str().unwrap();
        let bad = client
            .get(format!("{base}/api/blobs/{id}?w=640"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::UNPROCESSABLE_ENTITY, "{name}");
        let bad_head = client
            .head(format!("{base}/api/blobs/{id}?w=640"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(bad_head.status(), StatusCode::UNPROCESSABLE_ENTITY, "{name}");
        let bare = client
            .get(format!("{base}/api/blobs/{id}"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(bare.status(), StatusCode::OK, "{name}");
        assert_eq!(bare.bytes().await.unwrap().as_ref(), payload.as_slice());
    }

    // 10. Deleting backing blob purges cached thumbnails and returns 404 even with If-None-Match;
    //     blobs/ directory remains strictly flat (no thumbnail subdirectory created).
    assert!(delete_blob_in_store(&store_primary, &human_caller(), &png_id).unwrap());
    assert!(!global_thumbnail_cache().contains(&scope_primary, &png_id, ThumbnailTier::W640));
    assert!(!global_thumbnail_cache().contains(&scope_primary, &png_id, ThumbnailTier::W320));
    let after_del = client
        .get(format!("{base}/api/blobs/{png_id}?w=640"))
        .bearer_auth(token)
        .header("If-None-Match", &etag_640)
        .send()
        .await
        .unwrap();
    assert_eq!(after_del.status(), StatusCode::NOT_FOUND);

    for entry in std::fs::read_dir(primary_dir.join("blobs")).unwrap() {
        let entry = entry.unwrap();
        assert!(entry.file_type().unwrap().is_file(), "non-flat entry: {:?}", entry.path());
    }

    srv.shutdown().await;
}
