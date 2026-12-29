use axum::http::{HeaderMap, HeaderValue};
use axum::serve::Listener;
use impromptu_net::{
    authenticate_tailscale_unix_request, TailscaleAccessLevel, TailscaleAuthError,
    TailscaleServeUnixListener, TailscaleUnixPeerCred, TAILSCALE_FUNNEL_HEADER,
    TAILSCALE_USER_LOGIN_HEADER,
};
use serde_json::json;
use std::path::Path;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;

#[cfg(unix)]
async fn current_process_uid() -> u32 {
    let (a, _b) = UnixStream::pair().expect("unix pair");
    a.peer_cred().expect("peer_cred").uid()
}

#[cfg(unix)]
async fn spawn_mock_tailscaled(sock_path: &Path, stop: CancellationToken) {
    let listener = UnixListener::bind(sock_path).expect("bind mock tailscaled");
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = stop.cancelled() => break,
                r = listener.accept() => r,
            };
            let Ok((mut stream, _)) = accepted else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let body = if first_line.contains("addr=100.64.0.10") {
                    json!({
                        "Node": { "ID": 1, "StableID": "node-1", "Name": "alice-phone.ts.net.", "Tags": [] },
                        "UserProfile": { "ID": 10, "LoginName": "alice@example.com", "DisplayName": "Alice" }
                    })
                } else if first_line.contains("addr=100.64.0.20") {
                    json!({
                        "Node": { "ID": 2, "StableID": "node-2", "Name": "bob-phone.ts.net.", "Tags": [] },
                        "UserProfile": { "ID": 20, "LoginName": "bob@example.com", "DisplayName": "Bob" }
                    })
                } else if first_line.contains("addr=100.64.0.30") {
                    json!({
                        "Node": { "ID": 3, "StableID": "node-3", "Name": "ci.ts.net.", "Tags": ["tag:ci"] },
                        "UserProfile": { "ID": 30, "LoginName": "tagged-bot@example.com", "DisplayName": "CI" }
                    })
                } else {
                    json!({
                        "Node": { "ID": 4, "StableID": "node-4", "Name": "stranger.ts.net.", "Tags": [] },
                        "UserProfile": { "ID": 40, "LoginName": "eve@example.com", "DisplayName": "Eve" }
                    })
                };
                let body_str = body.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
}

