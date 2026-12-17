//! Minimal `axum` HTTP + SSE server exposing `TmuxEngine` verbs, state, and `EventQueue`.

use crate::{Event, TmuxCmd, TmuxEngine};
use axum::extract::State;
use axum::http::{header::HeaderName, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;

#[derive(Debug, Clone)]
pub struct WebConfig {
    pub bind: String,
    pub port: u16,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self { bind: "127.0.0.1".into(), port: 7710 }
    }
}

pub struct WebHandle {
    addr: SocketAddr,
    stop: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl WebHandle {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub async fn shutdown(mut self) {
        let _ = self.stop.send(true);
        if let Some(t) = self.task.take() {
            let _ = t.await;
        }
    }
}

impl Drop for WebHandle {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

#[derive(Clone)]
struct AppState {
    engine: Arc<Mutex<TmuxEngine>>,
    tx: broadcast::Sender<Value>,
    stop: watch::Receiver<bool>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CmdRequest {
    Structured(TmuxCmd),
    Text { cmd: String },
}

#[derive(Deserialize)]
struct EventRequest {
    kind: String,
    #[serde(default)]
    priority: i32,
    #[serde(default)]
    payload: Value,
}

fn lock_engine(engine: &Mutex<TmuxEngine>) -> std::sync::MutexGuard<'_, TmuxEngine> {
    engine.lock().unwrap_or_else(|e| e.into_inner())
}

fn snapshot_json(engine: &TmuxEngine) -> Value {
    json!({
        "state": engine.state(),
        "events": engine.history(),
    })
}

fn err_resp(status: StatusCode, msg: String) -> Response {
    (status, Json(json!({ "ok": false, "error": msg }))).into_response()
}

pub fn tmux_router(engine: Arc<Mutex<TmuxEngine>>, stop: watch::Receiver<bool>) -> Router {
    let (tx, _) = broadcast::channel(64);
    let app = AppState { engine, tx, stop };
    Router::new()
        .route("/", get(handle_index))
        .route("/widgets.js", get(handle_empty_widgets))
        .route("/api/state", get(handle_state))
        .route("/api/cmd", post(handle_cmd))
        .route("/api/event", post(handle_event))
        .route("/api/events", get(handle_events))
        .with_state(app)
}

async fn serve_router_with_stop(
    app: Router,
    stop: watch::Sender<bool>,
    cfg: WebConfig,
) -> Result<WebHandle, String> {
    let addr_str = format!("{}:{}", cfg.bind, cfg.port);
    let listener =
        TcpListener::bind(&addr_str).await.map_err(|e| format!("bind {addr_str}: {e}"))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let mut rx = stop.subscribe();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                while !*rx.borrow() {
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
    });
    Ok(WebHandle { addr, stop, task: Some(task) })
}

pub async fn serve_tmux(
    engine: Arc<Mutex<TmuxEngine>>,
    cfg: WebConfig,
) -> Result<WebHandle, String> {
    let (stop, rx) = watch::channel(false);
    serve_router_with_stop(tmux_router(engine, rx), stop, cfg).await
}

pub const INDEX_HTML: &str = include_str!("../assets/index.html");

async fn handle_index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn handle_empty_widgets() -> Response {
    ([(HeaderName::from_static("content-type"), "application/javascript; charset=utf-8")], "")
        .into_response()
}

async fn handle_state(State(app): State<AppState>) -> Response {
    let g = lock_engine(&app.engine);
    let mut body = snapshot_json(&g);
    body["ok"] = json!(true);
    (StatusCode::OK, Json(body)).into_response()
}

async fn handle_cmd(State(app): State<AppState>, Json(raw): Json<Value>) -> Response {
    let parsed: CmdRequest = match serde_json::from_value(raw) {
        Ok(r) => r,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, format!("invalid command JSON: {e}")),
    };
    let cmd = match parsed {
        CmdRequest::Structured(c) => c,
        CmdRequest::Text { cmd } => match TmuxCmd::parse(&cmd) {
            Ok(c) => c,
            Err(e) => return err_resp(StatusCode::BAD_REQUEST, e),
        },
    };
    let (emitted, snap) = {
        let mut g = lock_engine(&app.engine);
        match g.run(cmd) {
            Ok(ev) => (ev, snapshot_json(&g)),
            Err(e) => return err_resp(StatusCode::BAD_REQUEST, e),
        }
    };
    let _ = app.tx.send(snap.clone());
    (StatusCode::OK, Json(json!({ "ok": true, "emitted": emitted, "state": snap["state"], "events": snap["events"] }))).into_response()
}

async fn handle_event(State(app): State<AppState>, Json(req): Json<EventRequest>) -> Response {
    let kind = req.kind.trim();
    if kind.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "event kind must not be empty".into());
    }
    let ev = Event::new(kind, req.payload).with_priority(req.priority);
    let (emitted, snap) = {
        let mut g = lock_engine(&app.engine);
        match g.emit(ev) {
            Ok(evs) => (evs, snapshot_json(&g)),
            Err(e) => return err_resp(StatusCode::BAD_REQUEST, e),
        }
    };
    let _ = app.tx.send(snap.clone());
    (StatusCode::OK, Json(json!({ "ok": true, "emitted": emitted, "state": snap["state"], "events": snap["events"] }))).into_response()
}

async fn handle_events(State(app): State<AppState>) -> Response {
    let mut b_rx = app.tx.subscribe();
    let mut stop = app.stop.clone();
    let initial = {
        let g = lock_engine(&app.engine);
        snapshot_json(&g)
    };
    let (tx, rx) = mpsc::channel::<Result<SseEvent, Infallible>>(32);
    tokio::spawn(async move {
        if let Ok(ev) = SseEvent::default().event("ready").json_data(&initial) {
            if tx.send(Ok(ev)).await.is_err() {
                return;
            }
        }
        loop {
            if *stop.borrow() {
                break;
            }
            tokio::select! {
                _ = stop.changed() => break,
                res = b_rx.recv() => match res {
                    Ok(snap) => {
                        if let Ok(ev) = SseEvent::default().event("update").json_data(&snap) {
                            if tx.send(Ok(ev)).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    });
    let ka = KeepAlive::new().interval(Duration::from_secs(15)).text("keepalive");
    let sse = Sse::new(ReceiverStream::new(rx)).keep_alive(ka);
    ([(HeaderName::from_static("x-accel-buffering"), "no")], sse).into_response()
}
