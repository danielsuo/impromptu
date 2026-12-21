//! Shift-left regression guard: every embedded `ui/**/*.js` module's relative (`./`, `../`)
//! and importmap (`@imp/*`) static & dynamic ES module imports must resolve to HTTP 200 with a
//! JavaScript MIME type from the real `impromptu_ui` HTTP router, and `--hot-reload` disk mode
//! must serve relative component helpers (`ui/components/dist/omnibox_helpers.js`) directly from disk.

use agent_test_common::http::raw_http;
use impromptu_ui::asset_pack::{
    compute_asset_manifest_hash, embedded_asset_manifest, AssetManifest, AssetManifestEntry,
};
use impromptu_ui::{start_server, ServerConfig};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use tempfile::tempdir;

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            break;
        }
    }
    i
}

fn parse_js_quoted_string(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    let quote = *bytes.get(start)?;
    if quote != b'\'' && quote != b'"' {
        return None;
    }
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        let ch = bytes[i];
        if ch == b'\\' {
            i += 2;
            continue;
        }
        if ch == quote {
            return Some((out, i + 1));
        }
        out.push(ch as char);
        i += 1;
    }
    None
}

fn skip_template_literal(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
        } else if bytes[i] == b'`' {
            return i + 1;
        } else {
            i += 1;
        }
    }
    bytes.len()
}

/// Scans compiled ES2022 JS source for static `import ... from '...'`, side-effect `import '...'`,
/// `export ... from '...'`, and dynamic `import('...')` specifiers (ignoring comments, property
/// accesses like `.import()`, and string/template literals).
fn extract_all_esm_specifiers(src: &str) -> Vec<String> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut push_unique = |s: String| {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    };
    let mut i = 0;
    let mut prev_non_ws = 0u8;
    while i < bytes.len() {
        let next = skip_ws_and_comments(bytes, i);
        if next >= bytes.len() {
            break;
        }
        i = next;
        match bytes[i] {
            b'\'' | b'"' => {
                if let Some((_, end)) = parse_js_quoted_string(bytes, i) {
                    i = end;
                    prev_non_ws = b'"';
                } else {
                    i += 1;
                }
            }
            b'`' => {
                i = skip_template_literal(bytes, i);
                prev_non_ws = b'`';
            }
            b if is_ident_char(b) => {
                let start = i;
                while i < bytes.len() && is_ident_char(bytes[i]) {
                    i += 1;
                }
                let word = &src[start..i];
                let is_member = prev_non_ws == b'.';
                if !is_member && (word == "import" || word == "export") {
                    let after_kw = skip_ws_and_comments(bytes, i);
                    if word == "import" && bytes.get(after_kw) == Some(&b'(') {
                        let arg = skip_ws_and_comments(bytes, after_kw + 1);
                        if let Some((spec, end)) = parse_js_quoted_string(bytes, arg) {
                            let close = skip_ws_and_comments(bytes, end);
                            if matches!(bytes.get(close), Some(b')' | b',')) {
                                push_unique(spec);
                            }
                        }
                    } else if word == "import"
                        && matches!(bytes.get(after_kw), Some(b'\'' | b'"'))
                    {
                        if let Some((spec, end)) = parse_js_quoted_string(bytes, after_kw) {
                            push_unique(spec);
                            i = end;
                        }
                    } else {
                        // Walk forward through the import/export clause until `;` to find `from '...'`.
                        let mut j = after_kw;
                        let mut brace_depth = 0usize;
                        let mut seen_from = false;
                        while j < bytes.len() {
                            j = skip_ws_and_comments(bytes, j);
                            if j >= bytes.len() {
                                break;
                            }
                            match bytes[j] {
                                b';' => break,
                                b'{' => {
                                    brace_depth += 1;
                                    j += 1;
                                }
                                b'}' => {
                                    brace_depth = brace_depth.saturating_sub(1);
                                    j += 1;
                                }
                                b'\'' | b'"' => {
                                    if seen_from && brace_depth == 0 {
                                        if let Some((spec, _)) = parse_js_quoted_string(bytes, j) {
                                            push_unique(spec);
                                            break;
                                        }
                                    }
                                    if let Some((_, end)) = parse_js_quoted_string(bytes, j) {
                                        j = end;
                                    } else {
                                        j += 1;
                                    }
                                    seen_from = false;
                                }
                                b'`' => {
                                    j = skip_template_literal(bytes, j);
                                    seen_from = false;
                                }
                                c if is_ident_char(c) => {
                                    let ws = j;
                                    while j < bytes.len() && is_ident_char(bytes[j]) {
                                        j += 1;
                                    }
                                    let kw = &src[ws..j];
                                    if brace_depth == 0 && kw == "from" {
                                        seen_from = true;
                                    } else if brace_depth == 0 && (kw == "import" || kw == "export")
                                    {
                                        break;
                                    } else {
                                        seen_from = false;
                                    }
                                }
                                _ => {
                                    j += 1;
                                    seen_from = false;
                                }
                            }
                        }
                    }
                }
                prev_non_ws = bytes[i - 1];
            }
            c => {
                prev_non_ws = c;
                i += 1;
            }
        }
    }
    out
}

