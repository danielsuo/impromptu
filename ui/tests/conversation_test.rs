//! HTTP, validation, auth/CSRF, `/api/state`, and SSE tests for `/api/reply`.

use crate::common::*;
use impromptu_store::NodePutReq;
use impromptu_tape::{traces_db_path_for_store, TraceDb};

#[tokio::test]
async fn conversation_api_reply_query_state_and_sse() {
    let u = Ui::start_cfg("conv_api.db", |c| c).await;
    let human = impromptu_store::human_caller();
    u.store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-1".into()),
                tags: vec!["task".into()],
                body: json!({ "title": "Wire UI", "status": "open" }),
                ..Default::default()
            },
        )
        .unwrap();
    u.store
        .node_put(
            &human,
            NodePutReq {
                id: Some("thread-1".into()),
                tags: vec!["note".into()],
                body: json!({ "title": "Main thread" }),
                ..Default::default()
            },
        )
        .unwrap();

    // TraceDb entries must never leak into Conversation.
    let tdb = TraceDb::open(traces_db_path_for_store(&u.db)).unwrap();
    tdb.append("worker-1", 1, 0, "model.thought", json!({ "text": "internal thought" })).unwrap();
    tdb.append("worker-1", 1, 1, "tool.call", json!({ "name": "bash" })).unwrap();

    let mut sse = SseConn::ready(u.addr).await.unwrap();

    // Validation errors on /api/reply.
    let empty_err = u.req("POST", "/api/reply", Some(r#"{"body":"   "}"#), 400).await;
    assert_eq!(empty_err["ok"], false);
    u.req("POST", "/api/reply", Some(r#"{"body":"hi","extra":1}"#), 400).await;
    u.req("POST", "/api/reply", Some(r#"{"body":"hi","node_id":"missing-node"}"#), 404).await;
    u.req("POST", "/api/reply", Some(r#"{"body":"hi","store":"other.db"}"#), 400).await;

    // Cross-origin POST /api/reply must be blocked by CSRF middleware.
    let csrf =
        raw_http(u.addr, "POST", "/api/reply", &[("Origin", "https://evil.example")], Some(r#"{"body":"hi"}"#))
            .await;
    assert_eq!(csrf.status, 403);

    // Valid reply creates a message node, emits StoreEventKind::Message, and preserves TraceDb separation.
    let r1 = u
        .req(
            "POST",
            "/api/reply",
            Some(r#"{"body":"Hello team","thread_id":"thread-1","node_id":"task-1","to":["worker-1"]}"#),
            201,
        )
        .await;
    assert_eq!(r1["ok"], true);
    assert!(r1["message"]["tags"].as_array().unwrap().iter().any(|t| t == "message"));
    assert_eq!(r1["conversation_message"]["body"], "Hello team");
    assert_eq!(r1["conversation_message"]["author"], "human");
    assert_eq!(r1["conversation_message"]["thread_id"], "thread-1");
    assert_eq!(r1["conversation_message"]["node_id"], "task-1");
    assert_eq!(r1["conversation_message"]["to"], json!(["agent:worker-1"]));
    assert_eq!(r1["event"]["kind"], "message");

    // SSE receives store_event (kind=message) + refresh, without trace_delta.
    let sse_buf = sse
        .until(
            2,
            |b| b.contains("event: store_event") && b.contains("\"kind\":\"message\"") && b.contains("Hello team"),
            "store_event message",
        )
        .await;
    assert!(!sse_buf.contains("event: trace_delta"));

    // Second message without thread/node.
    u.req("POST", "/api/reply", Some(r#"{"body":"General ping","to":["role:lead"]}"#), 201).await;

    // /api/state exposes conversation cleanly without internal TraceDb entries.
    let st = u.req("GET", "/api/state", None, 200).await;
    let conv = st["conversation"].as_array().unwrap();
    assert_eq!(conv.len(), 2);
    assert_eq!(conv[0]["body"], "Hello team");
    assert_eq!(conv[0]["thread_id"], "thread-1");
    assert_eq!(conv[0]["node_id"], "task-1");
    assert_eq!(conv[1]["body"], "General ping");
    assert_eq!(conv[1]["to"], json!(["role:lead"]));
    let conv_str = serde_json::to_string(conv).unwrap();
    assert!(!conv_str.contains("internal thought"));
    assert!(!conv_str.contains("model.thought"));
}

#[tokio::test]
async fn conversation_routes_require_auth_when_remote_token_configured() {
    let u = Ui::start_cfg("conv_auth.db", |mut c| {
        c.allow_remote = true;
        c.auth_token = Some("conv-secret-token".into());
        c
    })
    .await;

    let unauth_get = raw_http(u.addr, "GET", "/api/state", &[], None).await;
    assert_eq!(unauth_get.status, 401);

    let unauth_post =
        raw_http(u.addr, "POST", "/api/reply", &[], Some(r#"{"body":"hi"}"#)).await;
    assert_eq!(unauth_post.status, 401);

    let auth = [("Authorization", "Bearer conv-secret-token")];
    let ok_post =
        raw_http(u.addr, "POST", "/api/reply", &auth, Some(r#"{"body":"authed hello"}"#)).await;
    assert_eq!(ok_post.status, 201);

    let ok_get = raw_http(u.addr, "GET", "/api/state", &auth, None).await;
    assert_eq!(ok_get.status, 200);
    assert!(ok_get.body().contains("authed hello"));
}

#[tokio::test]
async fn viewer_username_bootstrap_header_override_and_wake_router_human_post() {
    let u = Ui::start_cfg("viewer_user.db", |mut c| {
        c.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
        c.with_human_user("cfguser")
    })
    .await;

    // 1. Default shell, /api/state, and /api/ui/plugins expose configured user_name + viewer.
    let shell_default = raw_http(u.addr, "GET", "/", &[], None).await;
    assert_eq!(shell_default.status, 200);
    assert!(
        shell_default
            .body()
            .contains(r#"<meta name="imp-user-name" content="cfguser">"#),
        "expected imp-user-name meta in shell HTML: {}",
        &shell_default.body()[..shell_default.body().len().min(800)]
    );
    assert!(shell_default.body().contains(r#""user_name":"cfguser""#));

    let st_default = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st_default["user_name"], "cfguser");
    assert_eq!(st_default["viewer"]["user_name"], "cfguser");
    assert_eq!(st_default["viewer"]["principal"], "human:cfguser");

    let pl_default = u.req("GET", "/api/mvp/plugins", None, 200).await;
    assert_eq!(pl_default["user_name"], "cfguser");
    assert_eq!(pl_default["viewer"]["user_name"], "cfguser");

    // 2. Authenticated/proxy request header overrides configured user & OS $USER and strips @domain.
    let proxy_hdrs = [("X-Forwarded-User", "  Jdoe@example.com  ")];
    let shell_hdr = raw_http(u.addr, "GET", "/", &proxy_hdrs, None).await;
    assert_eq!(shell_hdr.status, 200);
    assert!(
        shell_hdr
            .body()
            .contains(r#"<meta name="imp-user-name" content="jdoe" data-source="header">"#),
        "expected header-sourced imp-user-name meta"
    );
    assert!(shell_hdr.body().contains(r#""user_name":"jdoe""#));

    let st_hdr = raw_http(u.addr, "GET", "/api/state", &proxy_hdrs, None).await;
    assert_eq!(st_hdr.status, 200);
    let st_hdr_json: serde_json::Value = serde_json::from_str(st_hdr.body()).unwrap();
    assert_eq!(st_hdr_json["user_name"], "jdoe");
    assert_eq!(st_hdr_json["viewer"]["user_name"], "jdoe");
    assert_eq!(st_hdr_json["viewer"]["principal"], "human:jdoe");

    // 3. Human message committed via /api/commit with body.author="human:jdoe" keeps a canonical
    //    `human:*` owner/principal so WakeRouter still delivers `human_post` wakes to channel lead.
    let now = epoch_ms();
    let commit_body = json!({
        "ops": [
            {
                "PutNode": {
                    "id": "msg-jdoe-1",
                    "tags": ["message"],
                    "body": {
                        "body": "Hello from jdoe",
                        "author": "human:jdoe",
                        "channel": "main",
                        "created_at": now
                    }
                }
            }
        ]
    })
    .to_string();
    let commit_resp = raw_http(
        u.addr,
        "POST",
        "/api/commit",
        &[("content-type", "application/json"), ("x-forwarded-user", "jdoe@example.com")],
        Some(&commit_body),
    )
    .await;
    assert_eq!(commit_resp.status, 200, "commit failed: {}", commit_resp.body());
    let node = u.store.node_get("msg-jdoe-1").unwrap().unwrap();
    assert!(impromptu_store::is_human_principal(&node.owner), "owner={}", node.owner);
    assert_eq!(node.body["author"], "human:jdoe");
    assert!(impromptu_store::is_human_principal(node.body["author"].as_str().unwrap()));

    // Verify WakeRouter recognizes the committed principal + body as a `human_post` and wakes `lead`.
    let hook_store = impromptu_store::in_memory_store();
    impromptu_swarm::configure_swarm_store(&hook_store);
    hook_store.install_hook_plugin(&impromptu_swarm::WakeRouter::default()).unwrap();
    hook_store
        .install_hook_plugin(&impromptu_swarm::AttentionCap {
            enabled: true,
            window_ms: 0,
            deliver_leading_edge: true,
        })
        .unwrap();
    let admin = impromptu_store::Caller::human("admin").unwrap();
    impromptu_swarm::actor_upsert(
        &hook_store,
        &admin,
        impromptu_swarm::ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    hook_store
        .node_put(
            &impromptu_store::Caller::new(node.owner.clone()),
            impromptu_store::NodePutReq {
                id: Some("msg-jdoe-wake".into()),
                tags: vec!["message".into()],
                body: node.body.clone(),
                expected_version: None,
            },
        )
        .unwrap();
    let evs = hook_store.events_since(0, None).unwrap();
    let lead_woke = evs.iter().any(|ev| {
        ev.kind == impromptu_swarm::EVENT_WAKE_DELIVER
            && ev.target == "agent:lead"
            && ev.payload["reason"].as_str() == Some("human_post")
    });
    assert!(
        lead_woke,
        "expected WakeRouter to deliver human_post wake to agent:lead; evs={evs:?}"
    );
}

#[tokio::test]
async fn chat_ui_thread_replies_commit_replies_to_and_wake_agents_with_live_swarm_hooks() {
    use impromptu_store::{
        in_memory_store, Caller, CommitMeta, CommitOp, Precondition, RpcStoreOpener,
    };
    use impromptu_swarm::{
        actor_upsert, configure_swarm_store, ActorUpsertReq, Swarm, EDGE_KIND_REPLIES_TO,
        EVENT_WAKE_DELIVER,
    };
    use std::sync::Arc;

    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let dir = tempfile::tempdir().unwrap();
    let db_p = dir.path().join("reply_hooks.db");
    let store = in_memory_store();
    configure_swarm_store(&store);
    store.install_hook_plugin(&Swarm::default()).unwrap();

    let admin = Caller::human("owner").unwrap();
    for (id, role) in [("lead", "lead"), ("worker1", "worker")] {
        actor_upsert(
            &store,
            &admin,
            ActorUpsertReq {
                id: Some(id.into()),
                handles: vec![format!("agent:{id}"), format!("role:{role}")],
                ..Default::default()
            },
        )
        .unwrap();
    }
    let mut srv_cfg = impromptu_ui::ServerConfig::new(db_p.clone())
        .with_embedded_plugin_assets([impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "swarm",
            assets: impromptu_swarm::EMBEDDED_UI_ASSETS,
        }])
        .with_preopened_store(
            store.clone(),
            db_p.clone(),
            Arc::new(RpcStoreOpener::default()),
        );
    srv_cfg.port = 0;
    let srv = impromptu_ui::start_server(srv_cfg).await.unwrap();
    let u = Ui::from_parts(dir, db_p, store, srv);

    // 1. Embedded `plugins/swarm/ui/dist/{graph,feed,thread}.js` served by the UI server must
    //    emit canonical `replies_to` (never retired `reply_to`) and allow `channel:*` replies.
    let plugins = u.req("GET", "/api/mvp/plugins", None, 200).await;
    let swarm_sha = plugins["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "swarm")
        .and_then(|p| p["sha16"].as_str())
        .expect("swarm UI plugin must be served");
    let graph_js =
        raw_http(u.addr, "GET", &format!("/plugin-assets/swarm/{swarm_sha}/ui/dist/graph.js"), &[], None)
            .await;
    assert_eq!(graph_js.status, 200);
    let resolve_import_local = |src: &str, remote: &str| -> String {
        let needle = format!("{remote} as ");
        for line in src
            .lines()
            .filter(|l| l.starts_with("import ") || l.starts_with("import{"))
        {
            if let Some(pos) = line.find(&needle) {
                let prev_ok = pos == 0
                    || !matches!(
                        line.as_bytes()[pos - 1],
                        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'$'
                    );
                if prev_ok {
                    let rest = &line[pos + needle.len()..];
                    let end = rest
                        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
                        .unwrap_or(rest.len());
                    if end > 0 {
                        return rest[..end].to_string();
                    }
                }
            }
        }
        remote.to_string()
    };
    let put_local = resolve_import_local(graph_js.body(), "putRepliesToEdge");
    assert!(
        graph_js.body().contains(&format!("{put_local}(")),
        "served graph.js must emit typed putRepliesToEdge(...) on reply writes"
    );
    assert!(
        !graph_js.body().contains("kind:EDGE_REPLY_TO")
            && !graph_js.body().contains("kind: EDGE_REPLY_TO")
            && !graph_js.body().contains("export const EDGE_REPLY_TO")
            && !graph_js.body().contains("as EDGE_REPLY_TO"),
        "served graph.js must not emit or export retired EDGE_REPLY_TO"
    );
    let msg_body_js = raw_http(
        u.addr,
        "GET",
        &format!("/plugin-assets/swarm/{swarm_sha}/ui/dist/message_body.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(msg_body_js.status, 200);
    assert!(
        msg_body_js.body().contains("EDGE_REPLIES_TO") && msg_body_js.body().contains("'channel:*'"),
        "served message_body.js SWARM_CHAT_WRITES must allow EDGE_REPLIES_TO and 'channel:*'"
    );
    assert!(
        !msg_body_js.body().contains("'reply_to'"),
        "served message_body.js must not list retired 'reply_to'"
    );
    let resolve_export_local = |src: &str, exported: &str| -> String {
        let needle = format!(" as {exported}");
        let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
        for line in src
            .lines()
            .filter(|l| l.starts_with("export ") || l.starts_with("export{"))
        {
            if let Some(pos) = line.find(&needle) {
                let after = pos + needle.len();
                let next_ok = after == line.len() || !is_ident(line.as_bytes()[after]);
                if next_ok {
                    let bytes = &line.as_bytes()[..pos];
                    let start = bytes.iter().rposition(|&b| !is_ident(b)).map_or(0, |i| i + 1);
                    if start < pos {
                        return line[start..pos].to_string();
                    }
                }
            }
        }
        exported.to_string()
    };
    let msg_writes_local = resolve_export_local(msg_body_js.body(), "SWARM_CHAT_WRITES");
    let thread_manifest_local = resolve_export_local(msg_body_js.body(), "SWARM_THREAD_MANIFEST");
    assert!(
        msg_body_js.body().lines().any(|l| {
            l.contains(&format!("const {thread_manifest_local}="))
                && l.contains("entry:'ui/dist/thread.js'")
                && l.contains(&format!("writes:{msg_writes_local}"))
        }),
        "served message_body.js SWARM_THREAD_MANIFEST capabilities.writes must bind SWARM_CHAT_WRITES"
    );
    let feed_js = raw_http(
        u.addr,
        "GET",
        &format!("/plugin-assets/swarm/{swarm_sha}/ui/dist/feed.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(feed_js.status, 200);
    let feed_writes_local = resolve_import_local(feed_js.body(), "SWARM_CHAT_WRITES");
    assert!(
        feed_js
            .body()
            .contains(&format!("writes:{feed_writes_local}"))
            && !feed_js.body().contains("'reply_to'"),
        "served feed.js capabilities.writes must bind SWARM_CHAT_WRITES"
    );
    let thread_js = raw_http(
        u.addr,
        "GET",
        &format!("/plugin-assets/swarm/{swarm_sha}/ui/dist/thread.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(thread_js.status, 200);
    assert!(
        thread_js.body().lines().any(|l| {
            (l.starts_with("export ") || l.starts_with("export{"))
                && l.contains("SWARM_THREAD_MANIFEST")
        }) && !thread_js.body().contains("'reply_to'"),
        "served thread.js must re-export SWARM_THREAD_MANIFEST and omit retired 'reply_to'"
    );

    // Seed a top-level human message, an agent reply under it, a nested reply under the agent
    // reply, and a non-main channel root message.
    let mk_ui_commit = |id: &str,
                        op_id: &str,
                        text: &str,
                        reply_to: Option<&str>,
                        channel: Option<&str>,
                        mention_agent: Option<&str>,
                        edge_kind: &str,
                        ts: i64| {
        let mut body = json!({
            "body": text,
            "author": "human:owner",
            "created_at": ts,
            "client_op_id": op_id,
        });
        let mut tags = vec![json!("message")];
        if let Some(ch) = channel {
            body["channel"] = json!(ch);
            tags.push(json!(format!("channel:{ch}")));
        }
        if let Some(parent) = reply_to {
            body["thread_id"] = json!(parent);
            body["reply_to"] = json!(parent);
        }
        if let Some(m) = mention_agent {
            body["to"] = json!([m]);
        }
        let mut ops = vec![json!({ "PutNode": { "id": id, "tags": tags, "body": body } })];
        if let Some(parent) = reply_to {
            ops.push(json!({ "PutEdge": { "src": id, "dst": format!("node:{parent}"), "kind": edge_kind } }));
        }
        if let Some(m) = mention_agent {
            ops.push(json!({ "PutEdge": { "src": id, "dst": format!("agent:{m}"), "kind": "mentions" } }));
        }
        let mut ev_payload = json!({ "message_id": id, "client_op_id": op_id });
        if let Some(parent) = reply_to {
            ev_payload["reply_to"] = json!(parent);
        }
        if let Some(m) = mention_agent {
            ev_payload["to"] = json!([m]);
        }
        ops.push(json!({
            "EmitEvent": { "kind": "message", "target": reply_to.unwrap_or(id), "payload": ev_payload }
        }));
        json!({
            "client_op_id": op_id,
            "preconditions": [{ "NodeVersion": { "id": id, "expected": 0 } }],
            "ops": ops,
        })
    };

    // Root human message.
    let root_payload = mk_ui_commit("msg-root", "op-root", "Root question", None, None, None, EDGE_KIND_REPLIES_TO, 1_000);
    u.req("POST", "/api/commit", Some(&root_payload.to_string()), 200).await;

    // Agent reply under `msg-root` and nested agent reply under `msg-agent-1`.
    let worker = Caller::agent("worker1").unwrap();
    u.store
        .commit_with_meta(
            &worker,
            &[Precondition::NodeVersion { id: "msg-agent-1".into(), expected: 0 }],
            &[
                CommitOp::PutNode {
                    id: Some("msg-agent-1".into()),
                    tags: vec!["message".into()],
                    owner: worker.principal.clone(),
                    body: json!({
                        "body": "Agent reply 1",
                        "author": "agent:worker1",
                        "created_at": 1_100,
                        "thread_id": "msg-root",
                        "reply_to": "msg-root",
                    }),
                },
                CommitOp::PutEdge {
                    actor: worker.principal.clone(),
                    src: "msg-agent-1".into(),
                    dst: impromptu_store::Handle::Node("msg-root".into()),
                    kind: Some(EDGE_KIND_REPLIES_TO.into()),
                },
            ],
            CommitMeta::default(),
        )
        .unwrap();
    u.store
        .commit_with_meta(
            &worker,
            &[Precondition::NodeVersion { id: "msg-nested-2".into(), expected: 0 }],
            &[
                CommitOp::PutNode {
                    id: Some("msg-nested-2".into()),
                    tags: vec!["message".into()],
                    owner: worker.principal.clone(),
                    body: json!({
                        "body": "Nested thread reply 2",
                        "author": "agent:worker1",
                        "created_at": 1_200,
                        "thread_id": "msg-agent-1",
                        "reply_to": "msg-agent-1",
                    }),
                },
                CommitOp::PutEdge {
                    actor: worker.principal.clone(),
                    src: "msg-nested-2".into(),
                    dst: impromptu_store::Handle::Node("msg-agent-1".into()),
                    kind: Some(EDGE_KIND_REPLIES_TO.into()),
                },
            ],
            CommitMeta::default(),
        )
        .unwrap();

    // 2. Retired `kind: "reply_to"` is vetoed 403 by live `Swarm` `store.commit.before` and leaves
    //    zero ghost node/edge in Store.
    let bad = mk_ui_commit("msg-vetoed", "op-vetoed", "Old client reply", Some("msg-root"), None, None, "reply_to", 1_250);
    let veto = u.req("POST", "/api/commit", Some(&bad.to_string()), 403).await;
    let veto_err = veto["error"].as_str().unwrap_or("");
    assert!(
        veto_err.contains("legacy edge kind 'reply_to' is retired")
            && veto_err.contains("replies_to"),
        "unexpected veto error: {veto}"
    );
    assert!(u.store.node_get("msg-vetoed").unwrap().is_none());

    // 3. Canonical `replies_to` replies succeed with HTTP 200 across:
    //    (a) top-level human message -> wakes `agent:lead`
    //    (b) agent reply -> wakes `agent:worker1`
    //    (c) nested thread message -> wakes `agent:lead`
    //    (d) non-main channel thread -> wakes `agent:lead`
    let cases = [
        ("msg-rep-root", "op-rep-root", "Follow-up on root", "msg-root", None, None, "agent:lead", 1_300),
        ("msg-rep-agent", "op-rep-agent", "Thanks @worker1, ship it", "msg-agent-1", None, Some("worker1"), "agent:worker1", 1_400),
        ("msg-rep-nested", "op-rep-nested", "Reply on nested message", "msg-nested-2", None, None, "agent:lead", 1_500),
    ];
    for (id, op_id, text, parent, ch, mention, expected_wake, ts) in cases {
        let before_seq = u.store.head_seq().unwrap();
        let req = mk_ui_commit(id, op_id, text, Some(parent), ch, mention, EDGE_KIND_REPLIES_TO, ts);
        let resp = u.req("POST", "/api/commit", Some(&req.to_string()), 200).await;
        assert_eq!(resp["client_op_id"], op_id);
        let edges = u.store.edge_list_kind(Some(id), None, Some(EDGE_KIND_REPLIES_TO)).unwrap();
        assert_eq!(edges.len(), 1, "expected 1 replies_to edge for {id}");
        assert_eq!(edges[0].dst, format!("node:{parent}"));
        assert!(
            u.store.edge_list_kind(Some(id), None, Some("reply_to")).unwrap().is_empty(),
            "zero retired reply_to edges may be written for {id}"
        );
        u.store.replay_after_cursor().await.unwrap();
        let evs = u.store.events_since(before_seq, None).unwrap();
        assert!(
            evs.iter().any(|e| e.kind == EVENT_WAKE_DELIVER && e.target == expected_wake),
            "reply {id} -> {parent} must wake {expected_wake}; evs={evs:?}"
        );
    }

    // Non-main channel root + reply.
    let ops_root = mk_ui_commit("msg-ops-root", "op-ops-root", "Ops root", None, Some("ops"), None, EDGE_KIND_REPLIES_TO, 1_600);
    u.req("POST", "/api/commit", Some(&ops_root.to_string()), 200).await;
    let before_ops = u.store.head_seq().unwrap();
    let ops_rep = mk_ui_commit("msg-ops-rep", "op-ops-rep", "Ops thread reply", Some("msg-ops-root"), Some("ops"), None, EDGE_KIND_REPLIES_TO, 1_700);
    u.req("POST", "/api/commit", Some(&ops_rep.to_string()), 200).await;
    let ops_edges = u.store.edge_list_kind(Some("msg-ops-rep"), None, Some(EDGE_KIND_REPLIES_TO)).unwrap();
    assert_eq!(ops_edges.len(), 1);
    assert_eq!(ops_edges[0].dst, "node:msg-ops-root");
    u.store.replay_after_cursor().await.unwrap();
    assert!(
        u.store
            .events_since(before_ops, None)
            .unwrap()
            .iter()
            .any(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:lead"),
        "non-main channel reply must wake agent:lead"
    );

    // 4. `GET /api/feed` rolls up all 5 replies (agent + nested + 3 human replies) under `msg-root`
    //    and `GET /api/feed?thread=msg-root` returns the full reply chain with canonical `replies_to`.
    let feed = u.req("GET", "/api/feed?channel=main&limit=20", None, 200).await;
    assert_eq!(feed["reply_summaries"]["msg-root"]["count"], 5, "feed={feed}");
    let thread = u
        .req("GET", "/api/feed?thread_root_id=msg-root&limit=20", None, 200)
        .await;
    let reply_ids: Vec<&str> = thread["replies"]
        .as_array()
        .or_else(|| thread["posts"].as_array())
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    for expected in ["msg-agent-1", "msg-nested-2", "msg-rep-root", "msg-rep-agent", "msg-rep-nested"] {
        assert!(reply_ids.contains(&expected), "missing {expected} in thread replies {reply_ids:?}");
    }

    // 5. Fallback `POST /api/reply` and `POST /api/nodes/{id}/reply` also pass live Swarm hooks
    //    and write only canonical `replies_to` edges.
    let api_rep = u
        .req("POST", "/api/reply", Some(r#"{"body":"API reply","thread_id":"msg-nested-2"}"#), 201)
        .await;
    let api_rep_id = api_rep["message"]["id"].as_str().unwrap();
    assert_eq!(
        u.store.edge_list_kind(Some(api_rep_id), None, Some(EDGE_KIND_REPLIES_TO)).unwrap().len(),
        1
    );
    let node_rep = u
        .req("POST", "/api/nodes/msg-root/reply", Some(r#"{"message":"Node note reply"}"#), 201)
        .await;
    let note_id = node_rep["note"]["id"].as_str().unwrap();
    assert_eq!(
        u.store.edge_list_kind(Some(note_id), None, Some(EDGE_KIND_REPLIES_TO)).unwrap().len(),
        1
    );
}

#[tokio::test]
async fn ts_canonical_write_edge_kinds_match_rust_graph_schema_registry() {
    use impromptu_services::register_inbox_graph_schemas;
    use impromptu_store::GraphSchemaRegistry;
    use impromptu_swarm::{
        register_swarm_graph_schemas, register_waiting_graph_schemas, EDGE_KIND_REPLIES_TO,
    };
    use impromptu_tasks::register_tasks_graph_schemas;
    use std::collections::BTreeSet;

    // 1. Authoritative Rust `GraphSchemaRegistry` union across all workspace providers.
    let mut reg = GraphSchemaRegistry::new();
    register_swarm_graph_schemas(&mut reg).unwrap();
    register_waiting_graph_schemas(&mut reg).unwrap();
    register_tasks_graph_schemas(&mut reg).unwrap();
    register_inbox_graph_schemas(&mut reg).unwrap();
    let rust_kinds: BTreeSet<String> = reg
        .edge_schemas()
        .into_iter()
        .map(|es| es.kind.as_str().to_string())
        .collect();
    assert!(rust_kinds.contains(EDGE_KIND_REPLIES_TO));
    assert!(!rust_kinds.contains("reply_to"));
    assert!(!rust_kinds.contains(""));

    // 2. Compiled & embedded `@imp/core/idb.js` `CANONICAL_WRITE_EDGE_KINDS` tuple (hermetic in
    //    both Cargo and sandboxed test runners).
    let u = Ui::start_cfg("edge_kinds_parity.db", |c| c).await;
    let manifest_hash = &impromptu_ui::asset_pack::embedded_asset_manifest().asset_manifest_hash;
    let idb_js = raw_http(
        u.addr,
        "GET",
        &format!("/assets/{manifest_hash}/ui/core/idb.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(idb_js.status, 200);
    let idb_src = idb_js.body();
    let resolve_export_local = |src: &str, exported: &str| -> String {
        let needle = format!(" as {exported}");
        for line in src.lines().filter(|l| l.contains("export{") || l.contains("export {")) {
            if let Some(pos) = line.find(&needle) {
                let after = pos + needle.len();
                let next_ok = after == line.len()
                    || !matches!(
                        line.as_bytes()[after],
                        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'$'
                    );
                if next_ok {
                    let before = &line[..pos];
                    let start = before
                        .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
                        .map_or(0, |i| i + 1);
                    if start < pos {
                        return before[start..].to_string();
                    }
                }
            }
        }
        exported.to_string()
    };
    let kinds_local = resolve_export_local(idb_src, "CANONICAL_WRITE_EDGE_KINDS");
    let start = [
        format!("export const {kinds_local} = Object.freeze(["),
        format!("\nconst {kinds_local}=Object.freeze(["),
        format!("}}const {kinds_local}=Object.freeze(["),
        format!("\nconst {kinds_local} = Object.freeze(["),
    ]
    .into_iter()
    .find_map(|m| idb_src.find(&m).map(|p| p + m.len()))
    .expect("ui/core/idb.js must export CANONICAL_WRITE_EDGE_KINDS");
    let end = idb_src[start..]
        .find("]);")
        .expect("CANONICAL_WRITE_EDGE_KINDS must close with ]);")
        + start;
    let raw_list = &idb_src[start..end];
    let ts_vec: Vec<String> = raw_list
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.strip_prefix('\'')
                .and_then(|t| t.strip_suffix('\''))
                .or_else(|| s.strip_prefix('"').and_then(|t| t.strip_suffix('"')))
                .unwrap_or_else(|| panic!("non-literal entry in CANONICAL_WRITE_EDGE_KINDS: {s}"))
                .to_string()
        })
        .collect();
    let ts_kinds: BTreeSet<String> = ts_vec.iter().cloned().collect();
    assert_eq!(
        ts_vec.len(),
        ts_kinds.len(),
        "CANONICAL_WRITE_EDGE_KINDS must contain zero duplicates: {ts_vec:?}"
    );
    assert!(!ts_kinds.contains("reply_to"), "retired 'reply_to' must never appear in TS write kinds");
    assert!(!ts_kinds.contains(""), "empty '' must never appear in TS write kinds");
    assert_eq!(
        ts_kinds, rust_kinds,
        "TS CanonicalWriteEdgeKind drifted from Rust GraphSchemaRegistry"
    );
    let put_local = resolve_export_local(idb_src, "putRepliesToEdge");
    assert!(
        (idb_src.contains(&format!("export function {put_local}("))
            || idb_src.contains(&format!("\nfunction {put_local}("))
            || idb_src.contains(&format!("}}function {put_local}(")))
            && idb_src.contains("kind:'replies_to'"),
        "ui/core/idb.js must export typed putRepliesToEdge emitting canonical 'replies_to'"
    );
}

#[tokio::test]
async fn api_reply_feed_commit_node_and_tags_source_view_contract() {
    let u = Ui::start_cfg("conv_source_view.db", |c| c).await;

    // 1. Valid POST /api/reply with source_view + idempotency replay & mismatch.
    let r_chat = u
        .req(
            "POST",
            "/api/reply",
            Some(r#"{"body":"From chat","source_view":"chat","client_op_id":"sv-op-1"}"#),
            201,
        )
        .await;
    let chat_id = r_chat["message"]["id"].as_str().unwrap().to_string();
    assert!(r_chat["message"]["tags"].as_array().unwrap().iter().any(|t| t == "view:chat"));
    assert!(r_chat["message"]["body"].get("source_view").is_none());
    assert_eq!(r_chat["conversation_message"]["source_view"], "chat");

    let replay = u
        .req(
            "POST",
            "/api/reply",
            Some(r#"{"body":"From chat","source_view":"chat","client_op_id":"sv-op-1"}"#),
            200,
        )
        .await;
    assert_eq!(replay["deduped"], true);
    u.req(
        "POST",
        "/api/reply",
        Some(r#"{"body":"From chat","source_view":"tasks","client_op_id":"sv-op-1"}"#),
        409,
    )
    .await;
    u.req(
        "POST",
        "/api/reply",
        Some(r#"{"body":"From chat","client_op_id":"sv-op-1"}"#),
        409,
    )
    .await;

    let r_vops = u
        .req(
            "POST",
            "/api/reply",
            Some(r#"{"body":"From custom","source_view":"v_ops-1"}"#),
            201,
        )
        .await;
    let vops_id = r_vops["message"]["id"].as_str().unwrap().to_string();

    // Programmatic POST /api/reply without source_view omits view:* and source_view.
    let r_plain = u.req("POST", "/api/reply", Some(r#"{"body":"No view"}"#), 201).await;
    let plain_id = r_plain["message"]["id"].as_str().unwrap().to_string();
    assert!(!r_plain["message"]["tags"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t.as_str().is_some_and(|s| s.starts_with("view:"))));
    assert!(r_plain["conversation_message"].get("source_view").is_none());

    // Thread replies from different views.
    let rep_fw = u
        .req(
            "POST",
            "/api/reply",
            Some(&json!({ "body": "Reply fw", "thread_id": chat_id, "source_view": "flywheel" }).to_string()),
            201,
        )
        .await;
    let rep_fw_id = rep_fw["message"]["id"].as_str().unwrap().to_string();
    let rep_set = u
        .req(
            "POST",
            "/api/reply",
            Some(&json!({ "body": "Reply settings", "thread_id": chat_id, "source_view": "settings" }).to_string()),
            201,
        )
        .await;
    let rep_set_id = rep_set["message"]["id"].as_str().unwrap().to_string();

    // 2. Invalid / reserved source_view values fail closed with 400 on /api/reply and /api/feed.
    for bad in [
        "", " ", "Chat", "class:foo", "view:class:foo", "surface:page", "a/b",
        "chat?token=1", "ops-", "constructor", "prototype",
    ] {
        u.req(
            "POST",
            "/api/reply",
            Some(&json!({ "body": "bad", "source_view": bad }).to_string()),
            400,
        )
        .await;
    }
    for bad_q in ["", "Chat", "class:foo", "view:class:foo", "a%2Fb", "ops-"] {
        u.req("GET", &format!("/api/feed?channel=main&source_view={bad_q}"), None, 400).await;
    }

    // 3. /api/feed projects optional source_view and filters channel & thread feeds (bypassing head cache).
    let feed_all = u.req("GET", "/api/feed?channel=main&limit=20", None, 200).await;
    let posts = feed_all["posts"].as_array().unwrap();
    let by_id = |id: &str| posts.iter().find(|p| p["id"] == id).unwrap();
    assert_eq!(by_id(&chat_id)["source_view"], "chat");
    assert_eq!(by_id(&vops_id)["source_view"], "v_ops-1");
    assert!(by_id(&plain_id).get("source_view").is_none());

    let feed_vops = u
        .req("GET", "/api/feed?channel=main&limit=20&source_view=v_ops-1", None, 200)
        .await;
    let vops_ids: Vec<&str> = feed_vops["posts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert_eq!(vops_ids, vec![vops_id.as_str()]);

    let th_fw = u
        .req(
            "GET",
            &format!("/api/feed?thread_root_id={chat_id}&limit=1&source_view=flywheel"),
            None,
            200,
        )
        .await;
    assert_eq!(th_fw["root"]["source_view"], "chat");
    let th_ids: Vec<&str> = th_fw["replies"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert_eq!(th_ids, vec![rep_fw_id.as_str()]);
    assert!(!th_ids.contains(&rep_set_id.as_str()));

    // 4. /api/commit, /api/node, and /api/tags/apply reject spoofed/duplicate view:* on message nodes.
    let bad_commit = json!({
        "client_op_id": "sv-bad-commit",
        "ops": [{ "PutNode": { "id": "m-bad-c", "tags": ["message", "view:class:vc_1"], "body": { "body": "x" } } }]
    });
    u.req("POST", "/api/commit", Some(&bad_commit.to_string()), 400).await;
    let ok_commit = json!({
        "client_op_id": "sv-ok-commit",
        "ops": [{ "PutNode": { "id": "m-ok-c", "tags": ["message", "view:tasks"], "body": { "body": "ok" } } }]
    });
    u.req("POST", "/api/commit", Some(&ok_commit.to_string()), 200).await;
    u.req(
        "POST",
        "/api/node",
        Some(r#"{"id":"m-bad-n","tags":["message","view:slug:foo"],"body":{"body":"x"}}"#),
        400,
    )
    .await;
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&json!({ "node_id": plain_id, "add": ["view:class:vc_1"] }).to_string()),
        400,
    )
    .await;
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&json!({ "node_id": chat_id, "add": ["view:tasks"] }).to_string()),
        400,
    )
    .await;
    // Non-message node with two-colon view:* remains allowed.
    let ok_view_node = json!({
        "client_op_id": "sv-ok-vi",
        "ops": [{ "PutNode": { "id": "vi_test_1", "tags": ["view_instance", "view:surface:page"], "body": { "class_id": "vc_1" } } }]
    });
    u.req("POST", "/api/commit", Some(&ok_view_node.to_string()), 200).await;
}
