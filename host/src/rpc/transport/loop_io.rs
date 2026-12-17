use super::{lock_or_recover, PendingMap};
use super::registry::{RawChunkSink, RegisteredMethod, RpcRegistry};
use crate::rpc::{
    validate_json_schema, CancelParams, MethodSpec, Request, Response, RpcError, RpcErrorCode,
    RpcFrame, RpcId, RPC_CANCEL_METHOD, RPC_METHODS_METHOD,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

struct InflightEntry {
    cancel: CancellationToken,
    is_stream: bool,
}
type InflightMap = Arc<Mutex<HashMap<RpcId, InflightEntry>>>;

struct InflightGuard {
    id: Option<RpcId>,
    inflight: InflightMap,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            lock_or_recover(&self.inflight).remove(&id);
        }
    }
}


pub(super) struct PeerLoopCtx<R> {
    pub(super) reader: R,
    pub(super) registry: Arc<RpcRegistry>,
    pub(super) pending: PendingMap,
    pub(super) tx_out: mpsc::Sender<RpcFrame>,
    pub(super) shutdown: CancellationToken,
    pub(super) writer_drain: CancellationToken,
}

async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, frame: &RpcFrame) -> bool {
    let Ok(mut line) = serde_json::to_string(frame) else {
        return true;
    };
    line.push('\n');
    writer.write_all(line.as_bytes()).await.is_ok()
}

pub(super) async fn writer_loop<W: AsyncWrite + Unpin>(
    mut writer: W,
    mut rx: mpsc::Receiver<RpcFrame>,
    writer_drain: CancellationToken,
    closed_tx: watch::Sender<bool>,
) {
    loop {
        tokio::select! {
            biased;
            maybe = rx.recv() => match maybe {
                Some(frame) => {
                    if !write_frame(&mut writer, &frame).await {
                        break;
                    }
                    if rx.is_empty() && writer.flush().await.is_err() {
                        break;
                    }
                }
                None => break,
            },
            _ = writer_drain.cancelled() => {
                while let Ok(frame) = rx.try_recv() {
                    if !write_frame(&mut writer, &frame).await {
                        break;
                    }
                }
                break;
            }
        }
    }
    let _ = writer.flush().await;
    drop(writer);
    let _ = closed_tx.send(true);
}

pub(super) async fn reader_loop<R: AsyncBufRead + Unpin>(ctx: PeerLoopCtx<R>) {
    let mut lines = ctx.reader.lines();
    let inflight: InflightMap = Arc::new(Mutex::new(HashMap::new()));
    let mut tasks = JoinSet::new();
    let (notify_tx, mut notify_rx) = mpsc::unbounded_channel::<(RegisteredMethod, Value)>();
    let notify_task = tokio::spawn(async move {
        while let Some((entry, params)) = notify_rx.recv().await {
            let _ = (entry.handler)(params, None, CancellationToken::new()).await;
        }
    });
    let mut explicit_shutdown = false;

    loop {
        tokio::select! {
            _ = ctx.shutdown.cancelled() => {
                explicit_shutdown = true;
                break;
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            line = lines.next_line() => match line {
                Ok(Some(raw)) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    handle_line(
                        trimmed,
                        &ctx.registry,
                        &ctx.pending,
                        &ctx.tx_out,
                        &inflight,
                        &notify_tx,
                        &mut tasks,
                    );
                }
                Ok(None) | Err(_) => break,
            }
        }
    }

    drop(notify_tx);
    lock_or_recover(&ctx.pending).clear();
    if explicit_shutdown {
        for (_, entry) in lock_or_recover(&inflight).drain() {
            entry.cancel.cancel();
        }
        tasks.abort_all();
    } else {
        // On reader EOF, let finite unary handlers finish and flush replies, but cancel
        // long-lived streaming RPCs (e.g. `store/watch`) so they cannot hang forever.
        for entry in lock_or_recover(&inflight).values() {
            if entry.is_stream {
                entry.cancel.cancel();
            }
        }
        let _ = notify_task.await;
    }
    while tasks.join_next().await.is_some() {}
    ctx.writer_drain.cancel();
}

fn handle_line(
    trimmed: &str,
    registry: &Arc<RpcRegistry>,
    pending: &PendingMap,
    tx_out: &mpsc::Sender<RpcFrame>,
    inflight: &InflightMap,
    notify_tx: &mpsc::UnboundedSender<(RegisteredMethod, Value)>,
    tasks: &mut JoinSet<()>,
) {
    match serde_json::from_str::<RpcFrame>(trimmed) {
        Ok(RpcFrame::Response(resp)) => {
            if let Some(tx) = lock_or_recover(pending).get(&resp.id).cloned() {
                let _ = tx.send(resp);
            }
        }
        Ok(RpcFrame::Request(req)) => {
            dispatch_request(req, registry, inflight, notify_tx, tx_out, tasks);
        }
        Err(e) => {
            if let Some(id) = extract_malformed_request_id(trimmed) {
                spawn_reply(
                    tx_out,
                    tasks,
                    Response::err(
                        id,
                        RpcError::new(
                            RpcErrorCode::InvalidRequest,
                            format!("invalid request frame: {e}"),
                        ),
                    ),
                );
            } else {
                eprintln!("[core::rpc] malformed wire frame: {e}");
            }
        }
    }
}

