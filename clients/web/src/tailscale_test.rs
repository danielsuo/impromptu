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

fn poly_mod_gf2(mut val: u32, gen: u32, gen_deg: u32) -> u32 {
    for bit in (gen_deg..32).rev() {
        if (val >> bit) & 1 == 1 {
            val ^= gen << (bit - gen_deg);
        }
    }
    val
}

/// Independently verifies ISO/IEC 18004 finder/separator/timing/dark-module patterns,
/// both BCH(15,5) format-info copies, both BCH(18,6) version-info copies (v7+), and
/// GF(256) Reed-Solomon syndromes `C(alpha^i) == 0` via exp/log tables (without reusing
/// `qr_rs_divisor` or `qr_rs_remainder`).
fn verify_qr_iso18004_structure_and_syndromes(qr: &QrMatrix) {
    let v = usize::from(qr.version);
    let n = qr.size;
    assert_eq!(n, 4 * v + 17);
    let get = |x: usize, y: usize| u32::from(qr.modules[y * n + x]);

    // Three 7x7 finder patterns + 1-module light separators.
    for (cx, cy) in [(3isize, 3isize), (n as isize - 4, 3), (3, n as isize - 4)] {
        for dy in -4..=4 {
            for dx in -4..=4 {
                let (x, y) = (cx + dx, cy + dy);
                if x < 0 || y < 0 || x >= n as isize || y >= n as isize {
                    continue;
                }
                let d = dx.abs().max(dy.abs());
                let want = u32::from(d != 2 && d != 4);
                assert_eq!(get(x as usize, y as usize), want, "finder mismatch at ({x},{y})");
            }
        }
    }
    // Timing patterns and fixed dark module (8, 4v + 9).
    for i in 8..(n - 8) {
        let want = u32::from(i.is_multiple_of(2));
        assert_eq!(get(i, 6), want, "h-timing mismatch at {i}");
        assert_eq!(get(6, i), want, "v-timing mismatch at {i}");
    }
    assert_eq!(get(8, 4 * v + 9), 1, "missing dark module");

    // Both 15-bit format-info copies match and satisfy BCH(15, 5) mod 0x537.
    let mut fmt1 = 0u32;
    for i in 0..=5 {
        fmt1 |= get(8, i) << i;
    }
    fmt1 |= get(8, 7) << 6;
    fmt1 |= get(8, 8) << 7;
    fmt1 |= get(7, 8) << 8;
    for i in 9..15 {
        fmt1 |= get(14 - i, 8) << i;
    }
    let mut fmt2 = 0u32;
    for i in 0..8 {
        fmt2 |= get(n - 1 - i, 8) << i;
    }
    for i in 8..15 {
        fmt2 |= get(8, n - 15 + i) << i;
    }
    assert_eq!(fmt1, fmt2, "format info copies diverged");
    let unmasked = fmt1 ^ 0x5412;
    assert_eq!(poly_mod_gf2(unmasked, 0x537, 10), 0, "format BCH(15,5) invalid");
    assert_eq!(unmasked >> 13, 0b00, "expected ECC-M");
    let mask = ((unmasked >> 10) & 7) as u8;
    assert_eq!(mask, qr.mask);

    // Both 18-bit version-info copies (v >= 7) satisfy BCH(18, 6) mod 0x1f25.
    if v >= 7 {
        let (mut vi1, mut vi2) = (0u32, 0u32);
        for i in 0..18 {
            let (a, b) = (n - 11 + (i % 3), i / 3);
            vi1 |= get(a, b) << i;
            vi2 |= get(b, a) << i;
        }
        assert_eq!(vi1, vi2, "version info copies diverged");
        assert_eq!(poly_mod_gf2(vi1, 0x1f25, 12), 0, "version BCH(18,6) invalid");
        assert_eq!((vi1 >> 12) as usize, v);
    }

    // Independent GF(256) exp/log tables (primitive polynomial 0x11d).
    let mut exp = [0u8; 512];
    let mut log = [0usize; 256];
    let mut x = 1u16;
    for i in 0..255 {
        exp[i] = x as u8;
        exp[i + 255] = x as u8;
        log[x as usize] = i;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= 0x11d;
        }
    }
    let mul = |a: u8, b: u8| -> u8 {
        if a == 0 || b == 0 {
            0
        } else {
            exp[log[a as usize] + log[b as usize]]
        }
    };

    let (_, is_func) = qr_draw_function_patterns(v, n);
    let total_cw = QR_TOTAL_CODEWORDS[v - 1];
    let mut codewords = vec![0u8; total_cw];
    let mut bit_idx = 0usize;
    let mut right = (n - 1) as isize;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        let r = right as usize;
        let upward = (r + 1) & 2 == 0;
        for vert in 0..n {
            let y = if upward { n - 1 - vert } else { vert };
            for j in 0..2 {
                let col = r - j;
                if is_func[y * n + col] {
                    continue;
                }
                let bit = qr.modules[y * n + col] ^ u8::from(qr_mask_bit(mask, col, y));
                if bit_idx < total_cw * 8 {
                    codewords[bit_idx >> 3] |= bit << (7 - (bit_idx & 7));
                } else {
                    assert_eq!(bit, 0, "remainder bit must be 0");
                }
                bit_idx += 1;
            }
        }
        right -= 2;
    }

    let ec_len = QR_M_EC_PER_BLOCK[v - 1];
    let num_blocks = QR_M_NUM_BLOCKS[v - 1];
    let data_cw = total_cw - ec_len * num_blocks;
    let short_len = data_cw / num_blocks;
    let num_short = num_blocks - (data_cw % num_blocks);
    let mut blocks: Vec<Vec<u8>> = (0..num_blocks)
        .map(|b| Vec::with_capacity(short_len + usize::from(b >= num_short) + ec_len))
        .collect();
    let mut pos = 0;
    for i in 0..=short_len {
        for (b, blk) in blocks.iter_mut().enumerate() {
            if i < short_len + usize::from(b >= num_short) {
                blk.push(codewords[pos]);
                pos += 1;
            }
        }
    }
    for _ in 0..ec_len {
        for blk in &mut blocks {
            blk.push(codewords[pos]);
            pos += 1;
        }
    }
    for (b, blk) in blocks.iter().enumerate() {
        for (i, &alpha_i) in exp.iter().enumerate().take(ec_len) {
            let mut syn = 0u8;
            for &c in blk {
                syn = mul(syn, alpha_i) ^ c;
            }
            assert_eq!(syn, 0, "v{v} block {b} RS syndrome S_{i} != 0");
        }
    }
}

