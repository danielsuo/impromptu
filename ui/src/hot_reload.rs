//! Unified `--hot-reload` discovery, `.ts`/`.tsx`/asset watching, and binary replacement monitor.

use impromptu_host::config::{resolve_path, try_load_config};
use impromptu_host::plugin::load_spec_from_path;
pub(crate) use impromptu_services::auto_update::{read_binary_stamp, wait_for_binary_update};
use impromptu_services::plugin_bridge::emit_plugin_event;
use impromptu_store::Store;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::{hash_map::DefaultHasher, BTreeMap};
use std::ffi::OsStr;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::process::Command;
use tokio::sync::{mpsc, watch, Notify};
use tokio_util::sync::CancellationToken;

type FileStamp = (u64, u128);

const TS_DEBOUNCE: Duration = Duration::from_millis(120);
const TS_BUILD_TIMEOUT: Duration = Duration::from_secs(60);

const ASSETS: &[(&str, &str, &str, &[u8])] = &[
    (
        "/manifest.webmanifest",
        "manifest.webmanifest",
        "application/manifest+json; charset=utf-8",
        include_bytes!("../static/manifest.webmanifest"),
    ),
    (
        "/icon.svg",
        "",
        "image/svg+xml; charset=utf-8",
        include_bytes!("../static/icon.svg"),
    ),
    (
        "/icon-192.png",
        "",
        "image/png",
        include_bytes!("../static/icon-192.png"),
    ),
    (
        "/icon-512.png",
        "",
        "image/png",
        include_bytes!("../static/icon-512.png"),
    ),
    (
        "/icon-512-maskable.png",
        "",
        "image/png",
        include_bytes!("../static/icon-512-maskable.png"),
    ),
    (
        "/apple-touch-icon.png",
        "",
        "image/png",
        include_bytes!("../static/apple-touch-icon.png"),
    ),
    (
        "/favicon.ico",
        "",
        "image/x-icon",
        include_bytes!("../static/favicon.ico"),
    ),
];

fn read_fe(fe: Option<&Path>, file: &str, fb: &'static [u8]) -> Cow<'static, [u8]> {
    let cands: &[&str] = match file {
        "manifest.webmanifest" => &["manifest.webmanifest", "static/manifest.webmanifest"],
        _ => &[file],
    };
    if let Some(dir) = fe {
        for cand in cands {
            if let Ok(bytes) = std::fs::read(dir.join(cand)) {
                if !bytes.is_empty() {
                    return Cow::Owned(bytes);
                }
            }
        }
    }
    Cow::Borrowed(fb)
}

fn scan_ext_files_into(dir: &Path, ext: &str, h: &mut DefaultHasher) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension() == Some(OsStr::new(ext)))
        .collect();
    paths.sort();
    for p in paths {
        if let Ok(bytes) = std::fs::read(&p) {
            p.file_name().hash(h);
            bytes.hash(h);
        }
    }
}

pub(crate) fn compute_ui_version(fe: Option<&Path>) -> String {
    let mut h = DefaultHasher::new();
    match crate::asset_pack::load_asset_manifest(fe) {
        Ok(m) => m.asset_manifest_hash.hash(&mut h),
        Err(err) => err.hash(&mut h),
    }
    for &(_, file, _, fb) in ASSETS.iter().filter(|a| !a.1.is_empty()) {
        read_fe(fe, file, fb).as_ref().hash(&mut h);
    }
    if let Some(dir) = fe {
        for root in crate::asset_pack::ui_roots_for_frontend_dir(dir) {
            scan_ext_files_into(&root.join("theme"), "css", &mut h);
            scan_ext_files_into(&root.join("theme/dist"), "js", &mut h);
            scan_ext_files_into(&root.join("components"), "css", &mut h);
            scan_ext_files_into(&root.join("components/dist"), "js", &mut h);
            scan_ext_files_into(&root.join("core/dist"), "js", &mut h);
            scan_ext_files_into(&root.join("dist"), "css", &mut h);
            scan_ext_files_into(&root.join("dist"), "js", &mut h);
            scan_ext_files_into(&root.join("dist"), "json", &mut h);
        }
    }
    format!("{:016x}", h.finish())
}

