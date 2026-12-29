//! Shared `StaticUiHost`, Store, and fail-closed Chrome CDP helpers for `impromptu_ui` tests.

use agent_test_common::http::{raw_http, HttpReply};
use axum::body::Bytes;
use impromptu_store::{
    Caller, CommitError, CommitMeta, CommitOp, CommitResult, Node, Precondition, Store,
    OMITTED_ACTOR,
};
use impromptu_ui::asset_pack::embedded_asset_manifest;
use impromptu_ui::frame::FrameStateStore;
use impromptu_ui::static_host::{StaticUiConfig, StaticUiHost};
use impromptu_ui::EmbeddedPluginAssetPack;
#[allow(unused_imports)]
pub use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::net::TcpListener;

pub fn header_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

pub fn open_store(name: &str) -> (TempDir, PathBuf, Store) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(name);
    let store = impromptu_store::open_store_path(&path).expect("open store");
    (dir, path, store)
}

/// ACL-enforcing [`FrameStateStore`] adapter over [`impromptu_store::Store`] for tests.
pub struct TestFrameStore<'a>(pub &'a Store);

impl FrameStateStore for TestFrameStore<'_> {
    fn read_node_for_caller(&self, caller: &Caller, id: &str) -> Option<Node> {
        let principal = caller.principal.trim();
        if principal.is_empty() || principal == OMITTED_ACTOR {
            return None;
        }
        let backend = self.0.backend();
        let multi_user = self.0.is_multi_user().ok()?
            || impromptu_store::backend::store_members_is_populated(backend.as_ref()).ok()?;
        let decl_authz = self.0.declarative_policy_read_authorizer().unwrap_or_else(|| {
            Arc::new(impromptu_store::DeclarativePolicyEngine::new()).read_authorizer()
        });
        let ext_authz = self
            .0
            .hooks_context_snapshot()
            .and_then(|c| c.extensions.get::<impromptu_store::ReadAuthorizerHandle>())
            .map(|h| Arc::clone(h.as_arc()));
        let policy = impromptu_store::SessionReadPolicy::Principal {
            bound: principal.to_string(),
            is_human: impromptu_store::is_human_principal(principal),
            restricted_tables: BTreeSet::new(),
            multi_user,
            authorizer: Some(impromptu_store::ReadAuthorizerHandle::new(
                impromptu_store::pipeline::compose_read_authorizers(ext_authz, decl_authz),
            )),
        };
        match policy.execute_read(
            backend.as_ref(),
            impromptu_store::StoreRead::Node { id: id.to_string() },
        ) {
            Ok(impromptu_store::StoreReadResult::Node(Some(node))) if !node.deleted => Some(node),
            _ => None,
        }
    }

    fn commit_with_meta(
        &self,
        caller: &Caller,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.0.commit_with_meta(caller, preconditions, ops, meta)
    }
}

pub fn build_test_shell_html(hash: &str, base_path: &str) -> String {
    let boot_js = if impromptu_ui_assets::lookup_asset("ui/shell_boot.js").is_some() {
        "ui/shell_boot.js"
    } else {
        "ui/boot.js"
    };
    format!(
        "<!doctype html>\n\
<html lang=\"en\" data-theme=\"terminal-one-dark\" data-scheme=\"dark\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content\">\n\
  <meta name=\"imp-asset-manifest\" content=\"{hash}\">\n\
  <meta name=\"imp-static-shell\" content=\"1\">\n\
  <title>Impromptu</title>\n\
  <link rel=\"stylesheet\" href=\"{base_path}/assets/{hash}/ui/theme.css\">\n\
  <link rel=\"stylesheet\" href=\"{base_path}/assets/{hash}/ui/boot.css\">\n\
  <link rel=\"manifest\" href=\"{base_path}/manifest.webmanifest\">\n\
</head>\n\
<body>\n\
  <div id=\"imp-root\" data-imp-static-ui=\"1\"></div>\n\
  <script type=\"module\" src=\"{base_path}/assets/{hash}/{boot_js}\"></script>\n\
</body>\n\
</html>\n"
    )
}

/// Running loopback [`StaticUiHost`] backed by embedded `impromptu_ui_assets`.
pub struct StaticUi {
    pub addr: SocketAddr,
    pub hash: String,
    pub ui_version: String,
    task: tokio::task::JoinHandle<()>,
}

impl StaticUi {
    pub async fn start() -> Self {
        Self::start_with(|_| {}, Vec::new(), Vec::new()).await
    }

    pub async fn start_with(
        configure: impl FnOnce(&mut StaticUiConfig),
        packs: Vec<EmbeddedPluginAssetPack>,
        disabled: Vec<String>,
    ) -> Self {
        Self::start_with_enabled(configure, packs, Vec::new(), disabled).await
    }

    pub async fn start_with_enabled(
        configure: impl FnOnce(&mut StaticUiConfig),
        packs: Vec<EmbeddedPluginAssetPack>,
        enabled: Vec<String>,
        disabled: Vec<String>,
    ) -> Self {
        impromptu_ui::register_ui_assets!(impromptu_ui_assets);
        let manifest = embedded_asset_manifest();
        let hash = manifest.asset_manifest_hash.clone();
        let ui_version = manifest.ui_version.clone();
        let mut cfg = StaticUiConfig {
            ui_version: ui_version.clone(),
            asset_manifest_hash: hash.clone(),
            ..StaticUiConfig::default()
        };
        configure(&mut cfg);
        let shell = Bytes::from(build_test_shell_html(&hash, &cfg.base_path));
        let mut builder = StaticUiHost::builder(cfg)
            .embedded_asset("index.html", shell.clone())
            .embedded_asset("shell.html", shell)
            .embedded_asset("sw.js", Bytes::from_static(impromptu_ui_assets::SW_JS))
            .embedded_plugin_packs(packs)
            .enabled_plugins(enabled)
            .disabled_plugins(disabled);
        for idx in 0..impromptu_ui_assets::asset_count() {
            if let Some((path, bytes)) = impromptu_ui_assets::asset_at(idx) {
                builder = builder
                    .embedded_asset(format!("assets/{hash}/{path}"), Bytes::from_static(bytes))
                    .embedded_asset(format!("assets/{path}"), Bytes::from_static(bytes));
            }
        }
        let host = builder.build().expect("build StaticUiHost");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                host.router().into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        Self { addr, hash, ui_version, task }
    }