#[test]
fn qr_short_medium_and_long_urls_pass_iso18004_syndromes_and_terminal_roundtrip() {
    let short = "https://a.ts.net";
    let medium = "impromptu://pair?v=1&url=https%3A%2F%2Fbox.example.ts.net%2Fimp&code=K7M4P9Q2abcdefghijklmn&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2";
    let long_native = "impromptu://pair?v=1&url=https%3A%2F%2Fworkstation-alpha-01.tailnet-example-9876.ts.net%3A8443%2Fworkspace%2Fstores%2Fdefault&code=K7M4P9Q2abcdefghijklmnopqrstuvwxyz0123456789ABCDEF_-&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2";
    let long_web = "https://workstation-alpha-01.tailnet-example-9876.ts.net:8443/workspace/pair#v=1&store=%2Fstores%2Fdefault&code=K7M4P9Q2abcdefghijklmnopqrstuvwxyz0123456789ABCDEF_-&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2";
    assert!(long_native.len() > 200 && long_web.len() > 200);

    for payload in [short, medium, long_native, long_web] {
        let qr = encode_qr(payload).expect("encode_qr");
        verify_qr_iso18004_structure_and_syndromes(&qr);

        let half = render_qr_terminal(&qr);
        let decoded_half = parse_rendered_halfblock_qr(&half, qr.mask);
        verify_qr_iso18004_structure_and_syndromes(&decoded_half);
        assert_eq!(decode_qr_byte_mode_and_verify_rs(&decoded_half), payload.as_bytes());

        let ascii = render_qr_ascii(&qr);
        let decoded_ascii = parse_rendered_ascii_qr(&ascii, qr.mask);
        assert_eq!(decode_qr_byte_mode_and_verify_rs(&decoded_ascii), payload.as_bytes());
    }
    assert!(encode_qr(long_native).unwrap().version >= 10);
}

