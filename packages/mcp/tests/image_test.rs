//! Unit and hermetic stdio / Streamable-HTTP tests for validated MCP inline
//! raster image pass-through (`Part::InlineData`).

use super::*;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use impromptu_mcp::config::{
    DEFAULT_MAX_INLINE_IMAGES, DEFAULT_MAX_INLINE_IMAGE_BYTES,
    DEFAULT_MAX_INLINE_IMAGE_TOTAL_BYTES, MAX_MAX_INLINE_IMAGES, MAX_MAX_INLINE_IMAGE_BYTES,
    MAX_MAX_INLINE_IMAGE_TOTAL_BYTES, MAX_RPC_FRAME_BYTES,
};
use impromptu_mcp::protocol::{McpReadResourceResult, McpResourceContents};
use impromptu_mcp::{
    format_resource_output, format_resource_result, format_tool_output, McpInlineImageLimits,
};
use impromptu_core::agent::Part;
use impromptu_core::tool::OutputTurnExt;

fn decode_parts(raw: &[Value]) -> Vec<Part> {
    raw.iter()
        .map(|v| serde_json::from_value::<Part>(v.clone()).expect("valid Part JSON"))
        .collect()
}

const TINY_PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D', b'R',
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, b'I', b'D', b'A', b'T', 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xae,
    0x42, 0x60, 0x82,
];
const TINY_JPEG: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0xFF, 0xD9,
];
const TINY_WEBP: &[u8] = b"RIFF\x0c\x00\x00\x00WEBPVP8 \x00\x00\x00\x00";
const TINY_GIF87A: &[u8] = b"GIF87a\x01\x00\x01\x00\x00\x00\x00;";
const TINY_GIF89A: &[u8] = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;";

fn text_block(text: &str) -> McpContentBlock {
    McpContentBlock {
        kind: "text".into(),
        text: Some(text.into()),
        mime_type: None,
        uri: None,
        data: None,
        resource: None,
        extra: BTreeMap::new(),
    }
}

fn image_block(mime: Option<&str>, data: Option<String>) -> McpContentBlock {
    McpContentBlock {
        kind: "image".into(),
        text: None,
        mime_type: mime.map(str::to_string),
        uri: None,
        data,
        resource: None,
        extra: BTreeMap::new(),
    }
}

fn resource_blob_block(uri: &str, mime: Option<&str>, blob: String) -> McpContentBlock {
    McpContentBlock {
        kind: "resource".into(),
        text: None,
        mime_type: None,
        uri: None,
        data: None,
        resource: Some(McpResourceContents {
            uri: uri.into(),
            mime_type: mime.map(str::to_string),
            text: None,
            blob: Some(blob),
        }),
        extra: BTreeMap::new(),
    }
}

