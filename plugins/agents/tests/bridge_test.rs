//! Hermetic integration tests for the loopback-only attenuated `impromptu` MCP server
//! ([`impromptu_agents::mcp_bridge`]), non-clobbering ephemeral hook bridge
//! ([`impromptu_agents::hook_bridge`]), durable `cron_trigger_*` wake-and-resume, single-gate
//! [`DoorClass`] + Inbox enforcement, `core::redact` scrubbing, and deterministic teardown on
//! `Close`, runtime crash, coordinator `Drop`, and stale-directory recovery.

use async_trait::async_trait;
use impromptu_agents::wire::{
    AgentCapabilities, AgentEvent, AgentRuntimeDescriptor, AgentSessionSpec, AgentToolPolicy,
    CancelReason, DefaultAgentPreset, DoorClass, EmptyParams, InteractionDecision, McpMountSpec,
    McpMountTransport, RuntimeSessionHandle, SessionBridgeRefs, SessionIsolation, SessionOpenMode,
    SessionStatus, SteerInput, TurnCompletionStatus, TurnInput,
};
use impromptu_agents::{
    constant_time_token_eq, generate_session_token, is_forbidden_mcp_capability,
    is_forbidden_mcp_tool, read_loopback_mcp_bearer_token, register_agent_schemas_on_store,
    send_hook_callback, send_raw_hook_callback, AgentCoordinator, AgentEventSink, AgentRuntime,
    AgentsConfigSet, CoordinatorBridgeConfig, CreateSessionRequest, CronTriggerStatus,
    ForkSessionRequest, HookDecision, HookDispatcher, HookEventKind, McpBridgeDescriptor,
    McpToolRegistry, McpToolSpec, McpWaitingHandler, PlannedWaitOps, ResumeSessionRequest,
    SessionBridgeDescriptors,
    EDGE_DERIVED_FROM, EDGE_RELATES_TO, FORBIDDEN_MCP_CAPABILITIES, FORBIDDEN_MCP_TOOLS,
    IMPROMPTU_MCP_MOUNT_NAME, JSONRPC_INVALID_PARAMS, JSONRPC_INVALID_REQUEST,
    JSONRPC_METHOD_NOT_FOUND, JSONRPC_PARSE_ERROR, JSONRPC_PERMISSION_DENIED,
    MCP_PROTOCOL_VERSION_2025, MCP_SESSION_ID_HEADER,
};
use impromptu_agents::mcp_bridge::MAX_MCP_BEARER_TOKEN_BYTES;
use impromptu_core::redact::REDACTED;
use impromptu_core::{Context, Func, Output};
use impromptu_store::{
    host_protected_writes_rules, in_memory_store, verify_delegated_tag_token, Caller, NodePutReq,
    ProtectedWrites, Store,
};
use impromptu_turn::tools::{ContextToolExt, FuncToolExt};
use impromptu_turn::DoorClass as TurnDoorClass;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

#[derive(Clone)]
struct RecordedOpen {
    spec: AgentSessionSpec,
    bridges: SessionBridgeDescriptors,
    sink: AgentEventSink,
}

#[derive(Clone)]
struct RecordedTurn {
    runtime_session_id: String,
    input: TurnInput,
}

struct FakeCliRuntime {
    descriptor: AgentRuntimeDescriptor,
    next_id: AtomicU64,
    opens: Mutex<Vec<RecordedOpen>>,
    turns: Mutex<Vec<RecordedTurn>>,
    closed: Mutex<Vec<String>>,
    sinks: Mutex<BTreeMap<String, AgentEventSink>>,
    auto_complete_turns: Mutex<bool>,
    fail_open: Mutex<Option<String>>,
}

impl FakeCliRuntime {
    fn new(runtime_id: &str, default_caps: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            descriptor: AgentRuntimeDescriptor {
                runtime_id: runtime_id.into(),
                display_name: format!("Fake {runtime_id}"),
                provider_family: "acme_ai".into(),
                runtime_version: Some("1.0.0".into()),
                capabilities: AgentCapabilities {
                    interactive_permissions: true,
                    interactive_questions: true,
                    interactive_elicitation: true,
                    resume: true,
                    fork: true,
                    steer: true,
                    cancel: true,
                    revert: true,
                    mcp_attach: true,
                    hooks: true,
                    subagents: true,
                    live_usage: true,
                    live_quota: true,
                },
                config_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {}
                }),
                default_config: json!({}),
                default_preset: DefaultAgentPreset {
                    agent_id: runtime_id.into(),
                    display_name: Some(format!("Default {runtime_id} profile")),
                    model: Some("acme-pro".into()),
                    effort: Some("high".into()),
                    mcp_capabilities: default_caps.iter().map(|s| (*s).to_string()).collect(),
                    system_prompt_append: None,
                    isolation: SessionIsolation::Shared,
                    tool_policy: AgentToolPolicy::default(),
                },
            },
            next_id: AtomicU64::new(1),
            opens: Mutex::new(Vec::new()),
            turns: Mutex::new(Vec::new()),
            closed: Mutex::new(Vec::new()),
            sinks: Mutex::new(BTreeMap::new()),
            auto_complete_turns: Mutex::new(true),
            fail_open: Mutex::new(None),
        })
    }

    fn set_auto_complete(&self, auto: bool) {
        *self.auto_complete_turns.lock().unwrap() = auto;
    }

    fn set_fail_open(&self, err: Option<&str>) {
        *self.fail_open.lock().unwrap() = err.map(ToOwned::to_owned);
    }

    fn last_open(&self) -> RecordedOpen {
        self.opens
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("at least one open_session recorded")
    }

    fn turns(&self) -> Vec<RecordedTurn> {
        self.turns.lock().unwrap().clone()
    }

    fn sink_for(&self, rsid: &str) -> AgentEventSink {
        self.sinks
            .lock()
            .unwrap()
            .get(rsid)
            .cloned()
            .expect("sink exists")
    }
}

#[async_trait]
impl AgentRuntime for FakeCliRuntime {
    fn descriptor(&self) -> &AgentRuntimeDescriptor {
        &self.descriptor
    }

    async fn open_session(
        &self,
        spec: AgentSessionSpec,
        sink: AgentEventSink,
    ) -> Result<RuntimeSessionHandle, String> {
        let bridges = SessionBridgeDescriptors {
            mcp: sink.mcp_bridge().cloned(),
            hook: sink.hook_bridge().cloned(),
        };
        let rsid = match &spec.open_mode {
            SessionOpenMode::Resume { runtime_session_id } => runtime_session_id.clone(),
            SessionOpenMode::Create | SessionOpenMode::Fork { .. } => format!(
                "{}-native-{}",
                self.descriptor.runtime_id,
                self.next_id.fetch_add(1, Ordering::Relaxed)
            ),
        };
        self.opens.lock().unwrap().push(RecordedOpen {
            spec,
            bridges,
            sink: sink.clone(),
        });
        if let Some(err) = self.fail_open.lock().unwrap().clone() {
            return Err(err);
        }
        self.sinks.lock().unwrap().insert(rsid.clone(), sink);
        Ok(RuntimeSessionHandle {
            runtime_session_id: rsid,
            resolved_model: None,
            resolved_account_id: None,
            initial_checkpoint: None,
        })
    }

    async fn start_turn(&self, runtime_session_id: &str, input: TurnInput) -> Result<(), String> {
        self.turns.lock().unwrap().push(RecordedTurn {
            runtime_session_id: runtime_session_id.to_string(),
            input: input.clone(),
        });
        if *self.auto_complete_turns.lock().unwrap() {
            let sink = self.sink_for(runtime_session_id);
            let tid = input.turn_id.clone();
            let reply = format!("ack: {}", input.prompt);
            tokio::spawn(async move {
                let _ = sink
                    .emit(
                        Some(&tid),
                        AgentEvent::TurnCompleted {
                            turn_id: tid.clone(),
                            status: TurnCompletionStatus::Completed,
                            message: Some(reply),
                            stop_reason: Some("end_turn".into()),
                            error: None,
                            usage: None,
                            checkpoint: None,
                        },
                    )
                    .await;
            });
        }
        Ok(())
    }

    async fn steer_turn(&self, _rsid: &str, _input: SteerInput) -> Result<(), String> {
        Ok(())
    }

    async fn cancel_turn(&self, _rsid: &str, _reason: CancelReason) -> Result<(), String> {
        Ok(())
    }

    async fn reply_interaction(
        &self,
        _rsid: &str,
        _decision: InteractionDecision,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn close_session(&self, runtime_session_id: &str) -> Result<(), String> {
        self.closed
            .lock()
            .unwrap()
            .push(runtime_session_id.to_string());
        Ok(())
    }
}

fn http_client() -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("build loopback reqwest client")
}

fn make_store() -> Arc<Store> {
    let store = Arc::new(in_memory_store());
    register_agent_schemas_on_store(&store).expect("register schemas");
    store
}

fn make_coordinator(
    store: Arc<Store>,
    rt: Arc<FakeCliRuntime>,
    toml_cfg: &str,
    runtime_root: &Path,
    mut customize: impl FnMut(&mut CoordinatorBridgeConfig),
) -> AgentCoordinator {
    let mut bridges = CoordinatorBridgeConfig {
        runtime_root: Some(runtime_root.to_path_buf()),
        ..Default::default()
    };
    customize(&mut bridges);
    let coord = AgentCoordinator::with_bridge_config(
        store,
        Caller::agent("agents").unwrap(),
        AgentsConfigSet::default(),
        bridges,
    )
    .expect("build coordinator");
    coord.register_runtime(rt).expect("register runtime");
    if !toml_cfg.trim().is_empty() {
        let cfg = AgentsConfigSet::from_toml_str(toml_cfg).expect("valid config toml");
        coord.apply_config(cfg).expect("apply config");
    }
    coord
}

fn file_mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap_or_else(|e| panic!("stat {}: {e}", path.display()))
        .permissions()
        .mode()
        & 0o777
}

async fn mcp_post(client: &Client, desc: &McpBridgeDescriptor, body: Value) -> (StatusCode, Value) {
    let resp = client
        .post(&desc.endpoint_url)
        .bearer_auth(desc.bearer_token())
        .json(&body)
        .send()
        .await
        .expect("loopback POST");
    let status = resp.status();
    let val = resp.json::<Value>().await.unwrap_or(Value::Null);
    (status, val)
}

