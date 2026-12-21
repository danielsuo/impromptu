//! Shared Store/HTTP/SSE test helpers used by `ui:ui_test` and the `ui_cdp_*` shards.

#[path = "common.rs"]
mod common_base;

#[allow(dead_code, unused_imports)]
pub(crate) mod common {
    pub use super::common_base::{
        cdp_chrome_bin, cdp_node_bin, cdp_node_has_websocket, cdp_python_bin, open_store,
        require_cdp_enabled, require_chrome_or_skip, run_cdp_python_script,
        run_cdp_python_script_exclusive, run_cdp_python_script_opt, upsert_agent,
        with_builtin_tape_plugin, with_tape_plugin,
    };
    pub use agent_test_common::http::{raw_http, HttpReply};
    use impromptu_store::{Caller, NodePutReq, Store};
    pub use impromptu_ui::start_server;
    use impromptu_ui::{ServerConfig, ServerHandle};
    pub use serde_json::{json, Value};
    use std::net::SocketAddr;
    use std::ops::Deref;
    use std::path::{Path, PathBuf};
    pub use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use tempfile::TempDir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpStream;

    pub fn epoch_ms() -> i64 {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64
    }

    pub fn put_node(s: &Store, c: &str, id: &str, body: Value) {
        let req = NodePutReq { id: Some(id.into()), tags: Vec::new(), body, expected_version: Some(0) };
        s.node_put(&Caller::new(c), req).unwrap();
    }

    pub fn skill_entry(n: &str, d: &str, s: &str, en: bool, mi: bool, ui: bool) -> Value {
        json!({"name":n,"description":d,"source":s,"enabled":en,"model_invocable":mi,"user_invocable":ui})
    }

    pub struct Ui {
        inner: super::common_base::Ui,
        pub db: PathBuf,
        pub store: Store,
    }

    impl Deref for Ui {
        type Target = super::common_base::Ui;

        fn deref(&self) -> &Self::Target {
            &self.inner
        }
    }

    impl Ui {
        pub fn from_parts(_tmp: TempDir, db: PathBuf, store: Store, srv: ServerHandle) -> Self {
            let addr = srv.addr();
            Self { inner: super::common_base::Ui { _tmp, addr, srv }, db, store }
        }

        pub async fn start_cfg(name: &str, f: impl FnOnce(ServerConfig) -> ServerConfig) -> Self {
            Self::start_seeded(name, |_, _| {}, f).await
        }

        pub async fn start_seeded(
            name: &str,
            seed: impl FnOnce(&Store, &Path),
            f: impl FnOnce(ServerConfig) -> ServerConfig,
        ) -> Self {
            let (inner, db, store) = super::common_base::Ui::start_seeded(name, seed, f).await;
            Self { inner, db, store }
        }

        pub async fn http(&self, m: &str, p: &str, h: &[(&str, &str)], b: Option<&str>) -> HttpReply {
            raw_http(self.addr, m, p, h, b).await
        }

        pub async fn pm(&self, p: &str, b: &str, want: u16, pat: &str) -> Value {
            let v = self.req("POST", p, Some(b), want).await;
            mj(&v, pat);
            v
        }

        pub async fn chk(&self, spec: &str) {
            let orig = format!("http://127.0.0.1:{}", self.addr.port());
            for item in spec.split(";;") {
                let (left, code) = item.trim().rsplit_once("->").unwrap();
                let (m, rest) = left.trim().split_once(' ').unwrap();
                let (p, b) = rest.split_once(' ').map_or((rest, None), |(p, b)| (p, Some(b)));
                let r = self.http(m, p, &[("Origin", &orig)], b).await;
                assert_eq!(r.status, code.trim().parse::<u16>().unwrap(), "{item}");
            }
        }

        pub async fn end(self) {
            self.inner.end().await;
        }
    }

    pub fn check_html(html: &str, inc: &str, exc: &str) {
        for s in inc.split(" ;; ").filter(|s| !s.trim().is_empty()) {
            assert!(html.contains(s.trim()), "missing `{s}`");
        }
        for s in exc.split(" ;; ").filter(|s| !s.trim().is_empty()) {
            assert!(!html.contains(s.trim()), "extra `{s}`");
        }
    }

    pub fn assert_in_order(h: &str, list: &str) {
        let mut prev = 0;
        for n in list.split(" ;; ").map(str::trim).filter(|s| !s.is_empty()) {
            let idx = h.find(n).unwrap_or_else(|| panic!("missing `{n}`"));
            assert!(prev <= idx, "order `{n}`");
            prev = idx + n.len();
        }
    }

    pub fn mj(actual: &Value, spec: &str) {
        assert_match(actual, serde_json::from_str(spec).unwrap());
    }

    pub fn assert_match(actual: &Value, expected: Value) {
        match expected {
            Value::Object(m) => {
                for (k, v) in m {
                    assert_match(&actual[&k], v);
                }
            }
            Value::Array(a) => {
                let g = actual.as_array().unwrap();
                assert!(g.len() >= a.len());
                for (i, v) in a.into_iter().enumerate() {
                    assert_match(&g[i], v);
                }
            }
            other => assert_eq!(actual, &other),
        }
    }

    pub struct SseConn {
        r: BufReader<TcpStream>,
        pub headers: String,
        pub buf: String,
    }

    impl SseConn {
        pub async fn connect(addr: SocketAddr, path: &str) -> Result<Self, String> {
            Self::connect_with_headers(addr, path, &[]).await
        }

        pub async fn connect_with_headers(
            addr: SocketAddr,
            path: &str,
            hdrs: &[(&str, &str)],
        ) -> Result<Self, String> {
            let mut s = TcpStream::connect(addr).await.map_err(|e| e.to_string())?;
            let p = addr.port();
            let mut req = format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nAccept: text/event-stream\r\n"
            );
            for (k, v) in hdrs {
                req.push_str(&format!("{k}: {v}\r\n"));
            }
            req.push_str("\r\n");
            s.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
            let mut r = BufReader::new(s);
            let mut line = String::new();
            let mut headers = String::new();
            loop {
                line.clear();
                let n = r.read_line(&mut line).await.map_err(|e| e.to_string())?;
                if n == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
                headers.push_str(&line);
            }
            Ok(Self { r, headers, buf: String::new() })
        }

        async fn read_until(&mut self, secs: u64, pred: impl Fn(&str) -> bool) -> bool {
            let dl = tokio::time::Instant::now() + Duration::from_secs(secs);
            let mut line = String::new();
            while tokio::time::Instant::now() < dl {
                if pred(&self.buf) {
                    return true;
                }
                line.clear();
                let rem = dl.saturating_duration_since(tokio::time::Instant::now());
                match tokio::time::timeout(
                    rem.min(Duration::from_millis(100)),
                    self.r.read_line(&mut line),
                )
                .await
                {
                    Ok(Ok(0)) => break,
                    Ok(Ok(_)) => self.buf.push_str(&line),
                    _ => {}
                }
            }
            pred(&self.buf)
        }

        pub async fn ready(addr: SocketAddr) -> Option<Self> {
            let mut c = Self::connect(addr, "/api/events").await.ok()?;
            c.read_until(2, |b| {
                b.split_once("event: ready").is_some_and(|(_, rest)| rest.contains("\n\n"))
            })
            .await
            .then_some(c)
        }

        pub async fn until(
            &mut self,
            secs: u64,
            pred: impl Fn(&str) -> bool,
            label: &str,
        ) -> String {
            assert!(self.read_until(secs, pred).await, "SSE timeout {label}:\n{}", self.buf);
            self.buf.clone()
        }
    }
}
