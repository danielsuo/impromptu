//! Regression tests for `task-5891`: fast, crisp, zero-CLS boot sequence across
//! mobile (`390x844`, `443x511`) and desktop (`1440x900`) in Light & Dark themes,
//! including cold, warm, `500ms`-delayed `/api/state`, and HTTP-500 fallback loads.

use crate::common::*;

#[tokio::test]
async fn boot_shell_html_contract_and_cached_version() {
    let u = Ui::start_seeded("boot_shell_contract.db", |_, _| {}, |c| c).await;

    let rz = agent_test_common::http::raw_http(u.addr, "GET", "/readyz", &[], None).await;
    assert_eq!(rz.status, 200);
    let rz_json: serde_json::Value = serde_json::from_str(rz.body()).unwrap();
    let _ui_ver = rz_json["ui_version"].as_str().expect("readyz ui_version");

    let ver_resp = agent_test_common::http::raw_http(u.addr, "GET", "/api/version", &[], None).await;
    assert_eq!(ver_resp.status, 200);
    let ver_json: serde_json::Value = serde_json::from_str(ver_resp.body()).unwrap();
    let mhash = ver_json["asset_manifest_hash"].as_str().expect("asset_manifest_hash");

    let idx = agent_test_common::http::raw_http(u.addr, "GET", "/", &[], None).await;
    assert_eq!(idx.status, 200);
    let html = idx.body();

    let idx2 = agent_test_common::http::raw_http(u.addr, "GET", "/index.html", &[], None).await;
    assert_eq!(idx2.status, 200);
    assert_ne!(html, idx2.body(), "GET / and GET /index.html must mint distinct per-request CSP nonces");
    assert!(
        idx2.body().contains(r#"<div id="imp-root" data-imp-shell="mvp">"#)
            && idx2.body().contains(r#"data-imp-boot-skeleton="1""#),
        "GET /index.html must serve canonical Workbench shell with static boot skeleton"
    );

    let expected_meta = format!("<meta name=\"imp-asset-manifest\" content=\"{mhash}\">");
    assert!(html.contains(&expected_meta), "GET / missing imp-asset-manifest meta: {html}");

    let head_end = html.find("</head>").expect("missing </head>");
    let bootstrap_pos = html.find("<script nonce=\"").expect("missing nonced theme bootstrap");
    let importmap_pos = html.find("<script type=\"importmap\" nonce=\"").expect("missing nonced importmap");
    let bundle_css_pos = html
        .find(&format!("<link rel=\"stylesheet\" href=\"/assets/{mhash}/ui/bundle.css\" data-imp-ui-bundle=\"1\">"))
        .expect("missing bundled ui/bundle.css link");
    let preload_pos = html.find("<link rel=\"modulepreload\" href=\"").expect("missing modulepreload");
    let root_pos = html.find("<div id=\"imp-root\" data-imp-shell=\"mvp\">").expect("missing #imp-root");
    assert!(html.contains("data-imp-boot-skeleton=\"1\""), "missing inline #imp-root boot skeleton");
    let plugins_pos = html
        .find("<script type=\"application/json\" id=\"imp-mvp-plugins\" nonce=\"")
        .expect("missing inline #imp-mvp-plugins");
    let entry_pos = html.find("<script type=\"module\" src=\"").expect("missing module entry");

    assert!(bootstrap_pos < importmap_pos, "zero-FOUC theme bootstrap must precede importmap");
    assert!(importmap_pos < bundle_css_pos, "importmap must precede stylesheet bundle");
    assert!(bundle_css_pos < preload_pos, "stylesheet bundle must precede modulepreload links");
    assert!(preload_pos < head_end, "modulepreload links must stay inside <head>");
    assert!(head_end < root_pos && root_pos < plugins_pos && plugins_pos < entry_pos);
    for lazy_stem in ["canvas_annotator", "diff_view"] {
        assert!(
            !html.contains(lazy_stem),
            "lazy {lazy_stem} must not be eagerly preloaded on GET /"
        );
    }

    let bundle_resp = agent_test_common::http::raw_http(
        u.addr,
        "GET",
        &format!("/assets/{mhash}/ui/bundle.css"),
        &[],
        None,
    )
    .await;
    assert_eq!(bundle_resp.status, 200);
    assert!(
        !bundle_resp.body().contains("imp-diff-view"),
        "ui/bundle.css must not inline lazy diff_view.css"
    );

    let all_resp = agent_test_common::http::raw_http(
        u.addr,
        "GET",
        &format!("/assets/{mhash}/ui/all.css"),
        &[],
        None,
    )
    .await;
    assert_eq!(all_resp.status, 200);
    assert!(
        all_resp.body().contains("@scope (imp-diff-view)"),
        "ui/all.css must include lazy diff_view.css"
    );

    for (rel, mime) in [
        ("ui/components/diff_view.js", "text/javascript"),
        ("ui/components/diff_view.css", "text/css"),
    ] {
        let resp = agent_test_common::http::raw_http(
            u.addr,
            "GET",
            &format!("/assets/{mhash}/{rel}"),
            &[],
            None,
        )
        .await;
        assert_eq!(resp.status, 200, "GET /assets/{mhash}/{rel}");
        let hdrs = resp.headers.to_ascii_lowercase();
        assert!(hdrs.contains("immutable"), "expected immutable cache-control for {rel}: {hdrs}");
        assert!(hdrs.contains(mime), "expected {mime} content-type for {rel}: {hdrs}");
    }

    let mvp_resp = agent_test_common::http::raw_http(u.addr, "GET", "/api/mvp/plugins", &[], None).await;
    assert_eq!(mvp_resp.status, 200);
    let mvp_json: serde_json::Value = serde_json::from_str(mvp_resp.body()).unwrap();
    let ui_assets: Vec<&str> = mvp_json["ui_assets"]
        .as_array()
        .expect("/api/mvp/plugins ui_assets")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    for rel in [
        "ui/components/canvas_annotator.css",
        "ui/components/canvas_annotator.js",
        "ui/components/diff_view.css",
        "ui/components/diff_view.js",
    ] {
        let expected = format!("/assets/{mhash}/{rel}");
        assert!(ui_assets.contains(&expected.as_str()), "offline precache missing {expected}");
    }

    let post_root = agent_test_common::http::raw_http(u.addr, "POST", "/", &[], None).await;
    assert_eq!(post_root.status, 405, "POST / must remain 405 Method Not Allowed");
    let head_root = agent_test_common::http::raw_http(u.addr, "HEAD", "/", &[], None).await;
    assert!(head_root.status == 200 && head_root.bytes.is_empty());

    let gr = agent_test_common::http::raw_http(u.addr, "GET", "/guardrails", &[], None).await;
    assert_eq!(gr.status, 303, "GET /guardrails must redirect to /?view=guardrails");
    assert!(
        gr.headers.to_ascii_lowercase().contains("location: /?view=guardrails\r\n"),
        "unexpected /guardrails headers: {}",
        gr.headers
    );

    let gal = agent_test_common::http::raw_http(u.addr, "GET", "/components", &[], None).await;
    assert_eq!(gal.status, 404, "legacy /components route must stay retired (use /__gallery)");

    u.end().await;
}