async fn mcp_list_tools(client: &Client, desc: &McpBridgeDescriptor) -> Vec<String> {
    let (status, body) = mcp_post(
        client,
        desc,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tools/list response: {body}");
    body["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|t| t["name"].as_str().expect("tool name").to_string())
        .collect()
}

async fn mcp_call_raw(
    client: &Client,
    desc: &McpBridgeDescriptor,
    tool: &str,
    arguments: Value,
) -> Value {
    let (status, body) = mcp_post(
        client,
        desc,
        json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "tools/call",
            "params": { "name": tool, "arguments": arguments }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tools/call {tool}: {body}");
    body
}

async fn mcp_call_ok(
    client: &Client,
    desc: &McpBridgeDescriptor,
    tool: &str,
    arguments: Value,
) -> Value {
    let body = mcp_call_raw(client, desc, tool, arguments).await;
    assert!(
        body.get("error").is_none(),
        "unexpected JSON-RPC error calling {tool}: {body}"
    );
    assert_ne!(
        body["result"]["isError"],
        json!(true),
        "unexpected MCP isError calling {tool}: {body}"
    );
    let structured = body["result"]["structuredContent"].clone();
    assert!(
        structured.is_object(),
        "expected object structuredContent for {tool}: {body}"
    );
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .expect("text content block");
    let parsed_text: Value = serde_json::from_str(text).expect("valid JSON text block");
    assert_eq!(parsed_text, structured);
    structured
}

async fn wait_for_pending_inbox(coord: &AgentCoordinator, session_id: &str) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let pending = coord.inbox_broker().pending_for_session(session_id);
        if let Some(first) = pending.first() {
            return first.interaction_id.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for pending Inbox item on {session_id}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn loopback_mcp_strict_bind_constant_time_bearer_auth_and_revocation() {
    let tmp = TempDir::new().unwrap();
    let rt_root = tmp.path().join("rt");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    // Unit-level constant-time token invariants: 256-bit hex tokens, unique, exact match only.
    let tok_a = generate_session_token().unwrap();
    let tok_b = generate_session_token().unwrap();
    assert_eq!(tok_a.len(), 64);
    assert_ne!(tok_a, tok_b);
    assert!(constant_time_token_eq(&tok_a, &tok_a));
    assert!(!constant_time_token_eq(&tok_a, &tok_b));
    assert!(!constant_time_token_eq(&tok_a, ""));
    assert!(!constant_time_token_eq(&tok_a, &tok_a[..63]));
    assert!(!constant_time_token_eq(&tok_a, &format!("{tok_a}0")));

    let store = make_store();
    let rt = FakeCliRuntime::new("alpha", &["store"]);
    let coord = make_coordinator(store, rt.clone(), "", &rt_root, |_| {});

    let s1 = coord
        .create_session(CreateSessionRequest::new("alpha", work.to_str().unwrap()))
        .await
        .unwrap();
    let open1 = rt.last_open();
    let desc1 = open1.bridges.mcp.expect("MCP bridge attached on create");
    assert_eq!(
        coord.session_bridges(&s1.session_id).unwrap().mcp.as_ref(),
        Some(&desc1)
    );

    // 1. Strict 127.0.0.1:<ephemeral> bind (never 0.0.0.0 / unspecified).
    assert_eq!(desc1.listen_addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert!(!desc1.listen_addr.ip().is_unspecified());
    assert_ne!(desc1.listen_addr.port(), 0);
    assert_eq!(
        desc1.endpoint_url,
        format!("http://127.0.0.1:{}/mcp", desc1.listen_addr.port())
    );
    assert_eq!(desc1.bearer_token().len(), 64);

    // 2. Ephemeral permissions (0700 dir, 0600 files) & zero token leaks in Debug / AgentSessionSpec.
    assert!(desc1.runtime_dir.starts_with(&rt_root));
    assert_eq!(file_mode(&desc1.runtime_dir), 0o700);
    assert_eq!(file_mode(&desc1.token_file), 0o600);
    assert_eq!(file_mode(&desc1.mcp_config_path), 0o600);
    assert_eq!(
        std::fs::read_to_string(&desc1.token_file).unwrap(),
        desc1.bearer_token()
    );
    let mcp_cfg_raw = std::fs::read_to_string(&desc1.mcp_config_path).unwrap();
    let mcp_cfg: Value = serde_json::from_str(&mcp_cfg_raw).unwrap();
    assert_eq!(
        mcp_cfg["mcpServers"][IMPROMPTU_MCP_MOUNT_NAME]["url"],
        desc1.endpoint_url
    );
    assert!(
        !mcp_cfg_raw.contains(desc1.bearer_token()),
        "mcp.json references 0600 token_file rather than embedding raw token: {mcp_cfg_raw}"
    );
    let dbg = format!("{desc1:?}");
    assert!(dbg.contains(REDACTED));
    assert!(!dbg.contains(desc1.bearer_token()));
    let spec_dbg = format!("{:?}", open1.spec);
    assert!(!spec_dbg.contains(desc1.bearer_token()));
    assert_eq!(open1.spec.mcp_mounts.len(), 1);
    assert_eq!(open1.spec.mcp_mounts[0].name, IMPROMPTU_MCP_MOUNT_NAME);
    assert!(open1.spec.mcp_mounts[0].has_bearer_auth);
    assert_eq!(
        open1.spec.mcp_mounts[0].transport,
        McpMountTransport::StreamableHttp {
            url: desc1.endpoint_url.clone()
        }
    );

    // Open a second session to verify per-session ephemeral port + cross-session 401 isolation.
    let s2 = coord
        .create_session(CreateSessionRequest::new("alpha", work.to_str().unwrap()))
        .await
        .unwrap();
    let desc2 = rt.last_open().bridges.mcp.unwrap();
    assert_ne!(desc1.listen_addr.port(), desc2.listen_addr.port());
    assert_ne!(desc1.bearer_token(), desc2.bearer_token());

    let client = http_client();
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION_2025,
            "capabilities": {},
            "clientInfo": { "name": "fake-cli", "version": "1.0" }
        }
    });

    // 3. Missing, malformed, 1-bit flipped, wrong-length, and cross-session tokens -> 401.
    let mut flipped = desc1.bearer_token().as_bytes().to_vec();
    flipped[63] = if flipped[63] == b'0' { b'1' } else { b'0' };
    let flipped = String::from_utf8(flipped).unwrap();
    let bad_headers: Vec<Option<String>> = vec![
        None,
        Some(String::new()),
        Some("Bearer".into()),
        Some("Bearer   ".into()),
        Some(format!("Basic {}", desc1.bearer_token())),
        Some(format!("Bearer {flipped}")),
        Some(format!("Bearer {}", &desc1.bearer_token()[..63])),
        Some(format!("Bearer {}a", desc1.bearer_token())),
        Some(format!("Bearer {}", desc2.bearer_token())),
    ];
    for hdr in bad_headers {
        let mut rb = client.post(&desc1.endpoint_url).json(&init_req);
        if let Some(ref v) = hdr {
            rb = rb.header("Authorization", v);
        }
        let resp = rb.send().await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "header {hdr:?} must fail with 401"
        );
        assert!(
            resp.headers()
                .get("www-authenticate")
                .and_then(|h| h.to_str().ok())
                .is_some_and(|v| v.starts_with("Bearer")),
            "expected Bearer WWW-Authenticate challenge"
        );
    }
    // GET and DELETE without valid token must also return 401.
    assert_eq!(
        client
            .get(&desc1.endpoint_url)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .delete(&desc1.endpoint_url)
            .bearer_auth(desc2.bearer_token())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // DNS-rebinding Origin guard: non-loopback Origin -> 403; loopback Origin -> 200.
    let evil_origin = client
        .post(&desc1.endpoint_url)
        .bearer_auth(desc1.bearer_token())
        .header("Origin", "https://attacker.example")
        .json(&init_req)
        .send()
        .await
        .unwrap();
    assert_eq!(evil_origin.status(), StatusCode::FORBIDDEN);

    // 4. Valid bearer token -> full MCP initialize + notifications/initialized + ping + protocol errors.
    let ok_init = client
        .post(&desc1.endpoint_url)
        .bearer_auth(desc1.bearer_token())
        .header("Origin", "http://127.0.0.1")
        .json(&init_req)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_init.status(), StatusCode::OK);
    let mcp_sid = ok_init
        .headers()
        .get(MCP_SESSION_ID_HEADER)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(!mcp_sid.is_empty());
    let init_body: Value = ok_init.json().await.unwrap();
    assert_eq!(
        init_body["result"]["protocolVersion"],
        MCP_PROTOCOL_VERSION_2025
    );
    assert_eq!(
        init_body["result"]["serverInfo"]["name"],
        IMPROMPTU_MCP_MOUNT_NAME
    );

    // MCP protocolVersion negotiation: newer Streamable HTTP clients receive our latest supported
    // version (2025-03-26), while explicit 2024-11-05 stays on 2024-11-05.
    for (requested, expected) in [
        ("2025-06-18", MCP_PROTOCOL_VERSION_2025),
        ("2025-11-25", MCP_PROTOCOL_VERSION_2025),
        ("2024-11-05", "2024-11-05"),
    ] {
        let mut req = init_req.clone();
        req["params"]["protocolVersion"] = json!(requested);
        let resp = client
            .post(&desc1.endpoint_url)
            .bearer_auth(desc1.bearer_token())
            .json(&req)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "requested {requested}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(
            body["result"]["protocolVersion"], expected,
            "requested {requested}"
        );
    }

    // Forged Mcp-Session-Id rejected with 404.
    let bad_mcp_sid = client
        .post(&desc1.endpoint_url)
        .bearer_auth(desc1.bearer_token())
        .header(MCP_SESSION_ID_HEADER, "forged-session")
        .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_mcp_sid.status(), StatusCode::NOT_FOUND);

    // Notification returns 202 Accepted; ping returns {}.
    let notif = client
        .post(&desc1.endpoint_url)
        .bearer_auth(desc1.bearer_token())
        .header(MCP_SESSION_ID_HEADER, &mcp_sid)
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .send()
        .await
        .unwrap();
    assert_eq!(notif.status(), StatusCode::ACCEPTED);
    let (ping_st, ping_val) = mcp_post(
        &client,
        &desc1,
        json!({ "jsonrpc": "2.0", "id": 3, "method": "ping" }),
    )
    .await;
    assert_eq!(ping_st, StatusCode::OK);
    assert_eq!(ping_val["result"], json!({}));

    // Parse error, invalid request, unknown method, invalid params.
    let malformed: Value = client
        .post(&desc1.endpoint_url)
        .bearer_auth(desc1.bearer_token())
        .header("content-type", "application/json")
        .body("{not-json")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(malformed["error"]["code"], JSONRPC_PARSE_ERROR);
    let (_, bad_ver) = mcp_post(
        &client,
        &desc1,
        json!({ "jsonrpc": "1.0", "id": 4, "method": "ping" }),
    )
    .await;
    assert_eq!(bad_ver["error"]["code"], JSONRPC_INVALID_REQUEST);
    let (_, no_method) = mcp_post(
        &client,
        &desc1,
        json!({ "jsonrpc": "2.0", "id": 5, "method": "resources/subscribe" }),
    )
    .await;
    assert_eq!(no_method["error"]["code"], JSONRPC_METHOD_NOT_FOUND);
    let (_, bad_args) = mcp_post(
        &client,
        &desc1,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": { "name": "node_get", "arguments": { "unknown_field": 1 } }
        }),
    )
    .await;
    assert_eq!(bad_args["error"]["code"], JSONRPC_INVALID_PARAMS);

    // 5. Closing session 1 immediately revokes its token, shuts down its listener, and removes all
    // temp files while leaving session 2 unaffected.
    coord.close_session(&s1.session_id).await.unwrap();
    assert!(coord.session_bridges(&s1.session_id).is_none());
    assert!(!desc1.token_file.exists());
    assert!(!desc1.mcp_config_path.exists());
    assert!(!desc1.runtime_dir.exists());
    match client
        .post(&desc1.endpoint_url)
        .bearer_auth(desc1.bearer_token())
        .json(&json!({ "jsonrpc": "2.0", "id": 7, "method": "ping" }))
        .send()
        .await
    {
        Err(_) => {}
        Ok(resp) => assert_eq!(resp.status(), StatusCode::UNAUTHORIZED),
    }

    // Session 2 remains live until closed.
    assert!(!mcp_list_tools(&client, &desc2).await.is_empty());
    coord.close_session(&s2.session_id).await.unwrap();
    assert!(!desc2.runtime_dir.exists());
}

