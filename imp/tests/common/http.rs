#![allow(dead_code)]

use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

#[derive(Debug, Clone)]
pub struct RecordedReq {
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub raw_headers: String,
    pub body: Value,
}
#[derive(Debug, Clone)]
pub struct Resp(pub u16, pub &'static str, pub String, pub bool, pub bool);
impl Resp {
    pub fn raw(st: u16, ct: &'static str, b: impl Into<String>) -> Self {
        Self(st, ct, b.into(), false, false)
    }
    pub fn ok(b: Value) -> Self {
        Self::raw(200, "application/json", b.to_string())
    }
    pub fn err(s: u16, m: &str) -> Self {
        Self::raw(s, "application/json", json!({"error": {"message": m}}).to_string())
    }
    pub fn sse(b: impl Into<String>) -> Self {
        Self(200, "text/event-stream", b.into(), true, false)
    }
}
type RespHandler = Arc<dyn Fn(&RecordedReq) -> Resp + Send + Sync>;

async fn handle_conn(st: TcpStream, handler: RespHandler, rq: Arc<Mutex<Vec<RecordedReq>>>) {
    let (mut rd, mut line) = (BufReader::new(st), String::new());
    if rd.read_line(&mut line).await.unwrap_or(0) == 0 {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
    let (mut headers, mut raw_headers) = (BTreeMap::new(), String::new());
    while {
        line.clear();
        rd.read_line(&mut line).await.unwrap_or(0) > 0 && !line.trim().is_empty()
    } {
        raw_headers.push_str(&line);
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len = headers.get("content-length").and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut buf = vec![0u8; len];
    let _ = rd.read_exact(&mut buf).await;
    let req = RecordedReq {
        path,
        headers,
        raw_headers,
        body: serde_json::from_slice(&buf).unwrap_or(Value::Null),
    };
    let r = handler(&req);
    rq.lock().unwrap().push(req);
    let (mut s, b) = (rd.into_inner(), r.2.as_bytes());
    let te = if r.3 {
        "Transfer-Encoding: chunked".into()
    } else {
        format!("Content-Length: {}", b.len())
    };
    let head = format!(
        "HTTP/1.1 {} OK\r\nContent-Type: {}\r\n{te}\r\nConnection: close\r\n\r\n",
        r.0, r.1
    );
    let mut out = head.into_bytes();
    if r.3 {
        for p in b.chunks((b.len() / 2).max(1)) {
            out.extend_from_slice(&[format!("{:x}\r\n", p.len()).as_bytes(), p, b"\r\n"].concat());
        }
        if !r.4 {
            out.extend_from_slice(b"0\r\n\r\n");
        }
    } else {
        out.extend_from_slice(b);
    }
    let _ = s.write_all(&out).await;
}
pub struct LoopbackServer {
    pub base_url: String,
    pub requests: Arc<Mutex<Vec<RecordedReq>>>,
    _task: tokio::task::JoinHandle<()>,
}
impl LoopbackServer {
    pub async fn start(responses: Vec<Resp>) -> Self {
        let q = Arc::new(Mutex::new(VecDeque::from(responses)));
        Self::start_handler(move |_| {
            q.lock().unwrap().pop_front().unwrap_or_else(|| Resp::err(500, "extra req"))
        })
        .await
    }
    pub async fn start_handler(h: impl Fn(&RecordedReq) -> Resp + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (addr, requests) = (listener.local_addr().unwrap(), Arc::new(Mutex::new(vec![])));
        let (hc, rc) = (Arc::new(h) as RespHandler, requests.clone());
        let _task = tokio::spawn(async move {
            while let Ok((st, _)) = listener.accept().await {
                tokio::spawn(handle_conn(st, hc.clone(), rc.clone()));
            }
        });
        Self { base_url: format!("http://{addr}"), requests, _task }
    }
    pub fn recorded(&self) -> Vec<RecordedReq> {
        self.requests.lock().unwrap().clone()
    }
    pub fn detach(self) -> String {
        let u = self.base_url.clone();
        std::mem::forget(self);
        u
    }
}
impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self._task.abort();
    }
}
pub struct HttpReply {
    pub status: u16,
    pub headers: String,
    pub bytes: Vec<u8>,
}
impl HttpReply {
    pub fn body(&self) -> &str {
        std::str::from_utf8(&self.bytes).unwrap()
    }
}
pub async fn raw_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers_in: &[(&str, &str)],
    body: Option<&str>,
) -> HttpReply {
    let mut st = TcpStream::connect(addr).await.unwrap();
    let mut r = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
    if !headers_in.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        r += &format!("Host: {addr}\r\n");
    }
    for (k, v) in headers_in {
        r += &format!("{k}: {v}\r\n");
    }
    let tail = body.map_or("\r\n".into(), |s| {
        format!("Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{s}", s.len())
    });
    st.write_all(format!("{r}{tail}").as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    st.read_to_end(&mut raw).await.unwrap();
    let sep = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let headers = String::from_utf8(raw[..sep].to_vec()).unwrap();
    let status =
        headers.lines().next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    HttpReply { status, headers, bytes: raw[sep + 4..].to_vec() }
}