fn png_of_len(len: usize) -> Vec<u8> {
    assert!(len >= 8);
    let mut buf = vec![0u8; len];
    buf[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    buf
}

#[test]
fn inline_image_config_defaults_clamping_and_fail_closed_parsing() {
    let def = McpConfig::default();
    assert_eq!(def.max_inline_images, DEFAULT_MAX_INLINE_IMAGES);
    assert_eq!(def.max_inline_image_bytes, DEFAULT_MAX_INLINE_IMAGE_BYTES);
    assert_eq!(
        def.max_inline_image_total_bytes,
        DEFAULT_MAX_INLINE_IMAGE_TOTAL_BYTES
    );
    assert_eq!(def.max_inline_images, 4);
    assert_eq!(def.max_inline_image_bytes, 2 * 1024 * 1024);
    assert_eq!(def.max_inline_image_total_bytes, 4 * 1024 * 1024);
    // Transport frame cap must comfortably hold the max total decoded budget in base64.
    let max_b64_total = MAX_MAX_INLINE_IMAGE_TOTAL_BYTES.div_ceil(3) * 4;
    assert!(MAX_RPC_FRAME_BYTES > max_b64_total + 1024 * 1024);

    let clamped = McpConfig::from_plugin_value(&json!({
        "max_inline_images": 999,
        "max_inline_image_bytes": 100_000_000,
        "max_inline_image_total_bytes": 200_000_000,
    }))
    .unwrap();
    assert_eq!(clamped.max_inline_images, MAX_MAX_INLINE_IMAGES);
    assert_eq!(clamped.max_inline_image_bytes, MAX_MAX_INLINE_IMAGE_BYTES);
    assert_eq!(
        clamped.max_inline_image_total_bytes,
        MAX_MAX_INLINE_IMAGE_TOTAL_BYTES
    );

    // Lowering only `max_inline_image_total_bytes` must never be widened back up.
    let tighter_total = McpConfig::from_plugin_value(&json!({
        "max_inline_image_total_bytes": 512,
    }))
    .unwrap();
    assert_eq!(tighter_total.max_inline_image_total_bytes, 512);
    assert_eq!(
        tighter_total.max_inline_image_bytes,
        DEFAULT_MAX_INLINE_IMAGE_BYTES
    );

    let zero = McpConfig::from_plugin_value(&json!({
        "max_inline_images": 0,
        "max_inline_image_bytes": 0,
        "max_inline_image_total_bytes": 0,
    }))
    .unwrap();
    assert_eq!(zero.inline_image_limits(), McpInlineImageLimits::DISABLED);

    for bad in [
        json!({ "max_inline_images": -1 }),
        json!({ "max_inline_images": "4" }),
        json!({ "max_inline_image_bytes": -10 }),
        json!({ "max_inline_image_total_bytes": true }),
    ] {
        let err = McpConfig::from_plugin_value(&bad).unwrap_err();
        assert!(err.contains("invalid [plugins.mcp] config"), "err={err}");
    }
}

#[test]
fn passes_through_all_safe_raster_formats_and_normalizes_mime_and_whitespace() {
    let png_b64 = B64.encode(TINY_PNG);
    let wrapped_png = format!("  {}\r\n\t{}\x0c{} \n", &png_b64[..20], &png_b64[20..50], &png_b64[50..]);
    let jpeg_b64 = B64.encode(TINY_JPEG);
    let webp_b64 = B64.encode(TINY_WEBP);
    let gif87_b64 = B64.encode(TINY_GIF87A);
    let gif89_b64 = B64.encode(TINY_GIF89A);

    let res = McpCallToolResult {
        content: vec![
            text_block("before Authorization: Bearer supersecret_token_12345"),
            image_block(Some(" IMAGE/PNG ; charset=binary "), Some(wrapped_png)),
            image_block(Some("image/jpeg"), Some(jpeg_b64.clone())),
            image_block(Some("Image/WebP"), Some(webp_b64.clone())),
            image_block(Some("image/gif"), Some(gif87_b64.clone())),
            resource_blob_block(
                "https://user:s3cr3t@example.com/anim.gif?token=tok_secret_99",
                Some("image/gif"),
                gif89_b64.clone(),
            ),
            text_block("after"),
        ],
        structured_content: Some(json!({ "ok": true })),
        is_error: false,
    };

    let limits = McpInlineImageLimits {
        max_images: 5,
        ..Default::default()
    };
    let formatted = format_tool_output(&res, 4096, limits).unwrap();
    assert_eq!(
        formatted.parts,
        vec![
            Part::InlineData {
                mime_type: "image/png".into(),
                data_base64: png_b64.clone(),
            },
            Part::InlineData {
                mime_type: "image/jpeg".into(),
                data_base64: jpeg_b64,
            },
            Part::InlineData {
                mime_type: "image/webp".into(),
                data_base64: webp_b64,
            },
            Part::InlineData {
                mime_type: "image/gif".into(),
                data_base64: gif87_b64,
            },
            Part::InlineData {
                mime_type: "image/gif".into(),
                data_base64: gif89_b64,
            },
        ]
    );
    assert!(formatted.text.contains("before Authorization: Bearer [REDACTED]"));
    assert!(!formatted.text.contains("supersecret_token_12345"));
    assert!(!formatted.text.contains("s3cr3t"));
    assert!(!formatted.text.contains("tok_secret_99"));
    assert!(formatted
        .text
        .contains(&format!("[image attached: image/png, {} bytes]", TINY_PNG.len())));
    assert!(formatted
        .text
        .contains(&format!("[image attached: image/jpeg, {} bytes]", TINY_JPEG.len())));
    assert!(formatted
        .text
        .contains(&format!("[image attached: image/webp, {} bytes]", TINY_WEBP.len())));
    assert!(formatted
        .text
        .contains(&format!("[image attached: image/gif, {} bytes]", TINY_GIF87A.len())));
    assert!(formatted.text.contains("anim.gif"));
    assert!(formatted.text.contains("after"));
    assert!(formatted.text.contains("\"ok\": true"));
    assert!(!formatted.text.contains(&png_b64));

    // `into_output()` attaches parts via `OutputTurnExt::with_parts`.
    let expected_parts = formatted.parts.clone();
    let expected_text = formatted.text.clone();
    let out = formatted.into_output();
    assert_eq!(out.value, Value::String(expected_text));
    assert_eq!(decode_parts(&out.parts()), expected_parts);

    // Text-only `format_tool_result` omits images without claiming they were attached.
    let text_only = format_tool_result(&res, 4096).unwrap();
    assert!(!text_only.contains("[image attached:"));
    assert!(text_only.contains("[image omitted: image/png, inline images disabled]"));
    assert!(!text_only.contains(&png_b64));
}

#[test]
fn rejects_unsafe_mimes_spoofed_magic_empty_and_corrupt_base64() {
    let png_b64 = B64.encode(TINY_PNG);
    let svg_b64 = B64.encode(b"<svg xmlns='http://www.w3.org/2000/svg'></svg>");
    let html_b64 = B64.encode(b"<script>alert(1)</script>");
    let jpeg_b64 = B64.encode(TINY_JPEG);
    let short_png_b64 = B64.encode(b"\x89PNG\r\n\x1a");
    let bad_png_b64 = B64.encode(b"\x89PNG\r\n\x1a\x00extra");
    let riff_wave_b64 = B64.encode(b"RIFF\x04\x00\x00\x00WAVE");
    let short_webp_b64 = B64.encode(b"RIFF\x04\x00\x00\x00WEB");
    let bad_gif_b64 = B64.encode(b"GIF90a\x01\x00\x01\x00");
    // 10-byte PNG ends in `==`; flipping the last base64 symbol's unused low bit is non-canonical.
    let mut non_canonical_b64 = B64.encode(png_of_len(10));
    assert!(non_canonical_b64.ends_with("A=="), "got {non_canonical_b64}");
    let replace_at = non_canonical_b64.len() - 3;
    non_canonical_b64.replace_range(replace_at..replace_at + 1, "B");
    let unpadded_b64 = non_canonical_b64.trim_end_matches('=').to_string();
    let url_safe_b64 = "iVBORw0KGgo-";
    let non_ascii_b64 = "iVBORw0K🦀";

    let cases: Vec<(Option<&str>, Option<String>, &str)> = vec![
        (Some("image/svg+xml"), Some(svg_b64.clone()), "unsupported MIME type"),
        (Some("image/svg+xml; charset=utf-8"), Some(png_b64.clone()), "unsupported MIME type"),
        (Some("text/html"), Some(html_b64.clone()), "unsupported MIME type"),
        (Some("application/octet-stream"), Some(png_b64.clone()), "unsupported MIME type"),
        (Some("image/jpg"), Some(jpeg_b64.clone()), "unsupported MIME type"),
        (Some("image/avif"), Some(png_b64.clone()), "unsupported MIME type"),
        (Some("image/png\nX-Injected: 1"), Some(png_b64.clone()), "unsupported MIME type"),
        (None, Some(png_b64.clone()), "unsupported MIME type"),
        (Some(""), Some(png_b64.clone()), "unsupported MIME type"),
        (Some("image/png"), Some(jpeg_b64.clone()), "magic bytes do not match declared MIME"),
        (Some("image/png"), Some(svg_b64.clone()), "magic bytes do not match declared MIME"),
        (Some("image/png"), Some(short_png_b64), "magic bytes do not match declared MIME"),
        (Some("image/png"), Some(bad_png_b64), "magic bytes do not match declared MIME"),
        (Some("image/jpeg"), Some(png_b64.clone()), "magic bytes do not match declared MIME"),
        (Some("image/webp"), Some(riff_wave_b64), "magic bytes do not match declared MIME"),
        (Some("image/webp"), Some(short_webp_b64), "magic bytes do not match declared MIME"),
        (Some("image/gif"), Some(bad_gif_b64), "magic bytes do not match declared MIME"),
        (Some("image/png"), None, "empty payload"),
        (Some("image/png"), Some(String::new()), "empty payload"),
        (Some("image/png"), Some("  \r\n\t  ".into()), "empty payload"),
        (Some("image/png"), Some("not!valid!b64!!!".into()), "invalid base64"),
        (Some("image/png"), Some("====".into()), "invalid base64"),
        (Some("image/png"), Some(unpadded_b64), "invalid base64"),
        (Some("image/png"), Some(non_canonical_b64), "invalid base64"),
        (Some("image/png"), Some(url_safe_b64.into()), "invalid base64"),
        (Some("image/png"), Some(non_ascii_b64.into()), "invalid base64"),
    ];

    for (mime, data, expected_reason) in cases {
        let probe = data.clone().unwrap_or_default();
        let res = McpCallToolResult {
            content: vec![
                text_block("keep-start"),
                image_block(mime, data),
                text_block("keep-end"),
            ],
            structured_content: None,
            is_error: false,
        };
        let out = format_tool_output(&res, 4096, McpInlineImageLimits::default()).unwrap();
        assert!(out.parts.is_empty(), "mime={mime:?} unexpectedly attached: {:?}", out.parts);
        assert!(out.text.contains("keep-start") && out.text.contains("keep-end"));
        assert!(out.text.contains("[image omitted:"), "mime={mime:?} text={}", out.text);
        assert!(
            out.text.contains(expected_reason),
            "mime={mime:?} expected '{expected_reason}' in '{}'",
            out.text
        );
        assert!(!out.text.contains("X-Injected"), "MIME header leaked: {}", out.text);
        if probe.trim().len() >= 4 {
            assert!(!out.text.contains(probe.trim()), "raw payload leaked: {}", out.text);
        }
    }
}

#[test]
fn enforces_pre_decode_size_guard_and_count_per_image_and_total_caps() {
    // 1. Exact padding-boundary check: 10 and 11 bytes both encode to 16 base64 chars.
    let png10 = B64.encode(png_of_len(10));
    let png11 = B64.encode(png_of_len(11));
    assert_eq!(png10.len(), 16);
    assert_eq!(png11.len(), 16);
    let boundary_limits = McpInlineImageLimits {
        max_images: 4,
        max_image_bytes: 10,
        max_total_bytes: 100,
    };
    let boundary = format_tool_output(
        &McpCallToolResult {
            content: vec![
                image_block(Some("image/png"), Some(png10.clone())),
                image_block(Some("image/png"), Some(png11)),
                // 20 invalid base64 chars exceed `max_b64_image` (16) and must be
                // rejected by the pre-decode size guard, not the base64 decoder.
                image_block(Some("image/png"), Some("!".repeat(20))),
            ],
            structured_content: None,
            is_error: false,
        },
        4096,
        boundary_limits,
    )
    .unwrap();
    assert_eq!(boundary.parts.len(), 1);
    assert_eq!(
        boundary.parts[0],
        Part::InlineData {
            mime_type: "image/png".into(),
            data_base64: png10,
        }
    );
    assert_eq!(
        boundary.text.matches("exceeds max_inline_image_bytes (10)").count(),
        2,
        "text={}",
        boundary.text
    );
    assert!(!boundary.text.contains("invalid base64"));

    // 2. 50 MiB raw payload (and whitespace-padded bomb) rejected before scanning/decoding.
    {
        let huge = "!".repeat(50 * 1024 * 1024);
        let out = format_tool_output(
            &McpCallToolResult {
                content: vec![
                    text_block("sibling-before"),
                    image_block(Some("image/png"), Some(huge)),
                    text_block("sibling-after"),
                ],
                structured_content: None,
                is_error: false,
            },
            4096,
            McpInlineImageLimits::default(),
        )
        .unwrap();
        assert!(out.parts.is_empty());
        assert!(out.text.contains("sibling-before") && out.text.contains("sibling-after"));
        assert!(
            out.text.contains(&format!(
                "[image omitted: image/png, exceeds max_inline_image_bytes ({DEFAULT_MAX_INLINE_IMAGE_BYTES})]"
            )),
            "text={}",
            out.text
        );
    }
    let ws_bomb = format!("{}{}", " ".repeat(4096), B64.encode(png_of_len(10)));
    let ws_out = format_tool_output(
        &McpCallToolResult {
            content: vec![image_block(Some("image/png"), Some(ws_bomb))],
            structured_content: None,
            is_error: false,
        },
        4096,
        boundary_limits,
    )
    .unwrap();
    assert!(ws_out.parts.is_empty());
    assert!(ws_out.text.contains("exceeds max_inline_image_bytes (10)"));

    // 3. Per-call total byte budget + per-image cap preserve in-budget images & sibling text.
    let img80 = B64.encode(png_of_len(80));
    let img90 = B64.encode(png_of_len(90));
    let img50 = B64.encode(png_of_len(50));
    let total_out = format_tool_output(
        &McpCallToolResult {
            content: vec![
                text_block("t1"),
                image_block(Some("image/png"), Some(img80.clone())),
                image_block(Some("image/png"), Some(img90)),
                image_block(Some("image/png"), Some(img50.clone())),
                text_block("t2"),
            ],
            structured_content: None,
            is_error: false,
        },
        4096,
        McpInlineImageLimits {
            max_images: 4,
            max_image_bytes: 100,
            max_total_bytes: 150,
        },
    )
    .unwrap();
    assert_eq!(
        total_out.parts,
        vec![
            Part::InlineData {
                mime_type: "image/png".into(),
                data_base64: img80,
            },
            Part::InlineData {
                mime_type: "image/png".into(),
                data_base64: img50,
            },
        ]
    );
    assert!(total_out.text.contains("exceeds max_inline_image_total_bytes (150)"));
    assert!(total_out.text.contains("t1") && total_out.text.contains("t2"));

    // 4. Default count cap (4) keeps the first 4 images and omits the 5th & 6th.
    let tiny = B64.encode(TINY_PNG);
    let mut content: Vec<McpContentBlock> = (0..6)
        .map(|_| image_block(Some("image/png"), Some(tiny.clone())))
        .collect();
    content.push(text_block("tail-text"));
    let count_out = format_tool_output(
        &McpCallToolResult {
            content,
            structured_content: None,
            is_error: false,
        },
        4096,
        McpInlineImageLimits::default(),
    )
    .unwrap();
    assert_eq!(count_out.parts.len(), 4);
    assert_eq!(count_out.text.matches("[image attached: image/png,").count(), 4);
    assert_eq!(
        count_out
            .text
            .matches("[image omitted: image/png, exceeds max_inline_images (4)]")
            .count(),
        2
    );
    assert!(count_out.text.contains("tail-text"));

    // 5. Text truncation still respects `max_output_bytes` without dropping attached parts.
    let long_out = format_tool_output(
        &McpCallToolResult {
            content: vec![
                image_block(Some("image/png"), Some(tiny.clone())),
                text_block(&"x".repeat(1000)),
            ],
            structured_content: None,
            is_error: false,
        },
        256,
        McpInlineImageLimits::default(),
    )
    .unwrap();
    assert_eq!(long_out.parts.len(), 1);
    assert!(long_out.text.len() <= 256);
    assert!(long_out.text.contains("[mcp output truncated:"));
}

#[test]
fn is_error_with_image_and_resource_blob_fallbacks_stay_safe() {
    let png_b64 = B64.encode(TINY_PNG);
    let err = format_tool_output(
        &McpCallToolResult {
            content: vec![
                text_block("failed: Authorization: Bearer supersecret_token_12345"),
                image_block(Some("image/png"), Some(png_b64.clone())),
                resource_blob_block("mem://err.png", Some("image/png"), png_b64.clone()),
            ],
            structured_content: None,
            is_error: true,
        },
        4096,
        McpInlineImageLimits::default(),
    )
    .unwrap_err();
    assert!(err.contains("[REDACTED]"));
    assert!(!err.contains("supersecret_token_12345"));
    assert!(err.contains("[image omitted: image/png, tool returned error]"));
    assert!(err.contains("[image omitted: image/png from mem://err.png, tool returned error]"));
    assert!(!err.contains(&png_b64));

    // Secrets straddling the truncation boundary are redacted before truncation
    // (otherwise cutting before `@` would leak URL userinfo, and expanding a
    // short truncated Bearer token to `[REDACTED]` would exceed `max_bytes`).
    let url_split = format!(
        "{} https://user:s3cr3t_long_pw@example.com/x {}",
        "a".repeat(185),
        "b".repeat(100)
    );
    let url_err = format_tool_output(
        &McpCallToolResult {
            content: vec![text_block(&url_split)],
            structured_content: None,
            is_error: true,
        },
        256,
        McpInlineImageLimits::default(),
    )
    .unwrap_err();
    assert!(url_err.len() <= 256, "len={}", url_err.len());
    assert!(url_err.contains("[mcp output truncated:"), "err={url_err}");
    assert!(url_err.contains("https://"), "err={url_err}");
    assert!(!url_err.contains("s3cr3t"), "userinfo leaked: {url_err}");

    let bearer_split = format!(
        "{} Authorization: Bearer supersecret_token_12345 {}",
        "a".repeat(180),
        "b".repeat(100)
    );
    let bearer_err = format_tool_output(
        &McpCallToolResult {
            content: vec![text_block(&bearer_split)],
            structured_content: None,
            is_error: true,
        },
        256,
        McpInlineImageLimits::default(),
    )
    .unwrap_err();
    assert!(bearer_err.len() <= 256, "len={}", bearer_err.len());
    assert!(bearer_err.contains("[mcp output truncated:"), "err={bearer_err}");
    assert!(bearer_err.contains("Authorization: Bearer [RED"), "err={bearer_err}");
    assert!(!bearer_err.contains("supe"), "token prefix leaked: {bearer_err}");

    // `format_resource_output` handles multi-item raster, SVG, HTML, octet-stream, and cap overflow.
    let html_b64 = B64.encode(b"<h1>hi</h1>");
    let svg_b64 = B64.encode(b"<svg/>");
    let res = McpReadResourceResult {
        contents: vec![
            McpResourceContents {
                uri: "mem://ok.png".into(),
                mime_type: Some("image/png".into()),
                text: None,
                blob: Some(png_b64.clone()),
            },
            McpResourceContents {
                uri: "mem://second.png".into(),
                mime_type: Some("image/png".into()),
                text: None,
                blob: Some(png_b64.clone()),
            },
            McpResourceContents {
                uri: "mem://vec.svg".into(),
                mime_type: Some("image/svg+xml".into()),
                text: None,
                blob: Some(svg_b64.clone()),
            },
            McpResourceContents {
                uri: "mem://page.html".into(),
                mime_type: Some("text/html".into()),
                text: None,
                blob: Some(html_b64.clone()),
            },
            McpResourceContents {
                uri: "mem://raw.bin".into(),
                mime_type: None,
                text: None,
                blob: Some(png_b64.clone()),
            },
        ],
    };
    let out = format_resource_output(
        &res,
        4096,
        McpInlineImageLimits {
            max_images: 1,
            ..Default::default()
        },
    );
    assert_eq!(
        out.parts,
        vec![Part::InlineData {
            mime_type: "image/png".into(),
            data_base64: png_b64.clone(),
        }]
    );
    assert!(out.text.contains("--- mem://ok.png ---"));
    assert!(out.text.contains("[image attached: image/png from mem://ok.png, 67 bytes]"));
    assert!(out
        .text
        .contains("[image omitted: image/png from mem://second.png, exceeds max_inline_images (1)]"));
    assert!(out
        .text
        .contains("[image omitted: image/svg+xml from mem://vec.svg, unsupported MIME type]"));
    assert!(out.text.contains(&format!(
        "[resource mem://page.html (text/html): {} base64 chars]",
        html_b64.len()
    )));
    assert!(out.text.contains(&format!(
        "[resource mem://raw.bin (application/octet-stream): {} base64 chars]",
        png_b64.len()
    )));
    assert!(!out.text.contains(&png_b64));
    assert!(!out.text.contains(&svg_b64));
    assert!(!out.text.contains(&html_b64));

    let text_only = format_resource_result(&res, 4096);
    assert!(text_only.contains("[image omitted: image/png from mem://ok.png, inline images disabled]"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_and_streamable_http_round_trip_inline_images_and_resource_blobs() {
    let png_b64 = B64.encode(TINY_PNG);
    let jpeg_b64 = B64.encode(TINY_JPEG);
    let webp_b64 = B64.encode(TINY_WEBP);
    let gif_b64 = B64.encode(TINY_GIF89A);

    // Hermetic stdio MCP server returning mixed text + image + embedded resource.blob + spoofed PNG.
    let dir = tempfile::tempdir().unwrap();
    let srv_sh = dir.path().join("img_stdio.sh");
    write_executable(
        &srv_sh,
        &format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":"2024-11-05","capabilities":{{"tools":{{}},"resources":{{}}}}}}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[{{"name":"snap","description":"Snap","annotations":{{"readOnlyHint":true}}}}]}}}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"stdio-snap"}},{{"type":"image","mimeType":"image/png","data":"{png_b64}"}},{{"type":"resource","resource":{{"uri":"mem://embed.jpg","mimeType":"image/jpeg","blob":"{jpeg_b64}"}}}},{{"type":"image","mimeType":"image/png","data":"{jpeg_b64}"}}]}}}}\n' "$id"
      ;;
    *'"method":"resources/read"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"contents":[{{"uri":"mem://frame.webp","mimeType":"image/webp","blob":"{webp_b64}"}}]}}}}\n' "$id"
      ;;
  esac
done
"#
        ),
    );

    // Hermetic Streamable-HTTP MCP server serving JSON and SSE image results + resource blob.
    let webp_http = webp_b64.clone();
    let gif_http = gif_b64.clone();
    let png_http = png_b64.clone();
    let app = Router::new().route(
        "/mcp",
        post(move |Json(body): Json<Value>| {
            let webp = webp_http.clone();
            let gif = gif_http.clone();
            let png = png_http.clone();
            async move {
                let method = body.get("method").and_then(Value::as_str).unwrap_or("");
                let id = body.get("id").and_then(Value::as_u64);
                match method {
                    "initialize" => Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2024-11-05",
                                    "capabilities": { "tools": {}, "resources": {} }
                                }
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                    "notifications/initialized" => Response::builder()
                        .status(StatusCode::ACCEPTED)
                        .body(Body::empty())
                        .unwrap(),
                    "tools/list" => Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "tools": [
                                        { "name": "json_shot", "description": "JSON image" },
                                        { "name": "sse_shot", "description": "SSE image" }
                                    ]
                                }
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                    "tools/call" => {
                        let name = body
                            .pointer("/params/name")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if name == "sse_shot" {
                            let payload = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "content": [
                                        { "type": "text", "text": "sse-frame" },
                                        { "type": "image", "mimeType": "image/webp", "data": webp }
                                    ]
                                }
                            });
                            Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "text/event-stream")
                                .body(Body::from(format!("event: message\ndata: {payload}\n\n")))
                                .unwrap()
                        } else {
                            Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "application/json")
                                .body(Body::from(
                                    json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": {
                                            "content": [
                                                { "type": "text", "text": "json-frame" },
                                                { "type": "image", "mimeType": "image/gif", "data": gif }
                                            ]
                                        }
                                    })
                                    .to_string(),
                                ))
                                .unwrap()
                        }
                    }
                    "resources/read" => Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "contents": [{
                                        "uri": "https://example.com/shot.png",
                                        "mimeType": "image/png",
                                        "blob": png
                                    }]
                                }
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                    _ => Response::builder()
                        .status(StatusCode::BAD_REQUEST)
                        .body(Body::empty())
                        .unwrap(),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let (client_r, srv_w) = tokio::io::duplex(64 * 1024);
    let (srv_r, client_w) = tokio::io::duplex(64 * 1024);
    let mgr = McpManager::new().unwrap();
    let mgr_task = Arc::clone(&mgr);
    let plugin_task =
        tokio::spawn(async move { build_mcp_plugin(mgr_task).serve_io(srv_r, srv_w).await });
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(client_r), client_w, RpcRegistry::new());

    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                config: json!({
                    "servers": {
                        "local": { "command": [srv_sh.to_string_lossy()] },
                        "web": { "url": format!("http://{addr}/mcp") }
                    }
                }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    let stdio_shot: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp.local.snap".into(),
                args: json!({}),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        decode_parts(&stdio_shot.parts),
        vec![
            Part::InlineData {
                mime_type: "image/png".into(),
                data_base64: png_b64.clone(),
            },
            Part::InlineData {
                mime_type: "image/jpeg".into(),
                data_base64: jpeg_b64,
            },
        ]
    );
    let stdio_text = stdio_shot.text.as_deref().unwrap_or("");
    assert!(stdio_text.contains("stdio-snap"));
    assert!(stdio_text.contains("[image attached: image/jpeg from mem://embed.jpg, 14 bytes]"));
    assert!(stdio_text.contains("magic bytes do not match declared MIME"));

    let stdio_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp_read_resource".into(),
                args: json!({ "server": "local", "uri": "mem://frame.webp" }),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        decode_parts(&stdio_res.parts),
        vec![Part::InlineData {
            mime_type: "image/webp".into(),
            data_base64: webp_b64.clone(),
        }]
    );

    let json_shot: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp.web.json_shot".into(),
                args: json!({}),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        decode_parts(&json_shot.parts),
        vec![Part::InlineData {
            mime_type: "image/gif".into(),
            data_base64: gif_b64,
        }]
    );
    assert!(json_shot.text.as_deref().unwrap_or("").contains("json-frame"));

    let sse_shot: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp.web.sse_shot".into(),
                args: json!({}),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        decode_parts(&sse_shot.parts),
        vec![Part::InlineData {
            mime_type: "image/webp".into(),
            data_base64: webp_b64,
        }]
    );
    assert!(sse_shot.text.as_deref().unwrap_or("").contains("sse-frame"));

    let http_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp_read_resource".into(),
                args: json!({ "server": "web", "uri": "https://example.com/shot.png" }),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        decode_parts(&http_res.parts),
        vec![Part::InlineData {
            mime_type: "image/png".into(),
            data_base64: png_b64,
        }]
    );

    // Text-only `McpManager` helpers remain clean and omit inline images.
    let plain_tool = mgr.call_tool("mcp.web.json_shot", json!({})).await.unwrap();
    assert!(plain_tool.contains("[image omitted: image/gif, inline images disabled]"));
    let plain_res = mgr
        .read_resource("web", "https://example.com/shot.png")
        .await
        .unwrap();
    assert!(plain_res.contains("[image omitted: image/png from https://example.com/shot.png, inline images disabled]"));

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams {
                reason: "image_test".into(),
            })
            .unwrap(),
        )
        .await;
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(3), plugin_task).await;
    mgr.shutdown().await;
    srv_handle.abort();
}
