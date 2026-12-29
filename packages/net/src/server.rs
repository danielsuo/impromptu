//! HTTP and Unix-socket `/events` server helpers speaking `core::rpc` & `core::emit`.

use crate::client::{parse_priority, trimmed, NetEventsConfig, NetRes};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, State};
use axum::http::{header, HeaderMap, StatusCode as SC};
use axum::{body::Bytes, routing::post, Json, Router};
use impromptu_core::agent::Part;
use impromptu_core::pkg::runtime::is_loopback_addr;
use impromptu_core::plugin::{EmitMsg, METHOD_AGENT_PING, METHOD_EVENT_EMIT};
use impromptu_core::rpc::{Request, Response, RpcError, RpcErrorCode, RpcId};
use impromptu_core::Event;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;

fn resolve_path(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let s = shellexpand::full_with_context_no_errors(
        raw,
        || std::env::var("HOME").ok(),
        |k| std::env::var(k).ok(),
    );
    if let (Ok(r), Some(t)) = (std::env::var("IMP_REPO_ROOT"), s.strip_prefix("//")) {
        return Some(Path::new(&r).join(t));
    }
    Some(PathBuf::from(s.as_ref()))
}

fn rpc_err(c: SC, id: RpcId, code: RpcErrorCode, msg: impl Into<String>) -> (SC, Value) {
    (c, json!(Response::err(id, RpcError::new(code, msg))))
}

fn plain_err(c: SC, m: &str) -> (SC, Value) {
    (c, json!({"ok": false, "error": m}))
}

pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;
pub type EmitMsgSink = Arc<dyn Fn(EmitMsg) + Send + Sync>;

#[derive(Clone, Default)]
pub struct ServerState {
    pub sink: Option<EventSink>,
    pub msg_sink: Option<EmitMsgSink>,
    pub token: Option<String>,
}

fn parse_emit_msg_from_value(mut v: Value) -> Result<EmitMsg, String> {
    let Some(kind) = trimmed(v["kind"].as_str()).map(String::from) else {
        return Err("missing 'kind'".into());
    };
    let priority = parse_priority(&v["priority"]);
    let parts: Vec<Part> = v
        .as_object_mut()
        .and_then(|o| o.remove("parts"))
        .filter(|val| !val.is_null())
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| format!("invalid 'parts': {e}"))?
        .unwrap_or_default();
    let targets: Vec<String> = v
        .as_object_mut()
        .and_then(|o| o.remove("targets"))
        .filter(|val| !val.is_null())
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| format!("invalid 'targets': {e}"))?
        .unwrap_or_default();
    let payload = v
        .as_object_mut()
        .and_then(|o| o.remove("payload"))
        .unwrap_or(v);
    let parts = parts
        .into_iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<Value>, _>>()
        .map_err(|e| format!("invalid 'parts': {e}"))?;
    Ok(EmitMsg { kind, payload, parts, priority, targets })
}

impl ServerState {
    fn check_token(&self, tok: Option<&str>) -> bool {
        self.token
            .as_deref()
            .is_none_or(|e| tok.is_some_and(|p| p.as_bytes().ct_eq(e.as_bytes()).into()))
    }

    fn emit_to_sinks(&self, msg: EmitMsg) -> Result<(), String> {
        if let Some(ms) = self.msg_sink.as_ref() {
            ms(msg);
            return Ok(());
        }
        if let Some(sink) = self.sink.as_ref() {
            let ev = msg.into_event()?;
            sink(ev);
            return Ok(());
        }
        Err("/events endpoint not enabled".into())
    }

    async fn dispatch_rpc(&self, htok: Option<&str>, mut req: Request) -> (SC, Value) {
        let id = req.id.clone().unwrap_or(RpcId::Int(0));
        let param_tok = req
            .params
            .as_object_mut()
            .and_then(|m| m.remove("token"))
            .and_then(|v| v.as_str().map(str::to_string));
        if !self.check_token(htok.or(param_tok.as_deref())) {
            return rpc_err(SC::UNAUTHORIZED, id, RpcErrorCode::Unauthorized, "unauthorized");
        }
        match req.method.as_str() {
            METHOD_AGENT_PING => (SC::OK, json!(Response::ok(id, json!({"ok": true})))),
            METHOD_EVENT_EMIT => {
                if self.msg_sink.is_none() && self.sink.is_none() {
                    return rpc_err(
                        SC::NOT_IMPLEMENTED,
                        id,
                        RpcErrorCode::NotFound,
                        "/events endpoint not enabled",
                    );
                }
                let msg = match parse_emit_msg_from_value(req.params) {
                    Ok(m) => m,
                    Err(e) => return rpc_err(SC::BAD_REQUEST, id, RpcErrorCode::InvalidParams, e),
                };
                if let Err(e) = self.emit_to_sinks(msg) {
                    return rpc_err(SC::BAD_REQUEST, id, RpcErrorCode::InvalidParams, e);
                }
                (SC::OK, json!(Response::ok(id, json!({"ok": true}))))
            }
            other => rpc_err(
                SC::NOT_FOUND,
                id,
                RpcErrorCode::MethodNotFound,
                format!("unknown rpc method '{other}'"),
            ),
        }
    }

