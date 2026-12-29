use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};

fn qr_hash(qr: &QrMatrix) -> String {
    let mut h = Sha256::new();
    for &m in &qr.modules {
        h.update(if m == 0 { b"0" } else { b"1" });
    }
    hex::encode(h.finalize())
}

fn decode_qr_byte_mode_and_verify_rs(qr: &QrMatrix) -> Vec<u8> {
    let version = usize::from(qr.version);
    let size = qr.size;
    let (_, is_func) = qr_draw_function_patterns(version, size);
    // Read format bits around top-left finder and verify BCH + mask.
    let mut fmt_bits = 0u32;
    let get = |x: usize, y: usize| u32::from(qr.modules[y * size + x]);
    for i in 0..=5 {
        fmt_bits |= get(8, i) << i;
    }
    fmt_bits |= get(8, 7) << 6;
    fmt_bits |= get(8, 8) << 7;
    fmt_bits |= get(7, 8) << 8;
    for i in 9..15 {
        fmt_bits |= get(14 - i, 8) << i;
    }
    let unmasked_fmt = fmt_bits ^ 0x5412;
    let mask = ((unmasked_fmt >> 10) & 0x7) as u8;
    assert_eq!(unmasked_fmt >> 13, 0b00, "expected ECC-M format indicator");
    assert_eq!(mask, qr.mask);

    // Extract unmasked codewords in zigzag order.
    let total_cw = QR_TOTAL_CODEWORDS[version - 1];
    let mut codewords = vec![0u8; total_cw];
    let mut bit_idx = 0usize;
    let mut right = (size - 1) as isize;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        let r = right as usize;
        let upward = (r + 1) & 2 == 0;
        for vert in 0..size {
            let y = if upward { size - 1 - vert } else { vert };
            for j in 0..2 {
                let x = r - j;
                let idx = y * size + x;
                if is_func[idx] {
                    continue;
                }
                let bit = qr.modules[idx] ^ u8::from(qr_mask_bit(mask, x, y));
                if bit_idx < total_cw * 8 {
                    codewords[bit_idx >> 3] |= bit << (7 - (bit_idx & 7));
                }
                bit_idx += 1;
            }
        }
        right -= 2;
    }

    // De-interleave blocks and verify Reed-Solomon remainders match exactly.
    let ec_len = QR_M_EC_PER_BLOCK[version - 1];
    let num_blocks = QR_M_NUM_BLOCKS[version - 1];
    let data_cw = total_cw - ec_len * num_blocks;
    let short_len = data_cw / num_blocks;
    let num_short = num_blocks - (data_cw % num_blocks);
    let mut data_blocks: Vec<Vec<u8>> = (0..num_blocks)
        .map(|b| Vec::with_capacity(short_len + usize::from(b >= num_short)))
        .collect();
    let mut pos = 0;
    for i in 0..=short_len {
        for (b, blk) in data_blocks.iter_mut().enumerate() {
            if i < short_len + usize::from(b >= num_short) {
                blk.push(codewords[pos]);
                pos += 1;
            }
        }
    }
    let mut ec_blocks = vec![vec![0u8; ec_len]; num_blocks];
    for i in 0..ec_len {
        for blk in &mut ec_blocks {
            blk[i] = codewords[pos];
            pos += 1;
        }
    }
    let divisor = qr_rs_divisor(ec_len);
    let mut data = Vec::with_capacity(data_cw);
    for (db, eb) in data_blocks.iter().zip(&ec_blocks) {
        assert_eq!(&qr_rs_remainder(db, &divisor), eb, "RS parity mismatch");
        data.extend_from_slice(db);
    }

    let read_bits = |offset: &mut usize, len: usize| -> usize {
        let mut v = 0usize;
        for _ in 0..len {
            let b = (data[*offset >> 3] >> (7 - (*offset & 7))) & 1;
            v = (v << 1) | usize::from(b);
            *offset += 1;
        }
        v
    };
    let mut off = 0usize;
    assert_eq!(read_bits(&mut off, 4), 0b0100, "expected byte mode");
    let count = read_bits(&mut off, if version <= 9 { 8 } else { 16 });
    (0..count).map(|_| read_bits(&mut off, 8) as u8).collect()
}

