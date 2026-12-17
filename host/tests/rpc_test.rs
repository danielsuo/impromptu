//! Behavioral tests for `impromptu_host::rpc` (JSON-RPC 2.0 / MCP wire compatibility,
//! `MethodSpec` schema validation, unary/streaming/notify dispatch, cancellation, and full-duplex
//! `RpcPeer` communication).

use impromptu_host::rpc::{
    validate_json_schema, validate_schema_definition, MethodSpec, Request, Response, RpcError,
    RpcErrorCode, RpcFrame, RpcId, RpcPeer, RpcRegistry, RPC_CANCEL_METHOD,
    RPC_METHODS_METHOD,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AddIn {
    a: i64,
    b: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AddOut {
    sum: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
enum StreamKind {
    Token,
    Metric,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StreamArgs {
    count: u64,
    #[serde(default)]
    label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StreamItem {
    idx: u64,
    kind: StreamKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StreamSummary {
    emitted: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LogNote {
    level: String,
    msg: String,
}

fn duplex_peers(left_reg: RpcRegistry, right_reg: RpcRegistry) -> (RpcPeer, RpcPeer) {
    let (a, b) = tokio::io::duplex(64 * 1024);
    let (a_r, a_w) = tokio::io::split(a);
    let (b_r, b_w) = tokio::io::split(b);
    (
        RpcPeer::spawn(BufReader::new(a_r), a_w, left_reg),
        RpcPeer::spawn(BufReader::new(b_r), b_w, right_reg),
    )
}

#[test]
fn wire_jsonrpc2_and_mcp_serialization_shape() {
    let req = Request::call(7u64, "tools/call", json!({ "name": "ls" }));
    let req_val = serde_json::to_value(&req).unwrap();
    assert_eq!(
        req_val,
        json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "ls" } })
    );

    let note = Request::notify("notifications/cancelled", json!({ "id": "abc" }));
    let note_val = serde_json::to_value(&note).unwrap();
    assert_eq!(
        note_val,
        json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "id": "abc" } })
    );
    assert!(note_val.get("id").is_none());

    // Unary Response must omit `done` on the wire (pure JSON-RPC 2.0).
    let ok = Response::ok(7u64, json!({ "ok": true }));
    let ok_val = serde_json::to_value(&ok).unwrap();
    assert_eq!(ok_val, json!({ "jsonrpc": "2.0", "id": 7, "result": { "ok": true } }));
    assert!(ok_val.get("done").is_none());

    let chunk = Response::chunk("req-9", json!({ "delta": "hi" }));
    let chunk_val = serde_json::to_value(&chunk).unwrap();
    assert_eq!(
        chunk_val,
        json!({ "jsonrpc": "2.0", "id": "req-9", "done": false, "result": { "delta": "hi" } })
    );

    let err = Response::err(
        RpcId::Str("req-9".into()),
        RpcError::new(RpcErrorCode::MethodNotFound, "missing"),
    );
    let err_val = serde_json::to_value(&err).unwrap();
    assert_eq!(
        err_val,
        json!({
            "jsonrpc": "2.0",
            "id": "req-9",
            "error": { "code": -32601, "message": "missing" }
        })
    );

    // Inbound frames omitting `jsonrpc` parse cleanly; malformed `method` does not spoof Response.
    let no_ver: RpcFrame =
        serde_json::from_str(r#"{"id":"mcp-1","method":"tools/list"}"#).unwrap();
    assert!(matches!(
        no_ver,
        RpcFrame::Request(Request { jsonrpc: None, id: Some(RpcId::Str(_)), .. })
    ));
    assert!(serde_json::from_str::<RpcFrame>(r#"{"id":1,"method":123}"#).is_err());
}

#[test]
fn method_spec_registration_and_schema_validation_rules() {
    let mut reg = RpcRegistry::new();

    for bad_name in ["", ".foo", "/foo", "foo/", "foo..bar", "foo//bar", "Foo/bar", "foo/1bar"] {
        let spec = MethodSpec::rpc::<(), ()>(bad_name);
        assert!(spec.validate().is_err(), "expected invalid method name '{bad_name}'");
    }
    for good_name in ["tools/list", "tools/call", "event/handle", "rpc_v2.ping-1"] {
        assert!(MethodSpec::rpc::<(), ()>(good_name).validate().is_ok());
    }

    // Notify-only method cannot declare chunk_schema.
    let bad_notify = MethodSpec {
        method: "events/emit".into(),
        input_schema: json!({ "type": "object" }),
        output_schema: None,
        chunk_schema: Some(json!({ "type": "string" })),
    };
    assert!(bad_notify.validate().is_err());

    // Unresolved $ref fails registration validation.
    let bad_ref = MethodSpec {
        method: "bad/ref".into(),
        input_schema: json!({ "$ref": "#/$defs/Missing" }),
        output_schema: Some(json!({ "type": "null" })),
        chunk_schema: None,
    };
    assert!(bad_ref.validate().is_err());

    // Reserved methods & duplicate registrations fail.
    assert!(reg.register_rpc::<(), (), _, _>(RPC_METHODS_METHOD, |_| async { Ok(()) }).is_err());
    assert!(reg.register_notify::<Value, _, _>(RPC_CANCEL_METHOD, |_| async { Ok(()) }).is_err());
    reg.register_rpc::<AddIn, AddOut, _, _>("math/add", |x| async move {
        Ok(AddOut { sum: x.a + x.b })
    })
    .unwrap();
    assert!(reg
        .register_rpc::<AddIn, AddOut, _, _>("math/add", |x| async move {
            Ok(AddOut { sum: x.a + x.b })
        })
        .is_err());

    // schemars $defs/$ref, anyOf (Option), oneOf/enum, minimum, and additionalProperties: false.
    let stream_spec = MethodSpec::stream::<StreamArgs, StreamItem, StreamSummary>("model/stream");
    stream_spec.validate().unwrap();
    validate_json_schema(&stream_spec.input_schema, &json!({ "count": 3 })).unwrap();
    validate_json_schema(&stream_spec.input_schema, &json!({ "count": 3, "label": null })).unwrap();
    assert!(validate_json_schema(&stream_spec.input_schema, &json!({ "count": -1 })).is_err());
    assert!(
        validate_json_schema(&stream_spec.input_schema, &json!({ "count": 1, "extra": 2 })).is_err()
    );
    validate_json_schema(
        stream_spec.chunk_schema.as_ref().unwrap(),
        &json!({ "idx": 0, "kind": "Token" }),
    )
    .unwrap();
    assert!(validate_json_schema(
        stream_spec.chunk_schema.as_ref().unwrap(),
        &json!({ "idx": 0, "kind": "Bogus" }),
    )
    .is_err());
}

#[tokio::test]
async fn rpc_unary_stream_notify_and_discovery() {
    let mut server_reg = RpcRegistry::new();
    server_reg
        .register_rpc::<(), Vec<String>, _, _>("tools/list", |_| async {
            Ok(vec!["bash".into(), "read_file".into()])
        })
        .unwrap();
    server_reg
        .register_rpc::<AddIn, AddOut, _, _>("tools/call", |x| async move {
            Ok(AddOut { sum: x.a + x.b })
        })
        .unwrap();
    server_reg
        .register_stream::<StreamArgs, StreamItem, StreamSummary, _, _>(
            "model/complete",
            |args, sink, _cancel| async move {
                for idx in 0..args.count {
                    sink.send(StreamItem { idx, kind: StreamKind::Token }).await?;
                }
                Ok(StreamSummary { emitted: args.count })
            },
        )
        .unwrap();

    let seen_notes = Arc::new(Mutex::new(Vec::<LogNote>::new()));
    let sn = seen_notes.clone();
    server_reg
        .register_notify::<LogNote, _, _>("event/emit", move |note| {
            let sn = sn.clone();
            async move {
                sn.lock().unwrap().push(note);
                Ok(())
            }
        })
        .unwrap();

    let (client, server) = duplex_peers(RpcRegistry::new(), server_reg);
    let specs = client.discover_remote(Duration::from_secs(2)).await.unwrap();
    assert!(specs.iter().any(|s| s.method == "tools/list"));
    assert!(specs.iter().any(|s| s.method == RPC_METHODS_METHOD));
    assert!(specs.iter().any(|s| s.method == RPC_CANCEL_METHOD));

    let tools: Vec<String> = client
        .call_typed("tools/list", &(), Some(Duration::from_secs(2)), None)
        .await
        .unwrap();
    assert_eq!(tools, vec!["bash", "read_file"]);

    let sum: AddOut = client
        .call_typed("tools/call", &AddIn { a: 19, b: 23 }, Some(Duration::from_secs(2)), None)
        .await
        .unwrap();
    assert_eq!(sum.sum, 42);

    let mut chunks = Vec::new();
    let summary: StreamSummary = client
        .stream_typed(
            "model/complete",
            &StreamArgs { count: 3, label: Some("run".into()) },
            Some(Duration::from_secs(2)),
            None,
            |c: StreamItem| {
                chunks.push(c.idx);
                Ok(())
            },
        )
        .await
        .unwrap();
    assert_eq!(chunks, vec![0, 1, 2]);
    assert_eq!(summary.emitted, 3);

    client
        .notify("event/emit", json!({ "level": "info", "msg": "booted" }))
        .await
        .unwrap();
    // Round-trip a call after notify so we know the server processed the earlier line.
    let _: Vec<String> = client
        .call_typed("tools/list", &(), Some(Duration::from_secs(2)), None)
        .await
        .unwrap();
    assert_eq!(
        seen_notes.lock().unwrap().as_slice(),
        &[LogNote { level: "info".into(), msg: "booted".into() }]
    );

    // Mode mismatches and invalid params fail with structured JSON-RPC 2.0 errors.
    let err = client
        .call("event/emit", json!({ "level": "info", "msg": "x" }), Some(Duration::from_secs(2)), None)
        .await
        .unwrap_err();
    assert_eq!(err.error_code(), Some(RpcErrorCode::InvalidRequest));

    let err = client
        .notify("tools/call", json!({ "a": 1, "b": 2 }))
        .await
        .unwrap_err();
    assert_eq!(err.error_code(), Some(RpcErrorCode::InvalidRequest));

    let err = client
        .call("tools/call", json!({ "a": "bad" }), Some(Duration::from_secs(2)), None)
        .await
        .unwrap_err();
    assert_eq!(err.error_code(), Some(RpcErrorCode::InvalidParams));

    client.close();
    server.close();
}

#[tokio::test]
async fn rpc_runtime_schema_rejection_on_server_and_client() {
    // 1. Server returns invalid output against its own MethodSpec -> client gets InvalidResult.
    let mut server_reg = RpcRegistry::new();
    let bad_out_spec = MethodSpec {
        method: "store/call".into(),
        input_schema: json!({ "type": "object", "required": ["table"] }),
        output_schema: Some(json!({ "type": "object", "required": ["rows"] })),
        chunk_schema: None,
    };
    server_reg
        .register_raw(
            bad_out_spec,
            Arc::new(|_params, _sink, _cancel| Box::pin(async { Ok(json!({ "wrong": 1 })) })),
        )
        .unwrap();

    // 2. Server handler sends invalid chunk against chunk_schema -> stream fails with InvalidResult.
    let bad_chunk_spec = MethodSpec {
        method: "model/bad_chunk".into(),
        input_schema: json!({ "type": "null" }),
        output_schema: Some(json!({ "type": "null" })),
        chunk_schema: Some(json!({ "type": "object", "required": ["text"] })),
    };
    let chunk_err_seen = Arc::new(AtomicBool::new(false));
    let ces = chunk_err_seen.clone();
    server_reg
        .register_raw(
            bad_chunk_spec,
            Arc::new(move |_params, sink, _cancel| {
                let ces = ces.clone();
                Box::pin(async move {
                    let s = sink.unwrap();
                    if let Err(e) = s.send(json!({ "not_text": 123 })).await {
                        ces.store(e.error_code() == Some(RpcErrorCode::InvalidResult), Ordering::SeqCst);
                        return Err(e);
                    }
                    Ok(Value::Null)
                })
            }),
        )
        .unwrap();

    let (client, server) = duplex_peers(RpcRegistry::new(), server_reg);
    let err = client
        .call("store/call", json!({ "table": "tasks" }), Some(Duration::from_secs(2)), None)
        .await
        .unwrap_err();
    assert_eq!(err.error_code(), Some(RpcErrorCode::InvalidResult));

    let err = client
        .stream("model/bad_chunk", Value::Null, Some(Duration::from_secs(2)), None, |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(err.error_code(), Some(RpcErrorCode::InvalidResult));
    assert!(chunk_err_seen.load(Ordering::SeqCst));

    client.close();
    server.close();
}

#[tokio::test]
async fn rpc_timeout_triggers_automatic_cancel_notify() {
    let cancelled = Arc::new(Notify::new());
    let c_srv = cancelled.clone();
    let mut server_reg = RpcRegistry::new();
    server_reg
        .register_stream::<(), Value, (), _, _>("work/slow", move |(), _sink, tok| {
            let c_srv = c_srv.clone();
            async move {
                tok.cancelled().await;
                c_srv.notify_one();
                Err(RpcError::new(RpcErrorCode::Cancelled, "aborted"))
            }
        })
        .unwrap();

    let (client, server) = duplex_peers(RpcRegistry::new(), server_reg);
    let err = client
        .stream("work/slow", Value::Null, Some(Duration::from_millis(40)), None, |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(err.error_code(), Some(RpcErrorCode::Timeout));

    tokio::time::timeout(Duration::from_secs(2), cancelled.notified())
        .await
        .expect("server handler should receive rpc/cancel after client timeout");

    client.close();
    server.close();
}

#[tokio::test]
async fn rpc_bidirectional_full_duplex_nested_calls() {
    // Host exposes `store/call`; plugin exposes `widget/action` which calls `store/call`
    // back over the exact same duplex transport while `widget/action` is inflight.
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_rpc::<AddIn, AddOut, _, _>("store/call", |x| async move {
            Ok(AddOut { sum: x.a * 10 + x.b })
        })
        .unwrap();

    let (a, b) = tokio::io::duplex(64 * 1024);
    let (a_r, a_w) = tokio::io::split(a);
    let (b_r, b_w) = tokio::io::split(b);

    let host = RpcPeer::spawn(BufReader::new(a_r), a_w, host_reg);
    let peer_slot: Arc<Mutex<Option<RpcPeer>>> = Arc::new(Mutex::new(None));
    let ps = peer_slot.clone();

    let mut plugin_reg = RpcRegistry::new();
    plugin_reg
        .register_rpc::<AddIn, AddOut, _, _>("widget/action", move |x| {
            let ps = ps.clone();
            async move {
                let p = ps.lock().unwrap().clone().expect("plugin peer installed");
                p.call_typed("store/call", &x, Some(Duration::from_secs(2)), None).await
            }
        })
        .unwrap();

    let plugin = RpcPeer::spawn(BufReader::new(b_r), b_w, plugin_reg);
    *peer_slot.lock().unwrap() = Some(plugin.clone());

    let out: AddOut = host
        .call_typed("widget/action", &AddIn { a: 4, b: 2 }, Some(Duration::from_secs(2)), None)
        .await
        .unwrap();
    assert_eq!(out.sum, 42);

    host.close();
    plugin.close();
}

#[tokio::test]
async fn rpc_server_accepts_mcp_string_id_and_omitted_jsonrpc() {
    let mut reg = RpcRegistry::new();
    reg.register_rpc::<(), String, _, _>("tools/ping", |_| async { Ok("pong".into()) })
        .unwrap();

    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let (s_r, s_w) = tokio::io::split(server_io);
    let (c_r, mut c_w) = tokio::io::split(client_io);

    let stop = CancellationToken::new();
    let srv_stop = stop.clone();
    let srv = tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(s_r), s_w, reg, Some(srv_stop)).await;
    });

    // Raw MCP-style frame with string id & omitted jsonrpc; plus invalid jsonrpc version.
    // Note: invalid envelope errors fast synchronously while valid RPCs run concurrently, so
    // collect both replies and match by `id` rather than assuming scheduler ordering.
    c_w.write_all(b"{\"id\":\"mcp-42\",\"method\":\"tools/ping\"}\n").await.unwrap();
    c_w.write_all(b"{\"jsonrpc\":\"1.0\",\"id\":2,\"method\":\"tools/ping\"}\n")
        .await
        .unwrap();
    c_w.flush().await.unwrap();

    let mut lines = BufReader::new(c_r).lines();
    let r_a: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    let r_b: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    let (l1, l2) = if r_a["id"] == "mcp-42" { (r_a, r_b) } else { (r_b, r_a) };
    assert_eq!(l1, json!({ "jsonrpc": "2.0", "id": "mcp-42", "result": "pong" }));
    assert_eq!(l2["id"], 2);
    assert_eq!(l2["error"]["code"], RpcErrorCode::InvalidRequest.code());

    stop.cancel();
    srv.await.unwrap();
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TreeNode {
    id: i64,
    children: Vec<TreeNode>,
}

#[test]
fn response_null_roundtrip_and_empty_response_rejected() {
    let ok_null = Response::ok(1u64, Value::Null);
    let wire = serde_json::to_string(&ok_null).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&wire).unwrap(),
        json!({ "jsonrpc": "2.0", "id": 1, "result": null })
    );
    let decoded: Response = serde_json::from_str(&wire).unwrap();
    assert_eq!(decoded, ok_null);
    assert_eq!(decoded.result, Some(Value::Null));
    decoded.validate_shape().unwrap();

    let chunk_null = Response::chunk(2u64, Value::Null);
    let chunk_wire = serde_json::to_string(&chunk_null).unwrap();
    let chunk_decoded: Response = serde_json::from_str(&chunk_wire).unwrap();
    assert_eq!(chunk_decoded, chunk_null);
    chunk_decoded.validate_shape().unwrap();

    // Missing both result and error violates JSON-RPC 2.0 §5.
    let empty: Response = serde_json::from_str(r#"{"jsonrpc":"2.0","id":1}"#).unwrap();
    assert!(empty.validate_shape().is_err());

    let empty_chunk: Response =
        serde_json::from_str(r#"{"jsonrpc":"2.0","id":1,"done":false}"#).unwrap();
    assert!(empty_chunk.validate_shape().is_err());
}

#[test]
fn recursive_ref_validates_nested_children_and_edge_cases() {
    let spec = MethodSpec::rpc::<TreeNode, ()>("tree/check");
    spec.validate().unwrap();
    validate_json_schema(
        &spec.input_schema,
        &json!({ "id": 1, "children": [{ "id": 2, "children": [{ "id": 3, "children": [] }] }] }),
    )
    .unwrap();
    let err = validate_json_schema(
        &spec.input_schema,
        &json!({ "id": 1, "children": [{ "id": 2, "children": [{ "id": "bad", "children": [] }] }] }),
    )
    .unwrap_err();
    assert!(err.contains("INTEGER") || err.contains("children"), "got: {err}");

    // Zero-progress same-value $ref cycle errors cleanly rather than skipping or hanging.
    let cycle_schema = json!({
        "$defs": { "Loop": { "$ref": "#/$defs/Loop" } },
        "$ref": "#/$defs/Loop"
    });
    assert!(validate_schema_definition(&cycle_schema).is_ok());
    assert!(validate_json_schema(&cycle_schema, &json!({ "x": 1 })).is_err());

    // Tuple schemas (Draft-07 items array and 2020-12 prefixItems), minItems/maxItems, bool schemas,
    // and unknown type rejection.
    validate_schema_definition(&json!(true)).unwrap();
    validate_schema_definition(&json!(false)).unwrap();
    assert!(validate_schema_definition(&json!({ "type": "strng" })).is_err());
    assert!(validate_json_schema(&json!({ "type": "strng" }), &json!("hi")).is_err());

    let draft7_tuple = json!({
        "type": "array",
        "items": [{ "type": "integer" }, { "type": "string" }],
        "minItems": 2,
        "maxItems": 2
    });
    validate_json_schema(&draft7_tuple, &json!([1, "ok"])).unwrap();
    assert!(validate_json_schema(&draft7_tuple, &json!([1, 2])).is_err());
    assert!(validate_json_schema(&draft7_tuple, &json!([1])).is_err());

    let tuple_2020 = MethodSpec::rpc::<(i64, String), ()>("tuple/check");
    tuple_2020.validate().unwrap();
    validate_json_schema(&tuple_2020.input_schema, &json!([7, "ok"])).unwrap();
    assert!(validate_json_schema(&tuple_2020.input_schema, &json!([7, 99])).is_err());
}

#[tokio::test]
async fn rpc_eof_drains_inflight_handlers_and_flushes_replies() {
    let mut reg = RpcRegistry::new();
    reg.register_rpc::<AddIn, AddOut, _, _>("math/slow_add", |x| async move {
        tokio::time::sleep(Duration::from_millis(35)).await;
        Ok(AddOut { sum: x.a + x.b })
    })
    .unwrap();

    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let (s_r, s_w) = tokio::io::split(server_io);
    let (c_r, mut c_w) = tokio::io::split(client_io);

    let srv = tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(s_r), s_w, reg, None).await;
    });

    // Write request then immediately close client write half (EOF) before handler finishes.
    c_w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"math/slow_add\",\"params\":{\"a\":17,\"b\":25}}\n")
        .await
        .unwrap();
    c_w.shutdown().await.unwrap();

    let mut lines = BufReader::new(c_r).lines();
    let line = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
        .await
        .expect("reply should arrive before server exits")
        .unwrap()
        .expect("server must flush reply before closing stdout");
    let resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(resp, json!({ "jsonrpc": "2.0", "id": 11, "result": { "sum": 42 } }));
    assert!(lines.next_line().await.unwrap().is_none());

    tokio::time::timeout(Duration::from_secs(2), srv).await.unwrap().unwrap();
}