#[cfg(unix)]
#[tokio::test]
async fn unix_socket_whois_identity_and_fail_closed_guards() {
    let dir = TempDir::new().expect("tempdir");
    let ts_sock = dir.path().join("tailscaled.sock");
    let stop = CancellationToken::new();
    spawn_mock_tailscaled(&ts_sock, stop.clone()).await;

    let my_uid = current_process_uid().await;
    let cred = TailscaleUnixPeerCred {
        uid: my_uid,
        gid: 0,
        pid: None,
    };
    let allow = vec!["alice@example.com".to_string()];
    let ro = vec!["bob@example.com".to_string()];
    let timeout = Duration::from_secs(2);

    // 1. Verified Unix peer + whois maps alice -> Full and bob -> ReadOnly.
    let mut h_alice = HeaderMap::new();
    h_alice.insert("x-forwarded-for", HeaderValue::from_static("100.64.0.10"));
    h_alice.insert(
        TAILSCALE_USER_LOGIN_HEADER,
        HeaderValue::from_static("alice@example.com"),
    );
    let ok_alice = authenticate_tailscale_unix_request(
        Some(cred),
        my_uid,
        &h_alice,
        &ts_sock,
        &allow,
        &ro,
        timeout,
    )
    .await
    .expect("alice auth");
    assert_eq!(ok_alice.identity.login_name, "alice@example.com");
    assert_eq!(ok_alice.access, TailscaleAccessLevel::Full);

    let mut h_bob = HeaderMap::new();
    h_bob.insert("x-forwarded-for", HeaderValue::from_static("100.64.0.20:4321"));
    let ok_bob = authenticate_tailscale_unix_request(
        Some(cred),
        my_uid,
        &h_bob,
        &ts_sock,
        &allow,
        &ro,
        timeout,
    )
    .await
    .expect("bob ro auth");
    assert_eq!(ok_bob.identity.login_name, "bob@example.com");
    assert_eq!(ok_bob.access, TailscaleAccessLevel::ReadOnly);

    // 2. Funnel header is unconditionally rejected.
    let mut h_funnel = h_alice.clone();
    h_funnel.insert(TAILSCALE_FUNNEL_HEADER, HeaderValue::from_static("1"));
    assert_eq!(
        authenticate_tailscale_unix_request(
            Some(cred),
            my_uid,
            &h_funnel,
            &ts_sock,
            &allow,
            &ro,
            timeout
        )
        .await
        .unwrap_err(),
        TailscaleAuthError::FunnelRejected
    );

    // 3. Missing Unix peer_cred (TCP spoof) or wrong UID fails closed.
    assert!(matches!(
        authenticate_tailscale_unix_request(None, my_uid, &h_alice, &ts_sock, &allow, &ro, timeout)
            .await
            .unwrap_err(),
        TailscaleAuthError::UntrustedPeer(_)
    ));
    assert!(matches!(
        authenticate_tailscale_unix_request(
            Some(cred),
            my_uid.saturating_add(1),
            &h_alice,
            &ts_sock,
            &allow,
            &ro,
            timeout
        )
        .await
        .unwrap_err(),
        TailscaleAuthError::UntrustedPeer(_)
    ));

    // 4. Multi-hop X-Forwarded-For rejected.
    let mut h_multi = HeaderMap::new();
    h_multi.insert(
        "x-forwarded-for",
        HeaderValue::from_static("100.64.0.10, 127.0.0.1"),
    );
    assert_eq!(
        authenticate_tailscale_unix_request(
            Some(cred),
            my_uid,
            &h_multi,
            &ts_sock,
            &allow,
            &ro,
            timeout
        )
        .await
        .unwrap_err(),
        TailscaleAuthError::MissingForwardedIp
    );

    // 5. Tagged node rejected.
    let mut h_tag = HeaderMap::new();
    h_tag.insert("x-forwarded-for", HeaderValue::from_static("100.64.0.30"));
    assert_eq!(
        authenticate_tailscale_unix_request(
            Some(cred),
            my_uid,
            &h_tag,
            &ts_sock,
            &["tagged-bot@example.com".to_string()],
            &ro,
            timeout
        )
        .await
        .unwrap_err(),
        TailscaleAuthError::TaggedNodeForbidden
    );

    // 6. Spoofed Tailscale-User-Login mismatching whois rejected.
    let mut h_spoof = HeaderMap::new();
    h_spoof.insert("x-forwarded-for", HeaderValue::from_static("100.64.0.20"));
    h_spoof.insert(
        TAILSCALE_USER_LOGIN_HEADER,
        HeaderValue::from_static("alice@example.com"),
    );
    assert_eq!(
        authenticate_tailscale_unix_request(
            Some(cred),
            my_uid,
            &h_spoof,
            &ts_sock,
            &allow,
            &ro,
            timeout
        )
        .await
        .unwrap_err(),
        TailscaleAuthError::IdentityMismatch
    );

    // 7. User outside allowlist rejected.
    let mut h_eve = HeaderMap::new();
    h_eve.insert("x-forwarded-for", HeaderValue::from_static("100.64.0.99"));
    assert_eq!(
        authenticate_tailscale_unix_request(
            Some(cred),
            my_uid,
            &h_eve,
            &ts_sock,
            &allow,
            &ro,
            timeout
        )
        .await
        .unwrap_err(),
        TailscaleAuthError::UserNotAllowed("eve@example.com".into())
    );

    // 8. TailscaleServeUnixListener binds and accepts verified peer UID.
    let serve_sock = dir.path().join("serve.sock");
    let mut serve_listener =
        TailscaleServeUnixListener::bind(&serve_sock, my_uid).expect("bind serve");
    let client_sock = serve_sock.clone();
    let client_task = tokio::spawn(async move { UnixStream::connect(client_sock).await.unwrap() });
    let (_accepted_stream, peer_cred) = serve_listener.accept().await;
    assert_eq!(peer_cred.uid, my_uid);
    let _ = client_task.await;

    stop.cancel();
}