#[test]
fn tailscale_m1_qr_golden_vectors_roundtrip_and_terminal_render() {
    // 1:1 parity with packages/workbench/ui/tests/workbench.test.ts (verified vs python-qrcode).
    let hello = encode_qr("hello").unwrap();
    assert_eq!((hello.version, hello.size, hello.mask), (1, 21, 0));
    assert_eq!(
        qr_hash(&hello),
        "99ccedcf0d82e92a63894c8b42e405a3ac50eafa33ee2ce68fa895813fdcb386"
    );
    assert_eq!(decode_qr_byte_mode_and_verify_rs(&hello), b"hello");

    let pair_uri = "impromptu://pair?v=1&url=https%3A%2F%2Fbox.example.ts.net%2Fimp&code=K7M4P9Q2abcdefghijklmn&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2";
    let q_pair = encode_qr(pair_uri).unwrap();
    assert_eq!((q_pair.version, q_pair.size, q_pair.mask), (8, 49, 2));
    assert_eq!(
        qr_hash(&q_pair),
        "18b02e3b3a816677f66845fa59183d5c4bfa9b6f194bea295566a3ccd50f8790"
    );
    assert_eq!(decode_qr_byte_mode_and_verify_rs(&q_pair), pair_uri.as_bytes());

    let web_url = "https://studio.tail1234.ts.net/imp/pair#code=K7M4P9Q2abcdefghijklmn";
    let q_web = encode_qr(web_url).unwrap();
    assert_eq!(decode_qr_byte_mode_and_verify_rs(&q_web), web_url.as_bytes());
    assert!(!format!("{q_web:?}").contains("modules"));

    let utf8 = "café-日本語";
    let q_utf8 = encode_qr(utf8).unwrap();
    assert_eq!(q_utf8.version, 2);
    assert_eq!(decode_qr_byte_mode_and_verify_rs(&q_utf8), utf8.as_bytes());

    assert!(encode_qr("").is_err());
    let max_payload = "x".repeat(QR_MAX_BYTES);
    let q_max = encode_qr(&max_payload).unwrap();
    assert_eq!(q_max.version, 16);
    assert_eq!(decode_qr_byte_mode_and_verify_rs(&q_max), max_payload.as_bytes());

    let too_long = format!("SECRET_MARKER_{}", "x".repeat(QR_MAX_BYTES));
    let err = encode_qr(&too_long).unwrap_err();
    assert!(!err.contains("SECRET_MARKER_"), "error must not echo payload: {err}");

    // Terminal half-block render round-trips every module + symmetric 4-module quiet zone.
    let rendered = render_qr_terminal(&hello);
    let lines: Vec<Vec<char>> = rendered.lines().map(|l| l.chars().collect()).collect();
    let total = hello.size + 2 * QR_QUIET_ZONE;
    assert_eq!(lines.len(), total.div_ceil(2));
    for (r, row) in lines.iter().enumerate() {
        assert_eq!(row.len(), total);
        for (x, &ch) in row.iter().enumerate() {
            let (top_light, bot_light) = match ch {
                '█' => (true, true),
                '▀' => (true, false),
                '▄' => (false, true),
                ' ' => (false, false),
                other => panic!("unexpected glyph {other:?}"),
            };
            for (dy, got_light) in [(0, top_light), (1, bot_light)] {
                let y = r * 2 + dy;
                let want_light = if y >= total {
                    false
                } else if x < QR_QUIET_ZONE
                    || y < QR_QUIET_ZONE
                    || x >= QR_QUIET_ZONE + hello.size
                    || y >= QR_QUIET_ZONE + hello.size
                {
                    true
                } else {
                    !hello.is_dark(x - QR_QUIET_ZONE, y - QR_QUIET_ZONE)
                };
                assert_eq!(got_light, want_light, "mismatch at ({x}, {y})");
            }
        }
    }
}

#[test]
fn tailscale_m1_funnel_paths_headers_and_cookie_secure_rules() {
    assert_eq!(validate_funnel_allow_path(" /.well-known/ ").unwrap(), "/.well-known");
    assert_eq!(validate_funnel_allow_path("/mcp").unwrap(), "/mcp");
    assert_eq!(validate_funnel_allow_path("/api/v1/connector/").unwrap(), "/api/v1/connector");
    for bad in [
        "", "/", "mcp", "/a//b", "/a/./b", "/a/../b", "/a/%2e%2e", "/a?x=1", "/a#f",
        "/a/*", "/a\\b", "/a\nb", "/api/auth", "/api/auth/", "/api/auth/login",
    ] {
        assert!(validate_funnel_allow_path(bad).is_err(), "must reject {bad:?}");
    }
    assert!(normalize_funnel_allow_paths(&["/imp".into()], "/imp").is_err());
    assert!(normalize_funnel_allow_paths(&["/imp/api/auth/status".into()], "/imp").is_err());

    // web_pair_url & query code detection.
    assert_eq!(
        build_web_pair_url("https://box.tail1234.ts.net/imp", "abc").as_deref(),
        Some("https://box.tail1234.ts.net/imp/pair#code=abc")
    );
    assert_eq!(
        build_web_pair_url("http://127.0.0.1:7700", "abc").as_deref(),
        Some("http://127.0.0.1:7700/pair#code=abc")
    );
    assert_eq!(
        build_web_pair_url("http://[::1]:7700/imp", "abc").as_deref(),
        Some("http://[::1]:7700/imp/pair#code=abc")
    );
    assert_eq!(build_web_pair_url("http://192.168.1.10:7700", "abc"), None);
    assert_eq!(build_web_pair_url("http://box.tail1234.ts.net", "abc"), None);
    assert!(has_forbidden_pair_query_param(Some("code=x")));
    assert!(has_forbidden_pair_query_param(Some("a=1&%2563ode=x")));
    assert!(has_forbidden_pair_query_param(Some("token=x")));
    assert!(!has_forbidden_pair_query_param(Some("mode=pwa")));

}

