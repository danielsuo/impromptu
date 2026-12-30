//! Shared HTTP test helpers for `impromptu_ui_test` submodules.

use agent_test_common::http::raw_http;
use serde_json::Value;
use std::net::SocketAddr;

pub async fn http_send_with_origin(
    addr: SocketAddr,
    method: &str,
    path: &str,
    origin: Option<&str>,
    body: Option<Value>,
) -> (u16, String, String, Option<Value>) {
    let payload = body.map(|v| v.to_string());
    let mut hdrs = Vec::new();
    if let Some(o) = origin {
        hdrs.push(("Origin", o));
    }
    let reply = raw_http(addr, method, path, &hdrs, payload.as_deref()).await;
    let body = reply.body().to_string();
    let parsed = serde_json::from_str::<Value>(&body).ok();
    (reply.status, reply.headers, body, parsed)
}

pub async fn http_send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, String, Option<Value>) {
    let (st, _, b, p) = http_send_with_origin(addr, method, path, None, body).await;
    (st, b, p)
}
