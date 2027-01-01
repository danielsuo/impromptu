//! `agents/sandbox_status` RPC and re-export parity tests for
//! `impromptu_agents::shell_sandbox` (canonical sandbox tests live in
//! `packages/permissions/tests/sandbox_test.rs`).

#![forbid(unsafe_code)]

use impromptu_agents::shell_sandbox::{probe_availability, SandboxProfile};
use impromptu_agents::{plugin_builder, ShellSandboxStatus, METHOD_AGENTS_SANDBOX_STATUS};
use impromptu_core::plugin::METHOD_PLUGIN_HELLO;
use serde_json::{json, Value};
use std::any::TypeId;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[test]
fn shell_sandbox_reexports_canonical_permissions_types() {
    assert_eq!(
        TypeId::of::<SandboxProfile>(),
        TypeId::of::<impromptu_permissions::sandbox::SandboxProfile>(),
    );
    assert_eq!(
        TypeId::of::<ShellSandboxStatus>(),
        TypeId::of::<impromptu_permissions::sandbox::ShellSandboxStatus>(),
    );
}

#[tokio::test]
async fn agents_sandbox_status_rpc_reports_probed_availability() {
    let expected = ShellSandboxStatus::from(probe_availability());
    let builder = plugin_builder().expect("plugin_builder");
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (srv_r, srv_w) = tokio::io::split(server_io);
    let srv = tokio::spawn(async move { builder.serve_io(srv_r, srv_w).await });
    let (cli_r, mut cli_w) = tokio::io::split(client_io);
    let mut lines = BufReader::new(cli_r).lines();

    let mut replies = Vec::new();
    for req in [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": METHOD_PLUGIN_HELLO,
            "params": {
                "rpc_version": 1,
                "agent_id": "ui-plugin-host",
                "host": { "principal": "human:owner" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": METHOD_AGENTS_SANDBOX_STATUS,
            "params": {}
        }),
    ] {
        let mut wire = serde_json::to_string(&req).unwrap();
        wire.push('\n');
        cli_w.write_all(wire.as_bytes()).await.unwrap();
        cli_w.flush().await.unwrap();
        let line = lines.next_line().await.unwrap().unwrap();
        replies.push(serde_json::from_str::<Value>(&line).unwrap());
    }

    assert!(
        replies[0].get("error").is_none(),
        "hello failed: {}",
        replies[0]
    );
    assert!(
        replies[1].get("error").is_none(),
        "sandbox_status failed: {}",
        replies[1]
    );
    let got: ShellSandboxStatus =
        serde_json::from_value(replies[1]["result"].clone()).expect("decode ShellSandboxStatus");
    assert_eq!(got, expected);

    drop(cli_w);
    drop(lines);
    tokio::time::timeout(std::time::Duration::from_secs(10), srv)
        .await
        .expect("server shutdown timeout")
        .expect("join server")
        .expect("serve_io");
}
