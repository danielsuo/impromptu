//! HTTP/1.1 & HTTP/2 (`h2c`) ETag/304 cache parity on `StaticUiHost`, disk asset invalidation,
//! and deterministic CSS minification + ESM chunk packing invariants.

use agent_test_common::http::raw_http;
use axum::body::Bytes;
use impromptu_ui::asset_pack::{
    embedded_asset_manifest, minify_css_bundle, pack_default_ui_esm_chunks,
    pack_plugin_esm_chunks, LAZY_UI_JS,
};
use impromptu_ui::esm_bundle::MAX_ESM_CHUNK_BYTES;
use impromptu_ui::static_host::{StaticUiConfig, StaticUiHost};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn header_val<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

/// Minimal dependency-free HTTP/2 (`h2c` prior-knowledge) helper for verifying protocol framing.
async fn h2c_get(
    addr: SocketAddr,
    path: &str,
    extra_headers: &[(&str, &str)],
    streaming_prefix_only: bool,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.expect("connect h2c");
    let authority = format!("127.0.0.1:{}", addr.port());
    let mut send = Vec::new();
    // Client connection preface + empty SETTINGS frame.
    send.extend_from_slice(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
    send.extend_from_slice(&[0, 0, 0, 0x04, 0x00, 0, 0, 0, 0]);

    // Literal-without-indexing HPACK block for stream 1.
    let mut hpack = Vec::new();
    let push_lit = |buf: &mut Vec<u8>, name: &str, val: &str| {
        let push_int = |b: &mut Vec<u8>, prefix_bits: u8, first_mask: u8, mut n: usize| {
            let max = (1usize << prefix_bits) - 1;
            if n < max {
                b.push(first_mask | (n as u8));
            } else {
                b.push(first_mask | (max as u8));
                n -= max;
                while n >= 128 {
                    b.push(((n & 0x7f) as u8) | 0x80);
                    n >>= 7;
                }
                b.push(n as u8);
            }
        };
        buf.push(0x00);
        push_int(buf, 7, 0x00, name.len());
        buf.extend_from_slice(name.as_bytes());
        push_int(buf, 7, 0x00, val.len());
        buf.extend_from_slice(val.as_bytes());
    };
    push_lit(&mut hpack, ":method", "GET");
    push_lit(&mut hpack, ":scheme", "http");
    push_lit(&mut hpack, ":authority", &authority);
    push_lit(&mut hpack, ":path", path);
    for (k, v) in extra_headers {
        push_lit(&mut hpack, &k.to_ascii_lowercase(), v);
    }
    let hlen = hpack.len();
    // HEADERS frame: flags = END_STREAM (0x1) | END_HEADERS (0x4), stream_id = 1.
    send.extend_from_slice(&[
        ((hlen >> 16) & 0xff) as u8,
        ((hlen >> 8) & 0xff) as u8,
        (hlen & 0xff) as u8,
        0x01,
        0x05,
        0,
        0,
        0,
        1,
    ]);
    send.extend_from_slice(&hpack);
    stream.write_all(&send).await.unwrap();

    let mut hdr_block = Vec::new();
    let mut body = Vec::new();
    let mut end_stream = false;
    let mut end_headers = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !(end_stream && end_headers) {
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(!rem.is_zero(), "h2c timeout on {path}");
        let mut fh = [0u8; 9];
        tokio::time::timeout(rem, stream.read_exact(&mut fh))
            .await
            .unwrap_or_else(|_| panic!("h2c frame header timeout on {path}"))
            .expect("read h2 frame header");
        let len = ((fh[0] as usize) << 16) | ((fh[1] as usize) << 8) | (fh[2] as usize);
        let ftype = fh[3];
        let flags = fh[4];
        let sid = u32::from_be_bytes([fh[5] & 0x7f, fh[6], fh[7], fh[8]]);
        let mut payload = vec![0u8; len];
        if len > 0 {
            let rem = deadline.saturating_duration_since(Instant::now());
            tokio::time::timeout(rem, stream.read_exact(&mut payload))
                .await
                .unwrap_or_else(|_| panic!("h2c frame payload timeout on {path}"))
                .expect("read h2 frame payload");
        }
        match ftype {
            0x04 if (flags & 0x01) == 0 => {
                // SETTINGS -> send SETTINGS ACK.
                stream
                    .write_all(&[0, 0, 0, 0x04, 0x01, 0, 0, 0, 0])
                    .await
                    .unwrap();
            }
            0x06 if (flags & 0x01) == 0 && payload.len() == 8 => {
                // PING -> send PING ACK.
                let mut ack = vec![0, 0, 8, 0x06, 0x01, 0, 0, 0, 0];
                ack.extend_from_slice(&payload);
                stream.write_all(&ack).await.unwrap();
            }
            0x01 | 0x09 if sid == 1 => {
                let mut slice = payload.as_slice();
                if ftype == 0x01 {
                    let pad = if (flags & 0x08) != 0 {
                        let p = slice[0] as usize;
                        slice = &slice[1..];
                        p
                    } else {
                        0
                    };
                    if (flags & 0x20) != 0 {
                        slice = &slice[5..];
                    }
                    slice = &slice[..slice.len() - pad];
                    if (flags & 0x01) != 0 {
                        end_stream = true;
                    }
                }
                if (flags & 0x04) != 0 {
                    end_headers = true;
                }
                hdr_block.extend_from_slice(slice);
            }
            0x00 if sid == 1 => {
                let mut slice = payload.as_slice();
                if (flags & 0x08) != 0 {
                    let p = slice[0] as usize;
                    slice = &slice[1..slice.len() - p];
                }
                body.extend_from_slice(slice);
                if !slice.is_empty() {
                    let inc = (slice.len() as u32).to_be_bytes();
                    let mut wu = Vec::with_capacity(26);
                    for s in [0u32, 1u32] {
                        let sb = s.to_be_bytes();
                        wu.extend_from_slice(&[0, 0, 4, 0x08, 0, sb[0], sb[1], sb[2], sb[3]]);
                        wu.extend_from_slice(&inc);
                    }
                    let _ = stream.write_all(&wu).await;
                }
                if (flags & 0x01) != 0 {
                    end_stream = true;
                }
                if streaming_prefix_only && body.windows(6).any(|w| w == b"event:") {
                    break;
                }
            }
            0x03 if sid == 1 => panic!("unexpected RST_STREAM on {path}: {payload:?}"),
            0x07 if payload.len() >= 8 => {
                let err = u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
                if err != 0 {
                    panic!("unexpected GOAWAY err={err} on {path}: {payload:?}");
                }
            }
            _ => {}
        }
    }

    let headers = decode_hpack(&hdr_block);
    let status = headers
        .iter()
        .find(|(k, _)| k == ":status")
        .and_then(|(_, v)| v.parse::<u16>().ok())
        .unwrap_or_else(|| panic!("missing :status in h2 response headers: {headers:?}"));
    (status, headers, body)
}

fn decode_hpack(block: &[u8]) -> Vec<(String, String)> {
    const STATIC_TABLE: &[(&str, &str)] = &[
        ("", ""),
        (":authority", ""),
        (":method", "GET"),
        (":method", "POST"),
        (":path", "/"),
        (":path", "/index.html"),
        (":scheme", "http"),
        (":scheme", "https"),
        (":status", "200"),
        (":status", "204"),
        (":status", "206"),
        (":status", "304"),
        (":status", "400"),
        (":status", "404"),
        (":status", "500"),
        ("accept-charset", ""),
        ("accept-encoding", "gzip, deflate"),
        ("accept-language", ""),
        ("accept-ranges", ""),
        ("accept", ""),
        ("access-control-allow-origin", ""),
        ("age", ""),
        ("allow", ""),
        ("authorization", ""),
        ("cache-control", ""),
        ("content-disposition", ""),
        ("content-encoding", ""),
        ("content-language", ""),
        ("content-length", ""),
        ("content-location", ""),
        ("content-range", ""),
        ("content-type", ""),
        ("cookie", ""),
        ("date", ""),
        ("etag", ""),
        ("expect", ""),
        ("expires", ""),
        ("from", ""),
        ("host", ""),
        ("if-match", ""),
        ("if-modified-since", ""),
        ("if-none-match", ""),
        ("if-range", ""),
        ("if-unmodified-since", ""),
        ("last-modified", ""),
        ("link", ""),
        ("location", ""),
        ("max-forwards", ""),
        ("proxy-authenticate", ""),
        ("proxy-authorization", ""),
        ("range", ""),
        ("referer", ""),
        ("refresh", ""),
        ("retry-after", ""),
        ("server", ""),
        ("set-cookie", ""),
        ("strict-transport-security", ""),
        ("transfer-encoding", ""),
        ("user-agent", ""),
        ("vary", ""),
        ("via", ""),
        ("www-authenticate", ""),
    ];
    fn read_int(b: &[u8], i: &mut usize, bits: u8) -> usize {
        let mask = ((1u16 << bits) - 1) as u8;
        let mut val = (b[*i] & mask) as usize;
        *i += 1;
        if val == mask as usize {
            let mut shift = 0usize;
            loop {
                let byte = b[*i];
                *i += 1;
                val += ((byte & 0x7f) as usize) << shift;
                if (byte & 0x80) == 0 {
                    break;
                }
                shift += 7;
            }
        }
        val
    }
    fn read_str(b: &[u8], i: &mut usize) -> String {
        let huff = (b[*i] & 0x80) != 0;
        let len = read_int(b, i, 7);
        let raw = &b[*i..*i + len];
        *i += len;
        if huff {
            hpack_huffman_decode(raw)
        } else {
            String::from_utf8_lossy(raw).into_owned()
        }
    }
    let mut dyn_table: Vec<(String, String)> = Vec::new();
    let lookup = |idx: usize, dt: &[(String, String)]| -> (String, String) {
        if idx < STATIC_TABLE.len() {
            let (k, v) = STATIC_TABLE[idx];
            (k.to_string(), v.to_string())
        } else {
            dt[idx - STATIC_TABLE.len()].clone()
        }
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < block.len() {
        let b0 = block[i];
        if (b0 & 0x80) != 0 {
            let idx = read_int(block, &mut i, 7);
            out.push(lookup(idx, &dyn_table));
        } else if (b0 & 0x40) != 0 {
            let idx = read_int(block, &mut i, 6);
            let name = if idx == 0 { read_str(block, &mut i) } else { lookup(idx, &dyn_table).0 };
            let val = read_str(block, &mut i);
            dyn_table.insert(0, (name.clone(), val.clone()));
            out.push((name, val));
        } else if (b0 & 0x20) != 0 {
            let _ = read_int(block, &mut i, 5);
        } else {
            let idx = read_int(block, &mut i, 4);
            let name = if idx == 0 { read_str(block, &mut i) } else { lookup(idx, &dyn_table).0 };
            let val = read_str(block, &mut i);
            out.push((name, val));
        }
    }
    out
}

fn hpack_huffman_decode(raw: &[u8]) -> String {
    // RFC 7541 Appendix B canonical Huffman table `(code, bit_len)` for symbols 0..=255.
    const TABLE: &[(u32, u8)] = &[
        (0x1ff8, 13), (0x7fffd8, 23), (0xfffffe2, 28), (0xfffffe3, 28), (0xfffffe4, 28),
        (0xfffffe5, 28), (0xfffffe6, 28), (0xfffffe7, 28), (0xfffffe8, 28), (0xffffea, 24),
        (0x3ffffffc, 30), (0xfffffe9, 28), (0xfffffea, 28), (0x3ffffffd, 30), (0xfffffeb, 28),
        (0xfffffec, 28), (0xfffffed, 28), (0xfffffee, 28), (0xfffffef, 28), (0xffffff0, 28),
        (0xffffff1, 28), (0xffffff2, 28), (0x3ffffffe, 30), (0xffffff3, 28), (0xffffff4, 28),
        (0xffffff5, 28), (0xffffff6, 28), (0xffffff7, 28), (0xffffff8, 28), (0xffffff9, 28),
        (0xffffffa, 28), (0xffffffb, 28), (0x14, 6), (0x3f8, 10), (0x3f9, 10), (0xffa, 12),
        (0x1ff9, 13), (0x15, 6), (0xf8, 8), (0x7fa, 11), (0x3fa, 10), (0x3fb, 10), (0xf9, 8),
        (0x7fb, 11), (0xfa, 8), (0x16, 6), (0x17, 6), (0x18, 6), (0x0, 5), (0x1, 5), (0x2, 5),
        (0x19, 6), (0x1a, 6), (0x1b, 6), (0x1c, 6), (0x1d, 6), (0x1e, 6), (0x1f, 6), (0x5c, 7),
        (0xfb, 8), (0x7ffc, 15), (0x20, 6), (0xffb, 12), (0x3fc, 10), (0x1ffa, 13), (0x21, 6),
        (0x5d, 7), (0x5e, 7), (0x5f, 7), (0x60, 7), (0x61, 7), (0x62, 7), (0x63, 7), (0x64, 7),
        (0x65, 7), (0x66, 7), (0x67, 7), (0x68, 7), (0x69, 7), (0x6a, 7), (0x6b, 7), (0x6c, 7),
        (0x6d, 7), (0x6e, 7), (0x6f, 7), (0x70, 7), (0x71, 7), (0x72, 7), (0xfc, 8), (0x73, 7),
        (0xfd, 8), (0x1ffb, 13), (0x7fff0, 19), (0x1ffc, 13), (0x3ffc, 14), (0x22, 6),
        (0x7ffd, 15), (0x3, 5), (0x23, 6), (0x4, 5), (0x24, 6), (0x5, 5), (0x25, 6), (0x26, 6),
        (0x27, 6), (0x6, 5), (0x74, 7), (0x75, 7), (0x28, 6), (0x29, 6), (0x2a, 6), (0x7, 5),
        (0x2b, 6), (0x76, 7), (0x2c, 6), (0x8, 5), (0x9, 5), (0x2d, 6), (0x77, 7), (0x78, 7),
        (0x79, 7), (0x7a, 7), (0x7b, 7), (0x7ffe, 15), (0x7fc, 11), (0x3ffd, 14), (0x1ffd, 13),
        (0xffffffc, 28), (0xfffe6, 20), (0x3fffd2, 22), (0xfffe7, 20), (0xfffe8, 20),
        (0x3fffd3, 22), (0x3fffd4, 22), (0x3fffd5, 22), (0x7fffd9, 23), (0x3fffd6, 22),
        (0x7fffda, 23), (0x7fffdb, 23), (0x7fffdc, 23), (0x7fffdd, 23), (0x7fffde, 23),
        (0xffffeb, 24), (0x7fffdf, 23), (0xffffec, 24), (0xffffed, 24), (0x3fffd7, 22),
        (0x7fffe0, 23), (0xffffee, 24), (0x7fffe1, 23), (0x7fffe2, 23), (0x7fffe3, 23),
        (0x7fffe4, 23), (0x1fffdc, 21), (0x3fffd8, 22), (0x7fffe5, 23), (0x3fffd9, 22),
        (0x7fffe6, 23), (0x7fffe7, 23), (0xffffef, 24), (0x3fffda, 22), (0x1fffdd, 21),
        (0xfffe9, 20), (0x3fffdb, 22), (0x3fffdc, 22), (0x7fffe8, 23), (0x7fffe9, 23),
        (0x1fffde, 21), (0x7fffea, 23), (0x3fffdd, 22), (0x3fffde, 22), (0xfffff0, 24),
        (0x1fffdf, 21), (0x3fffdf, 22), (0x7fffeb, 23), (0x7fffec, 23), (0x1fffe0, 21),
        (0x1fffe1, 21), (0x3fffe0, 22), (0x1fffe2, 21), (0x7fffed, 23), (0x3fffe1, 22),
        (0x7fffee, 23), (0x7fffef, 23), (0xfffea, 20), (0x3fffe2, 22), (0x3fffe3, 22),
        (0x3fffe4, 22), (0x7ffff0, 23), (0x3fffe5, 22), (0x3fffe6, 22), (0x7ffff1, 23),
        (0x3ffffe0, 26), (0x3ffffe1, 26), (0xfffeb, 20), (0x7fff1, 19), (0x3fffe7, 22),
        (0x7ffff2, 23), (0x3fffe8, 22), (0x1ffffec, 25), (0x3ffffe2, 26), (0x3ffffe3, 26),
        (0x3ffffe4, 26), (0x7ffffde, 27), (0x7ffffdf, 27), (0x3ffffe5, 26), (0xfffff1, 24),
        (0x1ffffed, 25), (0x7fff2, 19), (0x1fffe3, 21), (0x3ffffe6, 26), (0x7ffffe0, 27),
        (0x7ffffe1, 27), (0x3ffffe7, 26), (0x7ffffe2, 27), (0xfffff2, 24), (0x1fffe4, 21),
        (0x1fffe5, 21), (0x3ffffe8, 26), (0x3ffffe9, 26), (0xffffffd, 28), (0x7ffffe3, 27),
        (0x7ffffe4, 27), (0x7ffffe5, 27), (0xfffec, 20), (0xfffff3, 24), (0xfffed, 20),
        (0x1fffe6, 21), (0x3fffe9, 22), (0x1fffe7, 21), (0x1fffe8, 21), (0x7ffff3, 23),
        (0x3fffea, 22), (0x3fffeb, 22), (0x1ffffee, 25), (0x1ffffef, 25), (0xfffff4, 24),
        (0xfffff5, 24), (0x3ffffea, 26), (0x7ffff4, 23), (0x3ffffeb, 26), (0x7ffffe6, 27),
        (0x3ffffec, 26), (0x3ffffed, 26), (0x7ffffe7, 27), (0x7ffffe8, 27), (0x7ffffe9, 27),
        (0x7ffffea, 27), (0x7ffffeb, 27), (0xffffffe, 28), (0x7ffffec, 27), (0x7ffffed, 27),
        (0x7ffffee, 27), (0x7ffffef, 27), (0x7fffff0, 27), (0x3ffffee, 26),
    ];
    let mut out = Vec::new();
    let mut acc: u64 = 0;
    let mut bits: u8 = 0;
    for &byte in raw {
        acc = (acc << 8) | u64::from(byte);
        bits += 8;
        'sym: loop {
            for (sym, &(code, clen)) in TABLE.iter().enumerate() {
                if bits >= clen {
                    let top = ((acc >> (bits - clen)) & ((1u64 << clen) - 1)) as u32;
                    if top == code {
                        out.push(sym as u8);
                        bits -= clen;
                        acc &= (1u64 << bits) - 1;
                        continue 'sym;
                    }
                }
            }
            break;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn h2_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}


#[tokio::test]
async fn static_host_shell_and_assets_http1_http2_etag_304_parity() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let mf = embedded_asset_manifest();
    let hash = mf.asset_manifest_hash.clone();
    let theme_css = impromptu_ui_assets::lookup_asset("ui/theme.css").expect("ui/theme.css");
    let shell = Bytes::from(format!(
        "<!doctype html><meta name=\"imp-asset-manifest\" content=\"{hash}\"><title>Impromptu</title>"
    ));
    let host = StaticUiHost::builder(StaticUiConfig {
        ui_version: mf.ui_version.clone(),
        asset_manifest_hash: hash.clone(),
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", shell.clone())
    .embedded_asset("shell.html", shell)
    .embedded_asset("sw.js", Bytes::from_static(impromptu_ui_assets::SW_JS))
    .embedded_asset(format!("assets/{hash}/ui/theme.css"), Bytes::from_static(theme_css))
    .build()
    .expect("build StaticUiHost");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            host.router().into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let theme_path = format!("/assets/{hash}/ui/theme.css");
    for path in ["/", "/shell.html", theme_path.as_str(), "/sw.js", "/llms.txt", "/custom-elements.json"] {
        let h1 = raw_http(addr, "GET", path, &[], None).await;
        assert_eq!(h1.status, 200, "h1 GET {path}");
        let etag = header_val(&h1.headers, "etag").unwrap_or_else(|| panic!("missing ETag on {path}"));
        let (h2_st, h2_hdrs, h2_body) = h2c_get(addr, path, &[], false).await;
        assert_eq!(h2_st, 200, "h2 GET {path}");
        assert_eq!(h2_header(&h2_hdrs, "etag"), Some(etag), "ETag parity on {path}");
        assert_eq!(h2_body, h1.bytes, "body parity on {path}");

        let (nm_st, _, nm_body) = h2c_get(addr, path, &[("if-none-match", etag)], false).await;
        assert_eq!(nm_st, 304, "h2 304 on {path}");
        assert!(nm_body.is_empty(), "h2 304 empty body on {path}");
    }
    task.abort();
}

#[tokio::test]
async fn disk_ui_dir_asset_etag_rotates_on_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let assets = tmp.path().join("assets");
    std::fs::create_dir_all(&assets).unwrap();
    let css = assets.join("app.css");
    std::fs::write(&css, "body { color: red; }\n").unwrap();

    let host = StaticUiHost::builder(StaticUiConfig {
        ui_dir: Some(tmp.path().to_path_buf()),
        ..StaticUiConfig::default()
    })
    .build()
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            host.router().into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let r1 = raw_http(addr, "GET", "/assets/app.css", &[], None).await;
    assert_eq!(r1.status, 200);
    let e1 = header_val(&r1.headers, "etag").unwrap().to_string();
    assert_eq!(
        raw_http(addr, "GET", "/assets/app.css", &[("If-None-Match", &e1)], None).await.status,
        304
    );

    std::fs::write(&css, "body { color: rebeccapurple; margin: 0; }\n").unwrap();
    let r2 = raw_http(addr, "GET", "/assets/app.css", &[("If-None-Match", &e1)], None).await;
    assert_eq!(r2.status, 200);
    let e2 = header_val(&r2.headers, "etag").unwrap();
    assert_ne!(e1, e2);
    assert!(r2.body().contains("rebeccapurple"));
    task.abort();
}

#[test]
fn css_minify_and_esm_chunk_packers_are_deterministic_and_keep_lazy_standalone() {
    let (css, map_bytes) = minify_css_bundle(
        "bundle.css",
        &[
            ("a.css", b"/* comment */\n:root { --x: ; width: calc(100% - 8px); }\n"),
            ("b.css", b"div :hover { color: var(--x, ); }\n"),
        ],
    );
    let css_s = std::str::from_utf8(&css).unwrap();
    assert!(!css_s.contains("comment"));
    assert!(css_s.contains("--x: ;"), "css={css_s}");
    assert!(css_s.contains("calc(100% - 8px)"), "css={css_s}");
    assert!(css_s.contains("div :hover"), "css={css_s}");
    let map: Value = serde_json::from_slice(&map_bytes).unwrap();
    assert_eq!(map["version"], 3);
    assert_eq!(map["file"], "bundle.css");

    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let mut sources = BTreeMap::new();
    let mut existing = BTreeSet::new();
    for idx in 0..impromptu_ui_assets::asset_count() {
        if let Some((path, bytes)) = impromptu_ui_assets::asset_at(idx) {
            existing.insert(path.to_string());
            if path.starts_with("ui/") && path.ends_with(".js") {
                if let Ok(s) = std::str::from_utf8(bytes) {
                    sources.insert(path.to_string(), s.to_string());
                }
            }
        }
    }
    let p1 = pack_default_ui_esm_chunks(&sources, true, &existing);
    let p2 = pack_default_ui_esm_chunks(&sources, true, &existing);
    assert_eq!(p1.signature, p2.signature);
    assert!(!p1.chunks.is_empty(), "expected packed UI ESM chunks");
    for (name, chunk) in &p1.chunks {
        assert!(chunk.bytes.len() <= MAX_ESM_CHUNK_BYTES, "{name} exceeds MAX_ESM_CHUNK_BYTES");
        let sm: Value = serde_json::from_slice(&chunk.source_map_bytes(name)).unwrap();
        assert_eq!(sm["version"], 3);
    }
    for lazy in LAZY_UI_JS {
        assert!(!p1.replaced_modules.contains(*lazy), "lazy module {lazy} must stay standalone");
    }

    let s2t = impromptu_ui_assets::require_plugin_pack("speech2text");
    let mut dist_js = BTreeMap::new();
    for &(rel, bytes) in s2t {
        if rel.starts_with("ui/dist/") && rel.ends_with(".js") {
            dist_js.insert(rel.to_string(), std::str::from_utf8(bytes).unwrap());
        }
    }
    let pp1 = pack_plugin_esm_chunks("0123456789abcdef", &dist_js).expect("pack speech2text");
    let pp2 = pack_plugin_esm_chunks("0123456789abcdef", &dist_js).expect("pack speech2text");
    assert_eq!(
        pp1.as_ref().map(|p| &p.packed_sha16),
        pp2.as_ref().map(|p| &p.packed_sha16)
    );
}
