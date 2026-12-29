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
    assert!(body.contains(&format!("/assets/{}/ui/theme.css", u.hash)));
    assert!(body.contains(&format!("/assets/{}/ui/boot.css", u.hash)));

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
