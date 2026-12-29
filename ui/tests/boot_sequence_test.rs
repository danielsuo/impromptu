//! `StaticUiHost` boot shell HTML, manifest, and `/api/version` contract tests.

use crate::common::{header_value, json, StaticUi};

#[tokio::test]
async fn boot_shell_html_contract_and_cached_version() {
    let u = StaticUi::start().await;
    let root = u.http("GET", "/", &[], None).await;
    assert_eq!(root.status, 200);
    let body = root.body();
    assert!(body.contains("id=\"imp-root\""));
    assert!(body.contains(&format!("content=\"{}\"", u.hash)));
    let bundle_href = format!("/assets/{}/ui/bundle.css", u.hash);
    let extra_href = format!("/assets/{}/ui/components-extra.css", u.hash);
    let bundle_link =
        format!("<link rel=\"stylesheet\" href=\"{bundle_href}\" data-imp-ui-bundle=\"1\">");
    assert!(body.contains(&bundle_link), "missing bundled stylesheet link: {body}");
    assert!(
        !body.contains(&format!("href=\"{extra_href}\""))
            && !body.contains(&format!("href='{extra_href}'"))
            && !body
                .split("<link")
                .skip(1)
                .any(|seg| seg.split('>').next().is_some_and(|tag| tag.contains("components-extra.css"))),
        "cold boot shell must not eagerly link components-extra.css: {body}"
    );
    for unbundled in ["ui/theme.css", "ui/boot.css"] {
        let legacy_link = format!("<link rel=\"stylesheet\" href=\"/assets/{}/{unbundled}\">", u.hash);
        assert!(
            !body.contains(&legacy_link),
            "cold boot shell must not duplicate unbundled {unbundled} link: {body}"
        );
    }

    let bundle_css = u.http("GET", &bundle_href, &[], None).await;
    assert_eq!(bundle_css.status, 200, "GET {bundle_href} failed");
    assert!(
        header_value(&bundle_css.headers, "content-type")
            .unwrap_or("")
            .contains("text/css"),
        "headers={}",
        bundle_css.headers
    );
    assert!(
        !bundle_css.body().trim().is_empty(),
        "GET {bundle_href} returned empty CSS body"
    );

    let extra_css = u.http("GET", &extra_href, &[], None).await;
    assert_eq!(extra_css.status, 200, "GET {extra_href} failed");
    assert!(
        header_value(&extra_css.headers, "content-type")
            .unwrap_or("")
            .contains("text/css"),
        "headers={}",
        extra_css.headers
    );

    let mf = u.http("GET", "/manifest.webmanifest", &[], None).await;
    assert_eq!(mf.status, 200);
    assert!(
        header_value(&mf.headers, "content-type")
            .unwrap_or("")
            .contains("manifest+json"),
        "headers={}",
        mf.headers
    );
    let ver = u.get_json("/api/version", 200).await;
    assert_eq!(ver["asset_manifest_hash"], json!(u.hash));
    assert_eq!(ver["ui_version"], json!(u.ui_version));
    u.end().await;
}