    pub async fn http(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> HttpReply {
        raw_http(self.addr, method, path, headers, body).await
    }

    pub async fn get_json(&self, path: &str, expected: u16) -> Value {
        let r = self.http("GET", path, &[], None).await;
        assert_eq!(r.status, expected, "GET {path}: {}", r.body());
        serde_json::from_str(r.body()).unwrap_or_else(|e| panic!("GET {path} JSON ({e}): {}", r.body()))
    }

    pub async fn end(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

impl Drop for StaticUi {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[allow(dead_code)]
pub fn require_cdp_enabled() -> bool {
    matches!(
        std::env::var("IMP_REQUIRE_CDP")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

#[allow(dead_code)]
pub fn cdp_chrome_bin_opt(require_cdp: bool) -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("IMP_CHROME_BIN") {
        let p = PathBuf::from(&custom);
        if p.is_file() {
            return Some(p);
        }
        assert!(
            !require_cdp,
            "IMP_REQUIRE_CDP=1: IMP_CHROME_BIN='{}' does not exist",
            p.display()
        );
        return None;
    }
    for cand in ["/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser"] {
        let p = PathBuf::from(cand);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in ["google-chrome", "chromium", "chromium-browser"] {
                let p = dir.join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    assert!(
        !require_cdp,
        "IMP_REQUIRE_CDP=1: headless Chrome binary not found (set IMP_CHROME_BIN or install google-chrome)"
    );
    None
}

#[allow(dead_code)]
pub fn cdp_chrome_bin() -> Option<PathBuf> {
    cdp_chrome_bin_opt(require_cdp_enabled())
}

#[allow(dead_code)]
pub fn cdp_python_bin_opt(require_cdp: bool) -> Option<String> {
    let mut cands: Vec<String> = Vec::new();
    if Path::new("/usr/bin/python3").is_file() {
        cands.push("/usr/bin/python3".to_string());
    }
    cands.push("python3".to_string());
    for cand in cands {
        let ok = std::process::Command::new(&cand)
            .args(["-c", "import websockets"])
            .output()
            .is_ok_and(|o| o.status.success());
        if ok {
            return Some(cand);
        }
    }
    assert!(
        !require_cdp,
        "IMP_REQUIRE_CDP=1: python3 with 'websockets' module not found (checked /usr/bin/python3 and PATH python3)"
    );
    None
}

#[allow(dead_code)]
pub fn cdp_python_bin() -> Option<String> {
    cdp_python_bin_opt(require_cdp_enabled())
}

#[allow(dead_code)]
pub fn cdp_node_bin() -> String {
    std::env::var("NODE_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "node".to_string())
}

#[allow(dead_code)]
pub fn cdp_node_has_websocket() -> bool {
    let ok = std::process::Command::new(cdp_node_bin())
        .args(["-e", "process.exit(typeof WebSocket === 'function' ? 0 : 1)"])
        .status()
        .is_ok_and(|s| s.success());
    assert!(
        ok || !require_cdp_enabled(),
        "IMP_REQUIRE_CDP=1: node with global WebSocket not found"
    );
    ok
}

#[allow(dead_code)]
pub fn require_chrome_or_skip(test_name: &str) -> bool {
    let req = require_cdp_enabled();
    if cdp_chrome_bin_opt(req).is_none() || cdp_python_bin_opt(req).is_none() {
        eprintln!(
            "skipping {test_name}: headless Chrome or python3 websockets unavailable (set IMP_REQUIRE_CDP=1 to fail closed)"
        );
        return false;
    }
    true
}

#[allow(dead_code)]
pub async fn run_cdp_python_script_opt(
    py: &str,
    args: &[&str],
    require_cdp: bool,
) -> Option<std::process::Output> {
    let chrome = cdp_chrome_bin_opt(require_cdp)?;
    let py_bin = cdp_python_bin_opt(require_cdp)?;
    let out = tokio::process::Command::new(&py_bin)
        .env("IMP_CHROME_BIN", &chrome)
        .env("CHROME_BIN", &chrome)
        .arg("-c")
        .arg(py)
        .args(args)
        .output()
        .await
        .expect("run python3 cdp test");
    if out.status.code() == Some(77) {
        assert!(
            !require_cdp,
            "IMP_REQUIRE_CDP=1: CDP browser script exited with skip code 77 (no mocked/skipped browser passes allowed): stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return None;
    }
    Some(out)
}

// Keep functional CDP tests parallel while letting strict wall-clock latency
// and rAF frame-pacing tests run without sibling headless Chrome contention.
static CDP_PERF_GATE: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

#[allow(dead_code)]
pub async fn run_cdp_python_script(py: &str, args: &[&str]) -> Option<std::process::Output> {
    let _guard = CDP_PERF_GATE.read().await;
    run_cdp_python_script_opt(py, args, require_cdp_enabled()).await
}

#[allow(dead_code)]
pub async fn run_cdp_python_script_exclusive(
    py: &str,
    args: &[&str],
) -> Option<std::process::Output> {
    let _guard = CDP_PERF_GATE.write().await;
    run_cdp_python_script_opt(py, args, require_cdp_enabled()).await
}
