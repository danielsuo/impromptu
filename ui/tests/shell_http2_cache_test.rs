//! Integration tests for Instant Loads S3a:
//! - HTTP/2 (`h2c` prior-knowledge) + HTTP/1.1 dual-protocol parity on `/`, immutable assets,
//!   `/api/*`, and streaming SSE `/api/events`, plus clean graceful shutdown.
//! - Auth-fenced `bfcache` / weak `ETag` on `GET /` and `/index.html` (`200 -> 304`,
//!   `Cache-Control: private, max-age=0, must-revalidate`,
//!   `Vary: Accept-Encoding, Cookie, Authorization`, fresh CSP nonce per `200`, uncached `401`,
//!   and cross-viewer/auth/store/route/theme/plugin-toggle/disk-asset invalidation) while keeping
//!   `GET /shell.html` intact.
//! - Active-route `<link rel="modulepreload">` scoping (`GET /`, `?view=tasks`, `?view=settings`,
//!   aliases, and `0` sibling / disabled / Ring 2-3 / lazy preloads, with importmap preserved).
//! - Pre-gzipped immutable asset responses (`Vary: Accept-Encoding`, `ETag`,
//!   `Cache-Control: public, max-age=31536000, immutable`, `304`, uncompressed identity parity,
//!   and immediate on-disk hot-reload invalidation).

use agent_test_common::http::raw_http;
use flate2::read::GzDecoder;
use impromptu_ui::asset_pack::{
    compute_asset_manifest_hash, embedded_asset_manifest, AssetManifest, AssetManifestEntry,
};
use impromptu_ui::{start_server, ServerConfig};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn init_assets() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
}