#[tokio::test]
async fn rpc_eof_cancels_active_stream_and_exits_cleanly() {
    let mut reg = RpcRegistry::new();
    let stream_started = Arc::new(Notify::new());
    let stream_cancelled = Arc::new(AtomicBool::new(false));
    let started_c = stream_started.clone();
    let cancelled_c = stream_cancelled.clone();

    reg.register_stream::<StreamArgs, StreamItem, StreamSummary, _, _>(
        "stream/hang",
        move |_args, _sink, cancel| {
            let started = started_c.clone();
            let cancelled = cancelled_c.clone();
            async move {
                started.notify_one();
                cancel.cancelled().await;
                cancelled.store(true, Ordering::Release);
                Ok(StreamSummary { emitted: 0 })
            }
        },
    )
    .unwrap();
    reg.register_rpc::<AddIn, AddOut, _, _>("math/slow_add", |x| async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        Ok(AddOut { sum: x.a + x.b })
    })
    .unwrap();

    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let (s_r, s_w) = tokio::io::split(server_io);
    let (c_r, mut c_w) = tokio::io::split(client_io);

    let srv = tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(s_r), s_w, reg, None).await;
    });

    c_w.write_all(
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"stream/hang\",\"params\":{\"count\":1}}\n",
    )
    .await
    .unwrap();
    c_w.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), stream_started.notified())
        .await
        .expect("stream handler must start");

    c_w.write_all(
        b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"math/slow_add\",\"params\":{\"a\":20,\"b\":22}}\n",
    )
    .await
    .unwrap();
    c_w.shutdown().await.unwrap();

    let mut lines = BufReader::new(c_r).lines();
    let mut got_unary = false;
    while let Some(line) = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
        .await
        .expect("server must finish promptly after EOF")
        .unwrap()
    {
        let v: Value = serde_json::from_str(&line).unwrap();
        if v["id"] == 2 {
            assert_eq!(v["result"]["sum"], 42);
            got_unary = true;
        }
    }
    assert!(got_unary, "in-flight unary RPC must still drain on EOF");
    tokio::time::timeout(Duration::from_secs(2), srv).await.unwrap().unwrap();
    assert!(
        stream_cancelled.load(Ordering::Acquire),
        "active streaming RPC must be cancelled on reader EOF"
    );
}

