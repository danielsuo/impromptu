//! Smoke tests for `StaticUiHost` and `Ui` preset address-slot / auto-start semantics.

use crate::impromptu_ui_common::http_send;
use axum::body::Bytes;
use impromptu_ui::static_host::{StaticUiConfig, StaticUiHost};
use impromptu_ui::{ServerConfig, Ui};
use serde_json::json;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

#[tokio::test]
async fn static_host_smoke_and_ui_preset_addr_slot() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let slot = Arc::new(Mutex::new(None));
    let preset = Ui::new(ServerConfig::new("store.db")).with_addr_slot(Arc::clone(&slot));
    assert!(preset.is_auto_start());
    assert!(!Ui::auto_disabled().is_auto_start());
    assert_eq!(preset.url(), None);

    let host = StaticUiHost::builder(StaticUiConfig::default())
        .embedded_asset("index.html", Bytes::from_static(b"<!doctype html><title>Impromptu</title>"))
        .build()
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    *slot.lock().unwrap() = Some(addr);
    assert_eq!(preset.url(), Some(format!("http://{addr}")));

    let task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            host.router().into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let (st, _, parsed) = http_send(addr, "GET", "/healthz", None).await;
    assert_eq!(st, 200);
    assert_eq!(parsed.unwrap()["ok"], json!(true));
    let (st_mvp, _, mvp) = http_send(addr, "GET", "/api/mvp/plugins", None).await;
    assert_eq!(st_mvp, 200);
    assert!(mvp.unwrap()["enabled"].is_array());
    task.abort();
}