pub(crate) fn read_asset(
    fe: Option<&Path>,
    path: &str,
) -> Option<(&'static str, &'static str, Cow<'static, [u8]>)> {
    let key = match path {
        "/manifest.json" => "/manifest.webmanifest",
        p => p,
    };
    let &(_, file, ct, fb) = ASSETS.iter().find(|a| a.0 == key)?;
    if file.is_empty() {
        return Some((ct, "public, max-age=3600", Cow::Borrowed(fb)));
    }
    Some((ct, "no-store", read_fe(fe, file, fb)))
}

fn is_frontend_ui_dir(dir: &Path) -> bool {
    dir.is_dir()
        && (dir.join("dist/asset_manifest.json").is_file()
            || dir.join("theme/tokens.css").is_file()
            || dir.join("core/index.ts").is_file())
}

pub(crate) fn discover_frontend_dir_from(start: &Path) -> Option<PathBuf> {
    let user = std::env::var("USER").ok().filter(|u| !u.trim().is_empty());
    for anc in start.ancestors() {
        let ui_dir = anc.join("ui");
        if is_frontend_ui_dir(&ui_dir) {
            return Some(ui_dir);
        }
        if anc.file_name() == Some(OsStr::new("ui")) && is_frontend_ui_dir(anc) {
            return Some(anc.to_path_buf());
        }
        if let Some(ref u) = user {
            let ws_ui = anc.join("experimental/users").join(u).join("impromptu/ui");
            if is_frontend_ui_dir(&ws_ui) {
                return Some(ws_ui);
            }
        }
    }
    None
}

pub(crate) fn discover_frontend_dir() -> Option<PathBuf> {
    let roots = [
        std::env::current_dir().ok(),
        std::env::var_os("IMP_REPO_ROOT").map(PathBuf::from),
        std::env::current_exe().ok(),
    ];
    for root in roots.into_iter().flatten() {
        if let Some(found) = discover_frontend_dir_from(&root) {
            return Some(found);
        }
    }
    None
}

pub fn resolve_frontend_dir(raw: &str) -> Result<PathBuf, String> {
    let d = resolve_path(raw).ok_or("frontend_dir path must not be empty")?;
    d.is_dir()
        .then_some(d.clone())
        .ok_or_else(|| format!("frontend dir not found: {}", d.display()))
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((meta.len(), mtime_ns))
}

fn collect_ts_files(dir: &Path, depth: usize, out: &mut BTreeMap<PathBuf, FileStamp>) {
    if depth == 0 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        if path.is_dir() {
            if matches!(name, "dist" | "node_modules" | ".git" | "target") {
                continue;
            }
            collect_ts_files(&path, depth - 1, out);
        } else if matches!(
            path.extension().and_then(OsStr::to_str),
            Some("ts" | "tsx")
        ) {
            if let Some(stamp) = file_stamp(&path) {
                out.insert(path, stamp);
            }
        }
    }
}

fn scan_ts_sources(dir: &Path) -> BTreeMap<PathBuf, FileStamp> {
    let mut out = BTreeMap::new();
    collect_ts_files(dir, 3, &mut out);
    if dir.file_name() == Some(OsStr::new("ui")) {
        collect_ts_files(&dir.join("theme"), 3, &mut out);
        collect_ts_files(&dir.join("components"), 3, &mut out);
        collect_ts_files(&dir.join("core"), 3, &mut out);
        collect_ts_files(&dir.join("gallery"), 3, &mut out);
        if let Some(repo_dir) = dir.parent() {
            if let Ok(plugins) = std::fs::read_dir(repo_dir.join("plugins")) {
                for entry in plugins.filter_map(Result::ok) {
                    collect_ts_files(&entry.path().join("ui"), 3, &mut out);
                }
            }
        }
    }
    out
}

fn find_in_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(bin);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn find_workspace_node_tsc(start: &Path) -> Option<(PathBuf, PathBuf)> {
    for anc in start.ancestors() {
        let node = anc.join("third_party/nodejs/stable/bin/node");
        let ts_dir = anc.join("third_party/javascript/node_modules/typescript");
        if node.is_file() && ts_dir.is_dir() {
            let direct = ts_dir.join("v6_0_3/bin/tsc");
            if direct.is_file() {
                return Some((node, direct));
            }
            if let Ok(entries) = std::fs::read_dir(&ts_dir) {
                let mut vers: Vec<PathBuf> = entries
                    .filter_map(Result::ok)
                    .map(|e| e.path().join("bin/tsc"))
                    .filter(|p| p.is_file())
                    .collect();
                vers.sort();
                if let Some(tsc) = vers.pop() {
                    return Some((node, tsc));
                }
            }
        }
    }
    None
}