#[tokio::test]
async fn rpc_full_duplex_stream_over_128_chunks_with_nested_calls_no_deadlock() {
    let mut srv_reg = RpcRegistry::new();
    srv_reg
        .register_rpc::<AddIn, AddOut, _, _>("echo/add", |x| async move {
            Ok(AddOut { sum: x.a + x.b })
        })
        .unwrap();
    srv_reg
        .register_stream::<StreamArgs, StreamItem, StreamSummary, _, _>(
            "stream/burst",
            |args, sink, _cancel| async move {
                for idx in 0..args.count {
                    sink.send(StreamItem { idx, kind: StreamKind::Token }).await?;
                }
                Ok(StreamSummary { emitted: args.count })
            },
        )
        .unwrap();

    let (client, server) = duplex_peers(RpcRegistry::new(), srv_reg);
    let mut chunks = Vec::new();
    let mut nested_handle = None;

    // Emit 220 (> 128) chunks in one burst while `on_chunk` fires a nested RPC on the same peer.
    // Use tokio::task::block_in_place / futures or drive nested call after triggering burst?
    // Even better: spawn nested calls on the same peer while outer `stream_typed` hasn't drained
    // chunks yet, or check inside `on_chunk` by yielding via spawned handle!
    let client_for_nested = client.clone();
    let summary: StreamSummary = client
        .stream_typed(
            "stream/burst",
            &StreamArgs { count: 220, label: None },
            Some(Duration::from_secs(3)),
            None,
            |c: StreamItem| {
                if c.idx == 0 {
                    let c2 = client_for_nested.clone();
                    nested_handle = Some(tokio::spawn(async move {
                        c2.call_typed::<_, AddOut>(
                            "echo/add",
                            &AddIn { a: 20, b: 22 },
                            Some(Duration::from_secs(2)),
                            None,
                        )
                        .await
                    }));
                }
                chunks.push(c.idx);
                Ok(())
            },
        )
        .await
        .unwrap();
    assert_eq!(chunks.len(), 220);
    assert_eq!(summary.emitted, 220);
    let nested = nested_handle.unwrap().await.unwrap().unwrap();
    assert_eq!(nested.sum, 42);

    // Also prove `reader_loop` doesn't block when >128 chunks arrive BEFORE `stream_typed` even
    // advances `on_chunk`: a nested call inside an async stream consumer completes cleanly.
    let (a, b) = tokio::io::duplex(64 * 1024);
    let (a_r, a_w) = tokio::io::split(a);
    let (b_r, b_w) = tokio::io::split(b);
    let mut reg_b = RpcRegistry::new();
    reg_b
        .register_rpc::<AddIn, AddOut, _, _>("echo/add", |x| async move {
            Ok(AddOut { sum: x.a + x.b })
        })
        .unwrap();
    reg_b
        .register_stream::<StreamArgs, StreamItem, StreamSummary, _, _>(
            "stream/burst2",
            |args, sink, _cancel| async move {
                for idx in 0..args.count {
                    sink.send(StreamItem { idx, kind: StreamKind::Metric }).await?;
                }
                Ok(StreamSummary { emitted: args.count })
            },
        )
        .unwrap();
    let peer_a = RpcPeer::spawn(BufReader::new(a_r), a_w, RpcRegistry::new());
    let peer_b = RpcPeer::spawn(BufReader::new(b_r), b_w, reg_b);
    let (tx_first, rx_first) = tokio::sync::oneshot::channel();
    let mut tx_opt = Some(tx_first);
    let pa2 = peer_a.clone();
    let stream_fut = tokio::spawn(async move {
        peer_a
            .stream_typed::<_, StreamItem, StreamSummary, _>(
                "stream/burst2",
                &StreamArgs { count: 200, label: None },
                Some(Duration::from_secs(3)),
                None,
                move |_| {
                    if let Some(tx) = tx_opt.take() {
                        let _ = tx.send(());
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Ok(())
                },
            )
            .await
    });
    rx_first.await.unwrap();
    let nested2: AddOut = pa2
        .call_typed("echo/add", &AddIn { a: 1, b: 2 }, Some(Duration::from_secs(2)), None)
        .await
        .unwrap();
    assert_eq!(nested2.sum, 3);
    assert_eq!(stream_fut.await.unwrap().unwrap().emitted, 200);

    client.close();
    server.close();
    pa2.close();
    peer_b.close();
}

#[tokio::test]
async fn rpc_inbound_cancel_id_malformed_frame_and_panic_cleanup() {
    let mut reg = RpcRegistry::new();
    reg.register_rpc::<(), (), _, _>("work/panic", |()| async move {
        panic!("boom");
    })
    .unwrap();
    reg.register_rpc::<(), String, _, _>("work/ok", |()| async { Ok("fine".into()) })
        .unwrap();

    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let (s_r, s_w) = tokio::io::split(server_io);
    let (c_r, mut c_w) = tokio::io::split(client_io);

    let stop = CancellationToken::new();
    let srv_stop = stop.clone();
    let srv = tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(s_r), s_w, reg, Some(srv_stop)).await;
    });

    let mut lines = BufReader::new(c_r).lines();

    // 1. rpc/cancel sent with an `id` gets InvalidRequest (-32600).
    c_w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"rpc/cancel\",\"params\":{\"id\":1}}\n")
        .await
        .unwrap();
    c_w.flush().await.unwrap();
    let r1: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(r1["id"], 99);
    assert_eq!(r1["error"]["code"], RpcErrorCode::InvalidRequest.code());

    // 2. Malformed frame carrying an `id` gets InvalidRequest (-32600) instead of hanging.
    c_w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":77,\"method\":\"work/ok\",\"extra\":1}\n")
        .await
        .unwrap();
    c_w.flush().await.unwrap();
    let r2: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(r2["id"], 77);
    assert_eq!(r2["error"]["code"], RpcErrorCode::InvalidRequest.code());

    // 3. Handler panic cleans up `inflight` via InflightGuard so reusing id 55 succeeds.
    c_w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":55,\"method\":\"work/panic\",\"params\":null}\n")
        .await
        .unwrap();
    c_w.flush().await.unwrap();
    // Wait briefly for the panicking task to exit & drop InflightGuard, then reuse id 55.
    tokio::time::sleep(Duration::from_millis(30)).await;
    c_w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":55,\"method\":\"work/ok\",\"params\":null}\n")
        .await
        .unwrap();
    c_w.flush().await.unwrap();
    let r3: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(r3, json!({ "jsonrpc": "2.0", "id": 55, "result": "fine" }));

    stop.cancel();
    srv.await.unwrap();
}