#[test]
fn tailscale_m1_classify_serve_subpath_non443_foreground_and_config_load() {
    let opts = RemoteAccessProbeOptions {
        tailscale_bin: None,
        listen_port: 7700,
        base_path: "/imp".into(),
        public_url: Some("https://old.tail1234.ts.net/imp".into()),
        device_auth: true,
        auth_configured: true,
        trusted_proxies_configured: false,
        allow_funnel: false,
        funnel_allow_paths: Vec::new(),
        timeout: MAX_REMOTE_ACCESS_PROBE_TIMEOUT,
    };
    let status = br#"{"BackendState":"Running","Self":{"DNSName":"box.tail1234.ts.net.","KeyExpiry":"0001-01-01T00:00:00Z"},"CurrentTailnet":{"Name":"tail1234.ts.net","MagicDNSEnabled":true},"CertDomains":["box.tail1234.ts.net"]}"#;
    let serve = br#"{"TCP":{"8443":{"HTTPS":true}},"Web":{"box.tail1234.ts.net:8443":{"Handlers":{"/imp":{"Proxy":"http://127.0.0.1:7700/imp"}}}}}"#;
    let res = classify_running_with_serve(&opts, status, serve, 1_798_000_000_000);
    assert_eq!(res.state, RemoteAccessState::Active);
    assert_eq!(res.https_url.as_deref(), Some("https://box.tail1234.ts.net:8443/imp"));
    assert!(res.hints.iter().any(|h| h.contains("trusted_proxies")));
    assert!(res.hints.iter().any(|h| h.contains("public_url")));

    // Foreground AllowFunnel is also flagged.
    let fg = br#"{"Foreground":{"sess1":{"AllowFunnel":{"box.tail1234.ts.net:8443":true}}}}"#;
    let fg_res = classify_running_with_serve(&opts, status, fg, 1_798_000_000_000);
    assert_eq!(fg_res.state, RemoteAccessState::FunnelWarning);
    assert!(fg_res.funnel_active);

    // Null serve status -> off; foreign upstream port -> off.
    assert_eq!(
        classify_running_with_serve(&opts, status, b"null", 1_798_000_000_000).state,
        RemoteAccessState::Off
    );
    let other = br#"{"TCP":{"443":{"HTTPS":true}},"Web":{"box.tail1234.ts.net:443":{"Handlers":{"/imp":{"Proxy":"http://127.0.0.1:9999/imp"}}}}}"#;
    assert_eq!(
        classify_running_with_serve(&opts, status, other, 1_798_000_000_000).state,
        RemoteAccessState::Off
    );

    // TOML config loading normalizes and deduplicates funnel_allow_paths, rejects bad entries.
    let tmp = tempfile::tempdir().unwrap();
    let cfg_p = tmp.path().join("ok.toml");
    std::fs::write(
        &cfg_p,
        "[ui]\nallow_funnel = true\nfunnel_allow_paths = [\"/.well-known/\", \"/.well-known\", \"/mcp\"]\n",
    )
    .unwrap();
    let loaded = crate::settings::load_ui_config(Some(&cfg_p)).unwrap();
    assert_eq!(loaded.allow_funnel, Some(true));
    assert_eq!(loaded.funnel_allow_paths, vec!["/.well-known", "/mcp"]);

    let bad_p = tmp.path().join("bad.toml");
    std::fs::write(&bad_p, "[ui]\nfunnel_allow_paths = [\"/api/auth/pair/web\"]\n").unwrap();
    assert!(crate::settings::load_ui_config(Some(&bad_p)).is_err());
    assert!(crate::settings::validate_ui_settings_value(&json!({"allow_funnel": "yes"})).is_err());
    assert!(crate::settings::validate_ui_settings_value(&json!({"funnel_allow_paths": ["/"]})).is_err());
}