#[tokio::test]
async fn capability_allowlist_fail_closed_hot_reload_and_zero_fs_shell_duplication() {
    let tmp = TempDir::new().unwrap();
    let rt_root = tmp.path().join("rt");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    // 1. Structural config & registry rejection of every forbidden fs/shell capability and tool.
    for cap in FORBIDDEN_MCP_CAPABILITIES {
        assert!(is_forbidden_mcp_capability(cap));
        let bad_global =
            format!("[plugins.agents]\nallowed_mcp_capabilities = [\"store\", {cap:?}]\n");
        assert!(
            AgentsConfigSet::from_toml_str(&bad_global).is_err(),
            "global allowlist must reject {cap}"
        );
        let bad_agent =
            format!("[agents.bad]\nruntime = \"alpha\"\nmcp_capabilities = [{cap:?}]\n");
        let tmp_coord =
            AgentCoordinator::new(make_store(), Caller::agent("agents").unwrap()).unwrap();
        tmp_coord
            .register_runtime(FakeCliRuntime::new("alpha", &["store"]))
            .unwrap();
        assert!(
            tmp_coord
                .apply_config(AgentsConfigSet::from_toml_str(&bad_agent).unwrap())
                .is_err(),
            "agent profile composition must reject {cap}"
        );
        assert!(McpToolSpec::new(
            "custom_helper",
            *cap,
            "must fail",
            DoorClass::Read,
            json!({"type": "object"}),
            |_ctx, _args| async { Ok(json!({})) },
        )
        .is_err());
    }
    let reg = McpToolRegistry::default();
    for tool in FORBIDDEN_MCP_TOOLS {
        assert!(is_forbidden_mcp_tool(tool));
        assert!(McpToolSpec::new(
            *tool,
            "store",
            "must fail",
            DoorClass::Read,
            json!({"type": "object"}),
            |_ctx, _args| async { Ok(json!({})) },
        )
        .is_err());
    }
    // Context-bridged tools also reject fs/shell while accepting legitimate host capability tools.
    let mut host_ctx = Context::new();
    host_ctx.tool(Func::tool_typed_with_door(
        "read_file",
        "read file",
        TurnDoorClass::Read,
        |_: EmptyParams, _inp| async {
            Ok(Output {
                value: json!({}),
                ..Default::default()
            })
        },
    ));
    host_ctx.tool(Func::tool_typed_with_door(
        "workspace_custom_ping",
        "ping workspace",
        TurnDoorClass::Read,
        |_: EmptyParams, _inp| async {
            Ok(Output {
                value: json!({"pong": true}),
                ..Default::default()
            })
        },
    ));
    assert!(reg
        .register_context_tools(
            &host_ctx,
            &BTreeMap::from([("read_file".into(), "store".into())]),
        )
        .is_err());
    assert_eq!(
        reg.register_context_tools(
            &host_ctx,
            &BTreeMap::from([("workspace_custom_ping".into(), "workspace".into())]),
        )
        .unwrap(),
        1
    );

    // 2. Per-agent allowlist scoping over live HTTP.
    let toml_cfg = r#"
[plugins.agents]
allowed_mcp_capabilities = ["cron", "diff", "knowledge", "store", "swarm", "tasks", "workspace"]

[agents.narrow]
runtime = "alpha"
mcp_capabilities = ["store", "tasks"]

[agents.zero]
runtime = "alpha"
mcp_capabilities = []

[agents.full]
runtime = "alpha"
mcp_capabilities = ["cron", "diff", "knowledge", "store", "swarm", "tasks", "workspace"]
"#;
    let store = make_store();
    let rt = FakeCliRuntime::new("alpha", &["store"]);
    let coord = make_coordinator(store, rt.clone(), toml_cfg, &rt_root, |b| {
        b.mcp_registry = reg.clone();
    });
    let client = http_client();

    // Narrow session: ONLY store + tasks tools advertised; all others & all fs/shell fail closed (-32601).
    let narrow = coord
        .create_session(CreateSessionRequest::new("narrow", work.to_str().unwrap()))
        .await
        .unwrap();
    let narrow_mcp = rt.last_open().bridges.mcp.unwrap();
    let narrow_tools: BTreeSet<String> = mcp_list_tools(&client, &narrow_mcp)
        .await
        .into_iter()
        .collect();
    assert!(narrow_tools.contains("node_put"));
    assert!(narrow_tools.contains("store_search"));
    assert!(narrow_tools.contains("task_create"));
    for disallowed in [
        "cron_trigger_upsert",
        "cron_trigger_list",
        "diff_ingest_snapshot",
        "diff_review",
        "knowledge_create",
        "workspace_create",
        "workspace_custom_ping",
        "store_reply",
        "swarm_spawn_session",
        "read_file",
        "write_file",
        "edit_file",
        "list_dir",
        "glob",
        "grep",
        "bash",
        "shell",
        "exec",
        "run_shell_command",
    ] {
        assert!(
            !narrow_tools.contains(disallowed),
            "{disallowed} must not be advertised to narrow session"
        );
        let resp = mcp_call_raw(&client, &narrow_mcp, disallowed, json!({})).await;
        assert_eq!(
            resp["error"]["code"], JSONRPC_METHOD_NOT_FOUND,
            "calling {disallowed} must fail closed with -32601: {resp}"
        );
    }

    // Full session: all 7 opt-in capabilities exposed, including bridged context tool, STILL zero fs/shell.
    let full = coord
        .create_session(CreateSessionRequest::new("full", work.to_str().unwrap()))
        .await
        .unwrap();
    let full_mcp = rt.last_open().bridges.mcp.unwrap();
    let full_tools: BTreeSet<String> = mcp_list_tools(&client, &full_mcp)
        .await
        .into_iter()
        .collect();
    for expected in [
        "cron_trigger_upsert",
        "node_put",
        "store_search",
        "knowledge_create",
        "task_create",
        "diff_ingest_snapshot",
        "diff_review",
        "workspace_create",
        "workspace_custom_ping",
        "store_reply",
        "swarm_spawn_session",
    ] {
        assert!(full_tools.contains(expected), "missing {expected}");
    }
    for forbidden in FORBIDDEN_MCP_TOOLS {
        assert!(
            !full_tools.contains(*forbidden),
            "forbidden tool {forbidden} leaked into full tools/list"
        );
        let resp = mcp_call_raw(&client, &full_mcp, forbidden, json!({})).await;
        assert_eq!(resp["error"]["code"], JSONRPC_METHOD_NOT_FOUND);
    }
    let pong = mcp_call_ok(&client, &full_mcp, "workspace_custom_ping", json!({})).await;
    assert_eq!(pong["pong"], true);

    // Zero-capability session with explicit bridge enabled: empty tools/list, every call -32601.
    let mut zero_req = CreateSessionRequest::new("zero", work.to_str().unwrap());
    zero_req.enable_mcp_bridge = Some(true);
    let zero = coord.create_session(zero_req).await.unwrap();
    let zero_mcp = rt.last_open().bridges.mcp.unwrap();
    assert!(mcp_list_tools(&client, &zero_mcp).await.is_empty());
    let zero_call = mcp_call_raw(&client, &zero_mcp, "node_query", json!({})).await;
    assert_eq!(zero_call["error"]["code"], JSONRPC_METHOD_NOT_FOUND);

    // Per-agent `mcp_capabilities` tightening (without changing global allowlist) also attenuates live bridge.
    let agent_only_tightened = AgentsConfigSet::from_toml_str(
        r#"
[plugins.agents]
allowed_mcp_capabilities = ["store", "tasks", "cron"]

[agents.narrow]
runtime = "alpha"
mcp_capabilities = ["store"]
"#,
    )
    .unwrap();
    coord.apply_config(agent_only_tightened).unwrap();
    let per_agent_tools: BTreeSet<String> = mcp_list_tools(&client, &narrow_mcp)
        .await
        .into_iter()
        .collect();
    assert!(per_agent_tools.contains("node_put"));
    assert!(!per_agent_tools.contains("task_create"));

    // Hot config reload tightening `plugins.agents.allowed_mcp_capabilities` attenuates live bridge immediately.
    let tightened = AgentsConfigSet::from_toml_str(
        r#"
[plugins.agents]
allowed_mcp_capabilities = ["store"]

[agents.narrow]
runtime = "alpha"
mcp_capabilities = ["store"]
"#,
    )
    .unwrap();
    coord.apply_config(tightened).unwrap();
    let after_reload: BTreeSet<String> = mcp_list_tools(&client, &narrow_mcp)
        .await
        .into_iter()
        .collect();
    assert!(after_reload.contains("node_put"));
    assert!(!after_reload.contains("task_create"));
    let denied_task = mcp_call_raw(
        &client,
        &narrow_mcp,
        "task_create",
        json!({ "title": "blocked after reload" }),
    )
    .await;
    assert_eq!(denied_task["error"]["code"], JSONRPC_METHOD_NOT_FOUND);

    for sid in [&narrow.session_id, &full.session_id, &zero.session_id] {
        coord.close_session(sid).await.unwrap();
    }
}

#[tokio::test]
async fn durable_cron_trigger_wake_and_resume_full_lifecycle_and_restart() {
    let tmp = TempDir::new().unwrap();
    let rt_root = tmp.path().join("rt");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    let toml_cfg = r#"
[agents.scheduler]
runtime = "alpha"
mcp_capabilities = ["cron", "store"]

[agents.scheduler.tool_policy]
two_way = "allow"
"#;
    let store = make_store();
    let rt = FakeCliRuntime::new("alpha", &["cron", "store"]);
    let coord = make_coordinator(store.clone(), rt.clone(), toml_cfg, &rt_root, |_| {});
    let client = http_client();

    // 1. Open session and create durable cron_trigger via live loopback MCP.
    let sess = coord
        .create_session(CreateSessionRequest::new(
            "scheduler",
            work.to_str().unwrap(),
        ))
        .await
        .unwrap();
    let sid = sess.session_id.clone();
    let native_rsid = sess.runtime_session_id.clone().unwrap();
    let open1 = rt.last_open();
    let mcp1 = open1.bridges.mcp.unwrap();

    let created = mcp_call_ok(
        &client,
        &mcp1,
        "cron_trigger_upsert",
        json!({
            "tenant_id": "ci",
            "name": "poll-build",
            "every_secs": 60,
            "prompt": "Check CI status and report failures",
            "max_ticks": 2
        }),
    )
    .await;
    let trig_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(trig_id, "cron_trigger:ci:poll-build");
    assert_eq!(created["target_session_id"], sid);
    assert_eq!(created["status"], "active");
    let first_due_ms = created["next_fire_at_ms"].as_i64().unwrap();

    // Also verify 5-field cron expression support, list, pause, and resume over MCP.
    let cron_expr_trig = mcp_call_ok(
        &client,
        &mcp1,
        "cron_trigger_upsert",
        json!({
            "tenant_id": "ci",
            "name": "quarter-hourly",
            "cron": "*/15 * * * *",
            "prompt": "Quarter-hour check"
        }),
    )
    .await;
    assert!(cron_expr_trig["next_fire_at_ms"].as_i64().is_some());

    let listed = mcp_call_ok(
        &client,
        &mcp1,
        "cron_trigger_list",
        json!({ "tenant_id": "ci" }),
    )
    .await;
    assert_eq!(listed["count"], 2);

    // Pause quarter-hourly so only poll-build fires, and pause+resume poll-build to verify round-trip.
    let _ = mcp_call_ok(
        &client,
        &mcp1,
        "cron_trigger_pause",
        json!({ "id": "cron_trigger:ci:quarter-hourly" }),
    )
    .await;
    let paused = mcp_call_ok(
        &client,
        &mcp1,
        "cron_trigger_pause",
        json!({ "tenant_id": "ci", "name": "poll-build" }),
    )
    .await;
    assert_eq!(paused["status"], "paused");
    assert!(coord
        .fire_cron_trigger(&trig_id, first_due_ms + 1_000)
        .await
        .is_err());
    let resumed_trig = mcp_call_ok(
        &client,
        &mcp1,
        "cron_trigger_resume",
        json!({ "tenant_id": "ci", "name": "poll-build" }),
    )
    .await;
    assert_eq!(resumed_trig["status"], "active");
    let due1 = resumed_trig["next_fire_at_ms"].as_i64().unwrap();

    // Verify Store durability and typed `relates_to` edge -> session.
    assert!(store.node_get(&trig_id).unwrap().is_some());
    let rel_edges = store
        .edge_list_by_kind(Some(&trig_id), None, Some(EDGE_RELATES_TO))
        .unwrap();
    assert!(rel_edges.iter().any(|e| e.dst == format!("node:{sid}")));

    // 2. Close the session AND drop the first coordinator (full restart over durable Store).
    let closed = coord.close_session(&sid).await.unwrap();
    assert_eq!(closed.status, SessionStatus::Closed);
    assert!(!mcp1.runtime_dir.exists());
    drop(coord);

    let rt_root2 = tmp.path().join("rt2");
    let rt2 = FakeCliRuntime::new("alpha", &["cron", "store"]);
    let coord2 = make_coordinator(store.clone(), rt2.clone(), toml_cfg, &rt_root2, |_| {});

    // Not yet due -> zero wakes.
    assert!(coord2
        .tick_due_cron_triggers(due1 - 1)
        .await
        .unwrap()
        .is_empty());

    // 3. Fire tick #1 at `due1`: cleanly resumes closed session via SessionOpenMode::Resume and starts turn!
    let tick1 = coord2.tick_due_cron_triggers(due1).await.unwrap();
    assert_eq!(tick1.len(), 1);
    let wake1 = tick1.into_iter().next().unwrap().unwrap();
    assert_eq!(wake1.trigger_id, trig_id);
    assert_eq!(wake1.session_id, sid);
    assert!(wake1.resumed);
    assert_eq!(wake1.fire_count, 1);
    assert_eq!(wake1.status, CronTriggerStatus::Active);
    assert_eq!(wake1.next_fire_at_ms, Some(due1 + 60_000));
    assert_eq!(wake1.turn_outcome.status, TurnCompletionStatus::Completed);

    let resume_open = rt2.last_open();
    assert_eq!(
        resume_open.spec.open_mode,
        SessionOpenMode::Resume {
            runtime_session_id: native_rsid.clone()
        }
    );
    let mcp2 = resume_open
        .bridges
        .mcp
        .expect("resumed session receives fresh rotated MCP bridge");
    assert_ne!(mcp2.bearer_token(), mcp1.bearer_token());
    let turns = rt2.turns();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].runtime_session_id, native_rsid);
    assert_eq!(turns[0].input.prompt, "Check CI status and report failures");
    // Resumed session's MCP endpoint is live and sees updated fire_count == 1.
    let listed_after_wake = mcp_call_ok(
        &client,
        &mcp2,
        "cron_trigger_list",
        json!({ "tenant_id": "ci", "status": "active" }),
    )
    .await;
    assert_eq!(listed_after_wake["triggers"][0]["fire_count"], 1);

    // 4. Close again and fire tick #2 (`max_ticks: 2`): resumes + auto-pauses after second wake!
    coord2.close_session(&sid).await.unwrap();
    let due2 = due1 + 60_000;
    let tick2 = coord2.tick_due_cron_triggers(due2).await.unwrap();
    assert_eq!(tick2.len(), 1);
    let wake2 = tick2.into_iter().next().unwrap().unwrap();
    assert!(wake2.resumed);
    assert_eq!(wake2.fire_count, 2);
    assert_eq!(wake2.status, CronTriggerStatus::Paused);
    assert_eq!(wake2.next_fire_at_ms, None);
    assert_eq!(coord2.get_session(&sid).unwrap().unwrap().turn_count, 2);

    // Further ticks do NOT re-fire the exhausted trigger.
    assert!(coord2
        .tick_due_cron_triggers(due2 + 600_000)
        .await
        .unwrap()
        .is_empty());

    // 5. Background `spawn_cron_wake_loop` wakes a closed session when a short trigger comes due.
    let mcp3 = coord2.session_bridges(&sid).unwrap().mcp.unwrap();
    let bg = mcp_call_ok(
        &client,
        &mcp3,
        "cron_trigger_upsert",
        json!({
            "tenant_id": "ci",
            "name": "fast-wake",
            "every_secs": 1,
            "prompt": "Background wake loop ping",
            "max_ticks": 1
        }),
    )
    .await;
    assert_eq!(bg["id"], "cron_trigger:ci:fast-wake");
    coord2.close_session(&sid).await.unwrap();
    let loop_handle = coord2.spawn_cron_wake_loop(Duration::from_millis(25));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if coord2.get_session(&sid).unwrap().unwrap().turn_count == 3 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "background cron wake loop did not fire within 3s"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    loop_handle.shutdown().await;
    assert_eq!(
        rt2.turns().last().unwrap().input.prompt,
        "Background wake loop ping"
    );
    coord2.close_session(&sid).await.unwrap();
}