use impromptu_host::plugin::{check_schema_compatible, SchemaDir};

fn check_protocol_schema_compatible(baseline: &Value, current: &Value) -> Result<(), String> {
    let base_ver = baseline["rpc_version"].as_u64().ok_or("baseline missing rpc_version")?;
    let cur_ver = current["rpc_version"].as_u64().ok_or("current missing rpc_version")?;
    if cur_ver < base_ver {
        return Err(format!("rpc_version regressed from {base_ver} to {cur_ver}"));
    }
    if cur_ver > base_ver {
        return Ok(());
    }
    let base_methods = baseline["rpc_methods"].as_array().ok_or("baseline missing rpc_methods")?;
    let cur_methods = current["rpc_methods"].as_array().ok_or("current missing rpc_methods")?;
    let cur_map: std::collections::BTreeMap<&str, &Value> =
        cur_methods.iter().filter_map(|m| m["method"].as_str().map(|n| (n, m))).collect();
    for bm in base_methods {
        let name = bm["method"].as_str().ok_or("baseline method missing name")?;
        let cm = cur_map.get(name).ok_or_else(|| format!("RPC method '{name}' removed without version bump"))?;
        for key in ["output_schema", "chunk_schema"] {
            if bm.get(key).is_some_and(|v| !v.is_null()) != cm.get(key).is_some_and(|v| !v.is_null()) {
                return Err(format!("method '{name}' changed {key} presence without version bump"));
            }
        }
        check_schema_compatible(&format!("{name}.input"), &bm["input_schema"], &cm["input_schema"], SchemaDir::Input)?;
        for (key, lbl) in [("output_schema", "output"), ("chunk_schema", "chunk")] {
            if !bm[key].is_null() {
                check_schema_compatible(&format!("{name}.{lbl}"), &bm[key], &cm[key], SchemaDir::Output)?;
            }
        }
    }
    check_schema_compatible("manifest", &baseline["manifest"], &current["manifest"], SchemaDir::Input)?;
    check_schema_compatible("capability", &baseline["capability"], &current["capability"], SchemaDir::Input)
}