fn extract_malformed_request_id(raw: &str) -> Option<RpcId> {
    let Value::Object(map) = serde_json::from_str::<Value>(raw).ok()? else {
        return None;
    };
    let looks_like_request =
        map.contains_key("method") || (!map.contains_key("result") && !map.contains_key("error"));
    if !looks_like_request {
        return None;
    }
    serde_json::from_value::<RpcId>(map.get("id")?.clone()).ok()
}

fn spawn_reply(tx_out: &mpsc::Sender<RpcFrame>, tasks: &mut JoinSet<()>, resp: Response) {
    let tx = tx_out.clone();
    tasks.spawn(async move {
        let _ = tx.send(RpcFrame::Response(resp)).await;
    });
}

fn dispatch_request(
    req: Request,
    registry: &Arc<RpcRegistry>,
    inflight: &InflightMap,
    notify_tx: &mpsc::UnboundedSender<(RegisteredMethod, Value)>,
    tx_out: &mpsc::Sender<RpcFrame>,
    tasks: &mut JoinSet<()>,
) {
    if let Err(err) = req.validate_envelope() {
        if let Some(id) = req.id {
            spawn_reply(tx_out, tasks, Response::err(id, err));
        }
        return;
    }
    if req.method == RPC_CANCEL_METHOD {
        if let Some(id) = req.id {
            let err = RpcError::new(
                RpcErrorCode::InvalidRequest,
                format!("method '{}' is notify-only; omit 'id'", req.method),
            );
            spawn_reply(tx_out, tasks, Response::err(id, err));
            return;
        }
        if let Ok(p) = serde_json::from_value::<CancelParams>(req.params) {
            if let Some(entry) = lock_or_recover(inflight).get(&p.id) {
                entry.cancel.cancel();
            }
        }
        return;
    }
    if req.method == RPC_METHODS_METHOD {
        if let Some(id) = req.id {
            let res = match validate_json_schema(&json!({ "type": "null" }), &req.params) {
                Ok(()) => Response::ok(id, json!(registry.specs())),
                Err(e) => Response::err(id, RpcError::new(RpcErrorCode::InvalidParams, e)),
            };
            spawn_reply(tx_out, tasks, res);
        }
        return;
    }
    let Some(entry) = registry.methods.get(&req.method).cloned() else {
        if let Some(id) = req.id {
            let err = RpcError::new(
                RpcErrorCode::MethodNotFound,
                format!("unknown RPC method '{}'", req.method),
            );
            spawn_reply(tx_out, tasks, Response::err(id, err));
        }
        return;
    };
    if let Err(err) = validate_inbound_request(&entry.spec, &req) {
        if let Some(id) = req.id {
            spawn_reply(tx_out, tasks, Response::err(id, err));
        }
        return;
    }
    if req.id.is_none() {
        let _ = notify_tx.send((entry, req.params));
        return;
    }
    spawn_inbound_task(entry, req, inflight, tx_out, tasks);
}

fn validate_inbound_request(spec: &MethodSpec, req: &Request) -> Result<(), RpcError> {
    if spec.is_notify() && req.id.is_some() {
        return Err(RpcError::new(
            RpcErrorCode::InvalidRequest,
            format!("method '{}' is notify-only; omit 'id'", spec.method),
        ));
    }
    if !spec.is_notify() && req.id.is_none() {
        return Err(RpcError::new(
            RpcErrorCode::InvalidRequest,
            format!("method '{}' requires 'id'", spec.method),
        ));
    }
    validate_json_schema(&spec.input_schema, &req.params)
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
}

fn spawn_inbound_task(
    entry: RegisteredMethod,
    req: Request,
    inflight: &InflightMap,
    tx_out: &mpsc::Sender<RpcFrame>,
    tasks: &mut JoinSet<()>,
) {
    let tok = CancellationToken::new();
    let is_stream = entry.spec.chunk_schema.is_some();
    let sink = match (&req.id, &entry.spec.chunk_schema) {
        (Some(id), Some(cs)) => Some(RawChunkSink::new(id.clone(), cs.clone(), tx_out.clone())),
        _ => None,
    };
    if let Some(id) = &req.id {
        let mut guard = lock_or_recover(inflight);
        if guard.contains_key(id) {
            let err = RpcError::new(
                RpcErrorCode::InvalidRequest,
                format!("duplicate inflight request id '{id}'"),
            );
            spawn_reply(tx_out, tasks, Response::err(id.clone(), err));
            return;
        }
        guard.insert(id.clone(), InflightEntry { cancel: tok.clone(), is_stream });
    }
    let inflight_ref = inflight.clone();
    let tx = tx_out.clone();
    tasks.spawn(async move {
        let _guard = InflightGuard { id: req.id.clone(), inflight: inflight_ref };
        let res = (entry.handler)(req.params, sink, tok).await;
        if let Some(id) = req.id {
            let resp = match res {
                Ok(val) => match entry.spec.output_schema.as_ref() {
                    Some(os) => match validate_json_schema(os, &val) {
                        Ok(()) => Response::ok(id, val),
                        Err(e) => Response::err(
                            id,
                            RpcError::new(
                                RpcErrorCode::InvalidResult,
                                format!("handler output failed schema validation: {e}"),
                            ),
                        ),
                    },
                    None => Response::ok(id, val),
                },
                Err(err) => Response::err(id, err),
            };
            let _ = tx.send(RpcFrame::Response(resp)).await;
        }
    });
}