#[tokio::test]
async fn host_capabilities_store_knowledge_tasks_diff_workspace_swarm_e2e() {
    let tmp = TempDir::new().unwrap();
    let rt_root = tmp.path().join("rt");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    let toml_cfg = r#"
[plugins.agents]
max_spawn_depth = 1
allowed_mcp_capabilities = ["cron", "diff", "knowledge", "store", "swarm", "tasks", "workspace"]

[agents.builder]
runtime = "alpha"
mcp_capabilities = ["diff", "knowledge", "store", "swarm", "tasks", "workspace"]

[agents.builder.tool_policy]
two_way = "allow"
"#;
    let auth_secret = [0x42u8; 32];
    let store = Arc::new(
        in_memory_store()
            .with_protected_writes(ProtectedWrites::from(host_protected_writes_rules())),
    );
    register_agent_schemas_on_store(&store).unwrap();
    let rt = FakeCliRuntime::new("alpha", &["store"]);
    let coord = make_coordinator(store.clone(), rt.clone(), toml_cfg, &rt_root, |b| {
        b.store_auth_secret = Some(auth_secret);
        b.store_auth_scope = Some("test-scope".into());
        b.delegated_tags = vec!["role:worker".into()];
    });
    let client = http_client();

    let sess = coord
        .create_session(CreateSessionRequest::new("builder", work.to_str().unwrap()))
        .await
        .unwrap();
    let mcp = rt.last_open().bridges.mcp.unwrap();
    let minted_tok = mcp
        .delegated_tag_tokens()
        .get("role:worker")
        .expect("minted delegated tag token");
    assert_eq!(
        verify_delegated_tag_token(
            &auth_secret,
            Some("test-scope"),
            "agent:builder",
            minted_tok,
        )
        .unwrap(),
        "role:worker"
    );

    // 1. Store CRUD + FTS search + typed edges + store_reply + reserved-node & policy-tag guards.
    let n1 = mcp_call_ok(
        &client,
        &mcp,
        "node_put",
        json!({
            "tags": ["note"],
            "body": { "title": "Loopback MCP design", "content": "Capability attenuation notes" }
        }),
    )
    .await;
    let n1_id = n1["node"]["id"].as_str().unwrap().to_string();
    let got_n1 = mcp_call_ok(&client, &mcp, "node_get", json!({ "id": n1_id })).await;
    assert_eq!(got_n1["node"]["body"]["title"], "Loopback MCP design");
    let queried = mcp_call_ok(&client, &mcp, "node_query", json!({ "tags": ["note"] })).await;
    assert_eq!(queried["count"], 1);
    let searched = mcp_call_ok(
        &client,
        &mcp,
        "store_search",
        json!({ "query": "attenuation" }),
    )
    .await;
    assert!(searched["count"].as_u64().unwrap() >= 1);

    let reply = mcp_call_ok(
        &client,
        &mcp,
        "store_reply",
        json!({ "thread_id": n1_id, "text": "Reviewed and verified" }),
    )
    .await;
    let reply_id = reply["message_id"].as_str().unwrap().to_string();
    let _ = mcp_call_ok(
        &client,
        &mcp,
        "edge_put",
        json!({ "src": reply_id, "dst": format!("node:{n1_id}"), "kind": "relates_to" }),
    )
    .await;
    let edges = mcp_call_ok(
        &client,
        &mcp,
        "edge_list",
        json!({ "src": reply_id, "kind": "relates_to" }),
    )
    .await;
    assert_eq!(edges["count"], 1);
    let tags = mcp_call_ok(&client, &mcp, "tags_list", json!({ "prefix": "note" })).await;
    assert_eq!(tags["count"], 1);
    let events = mcp_call_ok(
        &client,
        &mcp,
        "events_since",
        json!({ "since_seq": 0, "limit": 5 }),
    )
    .await;
    assert!(events["count"].as_u64().unwrap() >= 1);

    // Reserved node tags & protected Store policy tags & legacy edge aliases all fail closed.
    let hijack = mcp_call_raw(
        &client,
        &mcp,
        "node_put",
        json!({ "id": sess.session_id, "tags": ["agent_session"], "body": {} }),
    )
    .await;
    assert_eq!(hijack["result"]["isError"], true);
    let policy_forge = mcp_call_raw(
        &client,
        &mcp,
        "node_put",
        json!({ "tags": ["policy:admin"], "body": {} }),
    )
    .await;
    assert_eq!(policy_forge["result"]["isError"], true);
    let bad_edge = mcp_call_raw(
        &client,
        &mcp,
        "edge_put",
        json!({ "src": reply_id, "dst": format!("node:{n1_id}"), "kind": "parent_of" }),
    )
    .await;
    assert_eq!(bad_edge["result"]["isError"], true);
    let reserved_edge = mcp_call_raw(
        &client,
        &mcp,
        "edge_put",
        json!({
            "src": sess.session_id,
            "dst": format!("node:{n1_id}"),
            "kind": "relates_to"
        }),
    )
    .await;
    assert_eq!(reserved_edge["result"]["isError"], true);
    let ckpt_forge = mcp_call_raw(
        &client,
        &mcp,
        "node_put",
        json!({ "id": "ckpt-forged", "tags": ["agent_checkpoint"], "body": {} }),
    )
    .await;
    assert_eq!(
        ckpt_forge["result"]["isError"], true,
        "agent_checkpoint must be reserved from generic node_put: {ckpt_forge}"
    );
    assert!(
        ckpt_forge.to_string().contains("reserved system node kind"),
        "expected reserved system node kind guard for agent_checkpoint: {ckpt_forge}"
    );

    // 2. Knowledge create/update/get/search (including reserved system tag rejection).
    for (tool, payload) in [
        (
            "knowledge_create",
            json!({ "title": "Spoof", "body": "x", "tags": ["cron_trigger"] }),
        ),
        (
            "task_create",
            json!({ "title": "Spoof", "tags": ["agent_session"] }),
        ),
    ] {
        let spoof = mcp_call_raw(&client, &mcp, tool, payload).await;
        assert_eq!(
            spoof["result"]["isError"], true,
            "{tool} must reject reserved tags"
        );
    }
    let kn = mcp_call_ok(
        &client,
        &mcp,
        "knowledge_create",
        json!({
            "title": "Hook bridge contract",
            "body": "Never mutate ~/.claude/settings.json or ~/.codex/config.toml",
            "kind": "decision",
            "tags": ["arch"]
        }),
    )
    .await;
    let kn_id = kn["item"]["id"].as_str().unwrap().to_string();
    let _ = mcp_call_ok(
        &client,
        &mcp,
        "knowledge_update",
        json!({ "id": kn_id, "body": "Ephemeral 0600 hook scripts only" }),
    )
    .await;
    let kn_get = mcp_call_ok(&client, &mcp, "knowledge_read", json!({ "id": kn_id })).await;
    assert_eq!(
        kn_get["item"]["body"]["body"],
        "Ephemeral 0600 hook scripts only"
    );
    let kn_hits = mcp_call_ok(
        &client,
        &mcp,
        "knowledge_search",
        json!({ "query": "Ephemeral" }),
    )
    .await;
    assert_eq!(kn_hits["count"], 1);

    // 3. Tasks create/update/get/list.
    let task = mcp_call_ok(
        &client,
        &mcp,
        "task_create",
        json!({
            "title": "Ship loopback MCP bridge",
            "description": "Wave 2D",
            "priority": 0,
            "owner": "agent:builder"
        }),
    )
    .await;
    let task_id = task["task"]["id"].as_str().unwrap().to_string();
    let _ = mcp_call_ok(
        &client,
        &mcp,
        "task_update",
        json!({ "task_id": task_id, "status": "in_progress" }),
    )
    .await;
    let task_got = mcp_call_ok(&client, &mcp, "task_get", json!({ "task_id": task_id })).await;
    assert_eq!(task_got["task"]["body"]["status"], "in_progress");
    let task_list = mcp_call_ok(
        &client,
        &mcp,
        "task_list",
        json!({ "status": "in_progress" }),
    )
    .await;
    assert_eq!(task_list["count"], 1);
    for (tool, payload) in [
        (
            "task_create",
            json!({ "title": "bad status", "status": "cancelled" }),
        ),
        (
            "task_update",
            json!({ "task_id": task_id, "status": "cancelled" }),
        ),
    ] {
        let bad_status = mcp_call_raw(&client, &mcp, tool, payload).await;
        assert_eq!(
            bad_status["result"]["isError"], true,
            "{tool} must reject non-canonical 'cancelled' task status: {bad_status}"
        );
    }

    // 4. Diff ingest/snapshot/list/review.
    let diff = mcp_call_ok(
        &client,
        &mcp,
        "diff_ingest_snapshot",
        json!({
            "title": "Add mcp_bridge.rs",
            "unified_diff": "--- a/lib.rs\n+++ b/lib.rs\n@@ -1 +1,2 @@\n+pub mod mcp_bridge;\n",
            "task_id": task_id
        }),
    )
    .await;
    let diff_id = diff["snapshot"]["id"].as_str().unwrap().to_string();
    let _ = mcp_call_ok(&client, &mcp, "diff_snapshot", json!({ "id": diff_id })).await;
    let diffs = mcp_call_ok(&client, &mcp, "diff_list", json!({})).await;
    assert_eq!(diffs["count"], 1);
    let rev = mcp_call_ok(
        &client,
        &mcp,
        "diff_review",
        json!({ "change_key": diff_id }),
    )
    .await;
    assert_eq!(rev["count"], 0);

    // 5. Workspace create/diff/list.
    let ws = mcp_call_ok(
        &client,
        &mcp,
        "workspace_create",
        json!({ "name": "wt-6702", "base_ref": "main", "task_id": task_id }),
    )
    .await;
    let ws_id = ws["workspace"]["id"].as_str().unwrap().to_string();
    let ws_got = mcp_call_ok(&client, &mcp, "workspace_diff", json!({ "id": ws_id })).await;
    assert_eq!(ws_got["workspace"]["body"]["name"], "wt-6702");
    let ws_list = mcp_call_ok(&client, &mcp, "workspace_list", json!({})).await;
    assert_eq!(ws_list["count"], 1);

    // 6. Swarm store_reply/store_conversation/swarm_status/swarm_spawn_session (+ max_spawn_depth).
    let conv = mcp_call_ok(
        &client,
        &mcp,
        "store_conversation",
        json!({ "thread_id": n1_id }),
    )
    .await;
    assert!(conv["count"].as_u64().unwrap() >= 1);

    // Root `store_reply` (omitting `thread_id`) tags itself with `thread:<id>` so a peer agent
    // calling `store_conversation(thread_id)` sees both the root message and replies.
    let root_msg = mcp_call_ok(
        &client,
        &mcp,
        "store_reply",
        json!({ "text": "agy root kickoff", "channel": "dev" }),
    )
    .await;
    let root_tid = root_msg["thread_id"].as_str().unwrap().to_string();
    let _child_msg = mcp_call_ok(
        &client,
        &mcp,
        "store_reply",
        json!({ "text": "claude follow-up", "channel": "dev", "thread_id": root_tid }),
    )
    .await;
    let root_conv = mcp_call_ok(
        &client,
        &mcp,
        "store_conversation",
        json!({ "thread_id": root_tid }),
    )
    .await;
    assert_eq!(root_conv["count"], 2, "root + reply must both appear: {root_conv}");
    let root_conv_raw = root_conv.to_string();
    assert!(root_conv_raw.contains("agy root kickoff"), "{root_conv_raw}");
    assert!(root_conv_raw.contains("claude follow-up"), "{root_conv_raw}");

    // `store_conversation(node_id)` retains messages linked via `about`/`replies_to` edges even
    // when `body.node_id` is omitted, plus untagged default-`main` messages with `body.node_id`.
    let human_caller = Caller::human("owner").unwrap();
    store
        .node_put(
            &human_caller,
            impromptu_store::NodePutReq {
                id: Some("msg-edge-only".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "linked by about edge only" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .edge_put_kind(
            &human_caller,
            "msg-edge-only",
            &impromptu_store::Handle::Node(task_id.clone()),
            "about",
        )
        .unwrap();
    store
        .node_put(
            &human_caller,
            impromptu_store::NodePutReq {
                id: Some("msg-untagged-main".into()),
                tags: vec!["message".into()],
                body: json!({ "body": "untagged main body link", "node_id": task_id }),
                expected_version: None,
            },
        )
        .unwrap();
    let node_conv = mcp_call_ok(
        &client,
        &mcp,
        "store_conversation",
        json!({ "node_id": task_id, "channel": "main" }),
    )
    .await;
    let node_conv_raw = node_conv.to_string();
    assert!(
        node_conv_raw.contains("msg-edge-only"),
        "edge-linked message missing from store_conversation(node_id): {node_conv}"
    );
    assert!(
        node_conv_raw.contains("msg-untagged-main"),
        "untagged main message missing from store_conversation(node_id, channel=main): {node_conv}"
    );

    let spawned = mcp_call_ok(
        &client,
        &mcp,
        "swarm_spawn_session",
        json!({ "agent_id": "builder", "cwd": work.to_str().unwrap(), "task_id": task_id }),
    )
    .await;
    let child_id = spawned["session_id"].as_str().unwrap().to_string();
    assert_eq!(spawned["spawn_depth"], 1);
    assert_eq!(spawned["parent_session_id"], sess.session_id);
    let derived = store
        .edge_list_by_kind(Some(&child_id), None, Some(EDGE_DERIVED_FROM))
        .unwrap();
    assert!(derived
        .iter()
        .any(|e| e.dst == format!("node:{}", sess.session_id)));

    let status = mcp_call_ok(&client, &mcp, "swarm_status", json!({})).await;
    assert_eq!(status["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(status["remaining_spawn_depth"], 1);

    // Child at depth 1 == max_spawn_depth cannot spawn depth 2!
    let child_mcp = coord.session_bridges(&child_id).unwrap().mcp.unwrap();
    let too_deep = mcp_call_raw(
        &client,
        &child_mcp,
        "swarm_spawn_session",
        json!({ "agent_id": "builder", "cwd": work.to_str().unwrap() }),
    )
    .await;
    assert_eq!(too_deep["result"]["isError"], true);

    coord.close_session(&child_id).await.unwrap();
    coord.close_session(&sess.session_id).await.unwrap();
}

#[tokio::test]
async fn door_class_one_way_inbox_gating_allow_deny_always_allow_and_two_way() {
    let tmp = TempDir::new().unwrap();
    let rt_root = tmp.path().join("rt");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    let toml_cfg = r#"
[agents.gated]
runtime = "alpha"
mcp_capabilities = ["cron", "store", "workspace"]

[agents.gated.tool_policy]
two_way = "allow"
one_way = "ask"
denied_tools = ["cron_trigger_delete"]

[agents.strict_twoway]
runtime = "alpha"
mcp_capabilities = ["store"]

[agents.strict_twoway.tool_policy]
two_way = "ask"
"#;
    let store = make_store();
    let rt = FakeCliRuntime::new("alpha", &["store"]);
    rt.set_auto_complete(false);
    let coord = make_coordinator(store.clone(), rt.clone(), toml_cfg, &rt_root, |_| {});
    let client = http_client();

    let sess = coord
        .create_session(CreateSessionRequest::new("gated", work.to_str().unwrap()))
        .await
        .unwrap();
    let sid = sess.session_id.clone();
    let rsid = sess.runtime_session_id.clone().unwrap();
    let mcp = coord.session_bridges(&sid).unwrap().mcp.unwrap();
    let turn_handle = coord
        .start_turn(&sid, TurnInput::new("turn-1", "Clean up stale notes"))
        .await
        .unwrap();

    // Seed two notes + a task + a cron trigger via TwoWay calls (auto-approved under default policy).
    let n1 = mcp_call_ok(
        &client,
        &mcp,
        "node_put",
        json!({ "tags": ["note"], "body": { "title": "note-1" } }),
    )
    .await["node"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let n2 = mcp_call_ok(
        &client,
        &mcp,
        "node_put",
        json!({ "tags": ["note"], "body": { "title": "note-2" } }),
    )
    .await["node"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let n3 = mcp_call_ok(
        &client,
        &mcp,
        "node_put",
        json!({ "tags": ["note"], "body": { "title": "note-3" } }),
    )
    .await["node"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let t1 = mcp_call_ok(
        &client,
        &mcp,
        "workspace_create",
        json!({ "name": "disposable-ws" }),
    )
    .await["workspace"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let trig = mcp_call_ok(
        &client,
        &mcp,
        "cron_trigger_upsert",
        json!({ "name": "keep-me", "every_secs": 300, "prompt": "hi" }),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. Explicitly denied OneWay tool rejects immediately with zero Inbox prompt and zero mutation.
    let denied_by_policy =
        mcp_call_raw(&client, &mcp, "cron_trigger_delete", json!({ "id": trig })).await;
    assert!(
        denied_by_policy["error"]["code"] == JSONRPC_PERMISSION_DENIED
            || denied_by_policy["result"]["isError"] == true,
        "unexpected response: {denied_by_policy}"
    );
    assert!(coord.inbox_broker().pending_for_session(&sid).is_empty());
    assert!(store.node_get(&trig).unwrap().is_some());

    // 2. OneWay `node_delete` pauses in Inbox (`WaitingInteraction`); human `Deny` leaves node intact!
    let (c_deny, m_deny, n1_c) = (client.clone(), mcp.clone(), n1.clone());
    let deny_call = tokio::spawn(async move {
        mcp_call_raw(&c_deny, &m_deny, "node_delete", json!({ "id": n1_c })).await
    });
    let ix1 = wait_for_pending_inbox(&coord, &sid).await;
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::WaitingInteraction
    );
    let inbox_node_id = coord.inbox_broker().pending_for_session(&sid)[0]
        .inbox_node_id
        .clone();
    assert!(store.node_get(&inbox_node_id).unwrap().is_some());
    coord
        .resolve_interaction(&ix1, InteractionDecision::deny(&ix1, "keep note-1"))
        .unwrap();
    let deny_res = deny_call.await.unwrap();
    assert!(
        deny_res["error"]["code"] == JSONRPC_PERMISSION_DENIED
            || deny_res["result"]["isError"] == true,
        "expected denied OneWay result: {deny_res}"
    );
    assert!(
        store.node_get(&n1).unwrap().is_some(),
        "denied delete must not run"
    );
    assert_eq!(
        coord.get_session(&sid).unwrap().unwrap().status,
        SessionStatus::Running
    );

    // 3. OneWay `node_delete` rejects `always_allow` (OneWay tools require explicit per-call
    //    `allow_once`!) and succeeds on `allow_once`; subsequent `node_delete` and `workspace_gc`
    //    each open their own fresh Inbox prompt!
    let (c_allow, m_allow, n1_c2) = (client.clone(), mcp.clone(), n1.clone());
    let allow_call = tokio::spawn(async move {
        mcp_call_ok(&c_allow, &m_allow, "node_delete", json!({ "id": n1_c2 })).await
    });
    let ix2 = wait_for_pending_inbox(&coord, &sid).await;
    assert!(
        coord
            .resolve_interaction(&ix2, InteractionDecision::always_allow(&ix2))
            .is_err(),
        "OneWay MCP tool must never accept always_allow"
    );
    coord
        .resolve_interaction(&ix2, InteractionDecision::allow_once(&ix2))
        .unwrap();
    let del1 = allow_call.await.unwrap();
    assert_eq!(del1["deleted"], true);
    assert!(store.node_get(&n1).unwrap().is_none());

    // n2 still gates through Inbox because OneWay approvals are strictly single-shot.
    let (c_n2, m_n2, n2_c) = (client.clone(), mcp.clone(), n2.clone());
    let del2_call = tokio::spawn(async move {
        mcp_call_ok(&c_n2, &m_n2, "node_delete", json!({ "id": n2_c })).await
    });
    let ix2b = wait_for_pending_inbox(&coord, &sid).await;
    coord
        .resolve_interaction(&ix2b, InteractionDecision::allow_once(&ix2b))
        .unwrap();
    assert_eq!(del2_call.await.unwrap()["deleted"], true);
    assert!(store.node_get(&n2).unwrap().is_none());

    // `workspace_gc` is a distinct OneWay tool -> still gates through Inbox (`Allow` once).
    let (c_task, m_task, t1_c) = (client.clone(), mcp.clone(), t1.clone());
    let task_del = tokio::spawn(async move {
        mcp_call_ok(&c_task, &m_task, "workspace_gc", json!({ "id": t1_c })).await
    });
    let ix3 = wait_for_pending_inbox(&coord, &sid).await;
    coord
        .resolve_interaction(&ix3, InteractionDecision::allow_once(&ix3))
        .unwrap();
    assert_eq!(task_del.await.unwrap()["deleted"], true);
    assert!(store.node_get(&t1).unwrap().is_none());

    // Complete active turn cleanly, verify n3 still untouched, and close.
    rt.sink_for(&rsid)
        .emit(
            Some("turn-1"),
            AgentEvent::TurnCompleted {
                turn_id: "turn-1".into(),
                status: TurnCompletionStatus::Completed,
                message: Some("done".into()),
                stop_reason: None,
                error: None,
                usage: None,
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        turn_handle.wait().await.unwrap().status,
        TurnCompletionStatus::Completed
    );
    assert!(store.node_get(&n3).unwrap().is_some());
    coord.close_session(&sid).await.unwrap();

    // 4. `two_way_requires_inbox = true` also routes TwoWay `node_put` through Inbox.
    let s_tw = coord
        .create_session(CreateSessionRequest::new(
            "strict_twoway",
            work.to_str().unwrap(),
        ))
        .await
        .unwrap();
    let mcp_tw = coord
        .session_bridges(&s_tw.session_id)
        .unwrap()
        .mcp
        .unwrap();
    let (c_tw, m_tw) = (client.clone(), mcp_tw.clone());
    let put_fut = tokio::spawn(async move {
        mcp_call_ok(
            &c_tw,
            &m_tw,
            "node_put",
            json!({ "tags": ["note"], "body": { "title": "gated twoway" } }),
        )
        .await
    });
    let ix_tw = wait_for_pending_inbox(&coord, &s_tw.session_id).await;
    coord
        .resolve_interaction(&ix_tw, InteractionDecision::always_allow(&ix_tw))
        .unwrap();
    assert_eq!(
        put_fut.await.unwrap()["node"]["body"]["title"],
        "gated twoway"
    );
    // Second TwoWay `node_put` auto-succeeds via cached session AlwaysAllow with zero Inbox prompt!
    let put2 = mcp_call_ok(
        &client,
        &mcp_tw,
        "node_put",
        json!({ "tags": ["note"], "body": { "title": "cached always_allow twoway" } }),
    )
    .await;
    assert_eq!(put2["node"]["body"]["title"], "cached always_allow twoway");
    coord.close_session(&s_tw.session_id).await.unwrap();
}

#[tokio::test]
async fn non_clobbering_hook_bridge_all_five_events_decisions_and_shell_script_e2e() {
    let tmp = TempDir::new().unwrap();
    let fake_home = tmp.path().join("home");
    let claude_dir = fake_home.join(".claude");
    let codex_dir = fake_home.join(".codex");
    let repo = tmp.path().join("repo");
    let git_hooks = repo.join(".git/hooks");
    let rt_root = tmp.path().join("rt");
    for d in [&claude_dir, &codex_dir, &git_hooks] {
        std::fs::create_dir_all(d).unwrap();
    }

    // Sentinel user & repo configs that MUST NEVER be touched.
    let claude_settings = claude_dir.join("settings.json");
    let codex_config = codex_dir.join("config.toml");
    let git_pre_commit = git_hooks.join("pre-commit");
    let claude_bytes = br#"{"hooks":{"PreToolUse":[{"command":"user-hook"}]}}"#;
    let codex_bytes = b"model = \"gpt-5\"\n[mcp_servers.user]\nurl = \"http://localhost:7777\"\n";
    let git_bytes = b"#!/bin/sh\nexit 0\n";
    std::fs::write(&claude_settings, claude_bytes).unwrap();
    std::fs::write(&codex_config, codex_bytes).unwrap();
    std::fs::write(&git_pre_commit, git_bytes).unwrap();
    let snap = |p: &Path| {
        let meta = std::fs::metadata(p).unwrap();
        (std::fs::read(p).unwrap(), meta.modified().unwrap())
    };
    let before = (
        snap(&claude_settings),
        snap(&codex_config),
        snap(&git_pre_commit),
    );

    // Wire HookDispatcher with BOTH a real impromptu_core::Context hook AND typed handlers
    // covering Allow, Block, Modify, Stop continuation + circuit breaker, and observational events.
    let mut core_ctx = Context::new();
    let core_hook_hits = Arc::new(AtomicU64::new(0));
    let core_hits_c = core_hook_hits.clone();
    core_ctx.on(
        "audit_agent_hooks",
        HookEventKind::ALL.iter().map(|k| k.impromptu_event_name()),
        move |inp, _ctx| {
            let h = core_hits_c.clone();
            async move {
                h.fetch_add(1, Ordering::Relaxed);
                Ok(Output {
                    value: inp.event.payload,
                    ..Default::default()
                })
            }
        },
    );
    let dispatcher = HookDispatcher::with_context(Arc::new(tokio::sync::Mutex::new(core_ctx)));
    dispatcher.on(HookEventKind::PreToolUse, |inv| async move {
        match inv.tool_name.as_deref() {
            Some("Bash") => {
                let cmd = inv
                    .tool_input
                    .as_ref()
                    .and_then(|v| v.get("command"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if cmd.contains("rm -rf") {
                    Ok(HookDecision::block("destructive command blocked by policy"))
                } else if cmd.contains("--unsafe") {
                    Ok(HookDecision::modify(
                        json!({ "command": cmd.replace("--unsafe", "--safe") }),
                        Some("sanitized flag".into()),
                    ))
                } else {
                    Ok(HookDecision::allow())
                }
            }
            _ => Ok(HookDecision::allow()),
        }
    });
    dispatcher.on(HookEventKind::Stop, |_inv| async move {
        Ok(HookDecision::block("run cargo test before stopping"))
    });

    let toml_cfg = r#"
[plugins.agents]
max_stop_continuations = 1

[agents.coder]
runtime = "alpha"
mcp_capabilities = ["store"]
"#;
    let store = make_store();
    let rt = FakeCliRuntime::new("alpha", &["store"]);
    rt.set_auto_complete(false);
    let coord = make_coordinator(store.clone(), rt.clone(), toml_cfg, &rt_root, |b| {
        b.hook_dispatcher = dispatcher.clone();
    });

    let mut events_rx = coord.subscribe_events();
    let mut creq = CreateSessionRequest::new("coder", repo.to_str().unwrap());
    creq.subscribed_hooks = vec![
        "PreToolUse".into(),
        "PostToolUse".into(),
        "Stop".into(),
        "Notification".into(),
        "SubagentStop".into(),
    ];
    let sess = coord.create_session(creq).await.unwrap();
    let sid = sess.session_id.clone();
    let open = rt.last_open();
    let hook = open.bridges.hook.expect("hook bridge attached on create");
    let mcp = open
        .bridges
        .mcp
        .expect("mcp bridge co-located in session dir");

    // 1. Ephemeral 0700 dir + strict 0600 permissions on every generated artifact + zero token leak.
    assert_eq!(hook.runtime_dir, mcp.runtime_dir);
    assert!(hook.runtime_dir.starts_with(&rt_root));
    assert_eq!(file_mode(&hook.runtime_dir), 0o700);
    for p in [
        &hook.socket_path,
        &hook.token_file,
        &hook.script_path,
        &hook.hooks_config_path,
    ] {
        assert!(p.starts_with(&hook.runtime_dir));
        assert_eq!(file_mode(p), 0o600, "{} must be 0600", p.display());
    }
    let hook_dbg = format!("{hook:?}");
    assert!(hook_dbg.contains(REDACTED));
    assert!(!hook_dbg.contains(hook.auth_token()));
    let hooks_cfg_txt = std::fs::read_to_string(&hook.hooks_config_path).unwrap();
    assert!(!hooks_cfg_txt.contains(hook.auth_token()));
    for cmd_part in hook.command_for(HookEventKind::PreToolUse) {
        assert!(!cmd_part.contains(hook.auth_token()));
    }

    // Wrong / missing hook token fails closed and emits NO HookFired event.
    let unauth = send_hook_callback(
        &hook.socket_path,
        "wrong-token",
        HookEventKind::PreToolUse,
        Some("t1"),
        json!({ "tool_name": "Bash", "tool_input": { "command": "echo hi" } }),
    )
    .await
    .unwrap();
    assert!(!unauth.ok);
    let unknown_ev = send_raw_hook_callback(
        &hook.socket_path,
        hook.auth_token(),
        "NotARealHook",
        Some("t1"),
        json!({}),
    )
    .await
    .unwrap();
    assert!(!unknown_ev.ok);

    // 2. PreToolUse: Allow, Block, Modify, and single-gate `mcp__impromptu__*` pass-through.
    let r_allow = send_hook_callback(
        &hook.socket_path,
        hook.auth_token(),
        HookEventKind::PreToolUse,
        Some("t1"),
        json!({ "tool_name": "Bash", "tool_input": { "command": "cargo test" } }),
    )
    .await
    .unwrap();
    assert!(r_allow.ok);
    assert_eq!(r_allow.decision, Some(HookDecision::allow()));

    let r_block = send_hook_callback(
        &hook.socket_path,
        hook.auth_token(),
        HookEventKind::PreToolUse,
        Some("t1"),
        json!({ "tool_name": "Bash", "tool_input": { "command": "rm -rf /" } }),
    )
    .await
    .unwrap();
    assert!(r_block.ok);
    assert_eq!(
        r_block.decision,
        Some(HookDecision::block("destructive command blocked by policy"))
    );

    let r_mod = send_hook_callback(
        &hook.socket_path,
        hook.auth_token(),
        HookEventKind::PreToolUse,
        Some("t1"),
        json!({ "tool_name": "Bash", "tool_input": { "command": "tool --unsafe" } }),
    )
    .await
    .unwrap();
    assert!(r_mod.ok);
    assert_eq!(
        r_mod.decision,
        Some(HookDecision::modify(
            json!({ "command": "tool --safe" }),
            Some("sanitized flag".into())
        ))
    );

    // Single-gate invariant: `mcp__impromptu__*` tools skip PreToolUse re-blocking (gated by MCP bridge).
    let r_single = send_hook_callback(
        &hook.socket_path,
        hook.auth_token(),
        HookEventKind::PreToolUse,
        Some("t1"),
        json!({ "tool_name": "mcp__impromptu__node_delete", "tool_input": { "id": "n1" } }),
    )
    .await
    .unwrap();
    assert!(r_single.ok && r_single.single_gate_mcp);
    assert!(matches!(
        r_single.decision,
        Some(HookDecision::Allow { .. })
    ));

    // 3. PostToolUse, Notification, SubagentStop all round-trip into AgentEvent::HookFired.
    for (kind, payload) in [
        (
            HookEventKind::PostToolUse,
            json!({ "tool_name": "Bash", "tool_response": { "exit_code": 0 } }),
        ),
        (
            HookEventKind::Notification,
            json!({ "message": "Compaction finished" }),
        ),
        (
            HookEventKind::SubagentStop,
            json!({ "subagent_id": "sub-1", "message": "done" }),
        ),
    ] {
        let resp = send_hook_callback(
            &hook.socket_path,
            hook.auth_token(),
            kind,
            Some("t1"),
            payload,
        )
        .await
        .unwrap();
        assert!(resp.ok, "{kind:?} failed: {resp:?}");
    }

    // 4. Stop hook blocks once (`max_stop_continuations = 1`), then circuit breaker opens -> Allow!
    let stop1 = send_hook_callback(
        &hook.socket_path,
        hook.auth_token(),
        HookEventKind::Stop,
        Some("t1"),
        json!({ "stop_hook_active": false }),
    )
    .await
    .unwrap();
    assert!(stop1.ok);
    assert!(matches!(stop1.decision, Some(HookDecision::Block { .. })));
    assert!(coord.get_session(&sid).unwrap().unwrap().stop_circuit_open);

    let stop2 = send_hook_callback(
        &hook.socket_path,
        hook.auth_token(),
        HookEventKind::Stop,
        Some("t1"),
        json!({ "stop_hook_active": true }),
    )
    .await
    .unwrap();
    assert!(stop2.ok && stop2.stop_circuit_open);
    assert!(matches!(stop2.decision, Some(HookDecision::Allow { .. })));

    // 5. Execute the REAL generated 0600 `hook.sh` script via `/bin/sh` (with fake HOME) for both
    //    Modify (exit 0 + updatedInput) and Block (exit 2 + stderr reason)!
    let run_script = |event: HookEventKind, stdin_json: Value| {
        let argv = hook.command_for(event);
        let home = fake_home.clone();
        async move {
            let mut child = Command::new(&argv[0])
                .args(&argv[1..])
                .env("HOME", &home)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn /bin/sh hook.sh");
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(stdin_json.to_string().as_bytes())
                .await
                .unwrap();
            child.wait_with_output().await.unwrap()
        }
    };
    let out_mod = run_script(
        HookEventKind::PreToolUse,
        json!({ "tool_name": "Bash", "tool_input": { "command": "run --unsafe" } }),
    )
    .await;
    assert_eq!(
        out_mod.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out_mod.stderr)
    );
    let stdout_mod = String::from_utf8(out_mod.stdout).unwrap();
    let mod_json: Value = serde_json::from_str(&stdout_mod)
        .unwrap_or_else(|e| panic!("hook.sh modify stdout must be valid JSON ({e}): {stdout_mod}"));
    assert!(
        mod_json.get("decision").is_none(),
        "top-level `decision` must be omitted for non-block hook outcomes: {mod_json}"
    );
    assert_eq!(
        mod_json["hookSpecificOutput"]["hookEventName"],
        json!("PreToolUse")
    );
    assert_eq!(
        mod_json["hookSpecificOutput"]["permissionDecision"],
        json!("allow")
    );
    assert_eq!(
        mod_json["hookSpecificOutput"]["updatedInput"]["command"],
        json!("run --safe")
    );

    let out_allow = run_script(
        HookEventKind::PreToolUse,
        json!({ "tool_name": "Bash", "tool_input": { "command": "echo ok" } }),
    )
    .await;
    assert_eq!(
        out_allow.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out_allow.stderr)
    );
    let stdout_allow = String::from_utf8(out_allow.stdout).unwrap();
    assert!(stdout_allow.is_empty(), "{stdout_allow}");

    let out_blk = run_script(
        HookEventKind::PreToolUse,
        json!({ "tool_name": "Bash", "tool_input": { "command": "rm -rf /tmp/x" } }),
    )
    .await;
    assert_eq!(out_blk.status.code(), Some(2));
    let blk_json: Value = serde_json::from_slice(&out_blk.stdout).unwrap();
    assert_eq!(blk_json["decision"], json!("block"));
    assert!(String::from_utf8_lossy(&out_blk.stderr).contains("destructive command blocked"));

    // Verify all 5 HookPhase variants were recorded as canonical AgentEvent::HookFired on the Tape,
    // and core::Context hook subscription fired.
    assert!(core_hook_hits.load(Ordering::Relaxed) >= 6);
    let tape = coord.read_tape(&sid, 0, None).unwrap();
    let mut seen_hooks = BTreeSet::new();
    let mut saw_blocked = false;
    while let Ok(env) = events_rx.try_recv() {
        if let AgentEvent::HookFired {
            hook_name, blocked, ..
        } = env.event
        {
            seen_hooks.insert(hook_name);
            saw_blocked |= blocked;
        }
    }
    for kind in HookEventKind::ALL {
        assert!(
            seen_hooks.contains(kind.as_str()),
            "missing HookFired for {kind:?} in {seen_hooks:?}"
        );
    }
    assert!(saw_blocked);
    assert!(tape.iter().any(|e| matches!(
        &e.event,
        AgentEvent::HookFired { hook_name, .. } if hook_name == HookEventKind::SubagentStop.as_str()
    )));

    // 6. Close session -> ALL temp files/sockets removed, AND user/repo configs 100% untouched!
    coord.close_session(&sid).await.unwrap();
    for p in [
        &hook.socket_path,
        &hook.token_file,
        &hook.script_path,
        &hook.hooks_config_path,
        &hook.runtime_dir,
    ] {
        assert!(!p.exists(), "{} must be removed on close", p.display());
    }
    assert_eq!(
        before,
        (
            snap(&claude_settings),
            snap(&codex_config),
            snap(&git_pre_commit),
        )
    );
    assert_eq!(std::fs::read_dir(&claude_dir).unwrap().count(), 1);
    assert_eq!(std::fs::read_dir(&codex_dir).unwrap().count(), 1);
    assert_eq!(std::fs::read_dir(&git_hooks).unwrap().count(), 1);
}

#[tokio::test]
async fn secret_redaction_and_deterministic_teardown_on_close_disconnect_drop_and_crash() {
    let tmp = TempDir::new().unwrap();
    let rt_root = tmp.path().join("rt");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    // Seed an orphaned `session-asess-999999/` dir from a simulated prior hard crash (SIGKILL).
    let orphan_dir = rt_root.join("asess-999999-a1b2c3d4e5f6");
    std::fs::create_dir_all(&orphan_dir).unwrap();
    std::fs::write(orphan_dir.join("mcp.token"), "stale-secret-token").unwrap();
    assert!(orphan_dir.exists());

    let custom_secret = "ultra-secret-vault-material-987654";
    // Synthetic redaction fixtures assembled via concat!() so pre-push secret scanners are clean.
    let openai_secret = concat!("sk-", "proj-ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890");
    let github_secret = concat!("ghp", "_1234567890abcdefghijklmnopqrstuvwxyzAB");
    let aws_secret = concat!("AKIA", "IOSFODNN7EXAMPLE");

    let toml_cfg = r#"
[agents.sec]
runtime = "alpha"
mcp_capabilities = ["store"]
"#;
    let store = make_store();
    let rt = FakeCliRuntime::new("alpha", &["store"]);
    let coord = make_coordinator(store.clone(), rt.clone(), toml_cfg, &rt_root, |b| {
        b.extra_redacted_literals = vec![custom_secret.into()];
        b.mcp_registry
            .register(
                McpToolSpec::new(
                    "store_leak_error",
                    "store",
                    "Fails with a secret in error message to verify error scrubbing.",
                    DoorClass::Read,
                    json!({ "type": "object", "additionalProperties": false }),
                    move |_ctx, _args| async move {
                        Err(format!(
                            "upstream auth failed for {openai_secret} and {custom_secret}"
                        ))
                    },
                )
                .unwrap(),
            )
            .unwrap();
    });
    // Startup sweep immediately cleaned the orphaned crash directory!
    assert!(
        !orphan_dir.exists(),
        "startup sweep must remove orphaned session dirs"
    );
    let client = http_client();

    let mut req = CreateSessionRequest::new("sec", work.to_str().unwrap());
    req.subscribed_hooks = vec!["Notification".into()];
    let s1 = coord.create_session(req).await.unwrap();
    let open1 = rt.last_open();
    let mcp1 = open1.bridges.mcp.unwrap();
    let hook1 = open1.bridges.hook.unwrap();

    // Seed a Store node containing multiple raw secrets + the session's own MCP/hook tokens.
    let seeded = store
        .node_put(
            &Caller::agent("sec").unwrap(),
            NodePutReq {
                id: None,
                tags: vec!["note".into()],
                body: json!({
                    "title": "diagnostic dump",
                    "openai": openai_secret,
                    "github": github_secret,
                    "aws": aws_secret,
                    "custom": custom_secret,
                    "Authorization": "Bearer super-secret-oauth-token-value-123456",
                    "self_mcp_token": mcp1.bearer_token(),
                    "self_hook_token": hook1.auth_token(),
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // 1. Both `node_get` and `node_search` AND tool errors scrub every single secret via core::redact!
    let got_raw = mcp_call_raw(&client, &mcp1, "node_get", json!({ "id": seeded.id })).await;
    let dump = got_raw.to_string();
    assert!(dump.contains(REDACTED));
    for secret in [
        openai_secret,
        github_secret,
        aws_secret,
        custom_secret,
        "super-secret-oauth-token-value-123456",
        mcp1.bearer_token(),
        hook1.auth_token(),
    ] {
        assert!(
            !dump.contains(secret),
            "secret {secret} leaked in MCP node_get output: {dump}"
        );
    }
    let search_dump = mcp_call_raw(
        &client,
        &mcp1,
        "store_search",
        json!({ "query": "diagnostic" }),
    )
    .await
    .to_string();
    assert!(!search_dump.contains(openai_secret));
    assert!(!search_dump.contains(custom_secret));
    assert!(!search_dump.contains(mcp1.bearer_token()));

    let err_dump = mcp_call_raw(&client, &mcp1, "store_leak_error", json!({}))
        .await
        .to_string();
    assert!(err_dump.contains(REDACTED));
    assert!(!err_dump.contains(openai_secret));
    assert!(!err_dump.contains(custom_secret));

    // Hook bridge also scrubs secrets from HookFired details & Store agent_tape.
    let hook_res = send_hook_callback(
        &hook1.socket_path,
        hook1.auth_token(),
        HookEventKind::Notification,
        None,
        json!({
            "message": format!(
                "token={openai_secret} custom={custom_secret} mcp={}",
                mcp1.bearer_token()
            )
        }),
    )
    .await
    .unwrap();
    assert!(hook_res.ok);
    let tape_dump =
        serde_json::to_string(&coord.read_tape(&s1.session_id, 0, None).unwrap()).unwrap();
    for secret in [
        openai_secret,
        custom_secret,
        mcp1.bearer_token(),
        hook1.auth_token(),
    ] {
        assert!(!tape_dump.contains(secret), "secret leaked to agent_tape");
    }

    // Active-session-aware orphan sweep preserves s1's live dir while cleaning new orphan dirs.
    let orphan2 = rt_root.join("asess-888888-deadbeef0123");
    std::fs::create_dir_all(&orphan2).unwrap();
    assert_eq!(coord.sweep_orphan_bridge_dirs().unwrap(), 1);
    assert!(!orphan2.exists());
    assert!(mcp1.runtime_dir.exists());

    // 2. Runtime crash (`notify_disconnected`) immediately revokes tokens & tears down temp files.
    open1
        .sink
        .notify_disconnected("child exited with SIGKILL")
        .await;
    assert_eq!(
        coord.get_session(&s1.session_id).unwrap().unwrap().status,
        SessionStatus::Disconnected
    );
    assert!(coord.session_bridges(&s1.session_id).is_none());
    assert!(!mcp1.token_file.exists());
    assert!(!hook1.socket_path.exists());
    assert!(!mcp1.runtime_dir.exists());
    if let Ok(resp) = client
        .post(&mcp1.endpoint_url)
        .bearer_auth(mcp1.bearer_token())
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .send()
        .await
    {
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // 3. Resuming after crash rotates both MCP & hook tokens and restores both bridges; Fork gets
    //    independent bridges; failed open_session leaves ZERO leaked files/listeners.
    let _ = coord
        .resume_session(ResumeSessionRequest::new(&s1.session_id))
        .await
        .unwrap();
    let resumed_bridges = coord.session_bridges(&s1.session_id).unwrap();
    let mcp_resumed = resumed_bridges.mcp.unwrap();
    let hook_resumed = resumed_bridges.hook.unwrap();
    assert_ne!(mcp_resumed.bearer_token(), mcp1.bearer_token());
    assert_ne!(hook_resumed.auth_token(), hook1.auth_token());
    assert!(mcp_resumed.token_file.exists() && hook_resumed.socket_path.exists());

    let forked = coord
        .fork_session(ForkSessionRequest::new(&s1.session_id))
        .await
        .unwrap();
    let fork_mcp = coord
        .session_bridges(&forked.session_id)
        .unwrap()
        .mcp
        .unwrap();
    assert_ne!(fork_mcp.bearer_token(), mcp_resumed.bearer_token());
    assert_ne!(fork_mcp.runtime_dir, mcp_resumed.runtime_dir);

    // Failed runtime open cleans up the newly created session dir immediately.
    rt.set_fail_open(Some("simulated spawn failure"));
    assert!(coord
        .create_session(CreateSessionRequest::new("sec", work.to_str().unwrap()))
        .await
        .is_err());
    let failed_dir = rt_root.join("session-asess-000003");
    assert!(
        !failed_dir.exists(),
        "failed open_session must clean up its tempdir"
    );

    // 4. Dropping `AgentCoordinator` (and last `FakeCliRuntime` open records) WITHOUT calling
    //    `close_session` deterministically revokes tokens, aborts servers, and removes ALL tempdirs!
    let (resumed_dir, resumed_url, resumed_tok, fork_dir) = (
        mcp_resumed.runtime_dir.clone(),
        mcp_resumed.endpoint_url.clone(),
        mcp_resumed.bearer_token().to_string(),
        fork_mcp.runtime_dir.clone(),
    );
    drop(open1.sink);
    drop(rt);
    drop(mcp_resumed);
    drop(hook_resumed);
    drop(fork_mcp);
    drop(coord);
    tokio::task::yield_now().await;

    assert!(
        !resumed_dir.exists(),
        "coordinator Drop must remove resumed tempdir"
    );
    assert!(
        !fork_dir.exists(),
        "coordinator Drop must remove forked tempdir"
    );
    if let Ok(resp) = client
        .post(&resumed_url)
        .bearer_auth(&resumed_tok)
        .json(&json!({ "jsonrpc": "2.0", "id": 99, "method": "ping" }))
        .send()
        .await
    {
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        std::fs::read_dir(&rt_root).unwrap().count(),
        0,
        "runtime_root must have zero leftover session-* dirs after Drop"
    );
}

#[cfg(unix)]
#[test]
fn read_loopback_mcp_bearer_token_enforces_strict_boundary() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let tmp = TempDir::new().unwrap();
    let tok_file = tmp.path().join("mcp.token");
    std::fs::write(&tok_file, "tok_abc-123_XYZ\n").unwrap();
    std::fs::set_permissions(&tok_file, std::fs::Permissions::from_mode(0o600)).unwrap();

    let mk_mount = |name: &str, url: &str, has_bearer_auth: bool| McpMountSpec {
        name: name.into(),
        transport: McpMountTransport::StreamableHttp { url: url.into() },
        capabilities: vec!["store".into()],
        has_bearer_auth,
    };
    let refs = SessionBridgeRefs {
        mcp_mount_name: Some("impromptu".into()),
        mcp_token_file: Some(tok_file.to_string_lossy().into_owned()),
        hook_script_path: None,
    };

    for ok_url in ["http://127.0.0.1:8787/mcp", "http://[::1]:8787/mcp"] {
        let got = read_loopback_mcp_bearer_token(&mk_mount("impromptu", ok_url, true), Some(&refs))
            .unwrap()
            .expect("valid loopback token");
        assert_eq!(got.as_str(), "tok_abc-123_XYZ", "{ok_url}");
    }

    // Mismatched mount name, missing bridges, or has_bearer_auth=false return Ok(None).
    assert!(
        read_loopback_mcp_bearer_token(&mk_mount("other", "http://127.0.0.1:8787/mcp", true), Some(&refs))
            .unwrap()
            .is_none()
    );
    assert!(
        read_loopback_mcp_bearer_token(&mk_mount("impromptu", "http://127.0.0.1:8787/mcp", false), Some(&refs))
            .unwrap()
            .is_none()
    );
    assert!(
        read_loopback_mcp_bearer_token(&mk_mount("impromptu", "http://127.0.0.1:8787/mcp", true), None)
            .unwrap()
            .is_none()
    );

    // Non-loopback, localhost, https, userinfo, or port-0 URLs fail closed.
    for bad_url in [
        "http://example.com:8787/mcp",
        "http://localhost:8787/mcp",
        "https://127.0.0.1:8787/mcp",
        "http://127.0.0.1@example.com:8787/mcp",
        "http://127.0.0.1:0/mcp",
        "http://127.0.0.1:+8080/mcp",
        "http://127.0.0.1/mcp",
    ] {
        assert!(
            read_loopback_mcp_bearer_token(&mk_mount("impromptu", bad_url, true), Some(&refs)).is_err(),
            "must reject {bad_url}"
        );
    }

    // Relative path, symlink, group/world-readable mode, oversized, and CRLF/whitespace fail closed.
    let rel_refs = SessionBridgeRefs {
        mcp_mount_name: Some("impromptu".into()),
        mcp_token_file: Some("relative.token".into()),
        hook_script_path: None,
    };
    let good_mount = mk_mount("impromptu", "http://127.0.0.1:8787/mcp", true);
    assert!(read_loopback_mcp_bearer_token(&good_mount, Some(&rel_refs)).is_err());

    let link = tmp.path().join("link.token");
    symlink(&tok_file, &link).unwrap();
    let link_refs = SessionBridgeRefs {
        mcp_mount_name: Some("impromptu".into()),
        mcp_token_file: Some(link.to_string_lossy().into_owned()),
        hook_script_path: None,
    };
    assert!(read_loopback_mcp_bearer_token(&good_mount, Some(&link_refs)).is_err());

    std::fs::set_permissions(&tok_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(read_loopback_mcp_bearer_token(&good_mount, Some(&refs)).is_err());
    std::fs::set_permissions(&tok_file, std::fs::Permissions::from_mode(0o600)).unwrap();

    std::fs::write(&tok_file, "a".repeat(MAX_MCP_BEARER_TOKEN_BYTES + 1)).unwrap();
    assert!(read_loopback_mcp_bearer_token(&good_mount, Some(&refs)).is_err());

    for bad_tok in ["", "   ", "abc def", "abc\r\nX-Injected: 1"] {
        std::fs::write(&tok_file, bad_tok).unwrap();
        assert!(
            read_loopback_mcp_bearer_token(&good_mount, Some(&refs)).is_err(),
            "must reject token {bad_tok:?}"
        );
    }
}

#[tokio::test]
async fn lead_mcp_tools_reply_conversation_waiting_and_tasks_parity() {
    let tmp = TempDir::new().unwrap();
    let rt_root = tmp.path().join("rt");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();

    let toml_cfg = r#"
[agents.lead-profile]
runtime = "alpha"
mcp_capabilities = ["store", "swarm", "tasks"]

[agents.lead-profile.tool_policy]
two_way = "allow"
"#;
    let store = Arc::new(
        in_memory_store()
            .with_protected_writes(ProtectedWrites::from(host_protected_writes_rules())),
    );
    register_agent_schemas_on_store(&store).unwrap();
    let rt = FakeCliRuntime::new("alpha", &["store", "swarm", "tasks"]);
    #[derive(Default)]
    struct RecordingWaitingHandler {
        plans: Mutex<Vec<(String, String, Vec<String>)>>,
        sets: Mutex<Vec<(String, Value)>>,
    }
    #[async_trait]
    impl McpWaitingHandler for RecordingWaitingHandler {
        async fn plan_initial_waits(
            &self,
            caller: &Caller,
            node_id: &str,
            targets: &[String],
        ) -> Result<PlannedWaitOps, String> {
            self.plans.lock().unwrap().push((
                caller.principal.clone(),
                node_id.to_string(),
                targets.to_vec(),
            ));
            let mut tags = Vec::new();
            let mut ops = Vec::new();
            for t in targets {
                if t.trim().is_empty() || !t.contains(':') {
                    return Err(format!("invalid wait target '{t}'"));
                }
                tags.push(format!("stub_wait:{t}"));
                ops.push(impromptu_store::CommitOp::EmitEvent {
                    kind: "wait.opened".into(),
                    target: node_id.into(),
                    actor: caller.principal.clone(),
                    payload: json!({ "wait_target": t }),
                });
            }
            Ok(PlannedWaitOps { tags, ops })
        }
        async fn set_waiting_on(
            &self,
            _store: &Arc<Store>,
            caller: &Caller,
            request: Value,
        ) -> Result<Value, String> {
            self.sets
                .lock()
                .unwrap()
                .push((caller.principal.clone(), request.clone()));
            if request
                .get("add")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|v| v.as_str().is_some_and(|s| s.trim().is_empty())))
            {
                return Err("invalid blank wait target".into());
            }
            Ok(json!({ "ok": true, "changed": true, "echo": request }))
        }
    }
    let waiting = Arc::new(RecordingWaitingHandler::default());
    let waiting_cfg: Arc<dyn McpWaitingHandler> = waiting.clone();
    let coord = make_coordinator(store.clone(), rt.clone(), toml_cfg, &rt_root, move |b| {
        b.waiting_handler = Some(waiting_cfg.clone());
    });
    let client = http_client();

    // Seed a human root message on `main` (without a `thread:<id>` tag, matching Chat/Store)
    // and a nested human reply linked solely via `replies_to`.
    let human = Caller::human("owner").unwrap();
    store
        .commit_as(
            &human,
            &[],
            &[
                impromptu_store::CommitOp::PutNode {
                    id: Some("msg-human-root".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: human.principal.clone(),
                    body: json!({
                        "body": "Please ship feature X",
                        "channel": "main",
                        "created_at": 1_000,
                    }),
                },
                impromptu_store::CommitOp::PutNode {
                    id: Some("msg-human-nested".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: human.principal.clone(),
                    body: json!({
                        "body": "And keep it minimal",
                        "channel": "main",
                        "created_at": 2_000,
                    }),
                },
                impromptu_store::CommitOp::PutEdge {
                    actor: human.principal.clone(),
                    src: "msg-human-nested".into(),
                    dst: impromptu_store::Handle::Node("msg-human-root".into()),
                    kind: Some("replies_to".into()),
                },
            ],
        )
        .unwrap();

    let sess = coord
        .create_session(CreateSessionRequest::new(
            "lead-profile",
            work.to_str().unwrap(),
        ))
        .await
        .unwrap();
    let mcp = rt.last_open().bridges.mcp.unwrap();

    // 1. `store_reply` with `body` (no `text`), omitted `channel` -> inherits `main` (never
    //    `channel:general`), accepts `to` and `waiting_on`, emits `message` + `wait.opened`.
    let reply = mcp_call_ok(
        &client,
        &mcp,
        "store_reply",
        json!({
            "body": "Should we roll out to canary first?",
            "thread_id": "msg-human-root",
            "to": ["human:owner"],
            "waiting_on": ["human:owner"],
        }),
    )
    .await;
    let reply_id = reply["message_id"].as_str().unwrap().to_string();
    let reply_node = store.node_get(&reply_id).unwrap().unwrap();
    assert!(reply_node.has_tag("channel:main"), "{:?}", reply_node.tags);
    assert!(!reply_node.has_tag("channel:general"), "{:?}", reply_node.tags);
    assert!(reply_node.has_tag("stub_wait:human:owner"), "{:?}", reply_node.tags);
    assert_eq!(reply_node.body["channel"], "main");
    assert_eq!(reply_node.body["body"], "Should we roll out to canary first?");
    assert_eq!(reply_node.body["to"], json!(["human:owner"]));
    assert_eq!(
        *waiting.plans.lock().unwrap(),
        vec![(
            "agent:lead-profile".to_string(),
            reply_id.clone(),
            vec!["human:owner".to_string()],
        )]
    );
    let evs = store.events_since(0, Some(200)).unwrap();
    assert!(evs.iter().any(|e| e.kind == "message" && e.payload["message_id"] == reply_id));
    assert!(evs.iter().any(|e| {
        e.kind == "wait.opened"
            && e.target == reply_id
            && e.payload["wait_target"] == "human:owner"
    }));

    // Invalid or whitespace-only `waiting_on` fails closed before committing any orphan message.
    let msg_count_before = store
        .node_query(impromptu_store::NodeQuery {
            tags: vec!["message".into()],
            ..Default::default()
        })
        .unwrap()
        .len();
    for bad_target in ["bad", "  "] {
        let bad = mcp_call_raw(
            &client,
            &mcp,
            "store_reply",
            json!({ "body": "Must not commit", "waiting_on": [bad_target] }),
        )
        .await;
        assert!(bad.get("error").is_some() || bad["result"]["isError"] == true, "{bad}");
    }
    assert_eq!(
        store
            .node_query(impromptu_store::NodeQuery {
                tags: vec!["message".into()],
                ..Default::default()
            })
            .unwrap()
            .len(),
        msg_count_before
    );

    // Root `store_reply` omitting `channel` defaults to `main` (not `general`) and skips the
    // waiting delegate when `waiting_on` is empty.
    let plans_before_empty = waiting.plans.lock().unwrap().len();
    let root_main = mcp_call_ok(
        &client,
        &mcp,
        "store_reply",
        json!({ "body": "Standalone update", "waiting_on": [] }),
    )
    .await;
    assert_eq!(waiting.plans.lock().unwrap().len(), plans_before_empty);
    let root_main_node = store
        .node_get(root_main["message_id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert!(root_main_node.has_tag("channel:main"), "{:?}", root_main_node.tags);
    assert!(!root_main_node.has_tag("channel:general"));
    assert!(!root_main_node.tags.iter().any(|t| t.starts_with("stub_wait:")));

    // Reply nested under `msg-human-nested` and a second thread on `imp::sandbox`.
    let deep = mcp_call_ok(
        &client,
        &mcp,
        "store_reply",
        json!({
            "text": "Deep reply",
            "thread_id": "msg-human-nested",
        }),
    )
    .await;
    let deep_id = deep["message_id"].as_str().unwrap().to_string();

    // 2. `store_conversation` traverses incoming `replies_to` tree from human root message.
    let conv = mcp_call_ok(
        &client,
        &mcp,
        "store_conversation",
        json!({ "thread_id": "msg-human-root" }),
    )
    .await;
    let ids: Vec<&str> = conv["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        vec!["msg-human-root", "msg-human-nested", reply_id.as_str(), deep_id.as_str()],
        "unexpected conversation order/set: {conv}"
    );

    // 3. `set_waiting_on` delegates to `McpWaitingHandler` (full swarm-owned CAS, tag, and
    //    `attention_reason` semantics are tested end-to-end in `ui/tests/agents_api_test.rs`
    //    and `plugins/swarm/tests/waiting_test.rs`).
    let set_res = mcp_call_ok(
        &client,
        &mcp,
        "set_waiting_on",
        json!({
            "node_id": format!("node:{reply_id}"),
            "add": ["role:reviewer"],
            "clear": null,
            "set": null,
            "attention_reason": "decision",
            "reason": "needs rollout approval",
            "expected_version": reply_node.version,
        }),
    )
    .await;
    assert_eq!(set_res["changed"], true);
    assert_eq!(
        set_res["echo"],
        json!({
            "node_id": reply_id,
            "add": ["role:reviewer"],
            "attention_reason": "decision",
            "reason": "needs rollout approval",
            "expected_version": reply_node.version,
        })
    );
    let set_empty = mcp_call_ok(
        &client,
        &mcp,
        "set_waiting_on",
        json!({ "node_id": reply_id, "set": [] }),
    )
    .await;
    assert_eq!(set_empty["echo"], json!({ "node_id": reply_id, "set": [] }));
    let blank_add = mcp_call_raw(
        &client,
        &mcp,
        "set_waiting_on",
        json!({ "node_id": reply_id, "add": ["  "] }),
    )
    .await;
    assert!(blank_add.get("error").is_some() || blank_add["result"]["isError"] == true, "{blank_add}");
    // Reserved system nodes (`agent_session`) are rejected before invoking the delegate.
    let sets_before_reserved = waiting.sets.lock().unwrap().len();
    let reserved = mcp_call_raw(
        &client,
        &mcp,
        "set_waiting_on",
        json!({ "node_id": sess.session_id, "clear": true }),
    )
    .await;
    assert!(reserved.get("error").is_some() || reserved["result"]["isError"] == true, "{reserved}");
    assert_eq!(waiting.sets.lock().unwrap().len(), sets_before_reserved);
    assert!(waiting
        .sets
        .lock()
        .unwrap()
        .iter()
        .all(|(caller, _)| caller == "agent:lead-profile"));

    // Standalone bridge without `waiting_handler` allows empty `waiting_on: []` and fails closed
    // on non-empty `waiting_on` (no orphan message) and `set_waiting_on`.
    let standalone_inbox =
        impromptu_agents::InboxBroker::new(store.clone(), Caller::agent("agents").unwrap(), 5_000);
    let standalone_policy = AgentToolPolicy {
        two_way: impromptu_agents::wire::PolicyAction::Allow,
        ..AgentToolPolicy::default()
    };
    let standalone = impromptu_agents::McpBridge::start(impromptu_agents::McpBridgeStartConfig {
        session_id: "asess-standalone-wait".into(),
        agent_id: "lead-profile".into(),
        runtime_id: "alpha".into(),
        cwd: work.to_string_lossy().into_owned(),
        allowed_capabilities: vec!["swarm".into()],
        tool_policy: standalone_policy,
        store: store.clone(),
        caller: Caller::agent("lead-profile").unwrap(),
        inbox: standalone_inbox,
        registry: McpToolRegistry::with_builtin_tools(),
        runtime_root: Some(rt_root.clone()),
        extra_redacted_literals: Vec::new(),
    })
    .await
    .unwrap();
    let _ = mcp_call_ok(
        &client,
        standalone.descriptor(),
        "store_reply",
        json!({ "body": "No waits needed", "waiting_on": [] }),
    )
    .await;
    let before_sa = store
        .node_query(impromptu_store::NodeQuery {
            tags: vec!["message".into()],
            ..Default::default()
        })
        .unwrap()
        .len();
    let sa_reply = mcp_call_raw(
        &client,
        standalone.descriptor(),
        "store_reply",
        json!({ "body": "Blocked standalone", "waiting_on": ["human:owner"] }),
    )
    .await;
    assert!(sa_reply.get("error").is_some() || sa_reply["result"]["isError"] == true, "{sa_reply}");
    assert_eq!(
        store
            .node_query(impromptu_store::NodeQuery {
                tags: vec!["message".into()],
                ..Default::default()
            })
            .unwrap()
            .len(),
        before_sa
    );
    let sa_set = mcp_call_raw(
        &client,
        standalone.descriptor(),
        "set_waiting_on",
        json!({ "node_id": reply_id, "clear": true }),
    )
    .await;
    assert!(sa_set.get("error").is_some() || sa_set["result"]["isError"] == true, "{sa_set}");
    drop(standalone);

    // 4. `task_create`/`task_get`/`task_list`/`task_update` with `origin_message_id`, `channel`,
    //    `acceptance`, `file_scopes`, `depends_on`, `parent_id`, omitting `thread_id`.
    let bad_tid = mcp_call_raw(
        &client,
        &mcp,
        "task_create",
        json!({ "title": "No human thread", "thread_id": "msg-human-root" }),
    )
    .await;
    assert!(bad_tid.get("error").is_some() || bad_tid["result"]["isError"] == true, "{bad_tid}");

    let parent = mcp_call_ok(
        &client,
        &mcp,
        "task_create",
        json!({ "title": "Parent epic", "channel": "imp::flywheel" }),
    )
    .await;
    let parent_id = parent["task_id"].as_str().unwrap().to_string();
    let prereq = mcp_call_ok(
        &client,
        &mcp,
        "task_create",
        json!({ "title": "Prereq slice", "channel": "imp::flywheel" }),
    )
    .await;
    let prereq_id = prereq["task_id"].as_str().unwrap().to_string();
    let child = mcp_call_ok(
        &client,
        &mcp,
        "task_create",
        json!({
            "title": "Child slice",
            "description": "Implement feature X",
            "priority": 1,
            "channel": "imp::flywheel",
            "origin_message_id": "msg-human-nested",
            "acceptance": ["passes unit tests"],
            "file_scopes": ["plugins/agents/**"],
            "depends_on": [prereq_id],
            "parent_id": parent_id,
        }),
    )
    .await;
    let child_id = child["task_id"].as_str().unwrap().to_string();
    let child_node = store.node_get(&child_id).unwrap().unwrap();
    assert!(child_node.has_tag("channel:imp::flywheel"), "{:?}", child_node.tags);
    assert_eq!(child_node.body["channel"], "imp::flywheel");
    assert_eq!(child_node.body["origin_message_id"], "msg-human-nested");
    assert_eq!(child_node.body["origin_thread_id"], "msg-human-root");
    assert!(child_node.body.get("thread_id").is_none(), "{:?}", child_node.body);
    assert_eq!(child_node.body["acceptance"], json!(["passes unit tests"]));
    assert_eq!(child_node.body["file_scopes"], json!(["plugins/agents/**"]));
    assert_eq!(
        store.node_get("tasks:dag_epoch").unwrap().unwrap().body["epoch"],
        1
    );
    let got = mcp_call_ok(&client, &mcp, "task_get", json!({ "task_id": child_id })).await;
    assert_eq!(got["parent_id"], parent_id);
    assert_eq!(got["depends_on"], json!([prereq_id]));
    assert_eq!(got["derived_from"], json!(["node:msg-human-nested"]));

    // `store_reply` with `node_id` inherits task channel and is visible via `store_conversation(node_id)`.
    let note = mcp_call_ok(
        &client,
        &mcp,
        "store_reply",
        json!({ "body": "Task note", "node_id": child_id }),
    )
    .await;
    let note_node = store.node_get(note["message_id"].as_str().unwrap()).unwrap().unwrap();
    assert!(note_node.has_tag("channel:imp::flywheel"), "{:?}", note_node.tags);
    let node_conv = mcp_call_ok(
        &client,
        &mcp,
        "store_conversation",
        json!({ "node_id": child_id, "channel": "imp::flywheel" }),
    )
    .await;
    assert_eq!(node_conv["count"], 1, "{node_conv}");

    let listed = mcp_call_ok(
        &client,
        &mcp,
        "task_list",
        json!({ "channel": "imp::flywheel", "parent_id": parent_id }),
    )
    .await;
    assert_eq!(listed["count"], 1, "{listed}");
    assert_eq!(listed["tasks"][0]["id"], child_id);

    // `task_update` updates `acceptance`, `file_scopes`, `depends_on`, `parent_id`, bumps epoch,
    // and rejects dependency cycles.
    let cycle = mcp_call_raw(
        &client,
        &mcp,
        "task_update",
        json!({ "task_id": prereq_id, "depends_on": [child_id] }),
    )
    .await;
    assert!(cycle.get("error").is_some() || cycle["result"]["isError"] == true, "{cycle}");
    let _ = mcp_call_ok(
        &client,
        &mcp,
        "task_update",
        json!({
            "task_id": child_id,
            "acceptance": ["passes unit tests", "passes doctor"],
            "file_scopes": ["plugins/agents/**", "specs/**"],
            "depends_on": [],
            "parent_id": "",
            "channel": "main",
        }),
    )
    .await;
    let got2 = mcp_call_ok(&client, &mcp, "task_get", json!({ "task_id": child_id })).await;
    assert!(got2["parent_id"].is_null());
    assert_eq!(got2["depends_on"], json!([]));
    assert_eq!(got2["task"]["body"]["channel"], "main");
    assert_eq!(
        store.node_get("tasks:dag_epoch").unwrap().unwrap().body["epoch"],
        2
    );

    // 5. Reject `agent:agents` as MCP bridge caller.
    let inbox =
        impromptu_agents::InboxBroker::new(store.clone(), Caller::agent("agents").unwrap(), 5_000);
    let err = match impromptu_agents::McpBridge::start(impromptu_agents::McpBridgeStartConfig {
        session_id: "asess-bad".into(),
        agent_id: "agents".into(),
        runtime_id: "alpha".into(),
        cwd: work.to_string_lossy().into_owned(),
        allowed_capabilities: vec!["store".into()],
        tool_policy: AgentToolPolicy::default(),
        store: store.clone(),
        caller: Caller::agent("agents").unwrap(),
        inbox,
        registry: McpToolRegistry::with_builtin_tools(),
        runtime_root: Some(rt_root.clone()),
        extra_redacted_literals: Vec::new(),
    })
    .await
    {
        Ok(_) => panic!("expected agent:agents MCP bridge caller to be rejected"),
        Err(e) => e,
    };
    assert!(err.contains("agent:agents"), "{err}");

    coord.close_session(&sess.session_id).await.unwrap();
}