#[test]
fn core_plugin_rpc_schema_v1_additive_compatibility() {
    let baseline: Value = serde_json::from_str(include_str!("rpc_schema_v1.json")).unwrap();
    let current = impromptu_host::plugin::protocol_schema();
    if let Err(err) = check_protocol_schema_compatible(&baseline, &current) {
        panic!("breaking core::rpc schema change under CORE_PLUGIN_RPC_VERSION={}: {err}", current["rpc_version"]);
    }
}

#[test]
fn rpc_schema_compatibility_checker_rejects_breaking_and_allows_additive_or_version_bump() {
    let baseline: Value = serde_json::from_str(include_str!("rpc_schema_v1.json")).unwrap();
    let mut additive = baseline.clone();
    let methods = additive["rpc_methods"].as_array_mut().unwrap();
    methods[0]["input_schema"]["properties"]["optional_note"] = json!({"type": ["string", "null"]});
    methods.push(json!({"method": "custom/ping", "input_schema": {"type": "object", "properties": {}}, "output_schema": {"type": "object", "properties": {}}, "chunk_schema": null}));
    assert!(check_protocol_schema_compatible(&baseline, &additive).is_ok());

    let mut removed = baseline.clone();
    removed["rpc_methods"].as_array_mut().unwrap().pop();
    assert!(check_protocol_schema_compatible(&baseline, &removed).is_err());

    let mut new_req = baseline.clone();
    new_req["rpc_methods"][0]["input_schema"]["required"] = json!(["brand_new_required_field"]);
    assert!(check_protocol_schema_compatible(&baseline, &new_req).is_err());

    let mut bad_type = baseline.clone();
    bad_type["rpc_methods"][0]["input_schema"]["properties"]["rpc_version"]["type"] = json!("string");
    assert!(check_protocol_schema_compatible(&baseline, &bad_type).is_err());

    bad_type["rpc_version"] = json!(baseline["rpc_version"].as_u64().unwrap() + 1);
    assert!(check_protocol_schema_compatible(&baseline, &bad_type).is_ok());
}