fn parse_rendered_halfblock_qr(rendered: &str, expected_mask: u8) -> QrMatrix {
    assert!(!rendered.contains('\x1b'), "render_qr_terminal must stay ANSI-free");
    let lines: Vec<Vec<char>> = rendered.lines().map(|l| l.chars().collect()).collect();
    let total = lines[0].len();
    assert_eq!(lines.len(), total.div_ceil(2));
    assert!(total > 2 * QR_QUIET_ZONE + 17);
    let size = total - 2 * QR_QUIET_ZONE;
    assert_eq!((size - 17) % 4, 0);
    let version = ((size - 17) / 4) as u8;
    let mut modules = vec![0u8; size * size];
    for (r, row) in lines.iter().enumerate() {
        assert_eq!(row.len(), total);
        for (x, &ch) in row.iter().enumerate() {
            let (top_light, bot_light) = match ch {
                '█' => (true, true),
                '▀' => (true, false),
                '▄' => (false, true),
                ' ' => (false, false),
                other => panic!("unexpected half-block glyph {other:?}"),
            };
            for (dy, is_light) in [(0, top_light), (1, bot_light)] {
                let y = r * 2 + dy;
                if y >= total {
                    assert!(!is_light, "trailing pad half-row must be dark at ({x}, {y})");
                } else if x < QR_QUIET_ZONE
                    || y < QR_QUIET_ZONE
                    || x >= QR_QUIET_ZONE + size
                    || y >= QR_QUIET_ZONE + size
                {
                    assert!(is_light, "quiet zone must be light at ({x}, {y})");
                } else {
                    modules[(y - QR_QUIET_ZONE) * size + (x - QR_QUIET_ZONE)] = u8::from(!is_light);
                }
            }
        }
    }
    QrMatrix { version, size, mask: expected_mask, modules }
}

fn parse_rendered_ascii_qr(rendered: &str, expected_mask: u8) -> QrMatrix {
    assert!(rendered.is_ascii(), "render_qr_ascii must be pure 7-bit ASCII");
    assert!(!rendered.contains('\x1b'), "render_qr_ascii must stay ANSI-free");
    let lines: Vec<&str> = rendered.lines().collect();
    let total = lines.len();
    let size = total - 2 * QR_QUIET_ZONE;
    assert_eq!((size - 17) % 4, 0);
    let version = ((size - 17) / 4) as u8;
    let mut modules = vec![0u8; size * size];
    let quiet_h = "#".repeat(2 * QR_QUIET_ZONE);
    for (y, line) in lines.iter().enumerate() {
        assert_eq!(line.len(), 2 * total, "expected 2 * (size + 8) columns");
        assert!(line.starts_with(&quiet_h) && line.ends_with(&quiet_h));
        if y < QR_QUIET_ZONE || y >= QR_QUIET_ZONE + size {
            assert!(line.bytes().all(|b| b == b'#'), "quiet row {y} must be all '#'");
        }
        for x in 0..total {
            let cell = &line[x * 2..x * 2 + 2];
            let is_light = match cell {
                "##" => true,
                "  " => false,
                other => panic!("unexpected ASCII QR cell {other:?} at ({x}, {y})"),
            };
            if x >= QR_QUIET_ZONE
                && y >= QR_QUIET_ZONE
                && x < QR_QUIET_ZONE + size
                && y < QR_QUIET_ZONE + size
            {
                modules[(y - QR_QUIET_ZONE) * size + (x - QR_QUIET_ZONE)] = u8::from(!is_light);
            }
        }
    }
    QrMatrix { version, size, mask: expected_mask, modules }
}

#[test]
fn qr_rendered_halfblock_and_ascii_decode_roundtrip_with_quiet_zone() {
    for payload in [
        "https://studio.tail1234.ts.net/imp/pair#code=K7M4P9Q2abcdefghijklmn",
        "impromptu://pair?v=1&url=http%3A%2F%2F192.168.1.42%3A7700&code=K7M4P9Q2abcdefghijklmn&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2",
    ] {
        let qr = encode_qr(payload).unwrap();
        let half = render_qr_terminal(&qr);
        let decoded_half = parse_rendered_halfblock_qr(&half, qr.mask);
        assert_eq!(decoded_half.size, qr.size);
        assert_eq!(decode_qr_byte_mode_and_verify_rs(&decoded_half), payload.as_bytes());

        let ascii = render_qr_ascii(&qr);
        assert_eq!(ascii.lines().next().unwrap().len(), 2 * (qr.size + 2 * QR_QUIET_ZONE));
        assert_eq!(ascii.lines().count(), qr.size + 2 * QR_QUIET_ZONE);
        let decoded_ascii = parse_rendered_ascii_qr(&ascii, qr.mask);
        assert_eq!(decoded_ascii.size, qr.size);
        assert_eq!(decode_qr_byte_mode_and_verify_rs(&decoded_ascii), payload.as_bytes());
    }
}