#[test]
fn open_offline_device_store_falls_back_to_store_http_auth_dir() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let cfg_dir = tmp.path().join("cfg");
    let store_dir = tmp.path().join("state");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::create_dir_all(&store_dir).unwrap();
    let cfg_path = cfg_dir.join("config.toml");
    let store_db = store_dir.join("store.db");

    // Relative [store.http].auth_dir resolves against config.toml parent when [ui].auth_dir is unset.
    std::fs::write(
        &cfg_path,
        "[store.http]\nauth_dir = \"../store_auth\"\npublic_url = \"https://box.tail.ts.net\"\n",
    )
    .unwrap();
    let (offline, _) =
        open_offline_device_store_for_config(Some(&cfg_path), &[store_db.as_path()])
            .expect("open store.http.auth_dir");
    assert_eq!(
        offline.auth_dir.canonicalize().unwrap(),
        tmp.path().join("store_auth").canonicalize().unwrap()
    );

    // Explicit [ui].auth_dir still takes precedence over [store.http].auth_dir.
    let ui_auth = tmp.path().join("ui_auth");
    std::fs::write(
        &cfg_path,
        format!(
            "[ui]\nauth_dir = \"{}\"\n\n[store.http]\nauth_dir = \"../store_auth\"\n",
            ui_auth.display()
        ),
    )
    .unwrap();
    let (offline_ui, _) =
        open_offline_device_store_for_config(Some(&cfg_path), &[store_db.as_path()])
            .expect("open ui.auth_dir");
    assert_eq!(
        offline_ui.auth_dir.canonicalize().unwrap(),
        ui_auth.canonicalize().unwrap()
    );

    // Invalid type and control characters in [store.http].auth_dir fail closed.
    std::fs::write(&cfg_path, "[store.http]\nauth_dir = 123\n").unwrap();
    assert!(open_offline_device_store_for_config(Some(&cfg_path), &[store_db.as_path()]).is_err());
    std::fs::write(&cfg_path, "[store.http]\nauth_dir = \"bad\\npath\"\n").unwrap();
    let err = open_offline_device_store_for_config(Some(&cfg_path), &[store_db.as_path()])
        .expect_err("control char must fail");
    assert!(err.contains("store.http.auth_dir"), "got: {err}");
}

#[cfg(unix)]
#[tokio::test]
async fn ui_probe_remote_access_falls_back_to_running_app_cli_for_status_and_serve() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let write_exe = |path: &Path, body: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };

    let primary_log = tmp.path().join("primary.log");
    let primary = tmp.path().join("brew/tailscale");
    write_exe(
        &primary,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\necho 'failed to connect to local Tailscale service; is Tailscale running?' >&2\nexit 1\n",
            primary_log.display()
        ),
    );

    let app_log = tmp.path().join("app.log");
    let app_cli = tmp.path().join("Applications/Tailscale.app/Contents/MacOS/Tailscale");
    write_exe(
        &app_cli,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$1\" in\n  status) printf '%s\\n' '{{\"BackendState\":\"Running\",\"Self\":{{\"DNSName\":\"mac.tail1234.ts.net.\"}},\"CurrentTailnet\":{{\"Name\":\"tail1234.ts.net\",\"MagicDNSEnabled\":true}},\"CertDomains\":[\"mac.tail1234.ts.net\"]}}' ;;\n  serve) printf '%s\\n' '{{\"TCP\":{{\"443\":{{\"HTTPS\":true}}}},\"Web\":{{\"mac.tail1234.ts.net:443\":{{\"Handlers\":{{\"/\":{{\"Proxy\":\"http://127.0.0.1:7700\"}}}}}}}}}}' ;;\nesac\n",
            app_log.display()
        ),
    );

    // Candidate builder adds executable fallback only when no explicit bin is set.
    assert_eq!(
        tailscale_probe_candidates(None, Some(&app_cli)),
        vec![Path::new("tailscale"), app_cli.as_path()]
    );
    assert_eq!(
        tailscale_probe_candidates(Some(&primary), Some(&app_cli)),
        vec![primary.as_path()]
    );
    assert_eq!(
        tailscale_probe_candidates(None, Some(&tmp.path().join("missing/Tailscale"))),
        vec![Path::new("tailscale")]
    );

    let opts = RemoteAccessProbeOptions {
        tailscale_bin: None,
        listen_port: 7700,
        base_path: String::new(),
        public_url: Some("https://mac.tail1234.ts.net".into()),
        device_auth: true,
        auth_configured: true,
        trusted_proxies_configured: true,
        allow_funnel: false,
        funnel_allow_paths: Vec::new(),
        timeout: MAX_REMOTE_ACCESS_PROBE_TIMEOUT,
    };

    // Stopped primary + running fallback -> uses fallback for both status and serve.
    let res = probe_remote_access_with_candidates(&opts, &[&primary, &app_cli], None).await;
    assert_eq!(res.state, RemoteAccessState::Active);
    assert_eq!(res.https_url.as_deref(), Some("https://mac.tail1234.ts.net"));
    assert_eq!(std::fs::read_to_string(&primary_log).unwrap(), "status --json\n");
    assert_eq!(
        std::fs::read_to_string(&app_log).unwrap(),
        "status --json\nserve status --json\n"
    );

    // Missing primary + stopped fallback -> reports DaemonStopped (not NotInstalled).
    let missing = tmp.path().join("missing/tailscale");
    let stopped = probe_remote_access_with_candidates(&opts, &[&missing, &primary], None).await;
    assert_eq!(stopped.state, RemoteAccessState::DaemonStopped);

    // Running primary never probes fallback.
    let _ = std::fs::remove_file(&primary_log);
    let running_first = probe_remote_access_with_candidates(&opts, &[&app_cli, &primary], None).await;
    assert_eq!(running_first.state, RemoteAccessState::Active);
    assert!(!primary_log.exists());
}
