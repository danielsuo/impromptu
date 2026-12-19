use crate::common::*;

#[tokio::test]
async fn slack_blob_upload_and_security_headers() {
    let u = Ui::start_cfg("slack_blobs.db", |c| c).await;
    let orig = format!("http://127.0.0.1:{}", u.addr.port());
    let png_bytes = b"PNG-binary-payload-v1";

    // Empty body rejected.
    let empty = u
        .http(
            "POST",
            "/api/blobs?filename=empty.png",
            &[("Origin", &orig), ("Content-Type", "image/png")],
            Some(""),
        )
        .await;
    assert_eq!(empty.status, 400, "{}", empty.body());

    // Upload valid PNG (path traversal sanitized).
    let up = u
        .http(
            "POST",
            "/api/blobs?filename=../../shot.png",
            &[("Origin", &orig), ("Content-Type", "image/png")],
            Some("PNG-binary-payload-v1"),
        )
        .await;
    assert_eq!(up.status, 201, "{}", up.body());
    let meta: Value = serde_json::from_slice(&up.bytes).unwrap();
    assert_eq!(meta["ok"], true);
    assert_eq!(meta["filename"], "shot.png");
    assert_eq!(meta["is_image"], true);
    let blob_id = meta["id"].as_str().unwrap().to_string();
    let blob_url = meta["url"].as_str().unwrap().to_string();
    assert_eq!(blob_url, format!("/api/blobs/{blob_id}"));

    // Content-addressed duplicate returns 200 with same ID.
    let dup = u
        .http(
            "POST",
            "/api/blobs?filename=shot2.png",
            &[("Origin", &orig), ("Content-Type", "image/png")],
            Some("PNG-binary-payload-v1"),
        )
        .await;
    assert_eq!(dup.status, 200, "{}", dup.body());
    let dup_meta: Value = serde_json::from_slice(&dup.bytes).unwrap();
    assert_eq!(dup_meta["id"], blob_id);

    // GET PNG serves inline with nosniff.
    let got = u.http("GET", &blob_url, &[], None).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.bytes, png_bytes);

    // SVG upload is sandboxed & forced to attachment download (zero inline SVG XSS).
    let svg = u
        .http(
            "POST",
            "/api/blobs?filename=evil.svg",
            &[("Origin", &orig), ("Content-Type", "image/svg+xml")],
            Some("<svg onload=alert(1)/>"),
        )
        .await;
    assert_eq!(svg.status, 201, "{}", svg.body());
    let svg_meta: Value = serde_json::from_slice(&svg.bytes).unwrap();
    assert_eq!(svg_meta["is_image"], false);
    let svg_got = u.http("GET", svg_meta["url"].as_str().unwrap(), &[], None).await;
    assert_eq!(svg_got.status, 200);
    let svg_hdrs = svg_got.headers.to_ascii_lowercase();
    assert!(svg_hdrs.contains("content-disposition: attachment; filename=\"evil.svg\""), "{svg_hdrs}");
    assert!(svg_hdrs.contains("content-security-policy: sandbox"), "{svg_hdrs}");

    // Invalid blob ID rejected.
    let bad_id = u.http("GET", "/api/blobs/not-a-sha256", &[], None).await;
    assert_eq!(bad_id.status, 400);

    u.end().await;
}

#[tokio::test]
async fn cdp_skip_exit_77_returns_none_instead_of_false_success() {
    let out = run_cdp_python_script_opt("import sys; sys.exit(77)", &[], false).await;
    assert!(
        out.is_none(),
        "exit(77) with require_cdp=false must map to None so callers skip post-CDP DB assertions"
    );
}

#[tokio::test]
#[should_panic(expected = "IMP_REQUIRE_CDP=1")]
async fn cdp_require_cdp_panics_on_exit_77() {
    let _ = run_cdp_python_script_opt("import sys; sys.exit(77)", &[], true).await;
}