fn find_header<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().skip(1).find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn extract_modulepreloads(html: &str) -> Vec<String> {
    let needle = "<link rel=\"modulepreload\" href=\"";
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find(needle) {
        let after = &rest[pos + needle.len()..];
        if let Some(end) = after.find('"') {
            out.push(after[..end].to_string());
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    out
}

fn extract_csp_nonce(headers: &str) -> Option<String> {
    let csp = find_header(headers, "content-security-policy")?;
    let pfx = "'nonce-";
    let idx = csp.find(pfx)?;
    let tail = &csp[idx + pfx.len()..];
    let end = tail.find('\'')?;
    Some(tail[..end].to_string())
}

fn gunzip(bytes: &[u8]) -> Vec<u8> {
    let mut dec = GzDecoder::new(bytes);
    let mut out = Vec::new();
    dec.read_to_end(&mut out).expect("valid gzip stream");
    out
}

fn write_plugin(
    root: &Path,
    name: &str,
    pages_toml: &str,
    has_boot: bool,
    extra_js: &str,
) -> PathBuf {
    let dir = root.join(name);
    let dist = dir.join("ui/dist");
    std::fs::create_dir_all(&dist).unwrap();
    let manifest = format!(
        "name = \"{name}\"\nversion = \"0.1.0\"\ndescription = \"{name} plugin\"\n\n{pages_toml}\n"
    );
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    if has_boot {
        std::fs::write(
            dist.join("boot.js"),
            "import './index.js';\nexport const booted = true;\n",
        )
        .unwrap();
    }
    std::fs::write(
        dist.join("index.js"),
        format!("import './chunk.js';\nexport const plugin = '{name}';\n{extra_js}\n"),
    )
    .unwrap();
    std::fs::write(
        dist.join("chunk.js"),
        format!("export const chunk = '{name}-chunk';\n{}", "// pad\n".repeat(120)),
    )
    .unwrap();
    dir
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

/// Waits briefly for background startup cache-warming ORM DDL to settle on a fresh store so
/// sequential `GET /` `ETag` assertions do not race a one-time `schema_version` bump.
async fn wait_for_stable_schema_version(addr: SocketAddr, headers: &[(&str, &str)]) {
    let mut last = None;
    for _ in 0..10 {
        let res = raw_http(addr, "GET", "/api/version", headers, None).await;
        assert_eq!(res.status, 200);
        let v: serde_json::Value = serde_json::from_str(res.body()).unwrap();
        let sv = v["schema_version"].as_u64().expect("schema_version");
        if last == Some(sv) {
            return;
        }
        last = Some(sv);
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

#[tokio::test]
async fn shell_bfcache_etag_invalidation_route_modulepreloads_and_http2_parity() {
    init_assets();
    let tmp = tempfile::tempdir().unwrap();
    let db1 = tmp.path().join("primary.db");
    let db2 = tmp.path().join("secondary.db");
    let _s1 = impromptu_store::open_store_path(&db1).unwrap();
    let _s2 = impromptu_store::open_store_path(&db2).unwrap();

    let builtin_root = tmp.path().join("builtin_plugins");
    let distro_root = tmp.path().join("distro_plugins");
    let ext_root = tmp.path().join("ext_plugins");
    let wb_dir = write_plugin(
        &builtin_root,
        "workbench",
        "[[ui.pages]]\nid = \"settings\"\ntitle = \"Settings\"\ndescription = \"Settings\"\nicon = \"settings\"\naria_label = \"Settings\"\nnav = \"actions\"\ndefault_priority = 1000\nwidget = \"workbench.settings\"",
        true,
        "",
    );
    let swarm_dir = write_plugin(
        &builtin_root,
        "swarm",
        "[[ui.pages]]\nid = \"chat\"\ntitle = \"Chat\"\ndescription = \"Chat\"\nicon = \"message-circle\"\naria_label = \"Chat\"\ndefault_priority = 10\nwidget = \"swarm.feed\"",
        false,
        "",
    );
    let tasks_dir = write_plugin(
        &distro_root,
        "tasks",
        "[[ui.pages]]\nid = \"tasks\"\ntitle = \"Tasks\"\ndescription = \"Tasks\"\nicon = \"check-square\"\naria_label = \"Tasks\"\ndefault_priority = 20\nwidget = \"tasks.board\"",
        false,
        "import '@imp/components/canvas_annotator.js';",
    );
    let models_dir = write_plugin(
        &builtin_root,
        "models",
        "[[ui.pages]]\nid = \"quota\"\ntitle = \"Quota\"\ndescription = \"Quota\"\nicon = \"gauge\"\naria_label = \"Quota\"\ndefault_priority = 50\nwidget = \"models.quota\"\nparams = [\"tab\"]\n\n[[ui.pages.aliases]]\nid = \"guardrails\"\nparams = { tab = \"guardrails\" }",
        false,
        "",
    );
    let sandbox_dir = write_plugin(
        &ext_root,
        "sandbox_ext",
        "[capabilities]\nallow = [\"widgets\"]\n\n[[ui.pages]]\nid = \"sandbox\"\ntitle = \"Sandbox\"\ndescription = \"Sandbox\"\nicon = \"box\"\naria_label = \"Sandbox\"\nmode = \"frame\"\nframe_entry = \"ui/dist/index.js\"\ndefault_priority = 60",
        false,
        "",
    );

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[ui]\ntheme = \"terminal-one-dark\"\n\n[plugins.sandbox_ext]\nallow = [\"widgets\"]\n",
    )
    .unwrap();

    let mut cfg = ServerConfig::new(&db1)
        .with_ui_assets_root(None)
        .with_store("secondary", &db2)
        .with_builtin_plugin_roots([wb_dir, swarm_dir, models_dir, tasks_dir]);
    cfg.port = 0;
    cfg.config_path = Some(cfg_path.clone());
    cfg.plugin_roots = vec![sandbox_dir];
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();
    wait_for_stable_schema_version(addr, &[]).await;

    // 1. Auth-fenced bfcache headers + weak ETag `200 -> 304` + fresh CSP nonce on `200`.
    let t_cold = Instant::now();
    let r1 = raw_http(addr, "GET", "/", &[], None).await;
    let cold_200_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(r1.status, 200);
    assert_eq!(
        find_header(&r1.headers, "cache-control"),
        Some("private, max-age=0, must-revalidate")
    );
    assert_eq!(
        find_header(&r1.headers, "vary"),
        Some("Accept-Encoding, Cookie, Authorization")
    );
    let etag1 = find_header(&r1.headers, "etag").expect("shell ETag").to_string();
    assert!(etag1.starts_with("W/\"shell:"), "expected weak shell ETag, got {etag1}");
    let nonce1 = extract_csp_nonce(&r1.headers).expect("CSP nonce");

    let r304 = raw_http(addr, "GET", "/", &[("If-None-Match", &etag1)], None).await;
    assert_eq!(
        r304.status,
        304,
        "etag1={etag1} etag2={:?} diff_lines={:?}",
        find_header(&r304.headers, "etag"),
        r1.body()
            .lines()
            .zip(r304.body().lines())
            .filter(|(a, b)| a != b)
            .take(8)
            .collect::<Vec<_>>(),
    );
    assert!(r304.bytes.is_empty());
    assert_eq!(
        find_header(&r304.headers, "cache-control"),
        Some("private, max-age=0, must-revalidate")
    );
    assert_eq!(
        find_header(&r304.headers, "vary"),
        Some("Accept-Encoding, Cookie, Authorization")
    );
    assert_eq!(find_header(&r304.headers, "etag"), Some(etag1.as_str()));
    assert_eq!(find_header(&r304.headers, "content-security-policy"), None);

    // Wait past the 50ms racy-mtime window, seed the warm shell cache, and sample 304 p50 over
    // a single HTTP/1.1 keep-alive connection (also verifying keep-alive reuse).
    tokio::time::sleep(Duration::from_millis(75)).await;
    let _ = raw_http(addr, "GET", "/", &[("If-None-Match", &etag1)], None).await;
    let mut ka = TcpStream::connect(addr).await.unwrap();
    let _ = ka.set_nodelay(true);
    let ka_req = format!(
        "GET / HTTP/1.1\r\nHost: {addr}\r\nConnection: keep-alive\r\nIf-None-Match: {etag1}\r\n\r\n"
    );
    let mut warm_304_samples = Vec::with_capacity(9);
    let mut ka_buf = [0u8; 2048];
    for _ in 0..9 {
        let t0 = Instant::now();
        ka.write_all(ka_req.as_bytes()).await.unwrap();
        let mut resp = Vec::new();
        while !resp.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = tokio::time::timeout(Duration::from_secs(3), ka.read(&mut ka_buf))
                .await
                .expect("keep-alive 304 timeout")
                .unwrap();
            assert!(n > 0, "unexpected EOF on HTTP/1.1 keep-alive 304");
            resp.extend_from_slice(&ka_buf[..n]);
        }
        warm_304_samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        let head = String::from_utf8_lossy(&resp);
        assert!(head.starts_with("HTTP/1.1 304 "), "expected keep-alive 304, got: {head}");
        assert!(resp.ends_with(b"\r\n\r\n"), "304 must have empty body");
    }
    drop(ka);
    warm_304_samples.sort_by(f64::total_cmp);
    let warm_304_p50_ms = warm_304_samples[warm_304_samples.len() / 2];

    let r304_gz = raw_http(
        addr,
        "GET",
        "/",
        &[("If-None-Match", &etag1), ("Accept-Encoding", "gzip")],
        None,
    )
    .await;
    assert_eq!(r304_gz.status, 304);
    assert!(r304_gz.bytes.is_empty());

    // Unconditional `200` still mints a fresh 128-bit nonce every time while keeping ETag stable.
    let r1_fresh = raw_http(addr, "GET", "/", &[], None).await;
    assert_eq!(r1_fresh.status, 200);
    assert_eq!(find_header(&r1_fresh.headers, "etag"), Some(etag1.as_str()));
    let nonce2 = extract_csp_nonce(&r1_fresh.headers).expect("second CSP nonce");
    assert_ne!(nonce1, nonce2, "200 shell responses must mint a fresh CSP nonce");

    // `/index.html` shares the exact bfcache/ETag contract.
    let idx = raw_http(addr, "GET", "/index.html", &[], None).await;
    assert_eq!(idx.status, 200);
    let idx_etag = find_header(&idx.headers, "etag").unwrap().to_string();
    assert_eq!(
        raw_http(addr, "GET", "/index.html", &[("If-None-Match", &idx_etag)], None)
            .await
            .status,
        304
    );

    // `GET /shell.html` version-scoped contract remains intact.
    let sh = raw_http(addr, "GET", "/shell.html", &[], None).await;
    assert_eq!(sh.status, 200);
    assert_eq!(
        find_header(&sh.headers, "cache-control"),
        Some("public, max-age=0, must-revalidate")
    );
    let sh_etag = find_header(&sh.headers, "etag").expect("shell.html etag").to_string();
    assert_eq!(
        raw_http(addr, "GET", "/shell.html", &[("If-None-Match", &sh_etag)], None)
            .await
            .status,
        304
    );

    // 2. Route-scoped modulepreloads (`GET /`, `?view=tasks`, `?view=settings`, alias, Ring 2/3).
    let html_default = r1.body();
    assert!(html_default.contains("\"@imp/core/\""), "importmap preserved");
    assert!(
        html_default.contains("/plugin-assets/tasks/")
            && html_default.contains("/plugin-assets/models/"),
        "sibling 1P plugins must remain advertised in shell plugin payload for navigation"
    );
    let pre_default = extract_modulepreloads(html_default);
    assert!(pre_default.iter().any(|u| u.contains("/plugin-assets/workbench/")));
    assert!(pre_default.iter().any(|u| u.contains("/plugin-assets/swarm/")));
    assert!(!pre_default.iter().any(|u| {
        u.contains("/plugin-assets/tasks/")
            || u.contains("/plugin-assets/models/")
            || u.contains("/plugin-assets/sandbox_ext/")
            || u.contains("canvas_annotator.js")
    }));

    let r_tasks = raw_http(addr, "GET", "/?view=tasks", &[("If-None-Match", &etag1)], None).await;
    assert_eq!(r_tasks.status, 200, "route change must miss GET / ETag");
    let pre_tasks = extract_modulepreloads(r_tasks.body());
    assert!(pre_tasks.iter().any(|u| u.contains("/plugin-assets/workbench/")));
    assert!(pre_tasks.iter().any(|u| u.contains("/plugin-assets/tasks/")));
    assert!(!pre_tasks.iter().any(|u| {
        u.contains("/plugin-assets/swarm/")
            || u.contains("/plugin-assets/models/")
            || u.contains("/plugin-assets/sandbox_ext/")
            || u.contains("canvas_annotator.js")
    }));

    let r_settings = raw_http(addr, "GET", "/?view=settings", &[], None).await;
    assert_eq!(r_settings.status, 200);
    let pre_settings = extract_modulepreloads(r_settings.body());
    assert!(pre_settings
        .iter()
        .all(|u| u.contains("/plugin-assets/workbench/") || u.starts_with("/assets/")));

    let r_alias = raw_http(addr, "GET", "/?view=guardrails", &[], None).await;
    assert_eq!(r_alias.status, 200);
    let pre_alias = extract_modulepreloads(r_alias.body());
    assert!(pre_alias.iter().any(|u| u.contains("/plugin-assets/models/")));
    assert!(!pre_alias
        .iter()
        .any(|u| u.contains("/plugin-assets/swarm/") || u.contains("/plugin-assets/tasks/")));

    let r_sandbox = raw_http(addr, "GET", "/?view=sandbox", &[], None).await;
    assert_eq!(r_sandbox.status, 200);
    assert!(
        r_sandbox.body().contains("\"name\":\"sandbox_ext\""),
        "granted Ring 2 frame plugin should be present in enabled shell payload"
    );
    let pre_sandbox = extract_modulepreloads(r_sandbox.body());
    assert!(!pre_sandbox.iter().any(|u| {
        u.contains("/plugin-assets/sandbox_ext/") || u.contains("/plugin-assets/swarm/")
    }));

    // 3. Cross-viewer, theme, store, and plugin-toggle invalidation.
    let r_other_viewer = raw_http(
        addr,
        "GET",
        "/",
        &[("X-Impromptu-Principal", "human:bob"), ("If-None-Match", &etag1)],
        None,
    )
    .await;
    assert_eq!(r_other_viewer.status, 200, "distinct principal must not 304");
    assert_ne!(find_header(&r_other_viewer.headers, "etag"), Some(etag1.as_str()));

    let r_theme_cookie = raw_http(
        addr,
        "GET",
        "/",
        &[("Cookie", "imp_theme=warm-paper.light.normal.l"), ("If-None-Match", &etag1)],
        None,
    )
    .await;
    assert_eq!(r_theme_cookie.status, 200, "theme cookie change must not 304");

    // Config-file theme edit invalidates ETag immediately.
    std::fs::write(
        &cfg_path,
        "[ui]\ntheme = \"warm-paper\"\ncolor_scheme = \"system\"\n\n[plugins.sandbox_ext]\nallow = [\"widgets\"]\n",
    )
    .unwrap();
    let r_theme_cfg = raw_http(addr, "GET", "/", &[("If-None-Match", &etag1)], None).await;
    assert_eq!(r_theme_cfg.status, 200, "config theme edit must invalidate ETag");
    let etag_theme = find_header(&r_theme_cfg.headers, "etag").unwrap().to_string();
    assert_ne!(etag_theme, etag1);

    // Distinct `Sec-CH-Prefers-Color-Scheme` under system scheme never shares ETag.
    let r_ch_dark = raw_http(
        addr,
        "GET",
        "/",
        &[("Sec-CH-Prefers-Color-Scheme", "\"dark\""), ("If-None-Match", &etag_theme)],
        None,
    )
    .await;
    assert_eq!(r_ch_dark.status, 200);

    // Multistore `?store_id=secondary` and active-store switch on `GET /` both rotate ETag.
    let r_store2 =
        raw_http(addr, "GET", "/?store_id=secondary", &[("If-None-Match", &etag_theme)], None)
            .await;
    assert_eq!(r_store2.status, 200);
    let etag_s1_q = find_header(
        &raw_http(addr, "GET", "/?store_id=default", &[], None).await.headers,
        "etag",
    )
    .unwrap()
    .to_string();
    let etag_s2_q = find_header(&r_store2.headers, "etag").unwrap().to_string();
    assert_ne!(etag_s1_q, etag_s2_q, "distinct stores must never match ETag");
    let sw_to_2 = raw_http(
        addr,
        "POST",
        "/api/store",
        &[],
        Some(&serde_json::json!({ "path": db2 }).to_string()),
    )
    .await;
    assert_eq!(sw_to_2.status, 200, "switch to db2 failed: {}", sw_to_2.body());
    let r_switched = raw_http(addr, "GET", "/", &[("If-None-Match", &etag_theme)], None).await;
    assert_eq!(r_switched.status, 200, "active store switch must invalidate GET / ETag");
    assert_ne!(find_header(&r_switched.headers, "etag"), Some(etag_theme.as_str()));
    let sw_back = raw_http(
        addr,
        "POST",
        "/api/store",
        &[],
        Some(&serde_json::json!({ "path": db1 }).to_string()),
    )
    .await;
    assert_eq!(sw_back.status, 200, "switch back to db1 failed: {}", sw_back.body());
    let etag_before_toggle = find_header(&raw_http(addr, "GET", "/", &[], None).await.headers, "etag")
        .unwrap()
        .to_string();

    // Store-level toggle of external plugin `sandbox_ext` invalidates `GET /` ETag (config untouched).
    let tog = raw_http(
        addr,
        "POST",
        "/api/plugins/sandbox_ext/toggle",
        &[],
        Some(r#"{"enabled":false}"#),
    )
    .await;
    assert_eq!(tog.status, 200, "toggle sandbox_ext failed: {}", tog.body());
    let r_after_ext_toggle =
        raw_http(addr, "GET", "/", &[("If-None-Match", &etag_before_toggle)], None).await;
    assert_eq!(
        r_after_ext_toggle.status, 200,
        "store-level plugin toggle must invalidate GET / ETag"
    );
    assert!(
        !r_after_ext_toggle.body().contains("\"name\":\"sandbox_ext\""),
        "disabled sandbox_ext must be removed from enabled plugin list"
    );
    let etag_after_ext_toggle = find_header(&r_after_ext_toggle.headers, "etag")
        .unwrap()
        .to_string();

    // Disabling default 1P builtin plugin `swarm` invalidates `GET /` ETag and promotes `tasks` preload.
    std::fs::write(
        &cfg_path,
        "[ui]\ntheme = \"warm-paper\"\ncolor_scheme = \"system\"\n\n[plugins.sandbox_ext]\nallow = [\"widgets\"]\n\n[plugins.swarm]\nenabled = false\n",
    )
    .unwrap();
    let r_after_disable =
        raw_http(addr, "GET", "/", &[("If-None-Match", &etag_after_ext_toggle)], None).await;
    assert_eq!(r_after_disable.status, 200);
    let pre_after_disable = extract_modulepreloads(r_after_disable.body());
    assert!(!pre_after_disable.iter().any(|u| u.contains("/plugin-assets/swarm/")));
    assert!(pre_after_disable.iter().any(|u| u.contains("/plugin-assets/tasks/")));

    // 4. Pre-gzipped immutable asset parity + HTTP/2 (`h2c`) parity on `/`, asset, `/api/*`, SSE.
    let m = embedded_asset_manifest();
    let asset_url = format!("/assets/{}/ui/bundle.css", m.asset_manifest_hash);
    let a_raw = raw_http(addr, "GET", &asset_url, &[], None).await;
    assert_eq!(a_raw.status, 200);
    assert_eq!(find_header(&a_raw.headers, "content-encoding"), None);
    assert_eq!(
        find_header(&a_raw.headers, "cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    assert_eq!(find_header(&a_raw.headers, "vary"), Some("Accept-Encoding"));

    let a_gz = raw_http(addr, "GET", &asset_url, &[("Accept-Encoding", "gzip")], None).await;
    assert_eq!(a_gz.status, 200);
    assert_eq!(find_header(&a_gz.headers, "content-encoding"), Some("gzip"));
    assert_eq!(
        find_header(&a_gz.headers, "cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    assert_eq!(find_header(&a_gz.headers, "vary"), Some("Accept-Encoding"));
    assert_eq!(gunzip(&a_gz.bytes), a_raw.bytes);
    let a_etag = find_header(&a_gz.headers, "etag").unwrap().to_string();
    assert_eq!(
        raw_http(
            addr,
            "GET",
            &asset_url,
            &[("Accept-Encoding", "gzip"), ("If-None-Match", &a_etag)],
            None,
        )
        .await
        .status,
        304
    );

    let (h2_st, h2_hdrs, h2_body) = h2c_get(addr, "/", &[("accept-encoding", "gzip")], false).await;
    assert_eq!(h2_st, 200);
    assert_eq!(
        h2_header(&h2_hdrs, "cache-control"),
        Some("private, max-age=0, must-revalidate")
    );
    let h2_etag = h2_header(&h2_hdrs, "etag").expect("h2 shell etag").to_string();
    let h2_html = String::from_utf8(gunzip(&h2_body)).unwrap();
    assert!(h2_html.contains("data-imp-shell=\"mvp\""));

    let (h2_304, _, h2_304_body) =
        h2c_get(addr, "/", &[("if-none-match", &h2_etag)], false).await;
    assert_eq!(h2_304, 304);
    assert!(h2_304_body.is_empty());

    let (h2_a_st, h2_a_hdrs, h2_a_body) =
        h2c_get(addr, &asset_url, &[("accept-encoding", "gzip")], false).await;
    assert_eq!(h2_a_st, 200);
    assert_eq!(h2_header(&h2_a_hdrs, "content-encoding"), Some("gzip"));
    assert_eq!(h2_a_body, a_gz.bytes, "h2c and h1.1 share identical pre-gzipped bytes");
    assert_eq!(gunzip(&h2_a_body), a_raw.bytes);

    let (h2_api_st, _, h2_api_body) = h2c_get(addr, "/api/version", &[], false).await;
    assert_eq!(h2_api_st, 200);
    let ver_json: serde_json::Value = serde_json::from_slice(&h2_api_body).unwrap();
    assert_eq!(ver_json["asset_manifest_hash"].as_str(), Some(m.asset_manifest_hash.as_str()));

    let (h2_sse_st, h2_sse_hdrs, h2_sse_prefix) =
        h2c_get(addr, "/api/events", &[], true).await;
    assert_eq!(h2_sse_st, 200);
    assert!(
        h2_header(&h2_sse_hdrs, "content-type")
            .unwrap_or("")
            .starts_with("text/event-stream")
    );
    assert!(String::from_utf8_lossy(&h2_sse_prefix).contains("event:"));

    println!(
        "[s3a-receipt] get_root cold_200={cold_200_ms:.3}ms ({}B) warm_304_p50={warm_304_p50_ms:.3}ms (0B) preloads(all_1p_fixture=9 default={} tasks={} settings={} alias={} sandbox={}) bundle_css(raw={}B gz={}B) h2c(root={h2_st} root_304={h2_304} asset={h2_a_st} api={h2_api_st} sse={h2_sse_st})",
        r1.bytes.len(),
        pre_default.len(),
        pre_tasks.len(),
        pre_settings.len(),
        pre_alias.len(),
        pre_sandbox.len(),
        a_raw.bytes.len(),
        a_gz.bytes.len(),
    );

    tokio::time::timeout(Duration::from_secs(4), srv.shutdown())
        .await
        .expect("clean graceful shutdown after h1.1 + h2c + SSE");
}

#[tokio::test]
async fn shell_auth_fence_and_disk_asset_hot_reload_invalidation() {
    init_assets();
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("auth.db");
    let _s = impromptu_store::open_store_path(&db).unwrap();

    // Seed a custom frontend_dir with mutable manifest + JS asset.
    let fe = tmp.path().join("ui");
    std::fs::create_dir_all(fe.join("dist")).unwrap();
    let write_fe_version = |fe: &Path, marker: &str| -> (String, Vec<u8>) {
        let theme_bytes = format!(":root {{ --s3a: '{marker}'; }}\n{}", "/* css */\n".repeat(80))
            .into_bytes();
        let boot_bytes =
            format!("export const boot = '{marker}';\n{}", "// boot-js-line\n".repeat(80))
                .into_bytes();
        std::fs::write(fe.join("dist/theme.css"), &theme_bytes).unwrap();
        std::fs::write(fe.join("dist/boot.js"), &boot_bytes).unwrap();
        let mk_entry = |b: &[u8], mime: &str| -> AssetManifestEntry {
            let sha256 = hex::encode(Sha256::digest(b));
            let sha16 = sha256[..16].to_string();
            AssetManifestEntry {
                sha256,
                sha16,
                bytes: b.len() as u64,
                gzip_bytes: b.len() as u64,
                mime: mime.to_string(),
            }
        };
        let mut assets = BTreeMap::new();
        assets.insert(
            "ui/theme.css".into(),
            mk_entry(&theme_bytes, "text/css; charset=utf-8"),
        );
        assets.insert(
            "ui/boot.js".into(),
            mk_entry(&boot_bytes, "text/javascript; charset=utf-8"),
        );
        let hash = compute_asset_manifest_hash(&assets);
        let manifest = AssetManifest {
            schema_version: 1,
            asset_manifest_hash: hash.clone(),
            ui_version: hash.clone(),
            theme_bootstrap: String::new(),
            assets,
        };
        std::fs::write(
            fe.join("dist/asset_manifest.json"),
            serde_json::to_string(&manifest).unwrap(),
        )
        .unwrap();
        (hash, boot_bytes)
    };

    let (hash_v1, boot_v1) = write_fe_version(&fe, "v1");
    let mut cfg = ServerConfig::new(&db).with_ui_assets_root(None);
    cfg.port = 0;
    cfg.auth_token = Some("secret-token-s3a".into());
    cfg.frontend_dir = Some(fe.clone());
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // Unauthenticated `GET /` returns 401 with `no-store` and zero ETag.
    let unauth = raw_http(addr, "GET", "/", &[], None).await;
    assert_eq!(unauth.status, 401);
    assert_eq!(find_header(&unauth.headers, "cache-control"), Some("no-store"));
    assert_eq!(find_header(&unauth.headers, "etag"), None);

    // Authenticated `GET /` via Bearer -> 200 + 304, distinct from Cookie session auth.
    let auth_br = [("Authorization", "Bearer secret-token-s3a")];
    wait_for_stable_schema_version(addr, &auth_br).await;
    let ok1 = raw_http(addr, "GET", "/", &auth_br, None).await;
    assert_eq!(ok1.status, 200);
    assert_eq!(
        find_header(&ok1.headers, "cache-control"),
        Some("private, max-age=0, must-revalidate")
    );
    assert_eq!(
        find_header(&ok1.headers, "vary"),
        Some("Accept-Encoding, Cookie, Authorization")
    );
    let et_br = find_header(&ok1.headers, "etag").unwrap().to_string();
    let ok1_304 = raw_http(
        addr,
        "GET",
        "/",
        &[auth_br[0], ("If-None-Match", &et_br)],
        None,
    )
    .await;
    assert_eq!(
        ok1_304.status,
        304,
        "et_br={et_br} et2={:?} diff_lines={:?}",
        find_header(&ok1_304.headers, "etag"),
        ok1.body()
            .lines()
            .zip(ok1_304.body().lines())
            .filter(|(a, b)| a != b)
            .take(8)
            .collect::<Vec<_>>(),
    );

    // Signed-in -> signed-out with prior `If-None-Match` stays gated at 401 `no-store`.
    let signed_out = raw_http(addr, "GET", "/", &[("If-None-Match", &et_br)], None).await;
    assert_eq!(signed_out.status, 401);
    assert_eq!(find_header(&signed_out.headers, "cache-control"), Some("no-store"));

    // Cookie credential never matches Bearer ETag.
    let ok_ck = raw_http(
        addr,
        "GET",
        "/",
        &[("Cookie", "imp_ui_auth=secret-token-s3a"), ("If-None-Match", &et_br)],
        None,
    )
    .await;
    assert_eq!(ok_ck.status, 200);
    assert_ne!(find_header(&ok_ck.headers, "etag"), Some(et_br.as_str()));

    // Settle past the 50ms racy-mtime guard so the shell fingerprint cache is populated before edit.
    tokio::time::sleep(Duration::from_millis(75)).await;
    assert_eq!(
        raw_http(addr, "GET", "/", &[auth_br[0], ("If-None-Match", &et_br)], None)
            .await
            .status,
        304
    );

    // Cached gzip on v1 asset matches v1 bytes; updating on-disk asset invalidates immediately.
    let v1_gz = raw_http(
        addr,
        "GET",
        &format!("/assets/{hash_v1}/ui/boot.js"),
        &[("Accept-Encoding", "gzip")],
        None,
    )
    .await;
    assert_eq!(v1_gz.status, 200);
    assert_eq!(gunzip(&v1_gz.bytes), boot_v1);

    let (hash_v2, boot_v2) = write_fe_version(&fe, "v2-updated");
    assert_ne!(hash_v1, hash_v2);
    let ok_v2 = raw_http(
        addr,
        "GET",
        "/",
        &[auth_br[0], ("If-None-Match", &et_br)],
        None,
    )
    .await;
    assert_eq!(ok_v2.status, 200, "on-disk asset edit must invalidate shell ETag");
    assert!(ok_v2.body().contains(&hash_v2));
    assert_eq!(
        raw_http(addr, "GET", &format!("/assets/{hash_v1}/ui/boot.js"), &[], None)
            .await
            .status,
        404
    );
    let v2_gz = raw_http(
        addr,
        "GET",
        &format!("/assets/{hash_v2}/ui/boot.js"),
        &[("Accept-Encoding", "gzip")],
        None,
    )
    .await;
    assert_eq!(v2_gz.status, 200);
    assert_eq!(gunzip(&v2_gz.bytes), boot_v2);

    srv.shutdown().await;
}

#[tokio::test]
async fn coarse_esm_chunks_serve_gzip_isolate_frames_and_rings_and_invalidate_on_edit() {
    init_assets();
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("esm.db");
    let _s = impromptu_store::open_store_path(&db).unwrap();

    // 1. Embedded UI + 1P plugin (with eager + lazy-shared module), 1P TLA fallback plugin,
    //    disabled 1P plugin, and granted Ring 2 sandboxed plugin.
    let builtins = tmp.path().join("plugins");
    let ext = tmp.path().join("ext");
    let wb_dir = builtins.join("workbench");
    std::fs::create_dir_all(wb_dir.join("ui/dist")).unwrap();
    std::fs::write(
        wb_dir.join("plugin.toml"),
        "name = \"workbench\"\nversion = \"0.1.0\"\n\n[[ui.pages]]\nid = \"settings\"\ntitle = \"Settings\"\ndescription = \"Settings\"\nicon = \"settings\"\naria_label = \"Settings\"\ndefault_priority = 100\nwidget = \"workbench.settings\"\n",
    )
    .unwrap();
    std::fs::write(
        wb_dir.join("ui/dist/shared.js"),
        "export const SHARED_TAG = 'wb-shared-v1';\nexport const HIDDEN_TAG = 'wb-hidden-v1';\n",
    )
    .unwrap();
    std::fs::write(
        wb_dir.join("ui/dist/index.js"),
        "import { signal } from '@imp/core/reactive.js';\nimport { defineButton } from '@imp/components/button.js';\nimport { SHARED_TAG } from './shared.js';\nexport { SHARED_TAG, signal, defineButton };\nexport const openLazy = () => import('./lazy_panel.js');\n",
    )
    .unwrap();
    std::fs::write(
        wb_dir.join("ui/dist/boot.js"),
        "import { SHARED_TAG } from './index.js';\nglobalThis.__wb = SHARED_TAG;\n",
    )
    .unwrap();
    std::fs::write(
        wb_dir.join("ui/dist/lazy_panel.js"),
        "import { HIDDEN_TAG } from './shared.js';\nexport const LAZY_ONLY_MARKER = 'lazy-' + HIDDEN_TAG;\n",
    )
    .unwrap();

    let tla_dir = builtins.join("tla_plug");
    std::fs::create_dir_all(tla_dir.join("ui/dist")).unwrap();
    std::fs::write(
        tla_dir.join("plugin.toml"),
        "name = \"tla_plug\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let tla_index = "import { v } from './dep.js';\nexport const out = v;\n";
    std::fs::write(tla_dir.join("ui/dist/index.js"), tla_index).unwrap();
    std::fs::write(
        tla_dir.join("ui/dist/dep.js"),
        "export const v = await Promise.resolve(7);\n",
    )
    .unwrap();

    let off_dir = write_plugin(&builtins, "off_plug", "", false, "");
    let r2_dir = write_plugin(
        &ext,
        "r2_plug",
        "[capabilities]\nallow = [\"widgets\"]\n\n[[ui.pages]]\nid = \"r2\"\ntitle = \"R2\"\ndescription = \"R2\"\nicon = \"box\"\naria_label = \"R2\"\nmode = \"frame\"\nframe_entry = \"ui/dist/index.js\"\ndefault_priority = 200",
        false,
        "",
    );

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[plugins.off_plug]\nenabled = false\n\n[plugins.r2_plug]\ngrant_manifest = true\n",
    )
    .unwrap();

    let mut cfg = ServerConfig::new(&db)
        .with_ui_assets_root(None)
        .with_builtin_plugin_roots([wb_dir.clone(), tla_dir.clone(), off_dir.clone()]);
    cfg.port = 0;
    cfg.allow_unauthenticated = true;
    cfg.config_path = Some(cfg_path);
    cfg.plugin_roots = vec![
        wb_dir.clone(),
        tla_dir.clone(),
        off_dir.clone(),
        r2_dir.clone(),
    ];
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let m = embedded_asset_manifest();
    let mhash = &m.asset_manifest_hash;
    let root = raw_http(addr, "GET", "/", &[], None).await;
    assert_eq!(root.status, 200);
    let root_etag = find_header(&root.headers, "etag").expect("etag").to_string();
    let root_html = root.body();
    let preloads = extract_modulepreloads(root_html);
    assert!(
        preloads.len() <= 6,
        "expected <= 6 active-route preloads, got {}: {preloads:?}",
        preloads.len()
    );
    assert!(!preloads.iter().any(|u| {
        u.contains("shared.js")
            || u.contains("lazy_panel.js")
            || u.contains("canvas_annotator")
            || u.contains("diff_view")
            || u.contains("webmcp_server")
            || u.contains("chunk-components-extra")
            || u.contains("off_plug")
            || u.contains("r2_plug")
    }));
    let ui_chunk_urls: Vec<&String> = preloads
        .iter()
        .filter(|u| u.starts_with(&format!("/assets/{mhash}/ui/")) && u.contains("/chunk-"))
        .collect();
    assert_eq!(ui_chunk_urls.len(), 3, "preloads={preloads:?}");
    assert!(ui_chunk_urls.iter().any(|u| u.contains("/chunk-theme-")));
    assert!(ui_chunk_urls.iter().any(|u| u.contains("/chunk-core-")));
    assert!(ui_chunk_urls.iter().any(|u| u.contains("/chunk-components-shell-")));
    for alias in ["@imp/theme", "@imp/core", "@imp/components-shell", "@imp/components-extra"] {
        assert!(root_html.contains(&format!("\"{alias}\"")), "importmap missing {alias}");
    }
    assert!(
        !root_html.contains("data-imp-ui-extra-bundle"),
        "cold / must defer ui/components-extra.css"
    );

    // UI chunks are immutable, pre-gzipped, <= 2 MiB, and withheld from cross-origin frames
    // (same-origin CORP, zero Access-Control-Allow-Origin on GET and OPTIONS).
    for url in &ui_chunk_urls {
        let gz = raw_http(
            addr,
            "GET",
            url,
            &[("Accept-Encoding", "gzip"), ("Origin", "null")],
            None,
        )
        .await;
        assert_eq!(gz.status, 200, "{url}");
        assert_eq!(find_header(&gz.headers, "content-encoding"), Some("gzip"));
        assert_eq!(
            find_header(&gz.headers, "cache-control"),
            Some("public, max-age=31536000, immutable")
        );
        assert_eq!(
            find_header(&gz.headers, "cross-origin-resource-policy"),
            Some("same-origin")
        );
        assert_eq!(find_header(&gz.headers, "access-control-allow-origin"), None);
        let raw = raw_http(addr, "GET", url, &[], None).await;
        assert_eq!(raw.status, 200);
        assert_eq!(find_header(&raw.headers, "content-encoding"), None);
        assert_eq!(gunzip(&gz.bytes), raw.bytes);
        assert!(raw.bytes.len() <= 2 * 1024 * 1024);
        // Every packed UI chunk advertises a deterministic, frame-isolated Source Map v3.
        let sm_hdr = find_header(&gz.headers, "sourcemap")
            .unwrap_or_else(|| panic!("missing SourceMap header on {url}"));
        let base_name = url.rsplit('/').next().unwrap();
        assert_eq!(sm_hdr, format!("{base_name}.map"));
        let sm_resp =
            raw_http(addr, "GET", &format!("{url}.map"), &[("Origin", "null")], None).await;
        assert_eq!(sm_resp.status, 200, "{url}.map");
        assert_eq!(
            find_header(&sm_resp.headers, "cross-origin-resource-policy"),
            Some("same-origin")
        );
        assert_eq!(find_header(&sm_resp.headers, "access-control-allow-origin"), None);
        let sm_json: serde_json::Value = serde_json::from_str(sm_resp.body()).unwrap();
        assert_eq!(sm_json["version"], 3);
        assert_eq!(sm_json["file"], base_name);
        assert!(!sm_json["sources"].as_array().unwrap().is_empty());
        let opt = raw_http(addr, "OPTIONS", url, &[("Origin", "null")], None).await;
        assert_eq!(opt.status, 204);
        assert_eq!(find_header(&opt.headers, "access-control-allow-origin"), None);
        assert_eq!(
            find_header(&opt.headers, "cross-origin-resource-policy"),
            Some("same-origin")
        );
        // Frame minting must reject synthetic UI chunks as srcUrl.
        let mint = raw_http(
            addr,
            "POST",
            "/api/frame",
            &[("Content-Type", "application/json")],
            Some(&format!(r#"{{"srcUrl":"{url}"}}"#)),
        )
        .await;
        assert!(mint.status >= 400, "frame accepted chunk {url}: {}", mint.status);
    }

    // Direct unbundled UI module URL stays 200 with public CORS for safe frame modules.
    let direct_reactive = raw_http(
        addr,
        "GET",
        &format!("/assets/{mhash}/ui/core/reactive.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(direct_reactive.status, 200);
    assert_eq!(
        find_header(&direct_reactive.headers, "access-control-allow-origin"),
        Some("*")
    );

    // `/shell.html` contains matching importmap chunk URLs, zero plugin inventory, and hashed CSP.
    let sh = raw_http(addr, "GET", "/shell.html", &[], None).await;
    assert_eq!(sh.status, 200);
    assert!(!sh.body().contains("/plugin-assets/"));
    for url in &ui_chunk_urls {
        assert!(sh.body().contains(url.as_str()), "shell.html missing {url}");
    }

    // `/api/mvp/plugins`: 1P packed, lazy excluded from eager boot, TLA fallback standalone,
    // disabled omitted, Ring 2 keeps raw sha16 and unbundled JS.
    let mvp_resp = raw_http(addr, "GET", "/api/mvp/plugins", &[], None).await;
    assert_eq!(mvp_resp.status, 200);
    let mvp: serde_json::Value = serde_json::from_str(mvp_resp.body()).unwrap();
    let ui_assets: Vec<&str> = mvp["ui_assets"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    for url in &ui_chunk_urls {
        assert!(ui_assets.contains(&url.as_str()));
    }
    assert!(!ui_assets.contains(&format!("/assets/{mhash}/ui/core/reactive.js").as_str()));
    assert!(ui_assets.contains(&format!("/assets/{mhash}/ui/core/host/sse_worker.js").as_str()));
    assert!(ui_assets.contains(&format!("/assets/{mhash}/ui/core/sw.js").as_str()));

    let enabled = mvp["enabled"].as_array().unwrap();
    let find_p = |n: &str| enabled.iter().find(|e| e["name"] == n);
    assert!(find_p("off_plug").is_none());
    let off_raw_sha = impromptu_ui::asset_pack::compute_plugin_assets_hash(&off_dir).unwrap();
    assert_eq!(
        raw_http(
            addr,
            "GET",
            &format!("/plugin-assets/off_plug/{off_raw_sha}/ui/dist/index.js"),
            &[],
            None
        )
        .await
        .status,
        404
    );

    let wb = find_p("workbench").expect("workbench");
    let wb_sha1 = wb["sha16"].as_str().unwrap().to_string();
    let wb_raw_sha1 = impromptu_ui::asset_pack::compute_plugin_assets_hash(&wb_dir).unwrap();
    assert_ne!(wb_sha1, wb_raw_sha1);
    let wb_assets: Vec<&str> = wb["assetUrls"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(wb_assets.iter().any(|u| u.ends_with("/ui/dist/boot.js")));
    assert!(wb_assets.iter().any(|u| u.ends_with("/ui/dist/index.js")));
    // Canonical per-plugin `entry.bundle.js` alias + v3 source map resolve deterministically,
    // and UI CSS bundles (`bundle.css` + `components-extra.css`) emit `SourceMap` headers.
    let wb_entry = raw_http(
        addr,
        "GET",
        &format!("/plugin-assets/workbench/{wb_sha1}/ui/dist/entry.bundle.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(wb_entry.status, 200);
    assert_eq!(find_header(&wb_entry.headers, "sourcemap"), Some("entry.bundle.js.map"));
    let wb_entry_map = raw_http(
        addr,
        "GET",
        &format!("/plugin-assets/workbench/{wb_sha1}/ui/dist/entry.bundle.js.map"),
        &[],
        None,
    )
    .await;
    assert_eq!(wb_entry_map.status, 200);
    let wb_entry_map_json: serde_json::Value = serde_json::from_str(wb_entry_map.body()).unwrap();
    assert_eq!(wb_entry_map_json["version"], 3);
    assert_eq!(wb_entry_map_json["file"], "boot.js");
    assert!(!wb_entry_map_json["sources"].as_array().unwrap().is_empty());
    for css_name in ["bundle.css", "components-extra.css"] {
        let css_resp =
            raw_http(addr, "GET", &format!("/assets/{mhash}/ui/{css_name}"), &[], None).await;
        assert_eq!(css_resp.status, 200, "{css_name}");
        assert_eq!(
            find_header(&css_resp.headers, "sourcemap"),
            Some(format!("{css_name}.map").as_str())
        );
        let css_map =
            raw_http(addr, "GET", &format!("/assets/{mhash}/ui/{css_name}.map"), &[], None).await;
        assert_eq!(css_map.status, 200, "{css_name}.map");
        let css_map_json: serde_json::Value = serde_json::from_str(css_map.body()).unwrap();
        assert_eq!(css_map_json["version"], 3);
        assert_eq!(css_map_json["file"], css_name);
    }
    assert!(wb_assets.iter().any(|u| u.ends_with("/ui/dist/lazy_panel.js")));
    assert!(!wb_assets.iter().any(|u| u.ends_with("/ui/dist/shared.js")));

    let wb_boot = raw_http(
        addr,
        "GET",
        &format!("/plugin-assets/workbench/{wb_sha1}/ui/dist/boot.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(wb_boot.status, 200);
    assert!(wb_boot.body().contains("wb-shared-v1"));
    assert!(!wb_boot.body().contains("LAZY_ONLY_MARKER"));
    let wb_lazy = raw_http(
        addr,
        "GET",
        &format!("/plugin-assets/workbench/{wb_sha1}/ui/dist/lazy_panel.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(wb_lazy.status, 200);
    assert!(wb_lazy.body().contains("from'./boot.js'"));
    // Direct sibling and raw-sha16 URLs stay 200 verbatim.
    let wb_shared = raw_http(
        addr,
        "GET",
        &format!("/plugin-assets/workbench/{wb_sha1}/ui/dist/shared.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(wb_shared.status, 200);
    assert!(wb_shared.body().contains("export const SHARED_TAG = 'wb-shared-v1';"));
    let wb_raw_boot = raw_http(
        addr,
        "GET",
        &format!("/plugin-assets/workbench/{wb_raw_sha1}/ui/dist/boot.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(wb_raw_boot.status, 200);
    assert!(wb_raw_boot.body().contains("import { SHARED_TAG } from './index.js';"));

    // Unsupported TLA plugin falls back cleanly to raw unbundled serving.
    let tla = find_p("tla_plug").expect("tla_plug");
    let tla_raw_sha = impromptu_ui::asset_pack::compute_plugin_assets_hash(&tla_dir).unwrap();
    assert_eq!(tla["sha16"].as_str(), Some(tla_raw_sha.as_str()));
    let tla_res = raw_http(
        addr,
        "GET",
        &format!("/plugin-assets/tla_plug/{tla_raw_sha}/ui/dist/index.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(tla_res.status, 200);
    assert_eq!(tla_res.body(), tla_index);

    // Ring 2 plugin stays isolated on raw sha16 with zero entryUrl/bootUrl/assetUrls.
    let r2 = find_p("r2_plug").expect("r2_plug");
    let r2_raw_sha = impromptu_ui::asset_pack::compute_plugin_assets_hash(&r2_dir).unwrap();
    assert_eq!(r2["sha16"].as_str(), Some(r2_raw_sha.as_str()));
    assert!(r2.get("entryUrl").is_none() && r2.get("bootUrl").is_none());
    assert_eq!(r2["assetUrls"], serde_json::json!([]));

    // 2. Editing a plugin file past the racy-mtime window rotates packed_sha16 and ETag, 404s old.
    tokio::time::sleep(Duration::from_millis(75)).await;
    std::fs::write(
        wb_dir.join("ui/dist/shared.js"),
        "export const SHARED_TAG = 'wb-shared-v2-edited';\nexport const HIDDEN_TAG = 'wb-hidden-v2';\n",
    )
    .unwrap();
    let root2 = raw_http(addr, "GET", "/", &[("If-None-Match", &root_etag)], None).await;
    assert_eq!(root2.status, 200, "plugin edit must invalidate GET / ETag");
    let mvp2: serde_json::Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/mvp/plugins", &[], None).await.body())
            .unwrap();
    let wb_sha2 = mvp2["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "workbench")
        .unwrap()["sha16"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(wb_sha2, wb_sha1);
    assert_eq!(
        raw_http(
            addr,
            "GET",
            &format!("/plugin-assets/workbench/{wb_sha1}/ui/dist/boot.js"),
            &[],
            None
        )
        .await
        .status,
        404
    );
    let wb_boot2 = raw_http(
        addr,
        "GET",
        &format!("/plugin-assets/workbench/{wb_sha2}/ui/dist/boot.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(wb_boot2.status, 200);
    assert!(wb_boot2.body().contains("wb-shared-v2-edited"));
    srv.shutdown().await;

    // 3. Editing a UI module under `frontend_dir` rotates chunk hash, importmap, and /shell.html CSP.
    let fe = tmp.path().join("fe_ui");
    std::fs::create_dir_all(fe.join("dist")).unwrap();
    std::fs::create_dir_all(fe.join("core/dist")).unwrap();
    let write_ui = |tag: &str| -> String {
        let theme = b":root{}\n".to_vec();
        let boot = b"import '@imp/core/b.js';\n".to_vec();
        let a = format!("export const A_TAG = '{tag}';\n").into_bytes();
        let b = b"import { A_TAG } from './a.js';\nexport const B_TAG = A_TAG + '!';\n".to_vec();
        std::fs::write(fe.join("dist/theme.css"), &theme).unwrap();
        std::fs::write(fe.join("dist/boot.js"), &boot).unwrap();
        std::fs::write(fe.join("core/dist/a.js"), &a).unwrap();
        std::fs::write(fe.join("core/dist/b.js"), &b).unwrap();
        let mk = |bytes: &[u8], mime: &str| {
            let sha256 = hex::encode(Sha256::digest(bytes));
            AssetManifestEntry {
                sha16: sha256[..16].to_string(),
                sha256,
                bytes: bytes.len() as u64,
                gzip_bytes: bytes.len() as u64,
                mime: mime.to_string(),
            }
        };
        let mut assets = BTreeMap::new();
        assets.insert("ui/theme.css".into(), mk(&theme, "text/css; charset=utf-8"));
        assets.insert("ui/boot.js".into(), mk(&boot, "text/javascript; charset=utf-8"));
        assets.insert("ui/core/a.js".into(), mk(&a, "text/javascript; charset=utf-8"));
        assets.insert("ui/core/b.js".into(), mk(&b, "text/javascript; charset=utf-8"));
        let hash = compute_asset_manifest_hash(&assets);
        let mf = AssetManifest {
            schema_version: 1,
            asset_manifest_hash: hash.clone(),
            ui_version: hash.clone(),
            theme_bootstrap: String::new(),
            assets,
        };
        std::fs::write(
            fe.join("dist/asset_manifest.json"),
            serde_json::to_string(&mf).unwrap(),
        )
        .unwrap();
        hash
    };
    let h1 = write_ui("ui-v1");
    let db2 = tmp.path().join("esm_fe.db");
    let _s2 = impromptu_store::open_store_path(&db2).unwrap();
    let mut cfg2 = ServerConfig::new(&db2).with_ui_assets_root(None);
    cfg2.port = 0;
    cfg2.allow_unauthenticated = true;
    cfg2.frontend_dir = Some(fe.clone());
    let srv2 = start_server(cfg2).await.unwrap();
    let a2 = srv2.addr();

    let s1 = raw_http(a2, "GET", "/", &[], None).await;
    let c1 = extract_modulepreloads(s1.body())
        .into_iter()
        .find(|u| u.contains("/chunk-core-"))
        .expect("v1 core chunk preload");
    assert!(c1.starts_with(&format!("/assets/{h1}/")));
    assert!(raw_http(a2, "GET", &c1, &[], None).await.body().contains("ui-v1"));
    let sh1 = raw_http(a2, "GET", "/shell.html", &[], None).await;
    let csp1 = find_header(&sh1.headers, "content-security-policy")
        .unwrap()
        .to_string();

    tokio::time::sleep(Duration::from_millis(75)).await;
    let h2 = write_ui("ui-v2-next");
    let s2 = raw_http(a2, "GET", "/", &[], None).await;
    let c2 = extract_modulepreloads(s2.body())
        .into_iter()
        .find(|u| u.contains("/chunk-core-"))
        .expect("v2 core chunk preload");
    assert!(c2.starts_with(&format!("/assets/{h2}/")));
    assert_ne!(c1.rsplit('/').next(), c2.rsplit('/').next(), "chunk sha16 must rotate");
    assert_eq!(raw_http(a2, "GET", &c1, &[], None).await.status, 404);
    assert!(raw_http(a2, "GET", &c2, &[], None).await.body().contains("ui-v2-next"));
    let sh2 = raw_http(a2, "GET", "/shell.html", &[], None).await;
    assert_ne!(
        find_header(&sh2.headers, "content-security-policy"),
        Some(csp1.as_str())
    );
    assert!(sh2.body().contains(&c2));
    // In-place tamper of a chunk member without manifest rotation must 404 the cached chunk.
    std::fs::write(fe.join("core/dist/a.js"), b"export const A_TAG = 'tampered';\n").unwrap();
    assert_eq!(raw_http(a2, "GET", &c2, &[], None).await.status, 404);
    srv2.shutdown().await;
}

fn write_stateful_oop_rpc_plugin(root: &Path, name: &str, state_file: &Path) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("plugin.sh");
    // Minimal `core::rpc` v1 responder: returns single-line JSON from `state_file` both for
    // typed plugin RPCs (`diff/list`, `views/class_list`) and per-caller `tools/call` envelopes.
    std::fs::write(
        &script,
        format!(
            r#"#!/usr/bin/env sh
set -eu
STATE={state:?}
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"{name}","version":"0.1.0"}}}}\n' "$id"
      ;;
    *'"method":"plugin/shutdown"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
      exit 0
      ;;
    *'"method":"config/reload"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      payload=$(tr -d '\n' < "$STATE" | sed 's/\\/\\\\/g; s/"/\\"/g')
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"text":"%s"}}}}\n' "$id" "$payload"
      ;;
    *)
      payload=$(tr -d '\n' < "$STATE")
      printf '{{"jsonrpc":"2.0","id":%s,"result":%s}}\n' "$id" "$payload"
      ;;
  esac
done
"#,
            state = state_file.to_string_lossy(),
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        dir.join("plugin.toml"),
        format!(
            "name = \"{name}\"\nversion = \"0.1.0\"\nrpc_version = 1\nhandshake = true\ncmd = [\"/bin/sh\", {:?}]\n\n[capabilities]\nallow = [\"tools\"]\n",
            script.to_string_lossy(),
        ),
    )
    .unwrap();
    dir
}

fn assert_private_api_cache_headers(headers: &str, path: &str) -> String {
    assert_eq!(
        find_header(headers, "cache-control"),
        Some("private, no-cache"),
        "{path}: expected private, no-cache, got {headers}"
    );
    let vary = find_header(headers, "vary").unwrap_or("").to_ascii_lowercase();
    for tok in ["accept-encoding", "cookie", "authorization"] {
        assert!(vary.contains(tok), "{path}: Vary missing '{tok}': {vary}");
    }
    let etag = find_header(headers, "etag")
        .unwrap_or_else(|| panic!("{path}: missing ETag header:\n{headers}"))
        .to_string();
    assert!(etag.starts_with("W/\""), "{path}: expected weak ETag, got {etag}");
    etag
}

/// Goal-1454 M0.3 (AC1 + AC2 + AC4 + Edge Cases #1, #3, #4):
/// - Unrelated background Store writes advancing `head_seq` keep ETags stable (`304 Not Modified`)
///   across `/api/{channels,feed,waiting,inbox,flywheel/health,agents,attachments/recent}`,
///   `/api/views/classes`, `/api/diff/changes`, and `GET /`.
/// - `/api/waiting` omits volatile `as_of_seq`; `/api/flywheel/health` (slim and `?detail=full`)
///   omits volatile `now_ms`, emits `X-Imp-Server-Now-Ms` on both `200` and `304`, and preserves
///   `304` even after its `ENRICHED_SWR_TTL` refresh fires.
/// - Domain mutations on every route immediately produce `200 OK` with a rotated ETag + fresh body.
/// - Distinct viewers/principals (and distinct `store_id`/`store_uid` mounts) NEVER receive each
///   other's ETag or `304`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m0_3_etags_survive_head_seq_churn_rotate_on_writes_and_fence_viewers_and_stores() {
    init_assets();
    let tmp = tempfile::tempdir().unwrap();
    let stores_dir = tmp.path().join("stores");
    std::fs::create_dir_all(&stores_dir).unwrap();
    let db1 = stores_dir.join("primary.db");
    let db2 = stores_dir.join("secondary.db");
    let auth_dir = tmp.path().join("auth");
    let plug_root = tmp.path().join("plugins");

    let diff_state = tmp.path().join("diff_state.json");
    std::fs::write(
        &diff_state,
        r#"{"ok":true,"changes":[{"change_id":"patch:c1","title":"initial"}],"providers":[]}"#,
    )
    .unwrap();
    let views_state = tmp.path().join("views_state.json");
    std::fs::write(
        &views_state,
        r#"{"classes":[{"node_version":1,"owner":"human:owner","updated_at_ms":0,"class":{"id":"vc_notes_card","slug":"notes_card","origin":"user","class_version":1,"title":"Card","lifecycle":"active"}}],"truncated":false}"#,
    )
    .unwrap();
    let diff_dir = write_stateful_oop_rpc_plugin(&plug_root, "diff", &diff_state);
    let views_dir = write_stateful_oop_rpc_plugin(&plug_root, "views", &views_state);
    let sandbox_dir = write_plugin(
        &plug_root,
        "sandbox_ext",
        "[capabilities]\nallow = [\"widgets\"]\n\n[[ui.pages]]\nid = \"sandbox\"\ntitle = \"Sandbox\"\ndescription = \"Sandbox\"\nicon = \"box\"\naria_label = \"Sandbox\"\nmode = \"frame\"\nframe_entry = \"ui/dist/index.js\"\ndefault_priority = 60",
        false,
        "",
    );
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[ui]\ntheme = \"terminal-one-dark\"\n\n[plugins.diff]\nenabled = true\nallow = [\"tools\"]\n\n[plugins.views]\nenabled = true\nallow = [\"tools\"]\n\n[plugins.sandbox_ext]\nenabled = true\nallow = [\"widgets\"]\n",
    )
    .unwrap();

    let tok = "m0-3-owner-secret";
    let mut cfg = ServerConfig::new(&db1)
        .with_ui_assets_root(None)
        .with_store("secondary", &db2)
        .with_builtin_plugin_roots([diff_dir, views_dir]);
    cfg.port = 0;
    cfg.auth_token = Some(tok.into());
    cfg.device_auth = true;
    cfg.auth_dir = Some(auth_dir.clone());
    cfg.config_path = Some(cfg_path);
    cfg.plugin_roots = vec![sandbox_dir];
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();
    let auth_val = format!("Bearer {tok}");
    let auth_hdr = [("Authorization", auth_val.as_str())];
    wait_for_stable_schema_version(addr, &auth_hdr).await;

    // Pair a second distinct viewer device bearer token to prove zero cross-principal 304 leaks.
    let hello: serde_json::Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/hello", &[], None).await.body(),
    )
    .unwrap();
    let inst = hello["instance_id"].as_str().unwrap();
    let das = impromptu_ui::device_auth::DeviceAuthStore::open(&auth_dir).unwrap();
    let ps = das
        .start_pairing(impromptu_ui::device_auth::PairStartInput {
            principal: "human:owner".into(),
            scope: impromptu_ui::device_auth::DeviceScope::ReadOnly,
            label: Some("viewer-b".into()),
            ttl_secs: impromptu_ui::device_auth::DEFAULT_PAIR_TTL_SECS,
            base_url: None,
            instance_id: inst.to_string(),
        })
        .unwrap();
    let orig = format!("http://127.0.0.1:{}", addr.port());
    let claim_body = serde_json::json!({
        "code": ps.code,
        "platform": "android",
    })
    .to_string();
    let claim = raw_http(
        addr,
        "POST",
        "/api/auth/pair/exchange",
        &[("Origin", orig.as_str()), ("Content-Type", "application/json")],
        Some(claim_body.as_str()),
    )
    .await;
    assert_eq!(claim.status, 200, "pair exchange: {}", claim.body());
    let claim_v: serde_json::Value = serde_json::from_str(claim.body()).unwrap();
    let dev_bearer = format!("Bearer {}", claim_v["access_token"].as_str().unwrap());

    let api_routes = [
        "/api/channels",
        "/api/feed",
        "/api/waiting",
        "/api/inbox",
        "/api/flywheel/health",
        "/api/flywheel/health?detail=full",
        "/api/models/catalog",
        "/api/agents",
        "/api/attachments/recent",
        "/api/views/classes",
        "/api/diff/changes",
    ];

    // 1. Cold 200 + ETag capture + contract checks on stripped volatile fields.
    let mut initial_etags: BTreeMap<&str, String> = BTreeMap::new();
    for path in api_routes {
        let r = raw_http(addr, "GET", path, &auth_hdr, None).await;
        assert_eq!(r.status, 200, "cold GET {path}: {}", r.body());
        let etag = assert_private_api_cache_headers(&r.headers, path);
        let body: serde_json::Value = serde_json::from_str(r.body()).unwrap();
        if path == "/api/waiting" {
            assert!(
                body.get("as_of_seq").is_none(),
                "/api/waiting must not serialize volatile as_of_seq: {body}"
            );
        }
        if path.starts_with("/api/flywheel/health") {
            assert!(
                body.get("now_ms").is_none(),
                "{path} must not serialize volatile now_ms in JSON body: {body}"
            );
            let hdr_now: i64 = find_header(&r.headers, "x-imp-server-now-ms")
                .unwrap_or_else(|| panic!("{path} missing X-Imp-Server-Now-Ms"))
                .parse()
                .expect("integer epoch ms");
            assert!(hdr_now > 1_700_000_000_000, "unexpected X-Imp-Server-Now-Ms: {hdr_now}");
        }
        // Immediate conditional GET -> 304 Not Modified with empty body.
        let r304 = raw_http(
            addr,
            "GET",
            path,
            &[auth_hdr[0], ("If-None-Match", etag.as_str())],
            None,
        )
        .await;
        assert_eq!(r304.status, 304, "immediate 304 {path}: {}", r304.body());
        assert!(r304.bytes.is_empty(), "{path}: 304 must carry 0 body bytes");
        assert_eq!(find_header(&r304.headers, "etag"), Some(etag.as_str()));
        if path.starts_with("/api/flywheel/health") {
            let h304_now: i64 = find_header(&r304.headers, "x-imp-server-now-ms")
                .expect("304 X-Imp-Server-Now-Ms")
                .parse()
                .unwrap();
            assert!(h304_now > 1_700_000_000_000);
        }
        initial_etags.insert(path, etag);
    }

    // Also capture shell `GET /` ETag.
    let shell0 = raw_http(addr, "GET", "/", &auth_hdr, None).await;
    assert_eq!(shell0.status, 200);
    let shell_et0 = find_header(&shell0.headers, "etag").unwrap().to_string();

    // 2. Commit 20 unrelated background Store writes advancing `head_seq` (heartbeats, traces,
    //    dispatch telemetry nodes) and assert EVERY route + `GET /` still returns 304!
    let store1 = impromptu_store::open_store_path(&db1).unwrap();
    let seq_before = store1.head_seq().unwrap();
    let writer = impromptu_store::human_caller();
    for i in 0..20 {
        store1
            .commit_as(
                &writer,
                &[],
                &[impromptu_store::CommitOp::PutNode {
                    id: Some(format!("bg-heartbeat-{i}")),
                    tags: vec!["agent_heartbeat".into(), "trace_span".into(), "dispatch_meta".into()],
                    owner: writer.principal.clone(),
                    body: serde_json::json!({ "tick": i, "rss_kb": 4096 + i }),
                }],
            )
            .unwrap();
    }
    let seq_after = store1.head_seq().unwrap();
    assert!(seq_after >= seq_before + 20, "expected head_seq advance >= 20 ({seq_before} -> {seq_after})");

    for path in api_routes {
        let et = &initial_etags[path];
        let r = raw_http(
            addr,
            "GET",
            path,
            &[auth_hdr[0], ("If-None-Match", et.as_str())],
            None,
        )
        .await;
        assert_eq!(
            r.status, 304,
            "{path} busted ETag after unrelated head_seq {seq_before}->{seq_after}: new_etag={:?} body={}",
            find_header(&r.headers, "etag"),
            r.body()
        );
        assert!(r.bytes.is_empty());
    }
    let shell_after_churn = raw_http(
        addr,
        "GET",
        "/",
        &[auth_hdr[0], ("If-None-Match", shell_et0.as_str())],
        None,
    )
    .await;
    assert_eq!(shell_after_churn.status, 304, "GET / must survive unrelated WAL churn");

    // Sleep past `/api/flywheel/health`'s 2 s ENRICHED_SWR_TTL (and `GET /`'s 2 s registry probe
    // window) and verify wall-clock advancement STILL yields 304 + monotone X-Imp-Server-Now-Ms.
    let h_t0: i64 = find_header(
        &raw_http(
            addr,
            "GET",
            "/api/flywheel/health",
            &[auth_hdr[0], ("If-None-Match", initial_etags["/api/flywheel/health"].as_str())],
            None,
        )
        .await
        .headers,
        "x-imp-server-now-ms",
    )
    .unwrap()
    .parse()
    .unwrap();
    tokio::time::sleep(Duration::from_millis(2150)).await;
    let mut h_t1_by_path = std::collections::HashMap::new();
    for hp in ["/api/flywheel/health", "/api/flywheel/health?detail=full"] {
        // First post-TTL request serves SWR slot and triggers background refresh.
        let r = raw_http(
            addr,
            "GET",
            hp,
            &[auth_hdr[0], ("If-None-Match", initial_etags[hp].as_str())],
            None,
        )
        .await;
        assert_eq!(r.status, 304, "{hp} must stay 304 across SWR wall-clock refresh");
        let h_t1: i64 = find_header(&r.headers, "x-imp-server-now-ms").unwrap().parse().unwrap();
        assert!(h_t1 > h_t0, "{hp}: X-Imp-Server-Now-Ms must advance ({h_t0} -> {h_t1})");
        h_t1_by_path.insert(hp, h_t1);
    }
    // Let the spawned SWR background recomputation land, then verify the freshly stripped
    // payload still matches the original weak ETag (`304`) with an advancing timestamp header.
    tokio::time::sleep(Duration::from_millis(350)).await;
    for hp in ["/api/flywheel/health", "/api/flywheel/health?detail=full"] {
        let r = raw_http(
            addr,
            "GET",
            hp,
            &[auth_hdr[0], ("If-None-Match", initial_etags[hp].as_str())],
            None,
        )
        .await;
        assert_eq!(r.status, 304, "{hp} must stay 304 after SWR background refresh lands");
        let h_t2: i64 = find_header(&r.headers, "x-imp-server-now-ms").unwrap().parse().unwrap();
        assert!(
            h_t2 > h_t1_by_path[hp],
            "{hp}: X-Imp-Server-Now-Ms must advance post-refresh ({} -> {h_t2})",
            h_t1_by_path[hp]
        );
    }
    assert_eq!(
        raw_http(
            addr,
            "GET",
            "/",
            &[auth_hdr[0], ("If-None-Match", shell_et0.as_str())],
            None,
        )
        .await
        .status,
        304,
        "GET / must remain 304 after 2 s shell_registry_rev probe when registries are unchanged"
    );

    // 3. Viewer-scope & store-scope fencing across ALL routes:
    //    (a) Distinct authenticated device viewer, (b) distinct `X-Impromptu-Principal`, and
    //    (c) distinct mounted store (`secondary`) must NEVER return 304 for primary owner's ETag.
    for path in api_routes {
        let owner_et = &initial_etags[path];
        // (a) Second device bearer principal -> 200 + distinct ETag, then 304 with its own ETag.
        let rb = raw_http(
            addr,
            "GET",
            path,
            &[
                ("Authorization", dev_bearer.as_str()),
                ("If-None-Match", owner_et.as_str()),
            ],
            None,
        )
        .await;
        assert_eq!(rb.status, 200, "{path}: cross-device viewer must never get 304");
        let dev_et = find_header(&rb.headers, "etag").unwrap().to_string();
        assert_ne!(&dev_et, owner_et, "{path}: cross-device ETag collision");
        let rb304 = raw_http(
            addr,
            "GET",
            path,
            &[
                ("Authorization", dev_bearer.as_str()),
                ("If-None-Match", dev_et.as_str()),
            ],
            None,
        )
        .await;
        assert_eq!(rb304.status, 304, "{path}: viewer-b must get 304 on its own ETag");

        // (b) Explicit caller principal `human:bob` vs default principal -> 200 + distinct ETag.
        let rp = raw_http(
            addr,
            "GET",
            path,
            &[
                auth_hdr[0],
                ("X-Impromptu-Principal", "human:bob"),
                ("If-None-Match", owner_et.as_str()),
            ],
            None,
        )
        .await;
        assert_eq!(rp.status, 200, "{path}: cross-principal must never get 304");
        let bob_et = find_header(&rp.headers, "etag").unwrap().to_string();
        assert_ne!(&bob_et, owner_et, "{path}: cross-principal ETag collision");

        // (c) Secondary mounted store (distinct store_id + store_uid, identical empty state) ->
        //     200 + distinct ETag (diff only mounts on default store, skip secondary for diff).
        if path != "/api/diff/changes" {
            let sep = if path.contains('?') { '&' } else { '?' };
            let spath = format!("{path}{sep}store_id=secondary");
            let rs = raw_http(
                addr,
                "GET",
                &spath,
                &[auth_hdr[0], ("If-None-Match", owner_et.as_str())],
                None,
            )
            .await;
            assert_eq!(rs.status, 200, "{spath}: cross-store must never get 304 ({})", rs.body());
            let sec_et = find_header(&rs.headers, "etag").unwrap().to_string();
            assert_ne!(&sec_et, owner_et, "{spath}: cross-store ETag collision");
        }
    }

    // 4. Real domain mutations MUST immediately invalidate the target route (`200 OK` + new ETag),
    //    then settle back to `304 Not Modified` on the new ETag.
    let post_hdr = [
        auth_hdr[0],
        ("Origin", orig.as_str()),
        ("Content-Type", "application/json"),
    ];
    let assert_rotated = |path: &'static str, old_et: String| async move {
        let r = raw_http(
            addr,
            "GET",
            path,
            &[auth_hdr[0], ("If-None-Match", old_et.as_str())],
            None,
        )
        .await;
        assert_eq!(r.status, 200, "{path}: must return 200 after domain write");
        let new_et = assert_private_api_cache_headers(&r.headers, path);
        assert_ne!(new_et, old_et, "{path}: ETag must rotate after domain write");
        let r2 = raw_http(
            addr,
            "GET",
            path,
            &[auth_hdr[0], ("If-None-Match", new_et.as_str())],
            None,
        )
        .await;
        assert_eq!(r2.status, 304, "{path}: rotated ETag must return 304");
        r.body().to_owned()
    };

    // 4a. /api/channels
    let ch = raw_http(
        addr,
        "POST",
        "/api/channels",
        &post_hdr,
        Some(r#"{"name":"m03-perf","description":"etag test"}"#),
    )
    .await;
    assert!(ch.status == 200 || ch.status == 201, "POST /api/channels: {} {}", ch.status, ch.body());
    let ch_body = assert_rotated("/api/channels", initial_etags["/api/channels"].clone()).await;
    assert!(ch_body.contains("m03-perf"));

    // 4b. /api/feed
    let msg = raw_http(
        addr,
        "POST",
        "/api/reply",
        &post_hdr,
        Some(r#"{"channel":"general","body":"fresh feed message"}"#),
    )
    .await;
    assert_eq!(msg.status, 201, "POST /api/reply: {}", msg.body());
    let feed_body = assert_rotated("/api/feed", initial_etags["/api/feed"].clone()).await;
    assert!(feed_body.contains("fresh feed message"));

    // 4c. /api/waiting (re-baseline first in case /api/reply altered waits, then add explicit wait)
    let wait_pre = raw_http(addr, "GET", "/api/waiting", &auth_hdr, None).await;
    let wait_pre_et = assert_private_api_cache_headers(&wait_pre.headers, "/api/waiting");
    store1
        .commit_as(
            &writer,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("task-m03-wait".into()),
                tags: vec![
                    "task".into(),
                    "status:blocked".into(),
                    "waiting:human:owner".into(),
                ],
                owner: writer.principal.clone(),
                body: serde_json::json!({ "title": "Needs owner decision" }),
            }],
        )
        .unwrap();
    let wait_body = assert_rotated("/api/waiting", wait_pre_et).await;
    assert!(wait_body.contains("task-m03-wait"), "wait_body={wait_body}");

    // 4d. /api/inbox
    store1
        .commit_as(
            &writer,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("inbox-m03-1".into()),
                tags: vec!["inbox".into(), "attention:review".into(), "status:pending".into()],
                owner: writer.principal.clone(),
                body: serde_json::json!({ "title": "Approve release", "kind": "review" }),
            }],
        )
        .unwrap();
    let inbox_body = assert_rotated("/api/inbox", initial_etags["/api/inbox"].clone()).await;
    assert!(inbox_body.contains("inbox-m03-1"));

    // 4e. /api/flywheel/health (re-baseline, commit snapshot, verify SWR refresh rotates ETag)
    let h_pre = raw_http(addr, "GET", "/api/flywheel/health", &auth_hdr, None).await;
    assert_eq!(h_pre.status, 200);
    let mut old_h_et = assert_private_api_cache_headers(&h_pre.headers, "/api/flywheel/health");
    assert!(
        !h_pre.body().contains("m03-suite"),
        "pre-mutation health must not contain m03-suite: {}",
        h_pre.body()
    );
    store1
        .commit_as(
            &writer,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("flywheel_health_snapshot:m03-suite".into()),
                tags: vec!["flywheel_health_snapshot".into()],
                owner: writer.principal.clone(),
                body: serde_json::json!({
                    "suite_id": "m03-suite",
                    "label": "M0.3 Suite",
                    "kind": "static",
                    "gate": "blocking",
                    "last_run_at_ms": 1_750_000_000_000_i64,
                    "last_status": "pass",
                    "ratchet_ok": true,
                    "metrics": []
                }),
            }],
        )
        .unwrap();
    // Wait briefly so the live SSE/cache invalidator or SWR refresh publishes the new snapshot.
    let mut rotated_health = false;
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        let r = raw_http(
            addr,
            "GET",
            "/api/flywheel/health",
            &[auth_hdr[0], ("If-None-Match", old_h_et.as_str())],
            None,
        )
        .await;
        if r.status == 200 {
            let new_et = assert_private_api_cache_headers(&r.headers, "/api/flywheel/health");
            assert_ne!(new_et, old_h_et);
            assert!(find_header(&r.headers, "x-imp-server-now-ms").is_some());
            assert!(serde_json::from_str::<serde_json::Value>(r.body()).unwrap().get("now_ms").is_none());
            if r.body().contains("m03-suite") {
                rotated_health = true;
                break;
            }
            old_h_et = new_et;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(rotated_health, "/api/flywheel/health ETag did not rotate after snapshot write");

    // 4f. /api/agents
    let ag = raw_http(
        addr,
        "POST",
        "/api/agents",
        &post_hdr,
        Some(r#"{"id":"worker-m03","role":"worker"}"#),
    )
    .await;
    assert!(ag.status == 200 || ag.status == 201, "POST /api/agents: {} {}", ag.status, ag.body());
    let ag_body = assert_rotated("/api/agents", initial_etags["/api/agents"].clone()).await;
    assert!(ag_body.contains("worker-m03"));

    // 4g. /api/attachments/recent
    let bl = raw_http(
        addr,
        "POST",
        "/api/blobs?filename=m03.txt",
        &[auth_hdr[0], ("Origin", orig.as_str()), ("Content-Type", "text/plain")],
        Some("hello instant local ui"),
    )
    .await;
    assert!(bl.status == 200 || bl.status == 201, "POST /api/blobs: {} {}", bl.status, bl.body());
    let att_body =
        assert_rotated("/api/attachments/recent", initial_etags["/api/attachments/recent"].clone())
            .await;
    assert!(att_body.contains("m03.txt"));

    // 4h. /api/views/classes
    std::fs::write(
        &views_state,
        r#"{"classes":[{"node_version":2,"owner":"human:owner","updated_at_ms":0,"class":{"id":"vc_notes_card","slug":"notes_card","origin":"user","class_version":2,"title":"Card v2","lifecycle":"active"}}],"truncated":false}"#,
    )
    .unwrap();
    let views_body =
        assert_rotated("/api/views/classes", initial_etags["/api/views/classes"].clone()).await;
    assert!(views_body.contains("Card v2"));

    // 4i. /api/diff/changes
    std::fs::write(
        &diff_state,
        r#"{"ok":true,"changes":[{"change_id":"patch:c1","title":"initial"},{"change_id":"patch:c2","title":"etag-fix"}],"providers":[]}"#,
    )
    .unwrap();
    let diff_body =
        assert_rotated("/api/diff/changes", initial_etags["/api/diff/changes"].clone()).await;
    assert!(diff_body.contains("etag-fix"));

    // 4j. GET / (in-process plugin toggle bumps `mvp_epoch` immediately, 0 ms)
    let tog = raw_http(
        addr,
        "POST",
        "/api/plugins/sandbox_ext/toggle",
        &post_hdr,
        Some(r#"{"enabled":false}"#),
    )
    .await;
    assert_eq!(tog.status, 200, "toggle sandbox_ext: {}", tog.body());
    let shell1 = raw_http(
        addr,
        "GET",
        "/",
        &[auth_hdr[0], ("If-None-Match", shell_et0.as_str())],
        None,
    )
    .await;
    assert_eq!(shell1.status, 200, "in-process plugin toggle must immediately rotate GET / ETag");
    assert_ne!(find_header(&shell1.headers, "etag").unwrap(), shell_et0);

    srv.shutdown().await;
}

/// Goal-1454 M0.3 (AC2 + Edge Case #2 / P2-1):
/// Direct out-of-process SQLite mutation of the `plugins` table (without calling any HTTP endpoint
/// and without bumping in-process `mvp_epoch`) is detected within the bounded `2 s`
/// `shell_registry_rev` probe window when `cur_db != checked_db_stamp`, refreshing `GET /` with a
/// new weak ETag and zero permanently stale shell HTML.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m0_3_shell_get_root_detects_out_of_process_sqlite_registry_mutation() {
    init_assets();
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("primary.db");
    let ext_root = tmp.path().join("ext");
    let oop_dir = write_plugin(
        &ext_root,
        "cli_toggled",
        "[capabilities]\nallow = [\"widgets\"]\n\n[[ui.pages]]\nid = \"cli_page\"\ntitle = \"CLI Page\"\ndescription = \"CLI\"\nicon = \"box\"\naria_label = \"CLI\"\nmode = \"frame\"\nframe_entry = \"ui/dist/index.js\"\ndefault_priority = 70",
        false,
        "",
    );
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[ui]\ntheme = \"terminal-one-dark\"\n\n[plugins.cli_toggled]\nallow = [\"widgets\"]\n",
    )
    .unwrap();

    let mut cfg = ServerConfig::new(&db).with_ui_assets_root(None);
    cfg.port = 0;
    cfg.config_path = Some(cfg_path);
    cfg.plugin_roots = vec![oop_dir];
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();
    wait_for_stable_schema_version(addr, &[]).await;

    let r0 = raw_http(addr, "GET", "/", &[], None).await;
    assert_eq!(r0.status, 200);
    assert!(r0.body().contains("cli_toggled"), "plugin should start enabled in shell HTML");
    assert!(r0.body().contains("\"cli_page\""), "enabled plugin page should start in shell HTML");
    assert!(
        !r0.body().contains("\"disabled\":[\"cli_toggled\"]"),
        "plugin must not start disabled"
    );
    let et0 = find_header(&r0.headers, "etag").unwrap().to_string();

    // Separate SQLite connection simulating an out-of-process `imp plugin disable cli_toggled`.
    let ext_store = impromptu_store::open_store_path(&db).unwrap();
    ext_store
        .ensure_table_spec(&impromptu_store::TableSpec {
            name: "plugins".into(),
            primary_key: "name".into(),
            columns: vec![
                impromptu_store::ColSpec::new("name", impromptu_store::ColType::Text),
                impromptu_store::ColSpec::new("path", impromptu_store::ColType::Text),
                impromptu_store::ColSpec::new("enabled", impromptu_store::ColType::Bool),
                impromptu_store::ColSpec::new("removed", impromptu_store::ColType::Bool),
                impromptu_store::ColSpec::new("source", impromptu_store::ColType::Text),
                impromptu_store::ColSpec::nullable("plugin_version", impromptu_store::ColType::Text),
                impromptu_store::ColSpec::new("description", impromptu_store::ColType::Text),
                impromptu_store::ColSpec::new("capabilities", impromptu_store::ColType::Json),
                impromptu_store::ColSpec::new("widgets_count", impromptu_store::ColType::Int),
                impromptu_store::ColSpec::new("layouts_count", impromptu_store::ColType::Int),
                impromptu_store::ColSpec::new("tools_count", impromptu_store::ColType::Int),
                impromptu_store::ColSpec::new("skills_count", impromptu_store::ColType::Int),
                impromptu_store::ColSpec::nullable("manifest_error", impromptu_store::ColType::Text),
            ],
            indexes: vec![impromptu_store::IndexSpec {
                name: "idx_plugins_enabled".into(),
                columns: vec!["enabled".into(), "removed".into()],
                unique: false,
            }],
            versioned: true,
        })
        .unwrap();
    let cli_caller = impromptu_store::human_caller();
    ext_store
        .commit_as(
            &cli_caller,
            &[],
            &[impromptu_store::CommitOp::TablePatch {
                table: "plugins".into(),
                pk: "cli_toggled".into(),
                fields: BTreeMap::from([("enabled".into(), impromptu_store::SqlVal::Bool(false))]),
                actor: cli_caller.principal.clone(),
                silent: false,
            }],
        )
        .unwrap();

    // Past the bounded 2 s `shell_registry_rev` probe window: `cur_db != checked_db_stamp`
    // triggers the lightweight probe, detects the `plugins` table revision change, rebuilds
    // `SHELL_STORE_CACHE`, and returns `200 OK` with a rotated ETag and updated shell HTML.
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let r1 = raw_http(addr, "GET", "/", &[("If-None-Match", et0.as_str())], None).await;
    assert_eq!(r1.status, 200, "OOP SQLite plugin disable must refresh GET / after <=2 s probe");
    let et1 = find_header(&r1.headers, "etag").unwrap().to_string();
    assert_ne!(et1, et0, "OOP SQLite plugin disable must rotate shell ETag");
    assert!(
        r1.body().contains("\"disabled\":[\"cli_toggled\"]") && !r1.body().contains("\"cli_page\""),
        "refreshed shell HTML must mark cli_toggled disabled and drop cli_page"
    );
    // Subsequent conditional GET with `et1` hits fast 304.
    assert_eq!(
        raw_http(addr, "GET", "/", &[("If-None-Match", et1.as_str())], None).await.status,
        304
    );

    srv.shutdown().await;
}

/// Goal-1454 M0.3 (AC3 + Edge Case #5):
/// `/api/models/catalog` caches `collect_plugin_model_catalog` behind config + plugin + models-table
/// revision stamps and pre-checks `If-None-Match` BEFORE recomputing:
/// - `304` runs in `< 3 ms` and warm `200` in `< 5 ms` with zero recomputation across unrelated
///   `head_seq` churn (even when cold discovery takes 80 ms).
/// - Editing `config.toml` (including a same-byte-length default-model change), editing a plugin
///   `[[models]]` manifest, or mutating the Store `models` table immediately invalidates the cache
///   and rotates the weak ETag.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m0_3_models_catalog_cache_prechecks_if_none_match_and_invalidates() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    init_assets();
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("primary.db");
    let plug_root = tmp.path().join("plugins");
    let provider_dir = plug_root.join("fastprov");
    std::fs::create_dir_all(&provider_dir).unwrap();
    let provider_toml = provider_dir.join("plugin.toml");
    std::fs::write(
        &provider_toml,
        "name = \"fastprov\"\nversion = \"0.1.0\"\nrpc_version = 1\n\n[capabilities]\nallow = [\"models\"]\n\n[[models]]\nname = \"fast\"\nschemes = [\"fast\"]\nmodels = [\"fast:alpha\"]\n",
    )
    .unwrap();

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[models]\ndefault = \"hook:model-a\"\n\n[plugins.fastprov]\nallow = [\"models\"]\n",
    )
    .unwrap();

    let hook_calls = Arc::new(AtomicUsize::new(0));
    let hook_calls_cb = hook_calls.clone();
    type MidBuildHook = Box<dyn FnOnce(&Path) + Send>;
    let mid_build: Arc<std::sync::Mutex<Option<MidBuildHook>>> =
        Arc::new(std::sync::Mutex::new(None));
    let mid_build_cb = mid_build.clone();
    let mut cfg = ServerConfig::new(&db)
        .with_ui_assets_root(None)
        .with_model_catalog(move |hook_store, _| {
            hook_calls_cb.fetch_add(1, Ordering::SeqCst);
            if let Some(op) = mid_build_cb.lock().unwrap().take() {
                op(hook_store);
            } else {
                // Simulate expensive cold provider discovery so any uncached 304/warm-200 fails hard.
                std::thread::sleep(Duration::from_millis(80));
            }
            Ok(impromptu_ui::UiModelCatalog {
                models: vec![
                    serde_json::json!({
                        "id": "hook:model-a",
                        "provider": "hook",
                        "tier": "standard",
                        "available": true,
                        "no_limit": true,
                        "source": "hook"
                    }),
                    serde_json::json!({
                        "id": "hook:model-b",
                        "provider": "hook",
                        "tier": "standard",
                        "available": true,
                        "no_limit": true,
                        "source": "hook"
                    }),
                ],
                default_model: None,
            })
        });
    cfg.port = 0;
    cfg.config_path = Some(cfg_path.clone());
    cfg.plugin_roots = vec![provider_dir];
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();
    wait_for_stable_schema_version(addr, &[]).await;
    // Settle the background observatory prewarm (which also invokes `load_ui_models` under
    // `observatory_flight_lock`) before measuring `/api/models/catalog`'s own cold hook call.
    assert_eq!(raw_http(addr, "GET", "/api/state", &[], None).await.status, 200);

    // 1. Cold GET computes once and populates cache.
    let calls_before_cold = hook_calls.load(Ordering::SeqCst);
    let r0 = raw_http(addr, "GET", "/api/models/catalog", &[], None).await;
    assert_eq!(r0.status, 200, "cold catalog: {}", r0.body());
    let et0 = assert_private_api_cache_headers(&r0.headers, "/api/models/catalog");
    let v0: serde_json::Value = serde_json::from_str(r0.body()).unwrap();
    assert_eq!(v0["default_model"], "hook:model-a");
    let calls_after_cold = hook_calls.load(Ordering::SeqCst);
    assert_eq!(calls_after_cold - calls_before_cold, 1);

    // Advance `head_seq` with unrelated writes; catalog cache + ETag must not blink.
    let store = impromptu_store::open_store_path(&db).unwrap();
    let caller = impromptu_store::human_caller();
    for i in 0..10 {
        store
            .commit_as(
                &caller,
                &[],
                &[impromptu_store::CommitOp::PutNode {
                    id: Some(format!("noise-{i}")),
                    tags: vec!["trace".into()],
                    owner: caller.principal.clone(),
                    body: serde_json::json!({ "i": i }),
                }],
            )
            .unwrap();
    }

    // 2. Measure 15 conditional `304` + 15 warm `200` requests: zero hook calls, median <3ms / <5ms.
    let mut d304 = Vec::with_capacity(15);
    for _ in 0..15 {
        let t = Instant::now();
        let r = raw_http(
            addr,
            "GET",
            "/api/models/catalog",
            &[("If-None-Match", et0.as_str())],
            None,
        )
        .await;
        d304.push(t.elapsed());
        assert_eq!(r.status, 304);
        assert!(r.bytes.is_empty());
    }
    let mut d200 = Vec::with_capacity(15);
    for _ in 0..15 {
        let t = Instant::now();
        let r = raw_http(addr, "GET", "/api/models/catalog", &[], None).await;
        d200.push(t.elapsed());
        assert_eq!(r.status, 200);
        assert_eq!(find_header(&r.headers, "etag"), Some(et0.as_str()));
    }
    for _ in 0..3 {
        let r = raw_http(
            addr,
            "GET",
            "/api/models/catalog",
            &[("Accept-Encoding", "gzip")],
            None,
        )
        .await;
        assert_eq!(r.status, 200);
        assert_eq!(find_header(&r.headers, "etag"), Some(et0.as_str()));
    }
    assert_eq!(
        hook_calls.load(Ordering::SeqCst),
        calls_after_cold,
        "warm 304 and warm 200 must never re-invoke collect_plugin_model_catalog"
    );
    d304.sort_unstable();
    d200.sort_unstable();
    let med_304_ms = d304[d304.len() / 2].as_secs_f64() * 1000.0;
    let med_200_ms = d200[d200.len() / 2].as_secs_f64() * 1000.0;
    eprintln!(
        "[m0.3-receipt] /api/models/catalog (cold_hook=80ms) warm_304_p50={med_304_ms:.3}ms warm_200_p50={med_200_ms:.3}ms hook_calls_delta=0"
    );
    let strict_perf = !cfg!(debug_assertions)
        || std::env::var("IMP_STRICT_PERF_BUDGETS").ok().as_deref() == Some("1");
    let (budget_304_ms, budget_200_ms) = if strict_perf { (3.0, 5.0) } else { (40.0, 40.0) };
    assert!(
        med_304_ms < budget_304_ms,
        "expected /api/models/catalog 304 median < {budget_304_ms} ms, got {med_304_ms:.3} ms"
    );
    assert!(
        med_200_ms < budget_200_ms,
        "expected /api/models/catalog warm 200 median < {budget_200_ms} ms, got {med_200_ms:.3} ms"
    );

    // 3. Same-length `config.toml` edit (`hook:model-a` -> `hook:model-b`) immediately invalidates.
    std::fs::write(
        &cfg_path,
        "[models]\ndefault = \"hook:model-b\"\n\n[plugins.fastprov]\nallow = [\"models\"]\n",
    )
    .unwrap();
    let r1 = raw_http(
        addr,
        "GET",
        "/api/models/catalog",
        &[("If-None-Match", et0.as_str())],
        None,
    )
    .await;
    assert_eq!(r1.status, 200, "config.toml edit must invalidate models/catalog cache");
    let et1 = assert_private_api_cache_headers(&r1.headers, "/api/models/catalog");
    assert_ne!(et1, et0);
    let v1: serde_json::Value = serde_json::from_str(r1.body()).unwrap();
    assert_eq!(v1["default_model"], "hook:model-b");

    // 4. Plugin manifest `[[models]]` update immediately invalidates.
    std::fs::write(
        &provider_toml,
        "name = \"fastprov\"\nversion = \"0.1.0\"\nrpc_version = 1\n\n[capabilities]\nallow = [\"models\"]\n\n[[models]]\nname = \"fast\"\nschemes = [\"fast\"]\nmodels = [\"fast:beta-pro\"]\n",
    )
    .unwrap();
    let r2 = raw_http(
        addr,
        "GET",
        "/api/models/catalog",
        &[("If-None-Match", et1.as_str())],
        None,
    )
    .await;
    assert_eq!(r2.status, 200, "plugin.toml [[models]] edit must invalidate models/catalog cache");
    let et2 = assert_private_api_cache_headers(&r2.headers, "/api/models/catalog");
    assert_ne!(et2, et1);
    assert!(r2.body().contains("fast:beta-pro"));

    // 4b. TOCTOU regression (`P1-1`): concurrent `config.toml`, `plugin.toml`, and `models` table
    //     mutations landing mid-build (after `collect_plugin_model_catalog` already read them,
    //     before `get_or_build_catalog` finishes) must NEVER poison `catalog_cache` with
    //     `(stale catalog, post-write stamps)`.
    // (i) Mid-build `config.toml` edit disables `fastprov` after plugins were already loaded.
    {
        let cfg_race = cfg_path.clone();
        *mid_build.lock().unwrap() = Some(Box::new(move |_| {
            std::fs::write(
                &cfg_race,
                "[models]\ndefault = \"hook:model-b\"\n\n[plugins.fastprov]\nenabled = false\nallow = [\"models\"]\n",
            )
            .unwrap();
        }));
    }
    // Force a rebuild via a benign `config.toml` whitespace change so `mid_build` fires mid-build.
    std::fs::write(
        &cfg_path,
        "[models]\ndefault = \"hook:model-b\"\n\n[plugins.fastprov]\nallow = [\"models\"]\n\n",
    )
    .unwrap();
    let r_cfg_stale = raw_http(addr, "GET", "/api/models/catalog", &[], None).await;
    assert_eq!(r_cfg_stale.status, 200);
    assert!(
        r_cfg_stale.body().contains("fast:beta-pro"),
        "in-flight build read fastprov before mid-build disable"
    );
    let et_cfg_stale = assert_private_api_cache_headers(&r_cfg_stale.headers, "/api/models/catalog");
    let r_cfg_after = raw_http(
        addr,
        "GET",
        "/api/models/catalog",
        &[("If-None-Match", et_cfg_stale.as_str())],
        None,
    )
    .await;
    assert_eq!(
        r_cfg_after.status, 200,
        "mid-build config.toml disable must not be cached as stale 304"
    );
    assert!(!r_cfg_after.body().contains("fast:beta-pro"));
    let et_cfg_after = assert_private_api_cache_headers(&r_cfg_after.headers, "/api/models/catalog");
    assert_ne!(et_cfg_after, et_cfg_stale);

    // (ii) Mid-build same-length `plugin.toml` edit (`fast:beta-pro` -> `fast:race-pro`).
    {
        let manifest_race = provider_toml.clone();
        *mid_build.lock().unwrap() = Some(Box::new(move |_| {
            std::fs::write(
                &manifest_race,
                "name = \"fastprov\"\nversion = \"0.1.0\"\nrpc_version = 1\n\n[capabilities]\nallow = [\"models\"]\n\n[[models]]\nname = \"fast\"\nschemes = [\"fast\"]\nmodels = [\"fast:race-pro\"]\n",
            )
            .unwrap();
        }));
    }
    std::fs::write(
        &cfg_path,
        "[models]\ndefault = \"hook:model-b\"\n\n[plugins.fastprov]\nallow = [\"models\"]\n",
    )
    .unwrap();
    let r_mf_stale = raw_http(addr, "GET", "/api/models/catalog", &[], None).await;
    assert_eq!(r_mf_stale.status, 200);
    assert!(r_mf_stale.body().contains("fast:beta-pro"));
    assert!(!r_mf_stale.body().contains("fast:race-pro"));
    let et_mf_stale = assert_private_api_cache_headers(&r_mf_stale.headers, "/api/models/catalog");
    let r_mf_after = raw_http(
        addr,
        "GET",
        "/api/models/catalog",
        &[("If-None-Match", et_mf_stale.as_str())],
        None,
    )
    .await;
    assert_eq!(
        r_mf_after.status, 200,
        "mid-build plugin.toml edit must not be cached as stale 304"
    );
    assert!(r_mf_after.body().contains("fast:race-pro"));
    let et2 = assert_private_api_cache_headers(&r_mf_after.headers, "/api/models/catalog");
    assert_ne!(et2, et_mf_stale);

    // (iii) Mid-build Store `models` table write after `list_active_models` already returned empty.
    {
        let race_caller = caller.clone();
        *mid_build.lock().unwrap() = Some(Box::new(move |hook_db| {
            let race_store = impromptu_store::open_store_path(hook_db).unwrap();
            race_store
                .ensure_table_spec(&impromptu_store::TableSpec {
                    name: "models".into(),
                    primary_key: "id".into(),
                    columns: vec![
                        impromptu_store::ColSpec::new("id", impromptu_store::ColType::Text),
                        impromptu_store::ColSpec::new("provider", impromptu_store::ColType::Text),
                        impromptu_store::ColSpec::new("tier", impromptu_store::ColType::Text),
                        impromptu_store::ColSpec::new(
                            "display_name",
                            impromptu_store::ColType::Text,
                        ),
                        impromptu_store::ColSpec::new("status", impromptu_store::ColType::Text),
                        impromptu_store::ColSpec::new("available", impromptu_store::ColType::Bool),
                        impromptu_store::ColSpec::nullable(
                            "quota_pct",
                            impromptu_store::ColType::Real,
                        ),
                        impromptu_store::ColSpec::nullable(
                            "bucket_id",
                            impromptu_store::ColType::Text,
                        ),
                        impromptu_store::ColSpec::nullable(
                            "surface",
                            impromptu_store::ColType::Text,
                        ),
                        impromptu_store::ColSpec::new("no_limit", impromptu_store::ColType::Bool),
                        impromptu_store::ColSpec::new("meta", impromptu_store::ColType::Json),
                    ],
                    indexes: Vec::new(),
                    versioned: true,
                })
                .unwrap();
            race_store
                .commit_as(
                    &race_caller,
                    &[],
                    &[impromptu_store::CommitOp::TablePut {
                        table: "models".into(),
                        pk: "store:raced-1".into(),
                        values: BTreeMap::from([
                            ("id".into(), impromptu_store::SqlVal::Text("store:raced-1".into())),
                            ("provider".into(), impromptu_store::SqlVal::Text("store".into())),
                            ("tier".into(), impromptu_store::SqlVal::Text("pro".into())),
                            ("display_name".into(), impromptu_store::SqlVal::Text("Raced 1".into())),
                            ("status".into(), impromptu_store::SqlVal::Text("ready".into())),
                            ("available".into(), impromptu_store::SqlVal::Bool(true)),
                            ("quota_pct".into(), impromptu_store::SqlVal::Real(99.0)),
                            ("bucket_id".into(), impromptu_store::SqlVal::Null),
                            ("surface".into(), impromptu_store::SqlVal::Null),
                            ("no_limit".into(), impromptu_store::SqlVal::Bool(false)),
                            ("meta".into(), impromptu_store::SqlVal::Json(serde_json::json!({}))),
                        ]),
                        actor: race_caller.principal.clone(),
                        silent: false,
                    }],
                )
                .unwrap();
        }));
    }
    std::fs::write(
        &cfg_path,
        "[models]\ndefault = \"hook:model-b\"\n\n[plugins.fastprov]\nallow = [\"models\"]\n\n",
    )
    .unwrap();
    let r_db_stale = raw_http(addr, "GET", "/api/models/catalog", &[], None).await;
    assert_eq!(r_db_stale.status, 200);
    assert!(
        !r_db_stale.body().contains("store:raced-1"),
        "in-flight build read empty models table before mid-build insert"
    );
    let et_db_stale = assert_private_api_cache_headers(&r_db_stale.headers, "/api/models/catalog");
    let r_db_after = raw_http(
        addr,
        "GET",
        "/api/models/catalog",
        &[("If-None-Match", et_db_stale.as_str())],
        None,
    )
    .await;
    assert_eq!(
        r_db_after.status, 200,
        "mid-build models table insert must not be cached as stale 304"
    );
    assert!(r_db_after.body().contains("store:raced-1"));
    let et2 = assert_private_api_cache_headers(&r_db_after.headers, "/api/models/catalog");
    assert_ne!(et2, et_db_stale);
    assert_eq!(
        raw_http(addr, "GET", "/api/models/catalog", &[("If-None-Match", et2.as_str())], None)
            .await
            .status,
        304
    );

    // 5. Store `models` table write immediately invalidates (and suppresses hook fallback).
    store
        .ensure_table_spec(&impromptu_store::TableSpec {
            name: "models".into(),
            primary_key: "id".into(),
            columns: vec![
                impromptu_store::ColSpec::new("id", impromptu_store::ColType::Text),
                impromptu_store::ColSpec::new("provider", impromptu_store::ColType::Text),
                impromptu_store::ColSpec::new("tier", impromptu_store::ColType::Text),
                impromptu_store::ColSpec::new("display_name", impromptu_store::ColType::Text),
                impromptu_store::ColSpec::new("status", impromptu_store::ColType::Text),
                impromptu_store::ColSpec::new("available", impromptu_store::ColType::Bool),
                impromptu_store::ColSpec::nullable("cooldown_until", impromptu_store::ColType::Int),
                impromptu_store::ColSpec::nullable("quota_pct", impromptu_store::ColType::Real),
                impromptu_store::ColSpec::nullable("bucket_id", impromptu_store::ColType::Text),
                impromptu_store::ColSpec::nullable("surface", impromptu_store::ColType::Text),
                impromptu_store::ColSpec::new("no_limit", impromptu_store::ColType::Bool),
                impromptu_store::ColSpec::new("meta", impromptu_store::ColType::Json),
            ],
            indexes: Vec::new(),
            versioned: true,
        })
        .unwrap();
    store
        .commit_as(
            &caller,
            &[],
            &[impromptu_store::CommitOp::TablePut {
                table: "models".into(),
                pk: "store:alpha-1".into(),
                values: BTreeMap::from([
                    ("id".into(), impromptu_store::SqlVal::Text("store:alpha-1".into())),
                    ("provider".into(), impromptu_store::SqlVal::Text("store".into())),
                    ("tier".into(), impromptu_store::SqlVal::Text("pro".into())),
                    ("display_name".into(), impromptu_store::SqlVal::Text("Alpha 1".into())),
                    ("status".into(), impromptu_store::SqlVal::Text("ready".into())),
                    ("available".into(), impromptu_store::SqlVal::Bool(true)),
                    ("quota_pct".into(), impromptu_store::SqlVal::Real(92.5)),
                    ("bucket_id".into(), impromptu_store::SqlVal::Null),
                    ("surface".into(), impromptu_store::SqlVal::Null),
                    ("no_limit".into(), impromptu_store::SqlVal::Bool(false)),
                    (
                        "meta".into(),
                        impromptu_store::SqlVal::Json(
                            serde_json::json!({ "supports_thinking": true }),
                        ),
                    ),
                ]),
                actor: caller.principal.clone(),
                silent: false,
            }],
        )
        .unwrap();
    let calls_before_store = hook_calls.load(Ordering::SeqCst);
    let r3 = raw_http(
        addr,
        "GET",
        "/api/models/catalog",
        &[("If-None-Match", et2.as_str())],
        None,
    )
    .await;
    assert_eq!(r3.status, 200, "models table write must invalidate models/catalog cache");
    let et3 = assert_private_api_cache_headers(&r3.headers, "/api/models/catalog");
    assert_ne!(et3, et2);
    assert!(r3.body().contains("store:alpha-1"));
    assert_eq!(hook_calls.load(Ordering::SeqCst), calls_before_store);

    // Mutate `tier` on the existing row -> immediate ETag rotation + sub-3ms 304 afterward.
    store
        .commit_as(
            &caller,
            &[],
            &[impromptu_store::CommitOp::TablePatch {
                table: "models".into(),
                pk: "store:alpha-1".into(),
                fields: BTreeMap::from([(
                    "tier".into(),
                    impromptu_store::SqlVal::Text("max".into()),
                )]),
                actor: caller.principal.clone(),
                silent: false,
            }],
        )
        .unwrap();
    let r4 = raw_http(
        addr,
        "GET",
        "/api/models/catalog",
        &[("If-None-Match", et3.as_str())],
        None,
    )
    .await;
    assert_eq!(r4.status, 200, "models table patch must invalidate models/catalog cache");
    let et4 = assert_private_api_cache_headers(&r4.headers, "/api/models/catalog");
    assert_ne!(et4, et3);
    assert_eq!(
        raw_http(addr, "GET", "/api/models/catalog", &[("If-None-Match", et4.as_str())], None)
            .await
            .status,
        304
    );

    // 6. Future `cooldown_until` immediately rotates the ETag (hiding the cooling model), serves
    //    304 while active, and automatically invalidates once `now_ms >= cooldown_until` with zero
    //    further Store or config mutations.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let cooldown_until = now_ms + 3_000;
    store
        .commit_as(
            &caller,
            &[],
            &[impromptu_store::CommitOp::TablePatch {
                table: "models".into(),
                pk: "store:alpha-1".into(),
                fields: BTreeMap::from([(
                    "cooldown_until".into(),
                    impromptu_store::SqlVal::Int(cooldown_until),
                )]),
                actor: caller.principal.clone(),
                silent: false,
            }],
        )
        .unwrap();
    let r_cd = raw_http(
        addr,
        "GET",
        "/api/models/catalog",
        &[("If-None-Match", et4.as_str())],
        None,
    )
    .await;
    assert_eq!(r_cd.status, 200, "cooldown_until patch must invalidate catalog cache");
    assert!(!r_cd.body().contains("store:alpha-1"), "cooling model must be excluded while active");
    let et_cd = assert_private_api_cache_headers(&r_cd.headers, "/api/models/catalog");
    assert_ne!(et_cd, et4);
    assert_eq!(
        raw_http(addr, "GET", "/api/models/catalog", &[("If-None-Match", et_cd.as_str())], None)
            .await
            .status,
        304
    );
    let rem_ms = (cooldown_until + 100 - impromptu_store::epoch_now_ms()).max(0) as u64;
    tokio::time::sleep(Duration::from_millis(rem_ms)).await;
    let r_cd_exp = raw_http(
        addr,
        "GET",
        "/api/models/catalog",
        &[("If-None-Match", et_cd.as_str())],
        None,
    )
    .await;
    assert_eq!(
        r_cd_exp.status, 200,
        "expired cooldown_until must invalidate catalog cache without any DB write"
    );
    assert!(r_cd_exp.body().contains("store:alpha-1"), "model must return after cooldown expires");
    let et5 = assert_private_api_cache_headers(&r_cd_exp.headers, "/api/models/catalog");
    assert_ne!(et5, et_cd);
    assert_eq!(
        raw_http(addr, "GET", "/api/models/catalog", &[("If-None-Match", et5.as_str())], None)
            .await
            .status,
        304
    );

    srv.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pillar1_shell_skeleton_preload_order_server_timing_and_epoch_mtime_304() {
    init_assets();
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("p1.db");
    let _s = impromptu_store::open_store_path(&db).unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();

    let builtin_root = tmp.path().join("builtin_plugins");
    let wb_dir = write_plugin(
        &builtin_root,
        "workbench",
        "[[ui.pages]]\nid = \"settings\"\ntitle = \"Settings\"\ndescription = \"Settings\"\nicon = \"settings\"\naria_label = \"Settings\"\nnav = \"actions\"\ndefault_priority = 1000\nwidget = \"workbench.settings\"",
        true,
        "import '@imp/core/reactive.js';\nimport '@imp/components/shell.js';\nimport '@imp/theme';\n",
    );
    let swarm_dir = write_plugin(
        &builtin_root,
        "swarm",
        "[[ui.pages]]\nid = \"chat\"\ntitle = \"Chat\"\ndescription = \"Chat\"\nicon = \"message-circle\"\naria_label = \"Chat\"\ndefault_priority = 10\nwidget = \"swarm.feed\"",
        false,
        "",
    );
    // Simulate a virtual filesystem reporting UNIX_EPOCH mtime on plugin directories.
    tokio::time::sleep(Duration::from_millis(65)).await;
    for d in [
        &builtin_root,
        &wb_dir,
        &wb_dir.join("ui"),
        &wb_dir.join("ui/dist"),
        &swarm_dir,
        &swarm_dir.join("ui"),
        &swarm_dir.join("ui/dist"),
    ] {
        std::fs::File::open(d)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
    }

    let mut cfg = ServerConfig::new(&db).with_ui_assets_root(None);
    cfg.port = 0;
    cfg.allow_unauthenticated = true;
    cfg.config_path = Some(cfg_path);
    cfg.builtin_plugin_roots = vec![builtin_root];
    cfg.plugin_roots = vec![wb_dir, swarm_dir];
    cfg.hot_reload = false;
    let mut hr_cfg = cfg.clone();
    hr_cfg.hot_reload = true;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    wait_for_stable_schema_version(addr, &[]).await;

    // 1. GET / serves inline nonced chrome skeleton, x-imp-ui-build-id, Server-Timing,
    //    and shell-critical chunks strictly ahead of the active-route plugin entry.
    let r0 = raw_http(addr, "GET", "/", &[], None).await;
    assert_eq!(r0.status, 200);
    let nonce = extract_csp_nonce(&r0.headers).expect("CSP nonce");
    let html = r0.body();
    assert!(html.contains(&format!("<style nonce=\"{nonce}\">.imp-boot-skel{{")));
    assert!(html.contains("<div id=\"imp-root\" data-imp-shell=\"mvp\"><div class=\"imp-boot-skel\" data-imp-boot-skeleton=\"1\""));
    let build_id = find_header(&r0.headers, "x-imp-ui-build-id")
        .expect("x-imp-ui-build-id on GET /")
        .to_string();
    assert!(html.contains(&format!("<meta name=\"imp-ui-build-id\" content=\"{build_id}\">")));
    let st0 = find_header(&r0.headers, "server-timing").expect("Server-Timing on GET /");
    assert!(
        st0.contains("shell;dur=") && st0.contains("store;dur=") && st0.contains("cache;desc=") && st0.contains("total;dur="),
        "unexpected GET / Server-Timing: {st0}"
    );

    let preloads = extract_modulepreloads(html);
    let pos_of = |needle: &str| {
        preloads
            .iter()
            .position(|u| u.contains(needle))
            .unwrap_or_else(|| panic!("missing preload `{needle}` in {preloads:?}"))
    };
    let swarm_pos = pos_of("/plugin-assets/swarm/");
    assert!(pos_of("chunk-core-") < swarm_pos, "preloads={preloads:?}");
    assert!(pos_of("chunk-components-shell-") < swarm_pos, "preloads={preloads:?}");
    assert!(pos_of("chunk-theme-") < swarm_pos, "preloads={preloads:?}");

    // 2. Warm GET / 304 hits SHELL_FP_CACHE + SHELL_STORE_CACHE + ETag cache even with mtime == 0.
    let etag = find_header(&r0.headers, "etag").expect("GET / ETag").to_string();
    let t0 = Instant::now();
    let r304 = raw_http(addr, "GET", "/", &[("If-None-Match", &etag)], None).await;
    let elapsed_304 = t0.elapsed();
    assert_eq!(r304.status, 304);
    assert!(r304.bytes.is_empty());
    assert_eq!(find_header(&r304.headers, "x-imp-ui-build-id"), Some(build_id.as_str()));
    let st304 = find_header(&r304.headers, "server-timing").expect("Server-Timing on GET / 304");
    assert!(st304.contains("cache;desc=hit"), "expected cached 304 hit with epoch mtime, got {st304} ({elapsed_304:?})");

    // 3. GET /shell.html serves SHA-256-hashed skeleton style, x-imp-ui-build-id, and cached 304.
    let sh0 = raw_http(addr, "GET", "/shell.html", &[], None).await;
    assert_eq!(sh0.status, 200);
    assert!(sh0.body().contains("data-imp-boot-skeleton=\"1\""));
    let sh_csp = find_header(&sh0.headers, "content-security-policy").expect("/shell.html CSP");
    assert!(sh_csp.contains("style-src 'self' 'sha256-"), "unexpected /shell.html CSP: {sh_csp}");
    assert_eq!(find_header(&sh0.headers, "x-imp-ui-build-id"), Some(build_id.as_str()));
    let sh_etag = find_header(&sh0.headers, "etag").expect("/shell.html ETag").to_string();
    let sh304 = raw_http(addr, "GET", "/shell.html", &[("If-None-Match", &sh_etag)], None).await;
    assert_eq!(sh304.status, 304);
    let sh_st = find_header(&sh304.headers, "server-timing").expect("/shell.html 304 Server-Timing");
    assert!(sh_st.contains("cache;desc=hit"), "unexpected /shell.html 304 Server-Timing: {sh_st}");

    // 4. /plugin-assets/* serves 2nd request from zero-Store fast path across WAL churn.
    let swarm_url = preloads[swarm_pos].clone();
    let pa0 = raw_http(addr, "GET", &swarm_url, &[], None).await;
    assert_eq!(pa0.status, 200);
    let pa0_st = find_header(&pa0.headers, "server-timing").expect("plugin-asset Server-Timing");
    assert!(pa0_st.contains("cache;desc=miss") && pa0_st.contains("store;dur="), "{pa0_st}");
    let ext = impromptu_store::open_store_path(&db).unwrap();
    ext.node_put(
        &impromptu_store::Caller::new("agent:noise"),
        impromptu_store::NodePutReq {
            id: Some("wal_noise_1".into()),
            tags: vec!["heartbeat".into()],
            body: serde_json::json!({ "ok": true }),
            expected_version: None,
        },
    )
    .unwrap();
    let pa1 = raw_http(addr, "GET", &swarm_url, &[], None).await;
    assert_eq!(pa1.status, 200);
    assert_eq!(pa1.bytes, pa0.bytes);
    let pa1_st = find_header(&pa1.headers, "server-timing").expect("plugin-asset hit Server-Timing");
    assert!(
        pa1_st.contains("cache;desc=hit") && !pa1_st.contains("store;dur="),
        "expected zero-Store /plugin-assets hit, got {pa1_st}"
    );

    // 5. /api/* responses carry Server-Timing, and GET / still 304s after unrelated WAL churn.
    let r0_etag = find_header(&r0.headers, "etag").expect("GET / ETag").to_string();
    let r_after_wal = raw_http(addr, "GET", "/", &[("If-None-Match", &r0_etag)], None).await;
    assert_eq!(r_after_wal.status, 304);
    let ver = raw_http(addr, "GET", "/api/version", &[], None).await;
    assert_eq!(ver.status, 200);
    let ver_st = find_header(&ver.headers, "server-timing").expect("/api/version Server-Timing");
    assert!(ver_st.contains("api;dur="), "unexpected /api/version Server-Timing: {ver_st}");

    // 6. /shell.html and /sw.js preserve hot_reload = false vs true (no leftover placeholder).
    let sh_off = raw_http(addr, "GET", "/shell.html", &[], None).await;
    assert_eq!(sh_off.status, 200);
    assert!(!sh_off.body().contains("imp-hot-reload"), "prod /shell.html must omit imp-hot-reload");
    let sh_off_etag = find_header(&sh_off.headers, "etag").expect("sh_off ETag").to_string();
    let sw_off = raw_http(addr, "GET", "/sw.js", &[], None).await;
    assert_eq!(sw_off.status, 200);
    assert!(!sw_off.body().contains("__IMP_HOT_RELOAD__"), "leftover placeholder in prod /sw.js");
    assert!(sw_off.body().contains("('')==='1'"), "expected empty hotReload injection in prod /sw.js");
    srv.shutdown().await;

    let hr_srv = start_server(hr_cfg).await.unwrap();
    let hr_addr = hr_srv.addr();
    let sh_on = raw_http(hr_addr, "GET", "/shell.html", &[], None).await;
    assert_eq!(sh_on.status, 200);
    assert!(
        sh_on.body().contains(r#"<meta name="imp-hot-reload" content="1">"#),
        "hot-reload /shell.html must emit imp-hot-reload meta"
    );
    let sh_on_etag = find_header(&sh_on.headers, "etag").expect("sh_on ETag").to_string();
    assert_ne!(sh_off_etag, sh_on_etag, "StaticShellCacheKey must partition by hot_reload");
    let sw_on = raw_http(hr_addr, "GET", "/sw.js", &[], None).await;
    assert_eq!(sw_on.status, 200);
    assert!(!sw_on.body().contains("__IMP_HOT_RELOAD__"), "leftover placeholder in hr /sw.js");
    assert!(sw_on.body().contains("('1')==='1'"), "expected '1' hotReload injection in hr /sw.js");
    assert_ne!(sw_off.body(), sw_on.body());
    hr_srv.shutdown().await;
}