fn resolve_module_specifier(base_logical: &str, spec: &str) -> Option<String> {
    let raw = if spec == "@imp/theme" {
        "ui/theme/index.js".to_string()
    } else if let Some(tail) = spec.strip_prefix("@imp/core/") {
        format!("ui/core/{tail}")
    } else if let Some(tail) = spec.strip_prefix("@imp/components/") {
        format!("ui/components/{tail}")
    } else if spec.starts_with("./") || spec.starts_with("../") {
        let dir = base_logical.rsplit_once('/').map_or("", |(d, _)| d);
        let mut stack: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
        for seg in spec.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    stack.pop()?;
                }
                s => stack.push(s),
            }
        }
        if stack.is_empty() {
            return None;
        }
        stack.join("/")
    } else {
        return None;
    };
    let clean = raw.split(['?', '#']).next().unwrap_or(&raw);
    if clean.ends_with(".js") || clean.ends_with(".mjs") {
        Some(clean.to_string())
    } else {
        Some(format!("{clean}.js"))
    }
}

fn is_js_mime(headers: &str) -> bool {
    headers.lines().any(|line| {
        let Some((k, v)) = line.split_once(':') else {
            return false;
        };
        if !k.trim().eq_ignore_ascii_case("content-type") {
            return false;
        }
        let mime = v.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        mime == "text/javascript" || mime == "application/javascript"
    })
}

#[test]
fn esm_scanner_handles_static_multiline_side_effect_export_and_dynamic() {
    let src = r#"
// import { Nope } from './commented_out.js';
/* export * from './block_comment.js'; */
import {
  A,
  B,
} from './omnibox_helpers.js';
import './side_effect.js';
export { C } from '../core/util.js';
export * from '@imp/components/icon.js';
const lazy = () => import('./canvas_annotator.js');
const tpl = `import { Fake } from './in_template.js';`;
obj.import('./not_dynamic.js');
"#;
    assert_eq!(
        extract_all_esm_specifiers(src),
        vec![
            "./omnibox_helpers.js",
            "./side_effect.js",
            "../core/util.js",
            "@imp/components/icon.js",
            "./canvas_annotator.js",
        ]
    );
}

