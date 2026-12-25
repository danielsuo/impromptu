//! Shared Store and UI server test helpers across `impromptu_ui` integration test crates.

use agent_test_common::http::raw_http;
use impromptu_store::{Caller, Store};
use impromptu_swarm::{Actor, ActorUpsertReq};
use impromptu_ui::{start_server, ServerConfig, ServerHandle};
pub use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn find_plugins_tape_under(dir: &Path, depth: usize) -> Option<PathBuf> {
    let cand = dir.join("plugins/tape");
    if cand.join("plugin.toml").is_file() {
        return Some(cand);
    }
    if depth == 0 {
        return None;
    }
    for ent in std::fs::read_dir(dir).ok()?.flatten() {
        let p = ent.path();
        if p.is_dir() {
            if let Some(found) = find_plugins_tape_under(&p, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

#[allow(dead_code)]
pub fn tape_plugin_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("TEST_SRCDIR") {
        if let Some(found) = find_plugins_tape_under(&PathBuf::from(dir), 5) {
            return found;
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins/tape")
}

#[allow(dead_code)]
pub fn with_tape_plugin(mut cfg: ServerConfig) -> ServerConfig {
    let dir = tape_plugin_dir();
    if !cfg.plugin_roots.contains(&dir) {
        cfg.plugin_roots.push(dir);
    }
    cfg
}

#[allow(dead_code)]
pub fn with_builtin_tape_plugin(mut cfg: ServerConfig) -> ServerConfig {
    let dir = tape_plugin_dir();
    if !cfg.builtin_plugin_roots.contains(&dir) {
        cfg.builtin_plugin_roots.push(dir);
    }
    cfg
}

fn find_file_under(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    let cand = dir.join(name);
    if cand.is_file() {
        return Some(cand);
    }
    if depth == 0 {
        return None;
    }
    for ent in std::fs::read_dir(dir).ok()?.flatten() {
        let p = ent.path();
        if p.is_dir() {
            if let Some(found) = find_file_under(&p, name, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn find_plugin_dir_under(dir: &Path, plugin_name: &str, depth: usize) -> Option<PathBuf> {
    let cand = dir.join("plugins").join(plugin_name);
    if cand.join("plugin.toml").is_file() {
        return Some(cand);
    }
    if depth == 0 {
        return None;
    }
    for ent in std::fs::read_dir(dir).ok()?.flatten() {
        let p = ent.path();
        if p.is_dir() {
            if let Some(found) = find_plugin_dir_under(&p, plugin_name, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

#[allow(dead_code)]
pub fn with_flywheel_plugin(staging_dir: &Path, mut cfg: ServerConfig) -> ServerConfig {
    let fw_src_dir = std::env::var_os("TEST_SRCDIR")
        .and_then(|d| find_plugin_dir_under(&PathBuf::from(d), "flywheel", 5))
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins/flywheel"));
    let exe_dir = std::env::current_exe().ok().and_then(|p| {
        p.ancestors()
            .skip(1)
            .take(6)
            .map(|d| d.join("impromptu-flywheel"))
            .find(|c| c.is_file())
    });
    let bin = option_env!("CARGO_BIN_EXE_impromptu-flywheel")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| exe_dir.filter(|p| p.is_file()))
        .or_else(|| {
            std::env::var_os("TEST_SRCDIR")
                .and_then(|d| find_file_under(&PathBuf::from(d), "impromptu-flywheel", 6))
        })
        .unwrap_or_else(|| fw_src_dir.join("impromptu-flywheel"));
    let out_dir = staging_dir.join("flywheel-plugin");
    std::fs::create_dir_all(&out_dir).expect("mkdir flywheel-plugin");
    let raw_toml =
        std::fs::read_to_string(fw_src_dir.join("plugin.toml")).expect("read flywheel plugin.toml");
    let abs_bin = std::fs::canonicalize(&bin).unwrap_or(bin);
    let patched = raw_toml.replace(
        "cmd = [\"impromptu-flywheel\"]",
        &format!(
            "cmd = [{}]",
            serde_json::to_string(&abs_bin.to_string_lossy()).unwrap()
        ),
    );
    std::fs::write(out_dir.join("plugin.toml"), patched).expect("write test flywheel/plugin.toml");
    if !cfg.plugin_roots.contains(&out_dir) {
        cfg.plugin_roots.push(out_dir);
    }
    cfg
}

pub fn open_store(db: &str) -> (TempDir, PathBuf, Store) {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join(db);
    (t, p.clone(), impromptu_store::open_store_path(&p).unwrap())
}

pub fn upsert_agent(
    s: &Store,
    id: &str,
    role: &str,
    w: Option<&str>,
    sp: Option<Value>,
    mt: Option<Value>,
) -> Actor {
    let clean = id.trim().strip_prefix("agent:").unwrap_or(id.trim());
    let role_tag = format!("role:{role}");
    impromptu_swarm::actor_upsert_host_spawn(
        s,
        &Caller::new(clean),
        ActorUpsertReq {
            id: Some(clean.into()),
            handles: vec![format!("agent:{clean}"), role_tag.clone()],
            working_on: w.map(str::to_string),
            spec: Some(sp.unwrap_or_else(|| json!({}))),
            meta: Some(mt.unwrap_or_else(|| json!({}))),
            ..Default::default()
        },
        &[role_tag],
    )
    .unwrap()
}

pub struct Ui {
    pub _tmp: TempDir,
    pub addr: SocketAddr,
    pub srv: ServerHandle,
}

impl Ui {
    pub async fn start_seeded(
        name: &str,
        seed: impl FnOnce(&Store, &Path),
        f: impl FnOnce(ServerConfig) -> ServerConfig,
    ) -> (Self, PathBuf, Store) {
        let (_tmp, db, store) = open_store(name);
        seed(&store, &db);
        let mut cfg = ServerConfig::new(&db);
        cfg.port = 0;
        let srv = start_server(f(cfg)).await.unwrap();
        let addr = srv.addr();
        (Self { _tmp, addr, srv }, db, store)
    }

    pub async fn req(&self, m: &str, p: &str, b: Option<&str>, want: u16) -> Value {
        let orig = format!("http://127.0.0.1:{}", self.addr.port());
        let mut hs = Vec::new();
        if !matches!(m, "GET" | "HEAD") {
            hs.push(("Origin", orig.as_str()));
        }
        if b.is_some() {
            hs.push(("Content-Type", "application/json"));
        }
        let r = raw_http(self.addr, m, p, &hs, b).await;
        assert_eq!(r.status, want, "{m} {p}: {}", r.body());
        serde_json::from_slice(&r.bytes).unwrap()
    }

    pub async fn end(self) {
        self.srv.shutdown().await;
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