    async fn dispatch(&self, htok: Option<&str>, raw: &[u8]) -> (SC, Value) {
        let Ok(mut v) = serde_json::from_slice::<Value>(raw) else {
            return plain_err(SC::BAD_REQUEST, "invalid JSON");
        };
        if v.get("method").and_then(Value::as_str).is_some() {
            let Ok(req) = serde_json::from_value::<Request>(v) else {
                return plain_err(SC::BAD_REQUEST, "invalid core::rpc Request");
            };
            return self.dispatch_rpc(htok, req).await;
        }
        if !v.is_object() {
            return plain_err(SC::BAD_REQUEST, "invalid JSON object");
        }
        let tok = htok.or_else(|| v["token"].as_str());
        if !self.check_token(tok) {
            return plain_err(SC::UNAUTHORIZED, "unauthorized");
        }
        let _ = v.as_object_mut().map(|m| m.remove("token"));
        if self.msg_sink.is_none() && self.sink.is_none() {
            return plain_err(SC::NOT_IMPLEMENTED, "/events endpoint not enabled");
        }
        let msg = match parse_emit_msg_from_value(v) {
            Ok(m) => m,
            Err(e) => return plain_err(SC::BAD_REQUEST, &e),
        };
        if let Err(e) = self.emit_to_sinks(msg) {
            return plain_err(SC::BAD_REQUEST, &e);
        }
        (SC::OK, json!({"ok": true}))
    }
}

async fn http_dispatch(
    State(s): State<ServerState>,
    AxumPath(op): AxumPath<String>,
    h: HeaderMap,
    body: Bytes,
) -> (SC, Json<Value>) {
    let tok = h
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().strip_prefix("Bearer "))
        .map(str::trim);
    let r = match op.as_str() {
        "events" => s.dispatch(tok, &body).await,
        _ => plain_err(SC::NOT_FOUND, "not found"),
    };
    (r.0, Json(r.1))
}

pub struct ServeHandle {
    http_addr: Option<SocketAddr>,
    unix_path: Option<PathBuf>,
    stop: CancellationToken,
    tasks: tokio::task::JoinSet<()>,
}

impl ServeHandle {
    pub fn http_addr(&self) -> Option<SocketAddr> {
        self.http_addr
    }

    pub fn unix_path(&self) -> Option<&PathBuf> {
        self.unix_path.as_ref()
    }

    pub async fn shutdown(mut self) {
        self.stop.cancel();
        self.tasks.shutdown().await;
    }
}

impl Drop for ServeHandle {
    fn drop(&mut self) {
        self.stop.cancel();
        let _ = self.unix_path.as_ref().map(std::fs::remove_file);
    }
}

async fn unix_conn(stream: UnixStream, state: ServerState, stop: CancellationToken) {
    let (rd, mut wr) = stream.into_split();
    let mut lines = BufReader::new(rd).lines();
    loop {
        let line_res = tokio::select! {
            _ = stop.cancelled() => break,
            r = lines.next_line() => r,
        };
        let Ok(Some(l)) = line_res else { break };
        let t = l.trim();
        if !t.is_empty() {
            let line = format!("{}\n", state.dispatch(None, t.as_bytes()).await.1);
            if wr.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
    }
}

pub async fn start_listeners(
    cfg: &NetEventsConfig,
    mut state: ServerState,
    stop: CancellationToken,
) -> NetRes<ServeHandle> {
    let (http_addr, unix_raw) =
        (trimmed(cfg.http_listen.as_deref()), trimmed(cfg.unix_listen.as_deref()));
    if http_addr.is_none() && unix_raw.is_none() {
        return Err("serve requires --http <addr> and/or --unix <path>".into());
    }
    state.token = trimmed(cfg.bearer_token.as_deref()).map(String::from);
    let (mut tasks, mut bound_http, mut bound_unix) = (tokio::task::JoinSet::new(), None, None);
    if let Some(addr) = http_addr {
        if !is_loopback_addr(addr) && state.token.is_none() {
            return Err(format!("non-loopback HTTP listener '{addr}' requires bearer_token"));
        }
        let l = TcpListener::bind(addr).await.map_err(|e| format!("bind '{addr}': {e}"))?;
        bound_http = Some(l.local_addr().map_err(|e| e.to_string())?);
        let app = Router::new()
            .route("/{op}", post(http_dispatch))
            .route("/{op}/", post(http_dispatch))
            .layer(DefaultBodyLimit::max(1024 * 1024))
            .with_state(state.clone());
        let st = stop.clone();
        tasks.spawn(async move {
            drop(axum::serve(l, app).with_graceful_shutdown(st.cancelled_owned()).await);
        });
    }
    if let Some(raw) = unix_raw {
        let p = resolve_path(raw).ok_or_else(|| format!("bad unix '{raw}'"))?;
        let _ = (p.parent().map(std::fs::create_dir_all), tokio::fs::remove_file(&p).await);
        let l = UnixListener::bind(&p).map_err(|e| format!("bind '{}': {e}", p.display()))?;
        bound_unix = Some(p.clone());
        let st = stop.clone();
        tasks.spawn(async move {
            while let Some(Ok((s, _))) = st.run_until_cancelled(l.accept()).await {
                tokio::spawn(unix_conn(s, state.clone(), st.clone()));
            }
            drop(tokio::fs::remove_file(&p).await);
        });
    }
    Ok(ServeHandle { http_addr: bound_http, unix_path: bound_unix, stop, tasks })
}