#[tokio::test]
async fn all_embedded_ui_js_imports_resolve_http_200_with_js_mime() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let manifest = embedded_asset_manifest();
    assert!(
        !manifest.assets.contains_key("ui/components/scroll_bounce.js"),
        "ui/components/scroll_bounce.js must be deleted from asset_manifest.json"
    );
    assert!(
        manifest.assets.contains_key("ui/components/omnibox_helpers.js"),
        "ui/components/omnibox_helpers.js must be packed in asset_manifest.json"
    );

    let tmp = tempdir().unwrap();
    let db = tmp.path().join("embedded_imports.db");
    let _store = impromptu_store::open_store_path(&db).unwrap();
    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.frontend_dir = None;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let hash = &manifest.asset_manifest_hash;
    let js_paths: Vec<String> = manifest
        .assets
        .keys()
        .filter(|k| k.ends_with(".js") || k.ends_with(".mjs"))
        .cloned()
        .collect();
    assert!(!js_paths.is_empty());

    let mut ok_set: BTreeSet<String> = BTreeSet::new();
    let mut bodies: HashMap<String, String> = HashMap::new();
    for path in &js_paths {
        let url = format!("/assets/{hash}/{path}");
        let reply = raw_http(addr, "GET", &url, &[], None).await;
        assert_eq!(reply.status, 200, "GET {url} returned {}", reply.status);
        assert!(
            is_js_mime(&reply.headers),
            "GET {url} missing JS MIME type in headers:\n{}",
            reply.headers
        );
        let body = reply.body().to_string();
        assert!(!body.is_empty(), "GET {url} returned empty body");
        ok_set.insert(path.clone());
        bodies.insert(path.clone(), body);
    }

    let mut broken = Vec::new();
    for path in &js_paths {
        let body = &bodies[path];
        for spec in extract_all_esm_specifiers(body) {
            let is_local_or_imp = spec.starts_with("./")
                || spec.starts_with("../")
                || spec == "@imp/theme"
                || spec.starts_with("@imp/");
            match resolve_module_specifier(path, &spec) {
                Some(target) => {
                    if !manifest.assets.contains_key(&target) || !ok_set.contains(&target) {
                        broken.push(format!("{path} -> {spec} (resolved: {target})"));
                    }
                }
                None if is_local_or_imp => {
                    broken.push(format!("{path} -> {spec} (escaped root or unmapped @imp/*)"));
                }
                None => {}
            }
        }
    }
    assert!(
        broken.is_empty(),
        "Embedded JS modules contain unresolved/404 imports:\n{}",
        broken.join("\n")
    );

    let scroll_js = &bodies["ui/components/scroll.js"];
    assert!(
        !scroll_js.contains("scroll_bounce"),
        "ui/components/scroll.js must not import deleted scroll_bounce.js"
    );
    let omnibox_js = &bodies["ui/components/omnibox.js"];
    assert!(
        omnibox_js.contains("./omnibox_helpers.js"),
        "ui/components/omnibox.js expected to import ./omnibox_helpers.js"
    );
    assert!(ok_set.contains("ui/components/omnibox_helpers.js"));

    srv.shutdown().await;
}

#[tokio::test]
async fn hot_reload_disk_mode_serves_component_helper_js_200_with_js_mime() {
    let tmp = tempdir().unwrap();
    let fe_dir = tmp.path().join("ui");
    let comp_dist = fe_dir.join("components/dist");
    let dist_dir = fe_dir.join("dist");
    fs::create_dir_all(&comp_dist).unwrap();
    fs::create_dir_all(&dist_dir).unwrap();

    let sentinel = b"// hot-reload sentinel\nexport const OMNIBOX_HELPER_SENTINEL = 1;\n";
    fs::write(comp_dist.join("omnibox_helpers.js"), sentinel).unwrap();

    let digest = hex::encode(Sha256::digest(sentinel));
    let mut assets = BTreeMap::new();
    assets.insert(
        "ui/components/omnibox_helpers.js".to_string(),
        AssetManifestEntry {
            sha256: digest.clone(),
            sha16: digest[..16].to_string(),
            bytes: sentinel.len() as u64,
            gzip_bytes: sentinel.len() as u64,
            mime: "text/javascript; charset=utf-8".to_string(),
        },
    );
    let manifest_hash = compute_asset_manifest_hash(&assets);
    let manifest = AssetManifest {
        schema_version: 1,
        asset_manifest_hash: manifest_hash.clone(),
        ui_version: manifest_hash.clone(),
        theme_bootstrap: String::new(),
        assets,
    };
    fs::write(
        dist_dir.join("asset_manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let db = tmp.path().join("hot_reload.db");
    let _store = impromptu_store::open_store_path(&db).unwrap();
    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.frontend_dir = Some(fe_dir);
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let srv = start_server(cfg).await.unwrap();

    let url = format!("/assets/{manifest_hash}/ui/components/omnibox_helpers.js");
    let reply = raw_http(srv.addr(), "GET", &url, &[], None).await;
    assert_eq!(reply.status, 200, "GET {url} returned {}", reply.status);
    assert!(
        is_js_mime(&reply.headers),
        "GET {url} missing JS MIME type:\n{}",
        reply.headers
    );
    assert_eq!(reply.bytes, sentinel);

    srv.shutdown().await;
}