fn resolve_ts_compiler_env(repo_root: &Path) -> Option<(Option<PathBuf>, PathBuf)> {
    let env_node = std::env::var_os("NODE_BIN")
        .map(PathBuf::from)
        .filter(|p| p.is_file());
    if let Some(tsc) = std::env::var_os("TSC_BIN")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some((env_node, tsc));
    }
    if let Some(tsc) = find_in_path("tsc") {
        return Some((env_node, tsc));
    }
    let local_tsc = repo_root.join("node_modules/.bin/tsc");
    if local_tsc.is_file() {
        return Some((env_node, local_tsc));
    }
    if let Some((node, tsc)) = find_workspace_node_tsc(repo_root) {
        return Some((Some(node), tsc));
    }
    None
}

fn find_repo_build_root(dir: &Path) -> Option<PathBuf> {
    for anc in dir.ancestors() {
        if anc.join("ui/scripts/build_frontend.sh").is_file() {
            return Some(anc.to_path_buf());
        }
    }
    None
}

fn find_tsconfig(dir: &Path) -> Option<PathBuf> {
    for anc in dir.ancestors().take(3) {
        let cfg = anc.join("tsconfig.json");
        if cfg.is_file() {
            return Some(cfg);
        }
    }
    None
}

async fn run_ts_build(dir: &Path) -> Result<(), String> {
    let mut cmd = if let Some(root) = find_repo_build_root(dir) {
        let script = root.join("ui/scripts/build_frontend.sh");
        let mut c = Command::new("bash");
        c.arg(&script).arg("--root").arg(&root);
        if let Some((node, tsc)) = resolve_ts_compiler_env(&root) {
            c.env("TSC_BIN", &tsc);
            if let Some(n) = node {
                c.env("NODE_BIN", &n);
            }
        }
        c
    } else if let Some(tsconfig) = find_tsconfig(dir) {
        let root = tsconfig.parent().unwrap_or(dir);
        let Some((node, tsc)) = resolve_ts_compiler_env(root) else {
            return Err("tsc not found in PATH, TSC_BIN, or node_modules".into());
        };
        let mut c = if let Some(n) = node {
            let mut ncmd = Command::new(n);
            ncmd.arg(&tsc);
            ncmd
        } else {
            Command::new(&tsc)
        };
        c.arg("-p").arg(&tsconfig);
        c
    } else {
        return Err("no ui/scripts/build_frontend.sh or tsconfig.json found".into());
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(TS_BUILD_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("tsc timed out after {}s", TS_BUILD_TIMEOUT.as_secs()))?
        .map_err(|e| format!("failed to run frontend build: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let detail = stderr.trim();
    let msg = if detail.is_empty() {
        stdout.trim()
    } else {
        detail
    };
    Err(format!("tsc exited with {}: {msg}", out.status))
}

pub(crate) fn spawn_frontend_watcher(
    dir: PathBuf,
    iv: Duration,
    tx: watch::Sender<u64>,
    fs_wake: Arc<Notify>,
    stop: CancellationToken,
) {
    let poll = iv.clamp(Duration::from_millis(10), Duration::from_millis(75));
    tokio::spawn(async move {
        let mut last = compute_ui_version(Some(&dir));
        let mut last_ts = scan_ts_sources(&dir);
        let mut pending_compile_at: Option<Instant> = None;
        let mut compile_in_flight = false;
        let mut dirty_during_compile = false;
        let mut warned_missing_tsc = false;
        let (done_tx, mut done_rx) = mpsc::unbounded_channel::<Result<(), String>>();

        stop.run_until_cancelled(async {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(poll) => {}
                    _ = fs_wake.notified() => {}
                    Some(res) = done_rx.recv() => {
                        compile_in_flight = false;
                        if let Err(err) = res {
                            if err.contains("not found") {
                                if !warned_missing_tsc {
                                    warned_missing_tsc = true;
                                    eprintln!("[ui] hot-reload: .ts/.tsx changed, {err} — serving existing dist/");
                                }
                            } else {
                                eprintln!("[ui] hot-reload ts compile failed: {err}");
                            }
                        }
                        if dirty_during_compile {
                            dirty_during_compile = false;
                            pending_compile_at = Some(Instant::now());
                        }
                    }
                }

                let next_ts = scan_ts_sources(&dir);
                if next_ts != last_ts {
                    last_ts = next_ts;
                    if compile_in_flight {
                        dirty_during_compile = true;
                    } else {
                        pending_compile_at = Some(Instant::now());
                    }
                }

                if !compile_in_flight {
                    if let Some(at) = pending_compile_at {
                        if at.elapsed() >= TS_DEBOUNCE {
                            pending_compile_at = None;
                            compile_in_flight = true;
                            let build_dir = dir.clone();
                            let tx_done = done_tx.clone();
                            tokio::spawn(async move {
                                let res = run_ts_build(&build_dir).await;
                                let _ = tx_done.send(res);
                            });
                        }
                    }
                }

                let next = compute_ui_version(Some(&dir));
                if next != last {
                    last = next;
                    tx.send_modify(|g| *g = g.saturating_add(1));
                }
            }
        })
        .await;
    });
}

pub(crate) fn apply_fail_safe_fs_change(
    store: &Store,
    cfg_path: Option<&Path>,
    plugin_roots: &[PathBuf],
    frontend_gen: &watch::Sender<u64>,
    payload: &Value,
) -> Result<bool, String> {
    let mut paths: Vec<String> = payload
        .get("paths")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if paths.is_empty() {
        if let Some(p) = payload.get("path").and_then(Value::as_str) {
            paths.push(p.to_string());
        }
    }
    let touches_cfg = cfg_path.is_some_and(|cp| {
        let cs = cp.to_string_lossy();
        paths.iter().any(|p| p == cs.as_ref() || p.ends_with(".toml"))
    });
    let plugin_manifests: Vec<&str> = paths
        .iter()
        .filter(|p| p.ends_with("plugin.toml"))
        .map(String::as_str)
        .collect();
    let touches_layout = paths.iter().any(|p| {
        p.ends_with(".tmux") || p.ends_with(".json") || p.ends_with(".jsonc") || p.ends_with(".html")
    });
    if !touches_cfg && plugin_manifests.is_empty() && !touches_layout {
        return Ok(false);
    }

    if let Some(cp) = cfg_path.filter(|_| touches_cfg && cp_exists(cfg_path)) {
        if let Err(err) = try_load_config::<Value>(cp) {
            let msg = format!("hot-reload rejected invalid config '{}': {err}", cp.display());
            eprintln!("[ui] {msg}; preserving last known-good state");
            let _ = emit_plugin_event(
                store,
                "ui",
                "hot_reload.error",
                "human",
                json!({ "error": msg, "paths": paths }),
            );
            return Err(msg);
        }
    }
    for mf in &plugin_manifests {
        let p = Path::new(mf);
        if p.is_file() {
            if let Err(err) = load_spec_from_path(p, cfg_path) {
                let msg = format!("hot-reload rejected invalid plugin manifest '{mf}': {err}");
                eprintln!("[ui] {msg}; preserving last known-good state");
                let _ = emit_plugin_event(
                    store,
                    "ui",
                    "hot_reload.error",
                    "human",
                    json!({ "error": msg, "paths": paths }),
                );
                return Err(msg);
            }
        }
    }

    if touches_cfg || !plugin_manifests.is_empty() {
        if let Err(err) = crate::plugins::seed_and_list_plugins(store, cfg_path, plugin_roots) {
            let msg = format!("hot-reload failed to refresh plugins: {err}");
            eprintln!("[ui] {msg}; preserving last known-good state");
            let _ = emit_plugin_event(
                store,
                "ui",
                "hot_reload.error",
                "human",
                json!({ "error": msg, "paths": paths }),
            );
            return Err(msg);
        }
        if let Err(e) = crate::plugins::sync_plugin_skills_to_store(store, cfg_path, plugin_roots, &[]) {
            eprintln!("[ui] sync_plugin_skills_to_store (hot_reload): {e}");
        }
    }
    frontend_gen.send_modify(|n| *n = n.wrapping_add(1));
    let _ = emit_plugin_event(
        store,
        "ui",
        "hot_reload.applied",
        "human",
        json!({ "paths": paths }),
    );
    Ok(true)
}

fn cp_exists(cfg_path: Option<&Path>) -> bool {
    cfg_path.is_some_and(Path::is_file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_services::auto_update::is_valid_executable_header;

    #[test]
    fn discover_frontend_dir_walks_ancestors() {
        let dir = tempfile::tempdir().unwrap();
        let ui = dir.path().join("ui");
        let core = ui.join("core");
        let nested = dir.path().join("ui/src/nested");
        std::fs::create_dir_all(&core).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(core.join("index.ts"), "export {};\n").unwrap();

        assert_eq!(discover_frontend_dir_from(&nested), Some(ui.clone()));
        assert_eq!(discover_frontend_dir_from(dir.path()), Some(ui.clone()));

        let empty = tempfile::tempdir().unwrap();
        assert_eq!(discover_frontend_dir_from(empty.path()), None);
    }

    #[test]
    fn read_fe_resolves_static_manifest_webmanifest() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("static")).unwrap();
        std::fs::write(dir.path().join("static/manifest.webmanifest"), "{\"name\":\"disk\"}\n")
            .unwrap();
        let (_, _, body) = read_asset(Some(dir.path()), "/manifest.webmanifest").unwrap();
        assert_eq!(body.as_ref(), b"{\"name\":\"disk\"}\n");
    }

    #[tokio::test] // allow_core_test
    async fn binary_watcher_validates_headers_and_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let (watched, txt) = (dir.path().join("watched-ui"), dir.path().join("plain.txt"));
        assert!(resolve_frontend_dir("   ").is_err() && read_binary_stamp(&watched).is_none());
        std::fs::write(&watched, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(&txt, "not-an-exec").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(
            &watched,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let stamp = read_binary_stamp(&watched).unwrap();
        assert!(is_valid_executable_header(&watched) && !is_valid_executable_header(&txt));
        let stop = CancellationToken::new();
        let sc = stop.clone();
        let t = tokio::spawn(async move {
            wait_for_binary_update(&watched, Some(stamp), Duration::from_millis(20), sc).await
        });
        tokio::time::sleep(Duration::from_millis(40)).await;
        stop.cancel();
        assert!(t.await.unwrap().is_none());
    }

    #[tokio::test] // allow_core_test
    async fn ts_change_triggers_build_frontend_and_sse_reload() {
        let dir = tempfile::tempdir().unwrap();
        let ui = dir.path().join("ui");
        let scripts = ui.join("scripts");
        let core = ui.join("core");
        let dist = core.join("dist");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(core.join("index.ts"), "/* ts-v1 */\n").unwrap();
        std::fs::write(dist.join("index.js"), "/* js-v1 */\n").unwrap();
        let build_script = scripts.join("build_frontend.sh");
        std::fs::write(
            &build_script,
            "#!/usr/bin/env bash\ncp \"$2/ui/core/index.ts\" \"$2/ui/core/dist/index.js\"\n",
        )
        .unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(
            &build_script,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();

        let (tx, mut rx) = watch::channel(0u64);
        let stop = CancellationToken::new();
        spawn_frontend_watcher(
            ui.clone(),
            Duration::from_millis(15),
            tx,
            Arc::new(Notify::new()),
            stop.clone(),
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
        std::fs::write(core.join("index.ts"), "/* ts-v2 */\n").unwrap();

        let changed = tokio::time::timeout(Duration::from_secs(3), rx.changed()).await;
        assert!(changed.is_ok(), "expected ts edit to trigger build and reload");
        assert_eq!(*rx.borrow(), 1);
        assert_eq!(
            std::fs::read_to_string(dist.join("index.js")).unwrap(),
            "/* ts-v2 */\n"
        );
        stop.cancel();
    }

    #[test]
    fn cli_hot_reload_and_toml_config_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let fe = dir.path().join("assets");
        std::fs::create_dir_all(&fe).unwrap();

        let cfg_default = dir.path().join("default.toml");
        std::fs::write(&cfg_default, "[store]\npath = \"/tmp/s.db\"\n").unwrap();
        let def_args = crate::UiServeArgs {
            port: 0,
            ..Default::default()
        };
        let (cfg_def, watch_def) =
            crate::Ui::build_cli_server_config(db.clone(), Some(&cfg_default), def_args.clone(), None)
                .unwrap();
        assert!(cfg_def.hot_reload && watch_def.is_some());

        let cfg_on = dir.path().join("on.toml");
        std::fs::write(
            &cfg_on,
            format!("[ui]\nhot_reload = true\nfrontend_dir = \"{}\"\n", fe.display()),
        )
        .unwrap();
        let (cfg, watch) =
            crate::Ui::build_cli_server_config(db.clone(), Some(&cfg_on), def_args.clone(), None)
                .unwrap();
        assert!(cfg.hot_reload && watch.is_some());
        assert_eq!(cfg.frontend_dir, Some(fe.clone()));

        let no_hr_args = crate::UiServeArgs {
            no_hot_reload: true,
            ..def_args.clone()
        };
        let (cfg_no_hr, watch_no_hr) =
            crate::Ui::build_cli_server_config(db.clone(), Some(&cfg_on), no_hr_args, None)
                .unwrap();
        assert!(!cfg_no_hr.hot_reload && watch_no_hr.is_none());

        let cfg_off = dir.path().join("off.toml");
        std::fs::write(&cfg_off, "[ui]\nhot_reload = false\n").unwrap();
        let (cfg_cfg_off, watch_cfg_off) =
            crate::Ui::build_cli_server_config(db.clone(), Some(&cfg_off), def_args.clone(), None)
                .unwrap();
        assert!(!cfg_cfg_off.hot_reload && watch_cfg_off.is_none());
        let on_args = crate::UiServeArgs {
            hot_reload: true,
            ..def_args
        };
        let (cfg_cli, watch_cli) =
            crate::Ui::build_cli_server_config(db, Some(&cfg_off), on_args, None).unwrap();
        assert!(cfg_cli.hot_reload && watch_cli.is_some());
    }

    #[test]
    fn fail_safe_fs_change_preserves_last_known_good_on_invalid_config() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        std::fs::write(&cfg, "[ui]\nhot_reload = true\n").unwrap();
        let store = impromptu_store::in_memory_store();
        let (tx, _rx) = watch::channel(0u64);

        let payload = json!({ "paths": [cfg.to_string_lossy()] });
        assert!(apply_fail_safe_fs_change(&store, Some(&cfg), &[], &tx, &payload).unwrap());
        assert_eq!(*tx.borrow(), 1);

        // Corrupt config.toml -> fail-safe rejects reload, emits hot_reload.error, keeps gen=1.
        std::fs::write(&cfg, "[ui\nbroken = [").unwrap();
        let err = apply_fail_safe_fs_change(&store, Some(&cfg), &[], &tx, &payload).unwrap_err();
        assert!(err.contains("hot-reload rejected invalid config"), "got: {err}");
        assert_eq!(*tx.borrow(), 1, "frontend_gen must not bump on invalid config");
        let events = store.events_since(0, Some(100)).unwrap();
        assert!(
            events.iter().any(|e| e.kind == "hot_reload.error"),
            "expected hot_reload.error event, got: {events:?}"
        );
    }

    #[test]
    fn compute_ui_version_tracks_theme_core_components_dist_and_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let ui = dir.path().join("ui");
        std::fs::create_dir_all(&ui).unwrap();

        let cases: &[(&str, &str)] = &[
            ("theme/tokens.css", ":root { --imp-test-token: 1px; }\n"),
            ("theme/dist/theme.js", "export const t = 1;\n"),
            ("core/dist/index.js", "export const c = 1;\n"),
            ("components/dist/button.js", "export const b = 1;\n"),
            ("dist/boot.js", "export const boot = 1;\n"),
            ("static/manifest.webmanifest", "{\"name\":\"Impromptu\"}\n"),
        ];

        let mut prev = compute_ui_version(Some(&ui));
        for (rel, body) in cases {
            let p = ui.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
            let next = compute_ui_version(Some(&ui));
            assert_ne!(next, prev, "compute_ui_version must change when {rel} updates");
            prev = next;
        }
    }
}