#[test]
fn core_ui_prompt_method_spec_and_blocked_kind_contract() {
    use impromptu_host::plugin::{
        host_methods, UiPromptRequest, UiPromptResponse, METHOD_UI_PROMPT,
    };
    use impromptu_host::rpc::MethodSpec;

    // `METHOD_UI_PROMPT` is reserved in `core::plugin::rpc` for follow-up supervisor dispatch;
    // `host_methods()` must not advertise it until `supervisor.rs` registers a live handler.
    assert!(
        !host_methods().iter().any(|m| m.method == METHOD_UI_PROMPT),
        "host_methods() must not advertise unimplemented ui/prompt dispatcher"
    );

    let spec = MethodSpec::rpc::<UiPromptRequest, UiPromptResponse>(METHOD_UI_PROMPT);
    spec.validate().unwrap();
    assert!(spec.input_schema["properties"]["blocked_kind"].is_object());

    let req: UiPromptRequest = serde_json::from_value(json!({
        "prompt": "Confirm destructive write",
        "blocked_kind": "one_way_gate",
        "title": "Action blocked",
        "timeout_ms": 5000
    }))
    .unwrap();
    assert_eq!(req.blocked_kind.as_deref(), Some("one_way_gate"));
    assert_eq!(req.title.as_deref(), Some("Action blocked"));

    // Reject unknown fields fail-closed.
    assert!(serde_json::from_value::<UiPromptRequest>(json!({
        "prompt": "ok",
        "unknown_field": 1
    }))
    .is_err());

    let resp: UiPromptResponse = serde_json::from_value(json!({
        "value": true,
        "blocked_kind": "one_way_gate"
    }))
    .unwrap();
    assert_eq!(resp.value, json!(true));
    assert_eq!(resp.blocked_kind.as_deref(), Some("one_way_gate"));
}

#[test]
fn validate_hello_methods_accepts_older_v1_hello_without_optional_omnibox_fields() {
    let baseline: Value = serde_json::from_str(include_str!("rpc_schema_v1.json")).unwrap();
    let old_hello = baseline["rpc_methods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["method"] == "plugin/hello")
        .unwrap()
        .clone();
    let old_hello_spec: impromptu_host::rpc::MethodSpec =
        serde_json::from_value(old_hello).unwrap();
    let shut_spec = impromptu_host::plugin::contract_method_spec("plugin/shutdown").unwrap();

    impromptu_host::plugin::validate_hello_methods("legacy_v1", &[old_hello_spec, shut_spec])
        .expect("older v1 HelloReply without optional commands/objects must remain compatible");

    let mut bad_hello = impromptu_host::plugin::contract_method_spec("plugin/hello").unwrap();
    bad_hello.output_schema = Some(serde_json::json!({}));
    assert!(
        impromptu_host::plugin::validate_hello_methods(
            "broken",
            &[bad_hello, impromptu_host::plugin::contract_method_spec("plugin/shutdown").unwrap()],
        )
        .is_err(),
        "empty HelloReply output_schema must still be rejected as drift"
    );
}
