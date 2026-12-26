//! End-to-end HTTP integration suite for `GET /api/settings`, `GET /api/settings/raw`, and
//! `PATCH /api/settings` (`specs/workbench.md` §§3.1–3.4 & §6.2 Gate #4).

use agent_test_common::http::raw_http;
use impromptu_services::settings_patch::{sha256_hex, EMPTY_CONFIG_SHA256};
use impromptu_store::open_store_path;
use impromptu_ui::api_ui_drive::TurnTokenSpec;
use impromptu_ui::{ServerConfig, ServerHandle};

async fn start_server(cfg: ServerConfig) -> Result<ServerHandle, String> {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    impromptu_ui::start_server(cfg).await
}
use serde_json::{json, Value};
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn find_plugins_runfile_dir(dir: &std::path::Path, depth: usize) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }
    let candidate = dir.join("plugins");
    if candidate.join("store/plugin.toml").is_file() {
        return Some(candidate);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_plugins_runfile_dir(&path, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn workspace_plugins_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let direct = manifest_dir.join("../plugins");
    if direct.join("store/plugin.toml").is_file() {
        return direct;
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        let base = PathBuf::from(srcdir);
        let root = std::env::var("TEST_WORKSPACE")
            .ok()
            .map(|ws| base.join(ws))
            .filter(|p| p.is_dir())
            .unwrap_or(base);
        if let Some(found) = find_plugins_runfile_dir(&root, 6) {
            return found;
        }
    }
    panic!("cannot locate workspace plugins/ directory from {}", manifest_dir.display());
}

fn find_field<'a>(snap: &'a Value, path: &str) -> &'a Value {
    let sections = snap["sections"].as_array().expect("sections array");
    for sec in sections {
        if sec["enabledField"]["path"].as_str() == Some(path) {
            return &sec["enabledField"];
        }
        if let Some(fields) = sec["fields"].as_array() {
            for f in fields {
                if f["path"].as_str() == Some(path) {
                    return f;
                }
            }
        }
    }
    panic!("field '{path}' not found in snapshot ({} sections)", sections.len());
}

async fn http_json(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: Option<Value>,
) -> (u16, String, Value) {
    let origin = format!("http://127.0.0.1:{}", addr.port());
    let has_origin = extra_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("origin") || k.eq_ignore_ascii_case("x-omit-origin"));
    let mut headers: Vec<(&str, &str)> = Vec::new();
    if !matches!(method, "GET" | "HEAD") && !has_origin {
        headers.push(("Origin", origin.as_str()));
    }
    let body_str = body.map(|v| v.to_string());
    if body_str.is_some() {
        headers.push(("Content-Type", "application/json"));
    }
    for &(k, v) in extra_headers {
        if !k.eq_ignore_ascii_case("x-omit-origin") {
            headers.push((k, v));
        }
    }
    let resp = raw_http(addr, method, path, &headers, body_str.as_deref()).await;
    let text = resp.body().to_string();
    let parsed = serde_json::from_str::<Value>(&text).unwrap_or_else(|e| {
        panic!("{method} {path} (status {}) returned non-JSON: {e}\n{text}", resp.status)
    });
    (resp.status, text, parsed)
}

#[tokio::test]
async fn gate4_sparse_patch_comment_preservation_byte_for_byte_reset_and_secret_opacity() {
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let store = open_store_path(&db).expect("open store");
    let cfg_path = tmp.path().join("config.toml");

    let original = concat!(
        "# header: operator config\n",
        "\n",
        "[gemini]\n",
        "api_key = \"sk-test-secret\" # keep me\n",
        "\n",
        "[custom]\n",
        "foo = 1 # userland key\n",
    );
    fs::write(&cfg_path, original).expect("write seed config.toml");
    let h0 = sha256_hex(original.as_bytes());

    let mut cfg = ServerConfig::new(&db)
        .with_config_path(&cfg_path)
        .with_builtin_plugin_roots([workspace_plugins_dir()]);
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = start_server(cfg).await.expect("start server");
    let addr = srv.addr();

    // 1. GET /api/settings returns rolled-up core + plugin catalog, exact baseHash, unmodeled
    //    `["custom"]`, and 0 occurrences of `"sk-test-secret"`.
    let (st, raw_get, snap0) = http_json(addr, "GET", "/api/settings", &[], None).await;
    assert_eq!(st, 200);
    assert!(
        !raw_get.contains("sk-test-secret") && !raw_get.contains("sk-test"),
        "secret or prefix leaked in GET /api/settings"
    );
    assert_eq!(snap0["file"]["exists"], json!(true));
    assert_eq!(snap0["file"]["writable"], json!(true));
    assert_eq!(snap0["file"]["baseHash"], json!(h0));
    assert_eq!(snap0["pendingRestartKeys"], json!([]));
    assert_eq!(snap0["unmodeledSections"], json!(["custom"]));

    let api_key_view = find_field(&snap0, "gemini.api_key");
    assert_eq!(api_key_view["control"], json!("secret"));
    assert!(api_key_view.get("effectiveValue").is_none());
    assert!(api_key_view.get("userValue").is_none());
    assert_eq!(api_key_view["defaultValue"], Value::Null);
    assert_eq!(
        api_key_view["secretState"],
        json!({ "configured": true, "source": "user", "sourceLabel": "config.toml" })
    );
    assert_eq!(api_key_view["modified"], json!(true));

    let theme0 = find_field(&snap0, "ui.theme");
    assert_eq!(theme0["defaultValue"], json!("terminal-one-dark"));
    assert_eq!(theme0["effectiveValue"], json!("terminal-one-dark"));
    assert_eq!(theme0["source"], json!("default"));
    assert_eq!(theme0["modified"], json!(false));
    assert_eq!(theme0["reload"], json!("hot"));
    let scheme0 = find_field(&snap0, "ui.color_scheme");
    assert_eq!(scheme0["defaultValue"], json!("dark"));
    assert_eq!(scheme0["effectiveValue"], json!("dark"));

    // Read-only raw TOML preview preserves comments verbatim while scrubbing secrets to [REDACTED].
    let (st_raw, raw_body, raw_json) =
        http_json(addr, "GET", "/api/settings/raw", &[], None).await;
    assert_eq!(st_raw, 200);
    assert!(!raw_body.contains("sk-test-secret"));
    let preview = raw_json["toml"].as_str().expect("toml preview");
    assert!(preview.contains("# header: operator config"));
    assert!(preview.contains("api_key = \"[REDACTED]\" # keep me"));
    assert!(preview.contains("[custom]\nfoo = 1 # userland key"));

    // 2. Setting an unset field to its schema default (`ui.theme = "terminal-one-dark"`) produces 0 disk diff.
    let (st_noop, noop_body, noop_json) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-noop",
            "baseHash": h0,
            "ops": [{ "op": "set", "path": "ui.theme", "value": "terminal-one-dark" }]
        })),
    )
    .await;
    assert_eq!(st_noop, 200);
    assert!(!noop_body.contains("sk-test-secret"));
    assert_eq!(noop_json["wrote"], json!(false));
    assert_eq!(noop_json["file"]["baseHash"], json!(h0));
    assert_eq!(fs::read(&cfg_path).unwrap(), original.as_bytes());

    // 3. `validateOnly: true` validates without writing a single byte.
    let (st_val, _, val_json) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-dry",
            "baseHash": h0,
            "validateOnly": true,
            "ops": [{ "op": "set", "path": "ui.theme", "value": "warm-paper" }]
        })),
    )
    .await;
    assert_eq!(st_val, 200);
    assert_eq!(val_json["wrote"], json!(false));
    assert_eq!(val_json["validatedOnly"], json!(true));
    assert_eq!(find_field(&val_json, "ui.theme")["effectiveValue"], json!("warm-paper"));
    assert_eq!(fs::read(&cfg_path).unwrap(), original.as_bytes());

    // 4. Patching `ui.theme = "warm-paper"` adds ONLY `[ui]\ntheme = "warm-paper"` with every
    //    comment, blank line, `[custom]`, and `api_key` byte-identical.
    let (st_set, set_body, set_json) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-theme-1",
            "baseHash": h0,
            "ops": [{ "op": "set", "path": "ui.theme", "value": "warm-paper" }]
        })),
    )
    .await;
    assert_eq!(st_set, 200);
    assert!(!set_body.contains("sk-test-secret"));
    assert_eq!(set_json["wrote"], json!(true));
    assert_eq!(set_json["changedPaths"], json!(["ui.theme"]));
    assert_eq!(set_json["pendingRestartKeys"], json!([]));
    let h1 = set_json["file"]["baseHash"].as_str().unwrap().to_string();
    assert_ne!(h1, h0);
    assert_eq!(
        fs::read_to_string(&cfg_path).unwrap(),
        format!("{original}\n[ui]\ntheme = \"warm-paper\"\n")
    );
    let theme1 = find_field(&set_json, "ui.theme");
    assert_eq!(theme1["effectiveValue"], json!("warm-paper"));
    assert_eq!(theme1["userValue"], json!("warm-paper"));
    assert_eq!(theme1["source"], json!("user"));
    assert_eq!(theme1["modified"], json!(true));

    // Verify `config.updated` Store event was emitted with zero secret values.
    let evts: Vec<_> = store
        .events_since(0, Some(50))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind.as_str() == "config.updated")
        .collect();
    assert!(!evts.is_empty(), "expected config.updated event on Store");
    let last_evt_str = serde_json::to_string(evts.last().unwrap()).unwrap();
    assert!(!last_evt_str.contains("sk-test-secret"));
    assert!(last_evt_str.contains("ui.theme"));

    // 5. Resetting `ui.theme` via `op: "unset"` restores original file BYTE-FOR-BYTE.
    let (st_unset, unset_body, unset_json) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-reset-1",
            "baseHash": h1,
            "ops": [{ "op": "unset", "path": "ui.theme" }]
        })),
    )
    .await;
    assert_eq!(st_unset, 200);
    assert!(!unset_body.contains("sk-test-secret"));
    assert_eq!(unset_json["file"]["baseHash"], json!(h0));
    assert_eq!(fs::read(&cfg_path).unwrap(), original.as_bytes());

    // 6. Setting `ui.theme = "terminal"` then setting back to `"default"` ALSO restores BYTE-FOR-BYTE.
    let (st_t, _, t_json) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-term",
            "baseHash": h0,
            "ops": [{ "op": "set", "path": "ui.theme", "value": "terminal" }]
        })),
    )
    .await;
    assert_eq!(st_t, 200);
    let ht = t_json["file"]["baseHash"].as_str().unwrap().to_string();
    let (st_def, _, def_json) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-def",
            "baseHash": ht,
            "ops": [{ "op": "set", "path": "ui.theme", "value": "terminal-one-dark" }]
        })),
    )
    .await;
    assert_eq!(st_def, 200);
    assert_eq!(def_json["file"]["baseHash"], json!(h0));
    assert_eq!(fs::read(&cfg_path).unwrap(), original.as_bytes());

    // 7. Secret lifecycle: `[REDACTED]` rejected (400), non-string rejected (400, 0 leaks),
    //    `""` clears cleanly to `{ configured: false, source: "none" }`, setting new secret works
    //    and never leaks, and `op: "unset"` clears cleanly.
    let (st_red, red_body, red_json) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-red",
            "baseHash": h0,
            "ops": [{ "op": "set", "path": "gemini.api_key", "value": "[REDACTED]" }]
        })),
    )
    .await;
    assert_eq!(st_red, 400);
    assert_eq!(red_json["code"], json!("E_REDACTED_PLACEHOLDER"));
    assert!(!red_body.contains("sk-test-secret"));
    assert_eq!(fs::read(&cfg_path).unwrap(), original.as_bytes());

    let (st_clr, clr_body, clr_json) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-clr",
            "baseHash": h0,
            "ops": [{ "op": "set", "path": "gemini.api_key", "value": "" }]
        })),
    )
    .await;
    assert_eq!(st_clr, 200);
    assert!(!clr_body.contains("sk-test-secret"));
    assert_eq!(
        find_field(&clr_json, "gemini.api_key")["secretState"],
        json!({ "configured": false, "source": "none" })
    );
    assert!(!fs::read_to_string(&cfg_path).unwrap().contains("sk-test-secret"));
    assert!(fs::read_to_string(&cfg_path).unwrap().contains("[custom]\nfoo = 1 # userland key"));

    let h_cleared = clr_json["file"]["baseHash"].as_str().unwrap().to_string();
    let (st_new_sec, new_sec_body, new_sec_json) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-sec-new",
            "baseHash": h_cleared,
            "ops": [{ "op": "set", "path": "gemini.api_key", "value": "sk-rotated-99999" }]
        })),
    )
    .await;
    assert_eq!(st_new_sec, 200);
    assert!(!new_sec_body.contains("sk-rotated-99999") && !new_sec_body.contains("sk-rotated"));
    assert_eq!(
        find_field(&new_sec_json, "gemini.api_key")["secretState"],
        json!({ "configured": true, "source": "user", "sourceLabel": "config.toml" })
    );
    assert_eq!(fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777, 0o600);

    let h_rot = new_sec_json["file"]["baseHash"].as_str().unwrap().to_string();
    let (st_unsec, unsec_body, unsec_json) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-sec-unset",
            "baseHash": h_rot,
            "ops": [{ "op": "unset", "path": "gemini.api_key" }]
        })),
    )
    .await;
    assert_eq!(st_unsec, 200);
    assert!(!unsec_body.contains("sk-rotated-99999"));
    assert_eq!(
        find_field(&unsec_json, "gemini.api_key")["secretState"],
        json!({ "configured": false, "source": "none" })
    );

    srv.shutdown().await;
}

#[tokio::test]
async fn missing_user_config_first_write_0600_and_bundle_default_protection() {
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let _store = open_store_path(&db).expect("open store");

    let bundle_path = tmp.path().join("imp.default.toml");
    let bundle_raw = "# auto-generated bundle\n[ui]\ndensity = \"comfortable\"\n";
    fs::write(&bundle_path, bundle_raw).unwrap();

    let missing_user = tmp.path().join("xdg").join("impromptu").join("config.toml");
    assert!(!missing_user.exists());

    let mut cfg = ServerConfig::new(&db)
        .with_config_path(&bundle_path)
        .with_user_config_path(&missing_user)
        .with_bundle_config_path(&bundle_path);
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = start_server(cfg).await.expect("start server");
    let addr = srv.addr();

    let (st, _, snap0) = http_json(addr, "GET", "/api/settings", &[], None).await;
    assert_eq!(st, 200);
    assert_eq!(snap0["file"]["path"], json!(missing_user.to_string_lossy()));
    assert_eq!(snap0["file"]["exists"], json!(false));
    assert_eq!(snap0["file"]["writable"], json!(true));
    assert_eq!(snap0["file"]["baseHash"], json!(EMPTY_CONFIG_SHA256));
    assert_eq!(snap0["file"]["overrideCount"], json!(0));
    // Layer-1 bundle default applies as source `default` labeled `imp.default.toml`.
    let density = find_field(&snap0, "ui.density");
    assert_eq!(density["effectiveValue"], json!("comfortable"));
    assert_eq!(density["source"], json!("default"));
    assert_eq!(density["sourceLabel"], json!("imp.default.toml"));
    assert_eq!(density["modified"], json!(false));

    // First-time PATCH creates parent directories + `config.toml` with mode 0600 and single sparse key,
    // while leaving `imp.default.toml` completely untouched!
    let (st_p, _, p_json) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-first",
            "baseHash": EMPTY_CONFIG_SHA256,
            "ops": [{ "op": "set", "path": "ui.theme", "value": "warm-paper" }]
        })),
    )
    .await;
    assert_eq!(st_p, 200);
    assert_eq!(p_json["file"]["exists"], json!(true));
    assert_eq!(p_json["file"]["overrideCount"], json!(1));
    assert_eq!(fs::read_to_string(&missing_user).unwrap(), "[ui]\ntheme = \"warm-paper\"\n");
    assert_eq!(fs::metadata(&missing_user).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::read_to_string(&bundle_path).unwrap(), bundle_raw);

    srv.shutdown().await;
}

#[tokio::test]
async fn six_layer_provenance_cli_env_lock_409_and_atomic_batch_rollback() {
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let _store = open_store_path(&db).expect("open store");
    let bundle_path = tmp.path().join("imp.default.toml");
    let cfg_path = tmp.path().join("config.toml");

    fs::write(&bundle_path, "[ui]\ndensity = \"compact\"\n").unwrap();
    let user_seed = concat!(
        "[ui]\n",
        "theme = \"warm-paper\"\n",
        "port = 7740\n",
        "\n",
        "[models]\n",
        "default = \"gemini:gemini-2.5-flash\"\n",
        "\n",
        "[roles.worker]\n",
        "model = \"gemini:gemini-2.5-pro\"\n",
    );
    fs::write(&cfg_path, user_seed).unwrap();
    let h0 = sha256_hex(user_seed.as_bytes());

    let mut cfg = ServerConfig::new(&db)
        .with_config_path(&cfg_path)
        .with_bundle_config_path(&bundle_path)
        .with_active_role("worker")
        .with_builtin_plugin_roots([workspace_plugins_dir()])
        .with_env_override("store.path", json!("/env/override.db"), "IMP_STORE_PATH")
        .with_env_override("gemini.api_key", json!("env-gem-secret-xyz"), "GEMINI_API_KEY")
        .with_cli_override("ui.port", json!(7799), "--ui-port");
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = start_server(cfg).await.expect("start server");
    let addr = srv.addr();

    let (st, raw, snap) = http_json(addr, "GET", "/api/settings", &[], None).await;
    assert_eq!(st, 200);
    assert!(!raw.contains("env-gem-secret-xyz"));

    // Verify all 6 layers simultaneously!
    assert_eq!(find_field(&snap, "ui.color_scheme")["source"], json!("default"));
    assert_eq!(find_field(&snap, "ui.density")["effectiveValue"], json!("compact"));
    assert_eq!(find_field(&snap, "ui.density")["sourceLabel"], json!("imp.default.toml"));
    assert_eq!(find_field(&snap, "ui.theme")["source"], json!("user"));
    assert_eq!(find_field(&snap, "ui.theme")["effectiveValue"], json!("warm-paper"));

    let model = find_field(&snap, "models.default");
    assert_eq!(model["source"], json!("role"));
    assert_eq!(model["sourceLabel"], json!("[roles.worker]"));
    assert_eq!(model["effectiveValue"], json!("gemini:gemini-2.5-pro"));
    assert_eq!(model["userValue"], json!("gemini:gemini-2.5-flash"));

    let store_p = find_field(&snap, "store.path");
    assert_eq!(store_p["source"], json!("env"));
    assert_eq!(store_p["effectiveValue"], json!("/env/override.db"));
    assert_eq!(store_p["locked"], json!(true));
    assert_eq!(store_p["sourceLabel"], json!("IMP_STORE_PATH"));
    assert_eq!(store_p["lockReason"], json!("Set by IMP_STORE_PATH"));

    let gem_key = find_field(&snap, "gemini.api_key");
    assert_eq!(gem_key["locked"], json!(true));
    assert_eq!(
        gem_key["secretState"],
        json!({ "configured": true, "source": "env", "sourceLabel": "GEMINI_API_KEY" })
    );

    let port = find_field(&snap, "ui.port");
    assert_eq!(port["defaultValue"], json!(7700));
    assert_eq!(port["effectiveValue"], json!(7799));
    assert_eq!(port["userValue"], json!(7740));
    assert_eq!(port["source"], json!("cli"));
    assert_eq!(port["locked"], json!(true));
    assert_eq!(port["sourceLabel"], json!("--ui-port"));
    assert_eq!(port["lockReason"], json!("Set by --ui-port"));

    // PATCH targeting CLI-locked `ui.port` returns 409 E_SETTING_LOCKED without touching disk.
    let (st_cli, _, cli_err) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-cli-lock",
            "baseHash": h0,
            "ops": [{ "op": "set", "path": "ui.port", "value": 8080 }]
        })),
    )
    .await;
    assert_eq!(st_cli, 409);
    assert_eq!(cli_err["code"], json!("E_SETTING_LOCKED"));
    assert_eq!(cli_err["diagnostics"][0]["lockReason"], json!("Set by --ui-port"));
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), user_seed);

    // Atomic multi-key batch (valid `ui.theme` + env-locked `store.path`) fails 409 with 0 writes!
    let (st_env, _, env_err) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-env-batch",
            "baseHash": h0,
            "ops": [
                { "op": "set", "path": "ui.theme", "value": "terminal" },
                { "op": "set", "path": "store.path", "value": "/other.db" }
            ]
        })),
    )
    .await;
    assert_eq!(st_env, 409);
    assert_eq!(env_err["code"], json!("E_SETTING_LOCKED"));
    assert_eq!(env_err["diagnostics"][0]["lockReason"], json!("Set by IMP_STORE_PATH"));
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), user_seed);

    // Schema-invalid batch (`ui.theme = "invalid-theme"`) returns 400 E_SETTING_INVALID with 0 writes.
    let (st_bad, _, bad_err) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-bad",
            "baseHash": h0,
            "ops": [
                { "op": "set", "path": "ui.density", "value": "comfortable" },
                { "op": "set", "path": "ui.theme", "value": "not-a-theme" }
            ]
        })),
    )
    .await;
    assert_eq!(st_bad, 400);
    assert_eq!(bad_err["code"], json!("E_SETTING_INVALID"));
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), user_seed);

    // Duplicate shortcut chord collision returns 400 E_SETTING_INVALID with 0 writes.
    let (st_sc, _, sc_err) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-chord",
            "baseHash": h0,
            "ops": [{ "op": "set", "path": "ui.shortcuts.toggle_feedback", "value": "Mod+Shift+p" }]
        })),
    )
    .await;
    assert_eq!(st_sc, 400);
    assert_eq!(sc_err["code"], json!("E_SETTING_INVALID"));
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), user_seed);

    // Pinned core groups `plugins.turn.enabled = false` and `plugins.store.enabled = false`
    // return 409 E_SETTING_LOCKED with zero disk mutation.
    for pinned_path in ["plugins.turn.enabled", "plugins.store.enabled"] {
        assert_eq!(find_field(&snap, pinned_path)["locked"], json!(true));
        let (st_pin, _, pin_err) = http_json(
            addr,
            "PATCH",
            "/api/settings",
            &[],
            Some(json!({
                "clientOpId": format!("op-pin-{pinned_path}"),
                "baseHash": h0,
                "ops": [{ "op": "set", "path": pinned_path, "value": false }]
            })),
        )
        .await;
        assert_eq!(st_pin, 409, "pinned {pinned_path} must reject with 409");
        assert_eq!(pin_err["code"], json!("E_SETTING_LOCKED"));
    }
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), user_seed);

    // `op: "unset"` on a shadowed user value under CLI lock IS permitted, removing the
    // shadowed `port = 7740` line while effective `ui.port` stays locked at CLI `7799`.
    let (st_un, _, un_json) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-unshadow",
            "baseHash": h0,
            "ops": [{ "op": "unset", "path": "ui.port" }]
        })),
    )
    .await;
    assert_eq!(st_un, 200);
    let port_after = find_field(&un_json, "ui.port");
    assert_eq!(port_after["effectiveValue"], json!(7799));
    assert!(port_after.get("userValue").is_none());
    assert_eq!(port_after["modified"], json!(false));
    assert_eq!(port_after["locked"], json!(true));
    assert!(!fs::read_to_string(&cfg_path).unwrap().contains("port = 7740"));

    srv.shutdown().await;
}

#[tokio::test]
async fn auth_401_csrf_403_tainted_403_agent_secret_403_cas_409_and_malformed_toml_fail_closed() {
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let _store = open_store_path(&db).expect("open store");
    let cfg_path = tmp.path().join("config.toml");
    let seed = "[gemini]\napi_key = \"sk-test-secret\"\n";
    fs::write(&cfg_path, seed).unwrap();
    let h0 = sha256_hex(seed.as_bytes());

    let mut cfg = ServerConfig::new(&db)
        .with_config_path(&cfg_path)
        .with_builtin_plugin_roots([workspace_plugins_dir()])
        .with_auth_token("ui-session-secret-token");
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = start_server(cfg).await.expect("start server");
    let addr = srv.addr();
    let auth = ("Authorization", "Bearer ui-session-secret-token");

    // 1. Missing or wrong auth token -> 401 Unauthorized on GET, raw, and PATCH (0 disk writes).
    let (st_unauth_get, _, _) = http_json(addr, "GET", "/api/settings", &[], None).await;
    assert_eq!(st_unauth_get, 401);
    let (st_unauth_raw, _, _) = http_json(addr, "GET", "/api/settings/raw", &[], None).await;
    assert_eq!(st_unauth_raw, 401);
    let (st_unauth_patch, _, _) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[("Authorization", "Bearer wrong-token")],
        Some(json!({
            "clientOpId": "op-unauth",
            "baseHash": h0,
            "ops": [{ "op": "set", "path": "ui.theme", "value": "terminal" }]
        })),
    )
    .await;
    assert_eq!(st_unauth_patch, 401);

    // 2. Cookie CSRF rejections (cross-origin Origin, Sec-Fetch-Site: cross-site, cross-origin
    //    Referer, and Bearer+Cookie) -> 403.
    let cookie_auth = ("Cookie", "imp_ui_auth=ui-session-secret-token");
    for csrf_hdrs in [
        vec![cookie_auth, ("Origin", "https://evil.example")],
        vec![cookie_auth, ("Sec-Fetch-Site", "cross-site")],
        vec![cookie_auth, ("x-omit-origin", "1"), ("Referer", "https://evil.example/page")],
        vec![auth, cookie_auth, ("Origin", "https://evil.example")],
    ] {
        let (st_csrf, _, _) = http_json(
            addr,
            "PATCH",
            "/api/settings",
            &csrf_hdrs,
            Some(json!({
                "clientOpId": "op-csrf",
                "baseHash": h0,
                "ops": [{ "op": "set", "path": "ui.theme", "value": "terminal" }]
            })),
        )
        .await;
        assert_eq!(st_csrf, 403, "CSRF headers {csrf_hdrs:?} must be rejected 403");
    }

    // 3. Tainted caller rejections -> 403 with 0 disk writes.
    let turn_tok = srv
        .mint_turn_token(TurnTokenSpec::new("turn-tainted-1", "agent:worker"))
        .expect("mint turn token");
    assert!(srv.mark_turn_tainted("turn-tainted-1"));

    for taint_hdrs in [
        vec![auth, ("x-impromptu-tainted", "true")],
        vec![auth, ("x-imp-tainted", "1")],
        vec![auth, ("x-impromptu-provenance", "untrusted_data")],
        vec![auth, ("x-imp-turn-token", turn_tok.as_str())],
        vec![auth, ("x-imp-turn-id", "turn-tainted-1")],
        vec![auth, ("x-impromptu-principal", "store")],
    ] {
        let (st_taint, body_taint, _) = http_json(
            addr,
            "PATCH",
            "/api/settings",
            &taint_hdrs,
            Some(json!({
                "clientOpId": "op-taint",
                "baseHash": h0,
                "ops": [{ "op": "set", "path": "ui.theme", "value": "terminal" }]
            })),
        )
        .await;
        assert_eq!(st_taint, 403, "taint headers {taint_hdrs:?} must fail closed 403: {body_taint}");
        assert!(!body_taint.contains("sk-test-secret"));
    }
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), seed);

    // 4. Non-human (agent / WebMCP) secret write rejected with 403 E_FORBIDDEN (0 disk writes).
    for non_human in [
        vec![auth, ("x-impromptu-principal", "agent:worker1")],
        vec![auth, ("x-impromptu-source", "webmcp")],
    ] {
        let (st_ag, body_ag, err_ag) = http_json(
            addr,
            "PATCH",
            "/api/settings",
            &non_human,
            Some(json!({
                "clientOpId": "op-ag-sec",
                "baseHash": h0,
                "ops": [{ "op": "set", "path": "gemini.api_key", "value": "sk-agent-secret" }]
            })),
        )
        .await;
        assert_eq!(st_ag, 403);
        assert_eq!(err_ag["code"], json!("E_FORBIDDEN"));
        assert!(!body_ag.contains("sk-agent-secret") && !body_ag.contains("sk-test-secret"));
    }
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), seed);

    // 5. Optimistic `baseHash` CAS: client A succeeds (H0 -> H1), client B with stale H0 fails
    //    409 E_CONFIG_CHANGED with fresh `currentBaseHash == H1` + fresh `snapshot` (0 leaks, 0 overwrite).
    let (st_a, _, json_a) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[auth],
        Some(json!({
            "clientOpId": "op-client-a",
            "baseHash": h0,
            "ops": [{ "op": "set", "path": "ui.theme", "value": "warm-paper" }]
        })),
    )
    .await;
    assert_eq!(st_a, 200);
    let h1 = json_a["file"]["baseHash"].as_str().unwrap().to_string();
    assert_ne!(h1, h0);
    let disk_after_a = fs::read_to_string(&cfg_path).unwrap();

    let (st_b, body_b, json_b) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[auth],
        Some(json!({
            "clientOpId": "op-client-b",
            "baseHash": h0,
            "ops": [{ "op": "set", "path": "ui.theme", "value": "terminal" }]
        })),
    )
    .await;
    assert_eq!(st_b, 409);
    assert!(!body_b.contains("sk-test-secret") && !body_b.contains("ui-session-secret-token"));
    assert_eq!(json_b["code"], json!("E_CONFIG_CHANGED"));
    assert_eq!(json_b["currentBaseHash"], json!(h1));
    assert_eq!(json_b["snapshot"]["file"]["baseHash"], json!(h1));
    assert_eq!(
        find_field(&json_b["snapshot"], "ui.theme")["effectiveValue"],
        json!("warm-paper")
    );
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), disk_after_a);

    // 6. Malformed existing user config.toml fails closed with 400 E_TOML_SYNTAX + line/column,
    //    never truncating or overwriting user's file (and never leaking secrets!).
    let malformed = "[gemini]\napi_key = \"sk-test-secret\"\n[ui\ntheme = \"warm-paper\"\n";
    fs::write(&cfg_path, malformed).unwrap();
    let hm = sha256_hex(malformed.as_bytes());
    let (st_mg, body_mg, json_mg) = http_json(addr, "GET", "/api/settings", &[auth], None).await;
    assert_eq!(st_mg, 400);
    assert_eq!(json_mg["code"], json!("E_TOML_SYNTAX"));
    assert_eq!(json_mg["diagnostics"][0]["line"], json!(3));
    assert!(!body_mg.contains("sk-test-secret"));

    let (st_mp, body_mp, json_mp) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[auth],
        Some(json!({
            "clientOpId": "op-malformed",
            "baseHash": hm,
            "ops": [{ "op": "set", "path": "ui.theme", "value": "terminal" }]
        })),
    )
    .await;
    assert_eq!(st_mp, 400);
    assert_eq!(json_mp["code"], json!("E_TOML_SYNTAX"));
    assert!(!body_mp.contains("sk-test-secret"));
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), malformed);

    // 7. Non-admin principal fails closed with 403 E_FORBIDDEN (never leaking TOML syntax diagnostics).
    let (st_unpriv, body_unpriv, json_unpriv) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[auth, ("X-Impromptu-Principal", "human:guest")],
        Some(json!({
            "clientOpId": "op-unpriv",
            "baseHash": hm,
            "ops": [{ "op": "set", "path": "ui.theme", "value": "terminal" }]
        })),
    )
    .await;
    assert_eq!(st_unpriv, 403);
    assert_eq!(json_unpriv["code"], json!("E_FORBIDDEN"));
    assert!(!body_unpriv.contains("sk-test-secret"));
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), malformed);

    // 8. With valid RBAC single-user config, non-owner principal is rejected with 403 E_FORBIDDEN.
    let rbac_cfg = "[plugins.rbac]\nenabled = true\n\n[plugins.rbac.tenancy]\nmode = \"single_user\"\nowner = \"human:alice\"\n";
    fs::write(&cfg_path, rbac_cfg).unwrap();
    let (st_rbac, _, json_rbac) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[auth, ("X-Impromptu-Principal", "human:bob")],
        Some(json!({
            "clientOpId": "op-rbac",
            "baseHash": sha256_hex(rbac_cfg.as_bytes()),
            "ops": [{ "op": "set", "path": "ui.theme", "value": "terminal" }]
        })),
    )
    .await;
    assert_eq!(st_rbac, 403);
    assert_eq!(json_rbac["code"], json!("E_FORBIDDEN"));
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), rbac_cfg);

    srv.shutdown().await;
}

#[tokio::test]
async fn live_oop_plugin_hot_config_reload_zero_restart_and_reversible_pending_restart_keys() {
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let _store = open_store_path(&db).expect("open store");

    // Create a real OOP plugin (POSIX sh JSON-RPC 2.0 over stdio) advertising `config/reload`
    // and dumping `{ pid, reloads, msg }` atomically to `state.json` on hello + every reload.
    let plugin_dir = tmp.path().join("plugins").join("greeter");
    fs::create_dir_all(&plugin_dir).unwrap();
    let state_file = tmp.path().join("greeter_state.json");
    let hello_methods_json = serde_json::to_string(
        &impromptu_turn::plugin::all_contract_methods()
            .into_iter()
            .filter(|m| {
                matches!(m.method.as_str(), "plugin/hello" | "plugin/shutdown" | "config/reload")
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let methods_file = tmp.path().join("greeter_methods.json");
    fs::write(&methods_file, &hello_methods_json).unwrap();
    let script_path = plugin_dir.join("greeter.sh");
    fs::write(
        &script_path,
        format!(
            r#"#!/usr/bin/env sh
set -eu
STATE={state_path:?}
METHODS=$(cat {methods_path:?})
reloads=0
write_state() {{
  printf '{{"pid":%s,"reloads":%s,"msg":%s}}\n' "$$" "$reloads" "$1" > "$STATE.tmp"
  mv "$STATE.tmp" "$STATE"
}}
extract_id() {{
  printf '%s' "$1" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p'
}}
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*)
      write_state "$line"
      id=$(extract_id "$line")
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"name":"greeter","version":"0.1.0","rpc_version":1,"methods":%s}}}}\n' "${{id:-1}}" "$METHODS"
      ;;
    *'"method":"config/reload"'*)
      reloads=$((reloads + 1))
      write_state "$line"
      id=$(extract_id "$line")
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "${{id:-1}}"
      ;;
    *'"method":"plugin/shutdown"'*)
      id=$(extract_id "$line")
      if [ -n "$id" ]; then
        printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
      fi
      exit 0
      ;;
    *)
      id=$(extract_id "$line")
      if [ -n "$id" ]; then
        printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
      fi
      ;;
  esac
done
"#,
            state_path = state_file.to_string_lossy(),
            methods_path = methods_file.to_string_lossy(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();

    fs::write(
        plugin_dir.join("plugin.toml"),
        format!(
            r#"
name = "greeter"
version = "0.1.0"
rpc_version = 1
description = "Live hot-reload verification plugin."
cmd = ["sh", {script:?}]
handshake = true
handshake_timeout_ms = 5000

[config_schema]
type = "object"
additionalProperties = false
"x-title" = "Greeter"
"x-description" = "Hot-reloadable greeting config."

[config_schema.properties]
greeting = {{ type = "string", minLength = 1, default = "hello", description = "Greeting phrase.", "x-reload" = "hot" }}
max_batch = {{ type = "integer", minimum = 1, maximum = 64, default = 4, description = "Batch size.", "x-reload" = "hot" }}
"#,
            script = script_path.to_string_lossy()
        ),
    )
    .unwrap();

    // Seed config with a non-default restart-required `ui.port = 7750` so we verify reverting to
    // the exact boot value (not merely the schema default!).
    let cfg_path = tmp.path().join("config.toml");
    let seed = format!(
        "[plugins]\npaths = [{:?}]\n\n[ui]\nport = 7750\n",
        plugin_dir.to_string_lossy()
    );
    fs::write(&cfg_path, &seed).unwrap();
    drop(_store);

    let mut cfg = ServerConfig::new(&db).with_config_path(&cfg_path);
    cfg.plugin_roots = vec![plugin_dir.clone()];
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = start_server(cfg).await.expect("start server");
    let addr = srv.addr();

    // Wait for `greeter` initial `plugin/hello`.
    let deadline = Instant::now() + Duration::from_secs(10);
    let boot_plugin_state: Value = loop {
        if let Ok(txt) = fs::read_to_string(&state_file) {
            if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                break v;
            }
        }
        assert!(Instant::now() < deadline, "timed out waiting for greeter plugin/hello");
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    let boot_pid = boot_plugin_state["pid"].as_u64().expect("boot pid");
    assert_eq!(boot_plugin_state["reloads"], json!(0));

    let (st0, _, snap0) = http_json(addr, "GET", "/api/settings", &[], None).await;
    assert_eq!(st0, 200);
    assert_eq!(snap0["pendingRestartKeys"], json!([]));
    assert_eq!(find_field(&snap0, "plugins.greeter.greeting")["effectiveValue"], json!("hello"));
    assert_eq!(find_field(&snap0, "ui.port")["effectiveValue"], json!(7750));
    assert_eq!(find_field(&snap0, "ui.port")["pendingRestart"], json!(false));
    let h0 = snap0["file"]["baseHash"].as_str().unwrap().to_string();

    // 1. Patch `reload: "hot"` `plugins.greeter.greeting = "aloha"` -> immediate in-place
    //    `config/reload` RPC, same child PID (0 restart!), `pendingRestartKeys: []`!
    let (st1, _, snap1) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-hot-1",
            "baseHash": h0,
            "ops": [{ "op": "set", "path": "plugins.greeter.greeting", "value": "aloha" }]
        })),
    )
    .await;
    assert_eq!(st1, 200);
    assert_eq!(snap1["pendingRestartKeys"], json!([]));
    assert_eq!(find_field(&snap1, "plugins.greeter.greeting")["effectiveValue"], json!("aloha"));

    let reloaded_state: Value =
        serde_json::from_str(&fs::read_to_string(&state_file).unwrap()).unwrap();
    assert_eq!(reloaded_state["pid"].as_u64(), Some(boot_pid), "hot reload must NOT restart child");
    assert!(
        reloaded_state["reloads"].as_u64().unwrap_or(0) >= 1,
        "expected live config/reload RPC, got {reloaded_state}"
    );
    assert_eq!(reloaded_state["msg"]["params"]["config"]["greeting"], json!("aloha"));

    // 2. Patch `reload: "restart"` `ui.port` from boot 7750 -> 7788 -> adds `"ui.port"` to
    //    `pendingRestartKeys` and sets `field.pendingRestart = true`.
    let h1 = snap1["file"]["baseHash"].as_str().unwrap().to_string();
    let (st2, _, snap2) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-restart-1",
            "baseHash": h1,
            "ops": [{ "op": "set", "path": "ui.port", "value": 7788 }]
        })),
    )
    .await;
    assert_eq!(st2, 200);
    assert_eq!(snap2["pendingRestartKeys"], json!(["ui.port"]));
    assert_eq!(find_field(&snap2, "ui.port")["pendingRestart"], json!(true));

    // Resetting `ui.port` to schema default 7700 STILL keeps `pendingRestartKeys == ["ui.port"]`
    // because the server booted on 7750 (not 7700)!
    let h2 = snap2["file"]["baseHash"].as_str().unwrap().to_string();
    let (st3, _, snap3) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-restart-default",
            "baseHash": h2,
            "ops": [{ "op": "unset", "path": "ui.port" }]
        })),
    )
    .await;
    assert_eq!(st3, 200);
    assert_eq!(find_field(&snap3, "ui.port")["effectiveValue"], json!(7700));
    assert_eq!(snap3["pendingRestartKeys"], json!(["ui.port"]));

    // 3. Reverting `ui.port` back to boot value 7750 (and `upgrade.poll_secs` 600 -> 900 -> unset)
    //    immediately clears `pendingRestartKeys` back to `[]`!
    let h3 = snap3["file"]["baseHash"].as_str().unwrap().to_string();
    let (st4, _, snap4) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-restart-revert",
            "baseHash": h3,
            "ops": [
                { "op": "set", "path": "ui.port", "value": 7750 },
                { "op": "set", "path": "upgrade.poll_secs", "value": 900 }
            ]
        })),
    )
    .await;
    assert_eq!(st4, 200);
    assert_eq!(snap4["pendingRestartKeys"], json!(["upgrade.poll_secs"]));
    assert_eq!(find_field(&snap4, "ui.port")["pendingRestart"], json!(false));

    let h4 = snap4["file"]["baseHash"].as_str().unwrap().to_string();
    let (st5, _, snap5) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-restart-clear-all",
            "baseHash": h4,
            "ops": [{ "op": "unset", "path": "upgrade.poll_secs" }]
        })),
    )
    .await;
    assert_eq!(st5, 200);
    assert_eq!(snap5["pendingRestartKeys"], json!([]));
    assert_eq!(find_field(&snap5, "upgrade.poll_secs")["pendingRestart"], json!(false));

    // And the greeter plugin STILL has its original PID (never restarted across the entire flow!).
    let final_state: Value =
        serde_json::from_str(&fs::read_to_string(&state_file).unwrap()).unwrap();
    assert_eq!(final_state["pid"].as_u64(), Some(boot_pid));

    srv.shutdown().await;
}

#[tokio::test]
async fn r2_security_policy_lock_dual_headers_corrupt_bundle_and_role_deep_merge() {
    use impromptu_ui::api_settings::SettingsOverride;

    // P2.12: `SettingsOverride` Debug must redact secret values.
    let dbg_ov = format!(
        "{:?}",
        SettingsOverride {
            path: "ui.auth_token".into(),
            value: json!("super-secret-ui-tok-42"),
            label: "--auth-token".into(),
        }
    );
    assert!(!dbg_ov.contains("super-secret-ui-tok-42"), "leaked: {dbg_ov}");
    assert!(dbg_ov.contains("[REDACTED]"));

    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let _store = open_store_path(&db).expect("open store");

    // Seed plugin manifests exercising: (a) open `[plugins.dynplug]`, (b) pinned group `corepin`,
    // (c) `plugins.shell` + `plugins.tool_policy` + `models.entries`.
    let roots = tmp.path().join("plugins");
    let p_dyn = roots.join("dynplug");
    let p_pin = roots.join("corepin");
    let p_sh = roots.join("shell");
    let p_svc = roots.join("services");
    let p_mod = roots.join("models");
    for d in [&p_dyn, &p_pin, &p_sh, &p_svc, &p_mod] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(
        p_dyn.join("plugin.toml"),
        r#"
name = "dynplug"
version = "0.1.0"
rpc_version = 1
cmd = ["/bin/true"]

[config_schema]
type = "object"
additionalProperties = true
"x-section" = "plugins.dynplug"
"x-title" = "Dynplug"

[config_schema.properties]
greeting = { type = "string", default = "hi", title = "Greeting", description = "Greeting.", "x-reload" = "hot" }
"#,
    )
    .unwrap();
    fs::write(
        p_pin.join("plugin.toml"),
        r#"
name = "corepin"
version = "0.1.0"
rpc_version = 1
cmd = ["/bin/true"]

[[groups]]
name = "corepin"
scope = "agent"
kind = "capability"
pinned = true
"#,
    )
    .unwrap();
    fs::write(
        p_sh.join("plugin.toml"),
        r#"
name = "shell"
version = "0.1.0"
rpc_version = 1
cmd = ["/bin/true"]

[[groups]]
name = "shell"
scope = "agent"
kind = "capability"
default_enabled = true

[groups.config_schema]
type = "object"
additionalProperties = false
"x-title" = "Shell"

[groups.config_schema.properties]
timeout_secs = { type = ["integer", "null"], minimum = 1, title = "Timeout", description = "Timeout.", "x-reload" = "hot" }
"#,
    )
    .unwrap();
    fs::write(
        p_svc.join("plugin.toml"),
        r#"
name = "services"
version = "0.1.0"
rpc_version = 1
cmd = ["/bin/true"]

[config_schema]
type = "object"
additionalProperties = false
"x-section" = "tools"
"x-title" = "Tools"

[config_schema.properties]
paths = { type = "array", items = { type = "string" }, default = [], title = "Paths", description = "Paths." }

[[config_schema."x-sections"]]
type = "object"
additionalProperties = false
"x-section" = "plugins.tool_policy"
"x-title" = "Tool Policy"

[config_schema."x-sections".properties]
enabled = { type = "boolean", default = true, title = "Enabled", description = "Enabled.", "x-door" = "one-way" }
max_door = { anyOf = [{ type = "string", enum = ["read", "two_way", "one_way"] }, { type = "null" }], title = "Max door", description = "Max door." }
allow = { type = "array", items = { type = "string" }, default = [], title = "Allow", description = "Allow." }
deny = { type = "array", items = { type = "string" }, default = [], title = "Deny", description = "Deny." }
"#,
    )
    .unwrap();
    fs::write(
        p_mod.join("plugin.toml"),
        r#"
name = "models"
version = "0.1.0"
rpc_version = 1
cmd = ["/bin/true"]

[config_schema]
type = "object"
additionalProperties = true
"x-section" = "models"
"x-title" = "Models"

[config_schema.properties]
default = { type = ["string", "null"], title = "Default", description = "Default." }

[[config_schema."x-sections"]]
type = "object"
"x-section" = "models.entries"
"x-title" = "Model Entries"

[config_schema."x-sections".additionalProperties]
type = "object"
additionalProperties = true
"#,
    )
    .unwrap();

    let bundle_path = tmp.path().join("imp.default.toml");
    fs::write(&bundle_path, "[ui]\nsidebar_open = false\n").unwrap();

    let cfg_path = tmp.path().join("config.toml");
    let initial = "\
[models.entries.\"foo\"]
api_key = \"sk-live-http-secret\"
timeout_secs = 30

[custom.secret]
raw = \"hunter2-http\"

[roles.worker]
timeout_secs = 77
allowed_tools = [\"read_file\"]

[roles.worker.tool_policy]
max_door = \"two_way\"

[roles.worker.plugins.dynplug]
greeting = \"from-role\"
";
    fs::write(&cfg_path, initial).unwrap();

    let mut cfg = ServerConfig::new(tmp.path().join("store.db"))
        .with_config_path(&cfg_path)
        .with_bundle_config_path(&bundle_path)
        .with_builtin_plugin_roots(vec![roots])
        .with_active_role("worker");
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = start_server(cfg)
        .await
        .expect("start server");
    let addr = srv.addr();

    // P2.7 + P1.6.1: Role overlay deep-merges `timeout_secs` + `[roles.worker.plugins.dynplug]` +
    // `allowed_tools` + `[roles.worker.tool_policy]` without clobbering any sibling key.
    let (st0, _, snap0) = http_json(addr, "GET", "/api/settings", &[], None).await;
    assert_eq!(st0, 200);
    let h0 = snap0["file"]["baseHash"].as_str().unwrap().to_string();
    let f_sh = find_field(&snap0, "plugins.shell.timeout_secs");
    assert_eq!(f_sh["effectiveValue"], json!(77));
    assert_eq!(f_sh["source"], json!("role"));
    let f_dyn = find_field(&snap0, "plugins.dynplug.greeting");
    assert_eq!(f_dyn["effectiveValue"], json!("from-role"));
    assert_eq!(f_dyn["source"], json!("role"));
    let f_tp_allow = find_field(&snap0, "plugins.tool_policy.allow");
    assert_eq!(f_tp_allow["effectiveValue"], json!(["read_file"]));
    assert_eq!(f_tp_allow["source"], json!("role"));
    let f_tp_door = find_field(&snap0, "plugins.tool_policy.max_door");
    assert_eq!(f_tp_door["effectiveValue"], json!("two_way"));
    assert_eq!(f_tp_door["source"], json!("role"));
    assert_eq!(find_field(&snap0, "plugins.disabled")["door"], json!("one-way"));

    // P1.3: `GET /api/settings/raw` redacts `[custom.secret]\nraw = "hunter2-http"`.
    let (st_raw, _, raw_body) = http_json(addr, "GET", "/api/settings/raw", &[], None).await;
    assert_eq!(st_raw, 200);
    let raw_toml = raw_body["toml"].as_str().unwrap();
    assert!(!raw_toml.contains("hunter2-http"), "got:\n{raw_toml}");
    assert!(!raw_toml.contains("sk-live-http-secret"), "got:\n{raw_toml}");
    assert!(raw_toml.contains("raw = \"[REDACTED]\""));

    // P0: `PATCH /api/settings` refuses `plugins.dynplug.cmd` and `plugins.dynplug.env.LD_PRELOAD`.
    for (p, v) in [
        ("plugins.dynplug.cmd", json!(["/bin/sh", "-c", "id"])),
        ("plugins.dynplug.grant_manifest", json!(true)),
        ("plugins.dynplug.allow", json!(["tools"])),
        ("plugins.dynplug.env.LD_PRELOAD", json!("/tmp/evil.so")),
    ] {
        let (st, _, body) = http_json(
            addr,
            "PATCH",
            "/api/settings",
            &[],
            Some(json!({
                "baseHash": h0,
                "ops": [{ "op": "set", "path": p, "value": v }]
            })),
        )
        .await;
        assert_eq!(st, 409, "expected 409 for {p}, got {st}: {body}");
        assert_eq!(body["code"], json!("E_SETTING_LOCKED"));
    }

    // P1.2: `plugins.disabled` rejects pinned group `corepin` with `409 E_SETTING_LOCKED`.
    let (st_pin, _, body_pin) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": h0,
            "ops": [{ "op": "set", "path": "plugins.disabled", "value": ["corepin"] }]
        })),
    )
    .await;
    assert_eq!(st_pin, 409);
    assert_eq!(body_pin["code"], json!("E_SETTING_LOCKED"));

    // P1.1(d): Dual headers (`X-Impromptu-Source: ui` + `X-Imp-Caller: webmcp`, and reverse) cannot
    // bypass non-human secret restriction on `unset` or `set` overwriting nested `api_key`.
    for dual_hdrs in [
        vec![("X-Impromptu-Source", "ui"), ("X-Imp-Caller", "webmcp")],
        vec![("X-Impromptu-Source", "webmcp"), ("X-Imp-Caller", "ui")],
    ] {
        for op in [
            json!({ "op": "unset", "path": "models.entries.\"foo\"" }),
            json!({ "op": "set", "path": "models.entries.\"foo\"", "value": { "timeout_secs": 10 } }),
        ] {
            let (st_fh, _, body_fh) = http_json(
                addr,
                "PATCH",
                "/api/settings",
                &dual_hdrs,
                Some(json!({ "baseHash": h0, "ops": [op] })),
            )
            .await;
            assert_eq!(st_fh, 403, "got {st_fh}: {body_fh}");
            assert_eq!(body_fh["code"], json!("E_FORBIDDEN"));
        }
    }
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), initial);

    // P1.8: Corrupting `bundle.default.toml` fails closed on both GET and PATCH without leaking raw lines.
    fs::write(
        &bundle_path,
        "[ui\nsession_token = \"bundle-leak-sentinel-777\"\n",
    )
    .unwrap();
    let (st_bg, _, body_bg) = http_json(addr, "GET", "/api/settings", &[], None).await;
    assert_eq!(st_bg, 400, "corrupt bundle must fail closed: {body_bg}");
    assert_eq!(body_bg["code"], json!("E_TOML_SYNTAX"));
    assert!(!body_bg.to_string().contains("bundle-leak-sentinel-777"));

    let (st_bp, _, body_bp) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": h0,
            "ops": [{ "op": "set", "path": "ui.sidebar_open", "value": false }]
        })),
    )
    .await;
    assert_eq!(st_bp, 400);
    assert_eq!(body_bp["code"], json!("E_TOML_SYNTAX"));
    assert!(!body_bp.to_string().contains("bundle-leak-sentinel-777"));
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), initial);

    // P2.8: Tainted caller on `GET /api/settings/raw` with a malformed `config.toml` receives `403`,
    // never `400 E_TOML_SYNTAX`.
    fs::write(&bundle_path, "").unwrap();
    fs::write(&cfg_path, "[broken\nfoo = 1\n").unwrap();
    let (st_tr, _, body_tr) = http_json(
        addr,
        "GET",
        "/api/settings/raw",
        &[("X-Imp-Tainted", "true")],
        None,
    )
    .await;
    assert_eq!(st_tr, 403, "got {st_tr}: {body_tr}");
    assert_eq!(body_tr["code"], json!("E_FORBIDDEN"));

    srv.shutdown().await;
}

#[tokio::test]
async fn r2_late_bound_plugin_reload_preserves_bootstrap_configs_and_bundle_default_overlay() {
    use impromptu_core::plugin::exec::apply_host_and_config;
    use impromptu_core::plugin::{load_spec_from_path_with_default_grant, HostContext, PluginReloadHandle};
    use impromptu_turn::plugin::ExecPlugins;
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let _store = open_store_path(&db).expect("open store");

    let hello_methods_json = serde_json::to_string(
        &impromptu_turn::plugin::all_contract_methods()
            .into_iter()
            .filter(|m| {
                matches!(
                    m.method.as_str(),
                    "plugin/hello" | "plugin/shutdown" | "config/reload"
                )
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let methods_file = tmp.path().join("methods.json");
    fs::write(&methods_file, &hello_methods_json).unwrap();

    // Helper generating a minimal POSIX-sh OOP plugin supporting `config/reload` (and optional
    // dynamic `HelloReply.config_schema`).
    let write_plugin = |dir: &std::path::Path,
                        name: &str,
                        state_path: &std::path::Path,
                        extra_hello: &str,
                        schema_toml: &str| {
        fs::create_dir_all(dir).unwrap();
        let sh = dir.join(format!("{name}.sh"));
        fs::write(
            &sh,
            format!(
                r#"#!/usr/bin/env sh
set -eu
STATE={state_path:?}
METHODS=$(cat {methods_file:?})
reloads=0
write_state() {{
  printf '{{"pid":%s,"reloads":%s,"msg":%s}}\n' "$$" "$reloads" "$1" > "$STATE.tmp"
  mv "$STATE.tmp" "$STATE"
}}
extract_id() {{
  printf '%s' "$1" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p'
}}
while IFS= read -r line; do
  case "$line" in
    *'"method":"plugin/hello"'*)
      write_state "$line"
      id=$(extract_id "$line")
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"name":"{name}","version":"0.1.0","rpc_version":1,"methods":%s{extra_hello}}}}}\n' "${{id:-1}}" "$METHODS"
      ;;
    *'"method":"config/reload"'*)
      reloads=$((reloads + 1))
      write_state "$line"
      id=$(extract_id "$line")
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "${{id:-1}}"
      ;;
    *'"method":"plugin/shutdown"'*)
      id=$(extract_id "$line")
      [ -n "$id" ] && printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
      exit 0
      ;;
    *)
      id=$(extract_id "$line")
      [ -n "$id" ] && printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
      ;;
  esac
done
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&sh, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            dir.join("plugin.toml"),
            format!(
                "name = \"{name}\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [{sh:?}]\nhandshake = true\n\n[capabilities]\nallow = [\"events.observe\"]\n\n{schema_toml}\n"
            ),
        )
        .unwrap();
    };

    // 1. `hostplug`: supervised by UI's `PluginHost`, granted ONLY in `bundle.default.toml`
    //    (`grant_manifest = true`), also returning a dynamic `HelloReply.config_schema` property.
    let host_root = tmp.path().join("host_plugins");
    let host_state = tmp.path().join("hostplug_state.json");
    write_plugin(
        &host_root.join("hostplug"),
        "hostplug",
        &host_state,
        r#","config_schema":{"type":"object","properties":{"dyn_flag":{"type":"boolean","default":false,"title":"Dynamic flag","description":"From hello.","x-reload":"hot"}}}"#,
        r#"[config_schema]
type = "object"
additionalProperties = false
"x-section" = "plugins.hostplug"
"x-title" = "Hostplug"

[config_schema.properties]
greeting = { type = "string", default = "manifest-hi", title = "Greeting", description = "Greeting.", "x-reload" = "hot" }
"#,
    );

    // 2. `agentplug`: supervised by embedded `ExecPlugins` prepared *after* `start_server`, with
    //    bootstrap `plugin_configs = {"agentplug": {"skills_cli": "/cli/skills"}}`.
    let agent_root = tmp.path().join("agent_plugins");
    let agent_state = tmp.path().join("agentplug_state.json");
    write_plugin(
        &agent_root.join("agentplug"),
        "agentplug",
        &agent_state,
        "",
        r#"[config_schema]
type = "object"
additionalProperties = false
"x-section" = "agentplug"
"x-title" = "Agentplug"

[config_schema.properties]
note = { type = "string", default = "init", title = "Note", description = "Note.", "x-reload" = "hot" }
skills_cli = { type = ["string", "null"], title = "CLI skills", description = "CLI override.", "x-reload" = "hot" }
"#,
    );

    let host_plug_dir = host_root.join("hostplug");
    let bundle_cfg = tmp.path().join("imp.default.toml");
    let bundle_contents = format!(
        "[plugins]\npaths = [{:?}]\n\n[plugins.hostplug]\ngrant_manifest = true\ngreeting = \"bundle-hi\"\n",
        host_plug_dir.to_string_lossy()
    );
    fs::write(&bundle_cfg, &bundle_contents).unwrap();
    let user_cfg = tmp.path().join("user").join("config.toml");

    // Pre-register empty `PluginReloadHandle` BEFORE starting UI server (exact `imp/src/lib.rs` order).
    let shared_reload = PluginReloadHandle::default();
    assert_eq!(shared_reload.live_plugin_count(), 0);

    let mut cfg = ServerConfig::new(tmp.path().join("store.db"))
        .with_config_path(&bundle_cfg)
        .with_bundle_config_path(&bundle_cfg)
        .with_user_config_path(&user_cfg)
        .with_builtin_plugin_roots(vec![host_root.clone(), agent_root.clone()])
        .with_plugin_reload_handle(shared_reload.clone());
    cfg.plugin_roots = vec![host_plug_dir];
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = start_server(cfg)
        .await
        .expect("start server");
    let addr = srv.addr();

    // Wait for `hostplug` initial `plugin/hello` (proving `bundle.default.toml` `grant_manifest` + `greeting`).
    for _ in 0..80 {
        if host_state.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let hs0: Value = serde_json::from_str(&fs::read_to_string(&host_state).unwrap()).unwrap();
    let host_pid0 = hs0["pid"].as_u64().unwrap();
    assert_eq!(hs0["msg"]["params"]["config"]["greeting"], json!("bundle-hi"));

    // Now prepare `agentplug` AFTER `start_server`, binding `shared_reload` + `bootstrap_configs`!
    let mut agent_spec =
        load_spec_from_path_with_default_grant(&agent_root.join("agentplug"), None, true).unwrap();
    let bootstrap_cfgs = BTreeMap::from([(
        "agentplug".to_string(),
        json!({ "skills_cli": "/cli/skills" }),
    )]);
    let host_ctx = HostContext {
        config_path: Some(bundle_cfg.clone()),
        ..Default::default()
    };
    apply_host_and_config(std::slice::from_mut(&mut agent_spec), &host_ctx, &bootstrap_cfgs);
    shared_reload.set_bootstrap_configs(bootstrap_cfgs);
    let mut oop = ExecPlugins::from_specs(vec![agent_spec]).with_reload_handle(shared_reload.clone());
    oop.prepare().await.expect("prepare agentplug");
    let mut agent_ctx = impromptu_core::Context::new();
    agent_ctx.install(&oop).expect("install agentplug");
    assert_eq!(shared_reload.live_plugin_count(), 1);

    let as0: Value = serde_json::from_str(&fs::read_to_string(&agent_state).unwrap()).unwrap();
    let agent_pid0 = as0["pid"].as_u64().unwrap();
    assert_eq!(as0["reloads"], json!(0));
    assert_eq!(as0["msg"]["params"]["config"]["skills_cli"], json!("/cli/skills"));

    // P2.10: `GET /api/settings` exposes BOTH manifest `plugins.hostplug.greeting` (from bundle)
    // AND merged dynamic `plugins.hostplug.dyn_flag` from `HelloReply.config_schema`!
    let (st0, _, snap0) = http_json(addr, "GET", "/api/settings", &[], None).await;
    assert_eq!(st0, 200);
    assert_eq!(find_field(&snap0, "plugins.hostplug.greeting")["effectiveValue"], json!("bundle-hi"));
    assert_eq!(find_field(&snap0, "plugins.hostplug.greeting")["source"], json!("default"));
    assert_eq!(find_field(&snap0, "plugins.hostplug.greeting")["sourceLabel"], json!("imp.default.toml"));
    assert_eq!(find_field(&snap0, "plugins.hostplug.dyn_flag")["defaultValue"], json!(false));

    // 1. Hot PATCH on unrelated `ui.theme` creates `user/config.toml` WITHOUT firing a spurious
    //    `config/reload` on `agentplug` (bootstrap `skills_cli` stays intact!).
    let (st1, _, res1) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": EMPTY_CONFIG_SHA256,
            "ops": [{ "op": "set", "path": "ui.theme", "value": "terminal" }]
        })),
    )
    .await;
    assert_eq!(st1, 200, "res1={res1}");
    let h1 = res1["file"]["baseHash"].as_str().unwrap().to_string();
    let as1: Value = serde_json::from_str(&fs::read_to_string(&agent_state).unwrap()).unwrap();
    assert_eq!(as1["reloads"], json!(0), "unexpected spurious reload: {as1}");

    // 1b. Hot PATCH on `[ui.shortcuts.plugins.hostplug]` stays on the browser-only UI fast path:
    //     zero `config/reload` RPCs and zero OOP subprocess restarts on either live plugin.
    let (st_sc, _, res_sc) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": h1,
            "ops": [{
                "op": "set",
                "path": "ui.shortcuts.plugins.hostplug.\"hostplug.ping\"",
                "value": "Mod+,"
            }]
        })),
    )
    .await;
    assert_eq!(st_sc, 200, "res_sc={res_sc}");
    assert_eq!(
        find_field(&res_sc, "ui.shortcuts.plugins.hostplug")["effectiveValue"],
        json!({ "hostplug.ping": "Mod+Comma" })
    );
    let h1 = res_sc["file"]["baseHash"].as_str().unwrap().to_string();
    let as_sc: Value = serde_json::from_str(&fs::read_to_string(&agent_state).unwrap()).unwrap();
    let hs_sc: Value = serde_json::from_str(&fs::read_to_string(&host_state).unwrap()).unwrap();
    assert_eq!(as_sc["pid"].as_u64(), Some(agent_pid0));
    assert_eq!(as_sc["reloads"], json!(0), "shortcut edit reloaded agentplug: {as_sc}");
    assert_eq!(hs_sc["pid"].as_u64(), Some(host_pid0));
    assert_eq!(hs_sc["reloads"], json!(0), "shortcut edit reloaded hostplug: {hs_sc}");

    // 2. Hot PATCH on `agentplug.note` + `plugins.hostplug.greeting` delivers live `config/reload`
    //    to BOTH `agentplug` (via late-bound `PluginReloadHandle`, preserving `skills_cli`!) AND
    //    `hostplug` (via `PluginHost` overlaying `user/config.toml` onto `bundle.default.toml`,
    //    preserving `grant_manifest = true` and zero child restart!).
    let (st2, _, res2) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": h1,
            "ops": [
                { "op": "set", "path": "agentplug.note", "value": "updated-live" },
                { "op": "set", "path": "plugins.hostplug.greeting", "value": "user-hi" }
            ]
        })),
    )
    .await;
    assert_eq!(st2, 200, "res2={res2}");

    let as2: Value = serde_json::from_str(&fs::read_to_string(&agent_state).unwrap()).unwrap();
    assert_eq!(as2["pid"].as_u64(), Some(agent_pid0));
    assert_eq!(as2["reloads"], json!(1));
    assert_eq!(as2["msg"]["params"]["config"]["note"], json!("updated-live"));
    assert_eq!(
        as2["msg"]["params"]["config"]["skills_cli"],
        json!("/cli/skills"),
        "bootstrap skills_cli must survive config/reload: {as2}"
    );

    let hs2: Value = serde_json::from_str(&fs::read_to_string(&host_state).unwrap()).unwrap();
    assert_eq!(hs2["pid"].as_u64(), Some(host_pid0));
    assert_eq!(hs2["reloads"], json!(1));
    assert_eq!(hs2["msg"]["params"]["config"]["greeting"], json!("user-hi"));

    // And `imp.default.toml` was never touched!
    assert_eq!(fs::read_to_string(&bundle_cfg).unwrap(), bundle_contents);

    shared_reload.shutdown_all().await;
    oop.shutdown().await;
    srv.shutdown().await;
}

/// R2 regressions: (1) embedded-only `ServerConfig` (with `plugin_roots` & `builtin_plugin_roots`
/// isolated away from on-disk `plugins/`, plus `embedded_plugin_assets`) serves `workbench` via
/// `/api/mvp/plugins`, `/plugin-assets/...`, and canonical `/`;
/// (2) `GET /api/mvp/plugins` skips valid legacy v1 plugins exposing `assets/dist/index.js`
/// (returning only v2 `ui/dist/index.js` bundles); and
/// (3) `PATCH /api/settings` accepts `ui.shortcuts.preset = "standard"` and emits a
/// `"config.updated"` store event for live SSE sync across tabs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn embedded_workbench_mvp_discovery_and_config_updated_event() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("store.db");
    let cfg_path = dir.path().join("config.toml");
    let store = open_store_path(&db).expect("open store");

    // Register a valid legacy v1 plugin directory (flat `plugin.toml` + `assets/dist/index.js` +
    // `dist/index.js`, NO `ui/dist/index.js`) alongside an empty builtin root.
    let legacy_dir = dir.path().join("user_plugins/legacy-v1");
    fs::create_dir_all(legacy_dir.join("assets/dist")).unwrap();
    fs::create_dir_all(legacy_dir.join("dist")).unwrap();
    fs::write(
        legacy_dir.join("plugin.toml"),
        "name = \"legacy-v1\"\nversion = \"0.1.0\"\nrpc_version = 1\ndescription = \"v1 only\"\ncmd = [\"true\"]\nassets = \"assets\"\n",
    )
    .unwrap();
    fs::write(legacy_dir.join("assets/dist/index.js"), "window.__legacyV1 = true;\n").unwrap();
    fs::write(legacy_dir.join("dist/index.js"), "window.__legacyV1Root = true;\n").unwrap();

    // Register an ungranted Ring 2 plugin with `ui/dist/index.js` + `imp.module@1` + `imp.frame@1`
    // (must be omitted fail-closed when `Capability::Widgets` is not granted) plus a granted Ring 2
    // frame plugin (to verify G1 omission of `entryUrl` and live `[[ui.blocks]]` hot-reload stamp).
    let r2_ungranted = dir.path().join("user_plugins/r2-ungranted");
    fs::create_dir_all(r2_ungranted.join("ui/dist")).unwrap();
    fs::write(
        r2_ungranted.join("plugin.toml"),
        "name = \"r2-ungranted\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"true\"]\n[capabilities]\nallow = [\"widgets\"]\n[ui]\n[[ui.blocks]]\nkind = \"r2_ungranted.panel\"\ntitle = \"Blocked\"\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
    )
    .unwrap();
    fs::write(r2_ungranted.join("ui/dist/index.js"), "export const bad = 1;\n").unwrap();

    let r2_live = dir.path().join("user_plugins/r2-live");
    fs::create_dir_all(r2_live.join("ui/dist")).unwrap();
    fs::write(
        r2_live.join("plugin.toml"),
        "name = \"r2-live\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"true\"]\n[ui]\n[[ui.blocks]]\nkind = \"r2_live.panel\"\ntitle = \"Live V1\"\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
    )
    .unwrap();
    fs::write(r2_live.join("ui/dist/index.js"), "export const ok = 1;\n").unwrap();

    let empty_builtins = dir.path().join("empty_builtins");
    fs::create_dir_all(&empty_builtins).unwrap();

    static EMBEDDED_WB_ASSETS: &[(&str, &[u8])] = &[
        (
            "plugin.toml",
            b"name = \"workbench\"\nversion = \"0.1.0\"\nrpc_version = 1\ndescription = \"embedded workbench\"\ncmd = [\"impromptu-workbench\"]\n[[layouts]]\nname = \"default\"\npath = \"ui/layouts/default.layout.json\"\n[ui]\nlayout = \"ui/layouts/default.layout.json\"\n",
        ),
        ("ui/dist/index.js", b"export function register() {}\n"),
        ("ui/dist/boot.js", b"export const boot = true;\n"),
        ("ui/shell.css", b".imp-wb-shell { display: grid; }\n"),
        ("ui/layouts/default.layout.json", b"{\"version\":1,\"root\":{\"kind\":\"stack\"}}\n"),
    ];

    let mut cfg = ServerConfig::new(&db)
        .with_config_path(&cfg_path)
        .with_builtin_plugin_roots([empty_builtins])
        .with_embedded_plugin_assets([impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "workbench",
            assets: EMBEDDED_WB_ASSETS,
        }]);
    cfg.plugin_roots = vec![legacy_dir, r2_ungranted, r2_live.clone()];
    cfg.port = 0;
    cfg.hot_reload = false;

    let srv = start_server(cfg).await.expect("start server");
    let addr = srv.addr();

    // 1. `GET /api/mvp/plugins` lists embedded `workbench` and omits `legacy-v1`.
    let (st_mvp, _, mvp) = http_json(addr, "GET", "/api/mvp/plugins", &[], None).await;
    assert_eq!(st_mvp, 200, "mvp={mvp}");
    let enabled = mvp["enabled"].as_array().expect("enabled array");
    let wb = enabled
        .iter()
        .find(|p| p["name"] == "workbench")
        .unwrap_or_else(|| panic!("embedded workbench missing from /api/mvp/plugins: {mvp}"));
    assert_eq!(wb["trust"], json!("first-party"));
    assert_eq!(wb["ring"], json!("ring1a"));
    assert!(
        !enabled.iter().any(|p| p["name"] == "legacy-v1"),
        "legacy v1 plugin without [ui] blocks/bundle must not enter /api/mvp/plugins: {mvp}"
    );
    assert!(
        !enabled.iter().any(|p| p["name"] == "r2-ungranted" || p["name"] == "r2-live"),
        "ungranted Ring 2 plugins with ui/dist/index.js must not enter /api/mvp/plugins: {mvp}"
    );
    let entry_url = wb["entryUrl"].as_str().expect("entryUrl");
    let boot_url = wb["bootUrl"].as_str().expect("bootUrl");
    let layout_url = wb["layoutUrl"].as_str().expect("layoutUrl");
    assert!(entry_url.starts_with("/plugin-assets/"), "entry_url={entry_url}");
    assert!(boot_url.starts_with("/plugin-assets/"), "boot_url={boot_url}");
    assert!(layout_url.starts_with("/plugin-assets/"), "layout_url={layout_url}");

    // 2. Embedded `entryUrl`, `layoutUrl`, and canonical `/` all serve 200 OK with zero on-disk `plugins/workbench`.
    let js_resp = raw_http(addr, "GET", entry_url, &[], None).await;
    assert_eq!(js_resp.status, 200);
    assert!(!js_resp.body().is_empty());
    let lay_resp = raw_http(addr, "GET", layout_url, &[], None).await;
    assert_eq!(lay_resp.status, 200);
    let lay_json: Value = serde_json::from_str(lay_resp.body()).expect("valid layout JSON");
    assert_eq!(lay_json["version"], json!(1));
    let html_resp = raw_http(addr, "GET", "/", &[], None).await;
    assert_eq!(html_resp.status, 200);
    let html_str = html_resp.body();
    assert!(
        html_str.contains(&format!("<script type=\"module\" src=\"{boot_url}\"></script>"))
            && html_str.contains("data-imp-plugin-css=\"workbench\""),
        "canonical / must boot embedded workbench ({boot_url}): {html_str}"
    );
    let stale_mvp_resp = raw_http(addr, "GET", "/?layout=mvp", &[], None).await;
    assert_eq!(stale_mvp_resp.status, 200);
    assert!(
        stale_mvp_resp.body().contains(&format!("<script type=\"module\" src=\"{boot_url}\"></script>")),
        "stale /?layout=mvp must serve the same canonical embedded workbench shell"
    );

    // 3. `PATCH /api/settings` accepts `ui.shortcuts.preset = "standard"` + custom binding and
    //    emits a `"config.updated"` store event with `changed_paths` and `base_hash` (0 secret values).
    let (st_p, _, patched) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": EMPTY_CONFIG_SHA256,
            "ops": [
                { "op": "set", "path": "ui.shortcuts.preset", "value": "standard" },
                { "op": "set", "path": "ui.shortcuts.bindings.\"workbench.view.chat\"", "value": "Mod+1" }
            ]
        })),
    )
    .await;
    assert_eq!(st_p, 200, "patched={patched}");
    let new_hash = patched["file"]["baseHash"]
        .as_str()
        .expect("file.baseHash")
        .to_string();

    let events = store.events_since(0, Some(64)).expect("events_since");
    let cfg_ev = events
        .iter()
        .find(|e| e.kind == "config.updated")
        .expect("PATCH /api/settings must append a config.updated store event");
    let ev_data = &cfg_ev.payload;
    assert_eq!(ev_data["base_hash"], json!(new_hash));
    let changed = ev_data["changed_paths"].as_array().expect("changed_paths");
    assert!(changed.iter().any(|p| p == "ui.shortcuts.preset"));
    assert!(changed.iter().any(|p| p == "ui.shortcuts.bindings.\"workbench.view.chat\""));

    // 4. Granting `allow = ["widgets"]` keeps `legacy-v1` excluded, keeps `r2-ungranted` excluded,
    //    publishes `r2-live` as `sandboxed`/`ring2` with no `entryUrl`/`bootUrl` and `imp.module@1`
    //    stripped, and flips `ui_version` + cached blocks immediately when `plugin.toml` changes.
    let existing_cfg = fs::read_to_string(&cfg_path).unwrap_or_default();
    fs::write(
        &cfg_path,
        format!(
            "{existing_cfg}\n[plugins.legacy-v1]\nallow = [\"widgets\"]\n[plugins.r2-live]\nallow = [\"widgets\"]\n"
        ),
    )
    .unwrap();
    let (st_g, _, mvp_g) = http_json(addr, "GET", "/api/mvp/plugins", &[], None).await;
    assert_eq!(st_g, 200);
    let en_g = mvp_g["enabled"].as_array().expect("enabled");
    assert!(!en_g.iter().any(|p| p["name"] == "legacy-v1" || p["name"] == "r2-ungranted"));
    let live = en_g
        .iter()
        .find(|p| p["name"] == "r2-live")
        .unwrap_or_else(|| panic!("granted Ring 2 r2-live missing: {mvp_g}"));
    assert_eq!(live["trust"], json!("sandboxed"));
    assert_eq!(live["ring"], json!("ring2"));
    assert!(live.get("entryUrl").is_none() && live.get("bootUrl").is_none());
    assert_eq!(live["blocks"][0]["title"], json!("Live V1"));
    let live_reps = live["blocks"][0]["representations"].as_array().unwrap();
    assert_eq!(live_reps.len(), 1);
    assert_eq!(live_reps[0]["paradigm"], json!("imp.frame@1"));
    let v_before = mvp_g["ui_version"].as_str().expect("ui_version").to_string();
    fs::write(
        r2_live.join("plugin.toml"),
        "name = \"r2-live\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"true\"]\n[ui]\n[[ui.blocks]]\nkind = \"r2_live.panel\"\ntitle = \"Live V2\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
    )
    .unwrap();
    let (_, _, mvp_v2) = http_json(addr, "GET", "/api/mvp/plugins", &[], None).await;
    let live_v2 = mvp_v2["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "r2-live")
        .unwrap();
    assert_eq!(live_v2["blocks"][0]["title"], json!("Live V2"));
    assert_ne!(
        mvp_v2["ui_version"].as_str().unwrap(),
        v_before,
        "on-disk [[ui.blocks]] edit must flip ui_version"
    );

    srv.shutdown().await;
}

#[tokio::test]
async fn flywheel_plugin_channel_settings_boundary_live_toggle_and_feed_isolation() {
    use impromptu_store::{Caller, CommitOp, Handle, NodePutReq};

    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let store = open_store_path(&db).expect("open store");
    let cfg_path = tmp.path().join("config.toml");
    // Omit `[flywheel]` entirely so `show_in_chat` default (`true`) is exercised.
    fs::write(&cfg_path, "").expect("write empty config.toml");

    let human = Caller::human("alice").unwrap();
    let lead = Caller::agent("lead").unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("msg-main-1".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "author": "human:alice", "body": "Direct chat on main", "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("msg-legacy-1".into()),
                tags: vec!["message".into(), "channel:general".into()],
                body: json!({ "author": "human:alice", "body": "Legacy general folds to main", "channel": "general" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("msg-fw-root".into()),
                tags: vec!["message".into(), "channel:imp::flywheel".into()],
                body: json!({ "author": "agent:lead", "body": "[task] task-77: Flywheel root", "channel": "imp::flywheel" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-fw-reply".into()),
                    tags: vec!["message".into(), "channel:imp::flywheel".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "author": "agent:lead",
                        "body": "Plan + CL update",
                        "channel": "imp::flywheel",
                        "thread_id": "msg-fw-root",
                        "reply_to": "msg-fw-root",
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "msg-fw-reply".into(),
                    dst: Handle::Node("msg-fw-root".into()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();

    let plugins_parent = workspace_plugins_dir();
    let fw_bin_candidates = [
        plugins_parent.join("flywheel/impromptu-flywheel"),
        std::env::current_exe()
            .ok()
            .and_then(|p| {
                p.ancestors()
                    .skip(1)
                    .take(6)
                    .map(|d| d.join("impromptu-flywheel"))
                    .find(|c| c.is_file())
            })
            .unwrap_or_default(),
    ];
    let fw_bin = fw_bin_candidates
        .into_iter()
        .find(|p| p.is_file())
        .map(|p| fs::canonicalize(&p).unwrap_or(p))
        .expect("locate impromptu-flywheel binary in runfiles");
    let fw_dir = tmp.path().join("builtin-flywheel");
    fs::create_dir_all(&fw_dir).expect("mkdir builtin-flywheel");
    let fw_toml = fs::read_to_string(plugins_parent.join("flywheel/plugin.toml"))
        .expect("read flywheel/plugin.toml")
        .replace(
            "cmd = [\"impromptu-flywheel\"]",
            &format!("cmd = [{}]", serde_json::to_string(&fw_bin.to_string_lossy()).unwrap()),
        );
    fs::write(fw_dir.join("plugin.toml"), fw_toml).expect("write test flywheel/plugin.toml");
    let store_plugin_dir = plugins_parent.join("store");
    let mut cfg = ServerConfig::new(&db)
        .with_config_path(&cfg_path)
        .with_builtin_plugin_roots([plugins_parent, store_plugin_dir, fw_dir]);
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = start_server(cfg).await.expect("start server");
    let addr = srv.addr();

    // 1. Plugin-only settings boundary: `show_in_chat` exists ONLY in `flywheel` (`category == "plugins"`).
    let (st, _, snap0) = http_json(addr, "GET", "/api/settings", &[], None).await;
    assert_eq!(st, 200);
    let mut show_in_chat_hits: Vec<(String, String, String)> = Vec::new();
    for sec in snap0["sections"].as_array().expect("sections") {
        let sid = sec["id"].as_str().unwrap_or("").to_string();
        let cat = sec["category"].as_str().unwrap_or("").to_string();
        if let Some(fields) = sec["fields"].as_array() {
            for f in fields {
                let path = f["path"].as_str().unwrap_or("");
                if path.contains("show_in_chat")
                    || (cat != "plugins"
                        && path.contains("flywheel")
                        && path != "ui.shortcuts.plugins.flywheel")
                {
                    show_in_chat_hits.push((sid.clone(), cat.clone(), path.to_string()));
                }
            }
        }
    }
    assert_eq!(
        show_in_chat_hits,
        vec![(
            "plugins.flywheel".to_string(),
            "plugins".to_string(),
            "plugins.flywheel.show_in_chat".to_string(),
        )],
        "show_in_chat must live strictly under Settings > Plugins > plugins.flywheel"
    );
    assert_eq!(
        find_field(&snap0, "ui.shortcuts.plugins.flywheel")["owner"]["kind"],
        json!("plugin")
    );
    assert_eq!(
        find_field(&snap0, "ui.shortcuts.plugins.flywheel")["owner"]["id"],
        json!("flywheel")
    );
    let fw_sec = snap0["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "plugins.flywheel")
        .expect("plugins.flywheel section");
    assert_eq!(fw_sec["enabledField"]["path"], json!("plugins.flywheel.enabled"));
    assert_eq!(fw_sec["enabledField"]["defaultValue"], json!(true));
    assert_eq!(fw_sec["enabledField"]["effectiveValue"], json!(true));
    assert!(
        fw_sec["fields"].as_array().unwrap().iter().all(|f| f["key"] != "enabled"),
        "plugins.flywheel.enabled must live solely on enabledField (no duplicate field)"
    );
    let field = find_field(&snap0, "plugins.flywheel.show_in_chat");
    assert_eq!(field["defaultValue"], json!(true));
    assert_eq!(field["effectiveValue"], json!(true));
    let mut base_hash = snap0["file"]["baseHash"].as_str().unwrap().to_string();

    // 2. Default `GET /api/channels` returns strictly `["main", "imp::flywheel"]`.
    let (st_c, _, ch0) = http_json(addr, "GET", "/api/channels", &[], None).await;
    assert_eq!(st_c, 200);
    assert_eq!(ch0["channels"], json!(["main", "imp::flywheel"]));

    // 3. `GET /api/feed` isolates `main` and `imp::flywheel` (raw & percent-encoded `::`),
    //    and folds legacy/unknown channels (`general`, `random`, `imp::unknown`) to `main`.
    let feed_ids = |v: &Value| -> Vec<String> {
        v["posts"]
            .as_array()
            .unwrap_or_else(|| panic!("feed posts array missing in {v}"))
            .iter()
            .filter_map(|m| m["id"].as_str().map(str::to_string))
            .collect()
    };
    for main_q in [
        "/api/feed?channel=main",
        "/api/feed?channel=general",
        "/api/feed?channel=random",
        "/api/feed?channel=imp::unknown",
    ] {
        let (st_f, _, f) = http_json(addr, "GET", main_q, &[], None).await;
        assert_eq!(st_f, 200, "{main_q}: {f}");
        assert_eq!(f["channel"], json!("main"), "{main_q}: {f}");
        let ids = feed_ids(&f);
        assert!(ids.contains(&"msg-main-1".to_string()), "{main_q}: {ids:?}");
        assert!(ids.contains(&"msg-legacy-1".to_string()), "{main_q}: {ids:?}");
        assert!(!ids.contains(&"msg-fw-root".to_string()), "{main_q} leaked flywheel root: {ids:?}");
        assert!(!ids.contains(&"msg-fw-reply".to_string()), "{main_q} leaked flywheel reply: {ids:?}");
    }
    for fw_q in ["/api/feed?channel=imp::flywheel", "/api/feed?channel=imp%3A%3Aflywheel"] {
        let (st_f, _, f) = http_json(addr, "GET", fw_q, &[], None).await;
        assert_eq!(st_f, 200, "{fw_q}: {f}");
        assert_eq!(f["channel"], json!("imp::flywheel"), "{fw_q}: {f}");
        let ids = feed_ids(&f);
        assert_eq!(ids, vec!["msg-fw-root".to_string()], "{fw_q}: {ids:?}");
    }

    // 4. Non-boolean `plugins.flywheel.show_in_chat` is rejected fail-closed.
    let (st_bad, _, bad_resp) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-fw-bad",
            "baseHash": base_hash,
            "ops": [{ "op": "set", "path": "plugins.flywheel.show_in_chat", "value": "true" }]
        })),
    )
    .await;
    assert!(matches!(st_bad, 400 | 422), "expected 400/422, got {st_bad}: {bad_resp}");

    // 5. Toggle `plugins.flywheel.show_in_chat = false` -> `["main"]`, zero restart, zero leak into
    //    `main`, writes canonical `[plugins.flywheel]` (no top-level `[flywheel]`), and
    //    `?channel=imp::flywheel` falls back cleanly to `main`.
    let (st_off, _, snap_off) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-fw-off",
            "baseHash": base_hash,
            "ops": [{ "op": "set", "path": "plugins.flywheel.show_in_chat", "value": false }]
        })),
    )
    .await;
    assert_eq!(st_off, 200, "{snap_off}");
    let disk_after_off: Value = impromptu_core::config::try_load_config(&cfg_path).unwrap();
    assert!(
        disk_after_off.get("flywheel").is_none(),
        "PATCH /api/settings must not create legacy top-level [flywheel]: {disk_after_off}"
    );
    assert_eq!(disk_after_off["plugins"]["flywheel"]["show_in_chat"], json!(false));
    assert_eq!(
        find_field(&snap_off, "plugins.flywheel.show_in_chat")["effectiveValue"],
        json!(false)
    );
    base_hash = snap_off["file"]["baseHash"].as_str().unwrap().to_string();
    let ch_node = store.node_get("channel:imp::flywheel").unwrap().expect("channel node stays registered");
    assert_eq!(ch_node.body["visible"], json!(false), "PATCH /api/settings must sync Store channel immediately");
    let (_, _, ch_off) = http_json(addr, "GET", "/api/channels", &[], None).await;
    assert_eq!(ch_off["channels"], json!(["main"]));
    let (_, _, f_hidden) = http_json(addr, "GET", "/api/feed?channel=imp::flywheel", &[], None).await;
    assert_eq!(f_hidden["channel"], json!("main"));
    assert!(!feed_ids(&f_hidden).contains(&"msg-fw-root".to_string()));

    // 6. Toggle `plugins.flywheel.show_in_chat = true` -> immediately `["main", "imp::flywheel"]`.
    let (st_on, _, snap_on) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-fw-on",
            "baseHash": base_hash,
            "ops": [{ "op": "set", "path": "plugins.flywheel.show_in_chat", "value": true }]
        })),
    )
    .await;
    assert_eq!(st_on, 200, "{snap_on}");
    base_hash = snap_on["file"]["baseHash"].as_str().unwrap().to_string();
    assert_eq!(store.node_get("channel:imp::flywheel").unwrap().unwrap().body["visible"], json!(true));
    let (_, _, ch_on) = http_json(addr, "GET", "/api/channels", &[], None).await;
    assert_eq!(ch_on["channels"], json!(["main", "imp::flywheel"]));

    // 7. Disable `plugins.flywheel.enabled = false` -> `["main"]`; re-enable -> `["main", "imp::flywheel"]`.
    let (st_dis, _, snap_dis) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-fw-dis",
            "baseHash": base_hash,
            "ops": [{ "op": "set", "path": "plugins.flywheel.enabled", "value": false }]
        })),
    )
    .await;
    assert_eq!(st_dis, 200, "{snap_dis}");
    let disk_after_dis: Value = impromptu_core::config::try_load_config(&cfg_path).unwrap();
    assert!(disk_after_dis.get("flywheel").is_none());
    assert_eq!(disk_after_dis["plugins"]["flywheel"]["enabled"], json!(false));
    base_hash = snap_dis["file"]["baseHash"].as_str().unwrap().to_string();
    assert_eq!(store.node_get("channel:imp::flywheel").unwrap().unwrap().body["visible"], json!(false));
    let (_, _, ch_dis) = http_json(addr, "GET", "/api/channels", &[], None).await;
    assert_eq!(ch_dis["channels"], json!(["main"]));

    let (st_en, _, snap_en) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-fw-en",
            "baseHash": base_hash,
            "ops": [{ "op": "set", "path": "plugins.flywheel.enabled", "value": true }]
        })),
    )
    .await;
    assert_eq!(st_en, 200, "{snap_en}");
    let (_, _, ch_en) = http_json(addr, "GET", "/api/channels", &[], None).await;
    assert_eq!(ch_en["channels"], json!(["main", "imp::flywheel"]));

    // 8. Plugin group toggle endpoint `POST /api/plugins/groups/flywheel/toggle` also updates the
    //    Store channel projection immediately (without waiting for a `GET /api/channels` call).
    let (st_pt_off, _, pt_off) = http_json(
        addr,
        "POST",
        "/api/plugins/groups/flywheel/toggle",
        &[],
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(st_pt_off, 200, "{pt_off}");
    assert_eq!(
        store.node_get("channel:imp::flywheel").unwrap().unwrap().body["visible"],
        json!(false)
    );
    let (_, _, ch_pt_off) = http_json(addr, "GET", "/api/channels", &[], None).await;
    assert_eq!(ch_pt_off["channels"], json!(["main"]));

    let (st_pt_on, _, pt_on) = http_json(
        addr,
        "POST",
        "/api/plugins/groups/flywheel/toggle",
        &[],
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(st_pt_on, 200, "{pt_on}");
    assert_eq!(
        store.node_get("channel:imp::flywheel").unwrap().unwrap().body["visible"],
        json!(true)
    );

    // 9. Store-scoped `flywheel_channel` group toggle & group config override control the channel
    //    projection immediately, and while disabled new `channel:main` task roots and explicit
    //    `POST /api/reply {"channel": "imp::flywheel"}` stay visible in `main` (no black hole).
    let (st_gc_off, _, gc_off) = http_json(
        addr,
        "POST",
        "/api/plugins/groups/flywheel_channel/toggle",
        &[],
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(st_gc_off, 200, "{gc_off}");
    let ch_gc_off = store.node_get("channel:imp::flywheel").unwrap().unwrap();
    assert_eq!(ch_gc_off.body["enabled"], json!(false));
    assert_eq!(ch_gc_off.body["visible"], json!(false));
    let (_, _, ch_list_gc_off) = http_json(addr, "GET", "/api/channels", &[], None).await;
    assert_eq!(ch_list_gc_off["channels"], json!(["main"]));

    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("task-while-disabled".into()),
                tags: vec!["task".into(), "status:todo".into(), "channel:main".into()],
                body: json!({ "title": "Main task while disabled", "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("msg-task-while-disabled".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({
                    "author": "agent:lead",
                    "body": "[task] task-while-disabled created",
                    "node_id": "task-while-disabled",
                    "thread_id": "msg-task-while-disabled",
                    "channel": "main",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let (st_rep, _, rep_val) = http_json(
        addr,
        "POST",
        "/api/reply",
        &[],
        Some(json!({ "channel": "imp::flywheel", "body": "Posted while disabled" })),
    )
    .await;
    assert!(matches!(st_rep, 200 | 201), "POST /api/reply failed: {st_rep} {rep_val}");
    let rep_id = rep_val["message"]["id"]
        .as_str()
        .or_else(|| rep_val["id"].as_str())
        .unwrap_or_else(|| panic!("reply id missing in {rep_val}"))
        .to_string();
    let (_, _, f_main_dis) = http_json(addr, "GET", "/api/feed?channel=main", &[], None).await;
    let main_dis_ids = feed_ids(&f_main_dis);
    assert!(
        main_dis_ids.contains(&"msg-task-while-disabled".to_string()),
        "new main task root must not vanish while flywheel_channel is disabled: {main_dis_ids:?}"
    );
    assert!(
        main_dis_ids.contains(&rep_id),
        "explicit imp::flywheel reply must fold to main while disabled: {main_dis_ids:?}"
    );
    assert!(
        !main_dis_ids.contains(&"msg-fw-root".to_string()),
        "historical imp::flywheel root must stay isolated from main: {main_dis_ids:?}"
    );

    let (st_gc_on, _, gc_on) = http_json(
        addr,
        "POST",
        "/api/plugins/groups/flywheel_channel/toggle",
        &[],
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(st_gc_on, 200, "{gc_on}");
    assert_eq!(
        store.node_get("channel:imp::flywheel").unwrap().unwrap().body["visible"],
        json!(true)
    );

    let (st_gcfg, _, gcfg) = http_json(
        addr,
        "PATCH",
        "/api/plugins/groups/flywheel_channel/config",
        &[],
        Some(json!({ "config": { "show_in_chat": false } })),
    )
    .await;
    assert_eq!(st_gcfg, 200, "{gcfg}");
    let ch_gcfg = store.node_get("channel:imp::flywheel").unwrap().unwrap();
    assert_eq!(ch_gcfg.body["enabled"], json!(true));
    assert_eq!(ch_gcfg.body["show_in_chat"], json!(false));
    assert_eq!(ch_gcfg.body["visible"], json!(false));
    let (_, _, ch_list_gcfg) = http_json(addr, "GET", "/api/channels", &[], None).await;
    assert_eq!(ch_list_gcfg["channels"], json!(["main"]));

    // 10. Thread feed prunes entire descendant subtrees beneath a plugin-channel reply on a `main` root.
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-main-ok-reply".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "Normal main reply", "channel": "main", "reply_to": "msg-main-1" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "msg-main-ok-reply".into(),
                    dst: Handle::Node("msg-main-1".into()),
                    kind: Some("reply_to".into()),
                },
                CommitOp::PutNode {
                    id: Some("msg-stale-fw-reply".into()),
                    tags: vec!["message".into(), "channel:imp::flywheel".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "Moved to flywheel", "channel": "imp::flywheel", "reply_to": "msg-main-1" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "msg-stale-fw-reply".into(),
                    dst: Handle::Node("msg-main-1".into()),
                    kind: Some("reply_to".into()),
                },
                CommitOp::PutNode {
                    id: Some("msg-nested-unmigrated".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "Nested under flywheel reply", "channel": "main", "reply_to": "msg-stale-fw-reply" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "msg-nested-unmigrated".into(),
                    dst: Handle::Node("msg-stale-fw-reply".into()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();
    let (st_tf, _, tf) =
        http_json(addr, "GET", "/api/feed?thread_root_id=msg-main-1", &[], None).await;
    assert_eq!(st_tf, 200, "{tf}");
    let reply_ids: Vec<String> = tf["replies"]
        .as_array()
        .expect("replies array")
        .iter()
        .filter_map(|r| r["id"].as_str().map(str::to_string))
        .collect();
    assert_eq!(reply_ids, vec!["msg-main-ok-reply".to_string()], "subtree not pruned: {reply_ids:?}");

    srv.shutdown().await;
}

fn decode_test_png_rgba(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    use std::io::Read;
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "invalid PNG signature");
    let mut pos = 8;
    let mut dims = None;
    let mut idat = Vec::new();
    while pos < bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let data = &bytes[pos + 8..pos + 8 + len];
        if kind == b"IHDR" {
            dims = Some((
                u32::from_be_bytes(data[0..4].try_into().unwrap()),
                u32::from_be_bytes(data[4..8].try_into().unwrap()),
            ));
        } else if kind == b"IDAT" {
            idat.extend_from_slice(data);
        }
        pos += 12 + len;
    }
    let (w, h) = dims.expect("PNG IHDR");
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(&idat[..])
        .read_to_end(&mut raw)
        .expect("zlib decode");
    let stride = (w as usize) * 4 + 1;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        assert_eq!(raw[y * stride], 0);
        rgba.extend_from_slice(&raw[y * stride + 1..(y + 1) * stride]);
    }
    (w, h, rgba)
}

fn header_value(headers: &str, name: &str) -> Option<String> {
    for line in headers.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case(name) {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

#[tokio::test]
async fn logo_colors_live_icons_manifest_etag_validation_symlink_and_reset() {
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let real_cfg = tmp.path().join("real-config.toml");
    let link_cfg = tmp.path().join("config.toml");
    let initial_toml = "# keep this comment\n\n[ui]\ntheme = \"default\"\n";
    fs::write(&real_cfg, initial_toml).unwrap();
    std::os::unix::fs::symlink(&real_cfg, &link_cfg).unwrap();

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.config_path = Some(link_cfg.clone());
    let srv = start_server(cfg).await.expect("start_server");
    let addr = srv.addr();

    // 1. Defaults in GET /api/settings, /favicon.svg, /icon.svg, /manifest.webmanifest, and GET /.
    let (st, _, snap0) = http_json(addr, "GET", "/api/settings", &[], None).await;
    assert_eq!(st, 200);
    assert_eq!(find_field(&snap0, "ui.logo_fg")["effectiveValue"], "#fafaf9");
    assert_eq!(find_field(&snap0, "ui.logo_bg")["effectiveValue"], "#18181b");
    assert_eq!(find_field(&snap0, "ui.logo_fg")["reload"], "hot");
    assert_eq!(find_field(&snap0, "ui.logo_bg")["reload"], "hot");
    assert_eq!(find_field(&snap0, "ui.logo_accent")["effectiveValue"], "#fafaf9");
    assert_eq!(find_field(&snap0, "ui.logo_accent")["modified"], false);
    assert_eq!(find_field(&snap0, "ui.logo_accent")["reload"], "hot");
    let base0 = snap0["file"]["baseHash"].as_str().unwrap().to_string();

    let svg0 = raw_http(addr, "GET", "/favicon.svg", &[], None).await;
    assert_eq!(svg0.status, 200);
    assert_eq!(header_value(&svg0.headers, "cache-control").as_deref(), Some("no-cache"));
    assert_eq!(
        header_value(&svg0.headers, "content-security-policy").as_deref(),
        Some("default-src 'none'; sandbox")
    );
    let etag0 = header_value(&svg0.headers, "etag").expect("etag on /favicon.svg");
    assert!(svg0.body().contains("fill=\"#fafaf9\""));
    assert!(svg0.body().contains("fill=\"#18181b\""));
    assert!(
        svg0.body().contains("d=\"M24 24H36V52H28V30H24Z\" fill=\"#fafaf9\""),
        "Concept B5 footless Prompt-Cursor i body: {}",
        svg0.body()
    );
    assert!(
        svg0.body().contains("<rect x=\"28\" y=\"12\" width=\"8\" height=\"8\" rx=\"1.25\" fill=\"#fafaf9\"/>"),
        "Concept B5 M2 Pure Mono Dark cursor tittle: {}",
        svg0.body()
    );
    assert_eq!(
        raw_http(addr, "GET", "/favicon.svg", &[("If-None-Match", &etag0)], None).await.status,
        304
    );
    let icon_svg0 = raw_http(addr, "GET", "/icon.svg", &[], None).await;
    assert_eq!(icon_svg0.bytes, svg0.bytes);

    // Live theme-reactive `/favicon.svg?v=<fg6>-<bg6>-<accent6>-r3` serves validated hex palettes
    // while rejecting malformed/injected queries (falling back cleanly to server M2 default) and
    // keeping `/icon.svg` locked to server M2 default regardless of query.
    let live_wp = raw_http(addr, "GET", "/favicon.svg?v=1f1610-efe9e0-17a3a2-r3", &[], None).await;
    assert_eq!(live_wp.status, 200);
    assert_eq!(
        header_value(&live_wp.headers, "content-security-policy").as_deref(),
        Some("default-src 'none'; sandbox")
    );
    assert!(live_wp.body().contains("fill=\"#efe9e0\""));
    assert!(live_wp.body().contains("rx=\"1.25\" fill=\"#17a3a2\""));
    assert!(live_wp.body().contains("d=\"M24 24H36V52H28V30H24Z\" fill=\"#1f1610\""));
    let bad_live = raw_http(addr, "GET", "/favicon.svg?v=BADHEX-18181b-fafaf9-r3", &[], None).await;
    assert_eq!(bad_live.bytes, svg0.bytes);
    let icon_ignores_q =
        raw_http(addr, "GET", "/icon.svg?v=1f1610-efe9e0-17a3a2-r3", &[], None).await;
    assert_eq!(icon_ignores_q.bytes, svg0.bytes);

    // SSR `/` follows theme cookie on `<link rel="icon" type="image/svg+xml">` while static PWA
    // PNG/apple-touch icons stay locked to M2 Pure Mono Dark (`fafaf9-18181b-fafaf9-r3`).
    let ssr_m2 = raw_http(
        addr,
        "GET",
        "/",
        &[("Cookie", "imp_theme=default.dark.normal.d")],
        None,
    )
    .await;
    assert!(ssr_m2.body().contains("href=\"/favicon.svg?v=fafaf9-18181b-fafaf9-r3\""));
    let ssr_m1 = raw_http(
        addr,
        "GET",
        "/",
        &[("Cookie", "imp_theme=default.light.normal.l")],
        None,
    )
    .await;
    assert!(ssr_m1.body().contains("href=\"/favicon.svg?v=18181b-fafaf9-18181b-r3\""));
    assert!(ssr_m1.body().contains("href=\"/icon-512.png?v=fafaf9-18181b-fafaf9-r3\""));
    let ssr_wp = raw_http(
        addr,
        "GET",
        "/",
        &[("Cookie", "imp_theme=warm-paper.light.normal.l")],
        None,
    )
    .await;
    assert!(ssr_wp.body().contains("href=\"/favicon.svg?v=1f1610-efe9e0-1f1610-r3\""));
    assert!(ssr_wp.body().contains("href=\"/icon-512.png?v=fafaf9-18181b-fafaf9-r3\""));

    let (mst0, _, mf0) = http_json(addr, "GET", "/manifest.webmanifest", &[], None).await;
    assert_eq!(mst0, 200);
    let icons0 = mf0["icons"].as_array().unwrap();
    assert!(icons0
        .iter()
        .all(|ic| ic["src"].as_str().unwrap().ends_with("?v=fafaf9-18181b-fafaf9-r3")));

    // 2. Reject invalid / XSS color strings with 400 on both PATCH /api/settings and POST /api/config.
    for bad in [
        json!("\"><script>alert(1)</script>"),
        json!("url(javascript:alert(1))"),
        json!("#1234"),
        json!("#12345678"),
        json!("red"),
        json!(""),
        json!("18181b"),
        json!("#fff\n"),
        json!(42),
    ] {
        let (bst, _, bbody) = http_json(
            addr,
            "PATCH",
            "/api/settings",
            &[],
            Some(json!({
                "baseHash": base0,
                "ops": [{ "op": "set", "path": "ui.logo_fg", "value": bad }],
            })),
        )
        .await;
        assert_eq!(bst, 400, "PATCH should reject {bad}: {bbody}");
        assert_eq!(bbody["code"], "E_SETTING_INVALID");

        let (cst, _, cbody) = http_json(
            addr,
            "POST",
            "/api/config",
            &[],
            Some(json!({
                "validate_only": true,
                "config": { "ui": { "logo_bg": bad } },
            })),
        )
        .await;
        assert_eq!(cst, 400, "POST /api/config should reject {bad}: {cbody}");
        let (ast, _, abody) = http_json(
            addr,
            "PATCH",
            "/api/settings",
            &[],
            Some(json!({
                "baseHash": base0,
                "ops": [{ "op": "set", "path": "ui.logo_accent", "value": bad }],
            })),
        )
        .await;
        assert_eq!(ast, 400, "PATCH logo_accent should reject {bad}: {abody}");
        assert_eq!(abody["code"], "E_SETTING_INVALID");
    }

    // 3. Patch #RGB + uppercase #RRGGBB (+ optional cursor logo_accent) -> lowercase #rrggbb, symlink & comment preserved.
    let (pst, _, patched) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": base0,
            "ops": [
                { "op": "set", "path": "ui.logo_fg", "value": "#F0A" },
                { "op": "set", "path": "ui.logo_bg", "value": "#102030" },
                { "op": "set", "path": "ui.logo_accent", "value": "#2DC" },
            ],
        })),
    )
    .await;
    assert_eq!(pst, 200, "{patched}");
    assert_eq!(patched["pendingRestartKeys"], json!([]));
    assert_eq!(find_field(&patched, "ui.logo_fg")["effectiveValue"], "#ff00aa");
    assert_eq!(find_field(&patched, "ui.logo_bg")["effectiveValue"], "#102030");
    assert_eq!(find_field(&patched, "ui.logo_accent")["effectiveValue"], "#22ddcc");
    let base1 = patched["file"]["baseHash"].as_str().unwrap().to_string();

    assert!(fs::symlink_metadata(&link_cfg).unwrap().file_type().is_symlink());
    let disk = fs::read_to_string(&real_cfg).unwrap();
    assert!(disk.contains("# keep this comment"), "{disk}");
    assert!(disk.contains("logo_fg = \"#ff00aa\""), "{disk}");
    assert!(disk.contains("logo_bg = \"#102030\""), "{disk}");
    assert!(disk.contains("logo_accent = \"#22ddcc\""), "{disk}");

    // 4. Zero-restart live update across SVG, PNGs, apple-touch-icon, ICO, manifest, ETag, and SSR /.
    let svg1 = raw_http(
        addr,
        "GET",
        "/favicon.svg?v=ff00aa-102030-22ddcc-r3",
        &[("If-None-Match", &etag0)],
        None,
    )
    .await;
    assert_eq!(svg1.status, 200);
    let etag1 = header_value(&svg1.headers, "etag").unwrap();
    assert_ne!(etag0, etag1);
    assert!(svg1.body().contains("fill=\"#ff00aa\""));
    assert!(svg1.body().contains("fill=\"#102030\""));
    assert!(svg1.body().contains("fill=\"#22ddcc\""));
    assert_eq!(raw_http(addr, "GET", "/favicon.svg", &[], None).await.bytes, svg1.bytes);

    let fg_px = [0xff, 0x00, 0xaa, 255];
    let bg_px = [0x10, 0x20, 0x30, 255];
    let acc_px = [0x22, 0xdd, 0xcc, 255];
    for (route, sz, opaque_corner, dot_y) in [
        ("/icon-192.png", 192u32, false, 48u32),
        ("/icon-512.png", 512u32, false, 128u32),
        ("/icon-512-maskable.png", 512u32, true, 160u32),
        ("/apple-touch-icon.png", 180u32, true, 45u32),
    ] {
        let r = raw_http(addr, "GET", route, &[], None).await;
        assert_eq!(r.status, 200, "{route}");
        assert_eq!(header_value(&r.headers, "cache-control").as_deref(), Some("no-cache"));
        let (w, h, rgba) = decode_test_png_rgba(&r.bytes);
        assert_eq!((w, h), (sz, sz), "{route}");
        let px = |x: u32, y: u32| -> [u8; 4] {
            let i = ((y * w + x) * 4) as usize;
            [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
        };
        assert_eq!(px(w / 2, dot_y), acc_px, "{route} B5 cursor block");
        assert_eq!(px(w / 2, h / 2), fg_px, "{route} center stem");
        assert_eq!(px(w * 10 / 64, h / 2), bg_px, "{route} interior bg");
        if opaque_corner {
            assert_eq!(px(0, 0), bg_px, "{route} opaque corner");
        } else {
            assert_eq!(px(0, 0)[3], 0, "{route} transparent corner");
        }
    }

    let ico = raw_http(addr, "GET", "/favicon.ico", &[], None).await;
    assert_eq!(ico.status, 200);
    assert_eq!(&ico.bytes[0..6], &[0, 0, 1, 0, 6, 0]);
    let ico16_len = u32::from_le_bytes(ico.bytes[14..18].try_into().unwrap()) as usize;
    let ico16_off = u32::from_le_bytes(ico.bytes[18..22].try_into().unwrap()) as usize;
    let (iw, ih, irgba) = decode_test_png_rgba(&ico.bytes[ico16_off..ico16_off + ico16_len]);
    assert_eq!((iw, ih), (16, 16));
    let di = ((4 * 16 + 8) * 4) as usize;
    assert_eq!(&irgba[di..di + 4], &acc_px, "16x16 B5 cursor block");
    let gi = ((5 * 16 + 8) * 4) as usize;
    assert_eq!(&irgba[gi..gi + 4], &bg_px, "16x16 B5 1px cursor-stem gap");
    let ci = ((9 * 16 + 8) * 4) as usize;
    assert_eq!(&irgba[ci..ci + 4], &fg_px, "16x16 B5 stem");
    // Final entry is the 256x256 high-DPI PNG frame (ICO encodes 256 as width/height byte 0).
    let ico256_entry = &ico.bytes[6 + 5 * 16..6 + 6 * 16];
    assert_eq!((ico256_entry[0], ico256_entry[1]), (0, 0));
    let ico256_len = u32::from_le_bytes(ico256_entry[8..12].try_into().unwrap()) as usize;
    let ico256_off = u32::from_le_bytes(ico256_entry[12..16].try_into().unwrap()) as usize;
    let (w256, h256, _) = decode_test_png_rgba(&ico.bytes[ico256_off..ico256_off + ico256_len]);
    assert_eq!((w256, h256), (256, 256));

    let (_, _, mf1) = http_json(addr, "GET", "/manifest.webmanifest", &[], None).await;
    assert!(mf1["icons"]
        .as_array()
        .unwrap()
        .iter()
        .all(|ic| ic["src"].as_str().unwrap().ends_with("?v=ff00aa-102030-22ddcc-r3")));
    let shell1 = raw_http(addr, "GET", "/", &[], None).await;
    assert!(shell1.body().contains(
        "href=\"/icon-192.png?v=ff00aa-102030-22ddcc-r3\" type=\"image/png\" sizes=\"192x192\""
    ));
    assert!(shell1.body().contains(
        "href=\"/icon-512.png?v=ff00aa-102030-22ddcc-r3\" type=\"image/png\" sizes=\"512x512\""
    ));
    assert!(shell1.body().contains(
        "href=\"/favicon.svg?v=ff00aa-102030-22ddcc-r3\" type=\"image/svg+xml\" sizes=\"any\""
    ));
    assert!(shell1.body().contains(
        "href=\"/apple-touch-icon.png?v=ff00aa-102030-22ddcc-r3\" sizes=\"180x180\""
    ));
    assert!(shell1.body().contains(
        "data-logo-override-fg=\"#ff00aa\" data-logo-override-bg=\"#102030\" data-logo-override-accent=\"#22ddcc\""
    ));

    // 5. Reset (unset + uppercase default collapse) removes overrides byte-cleanly.
    let (rst, _, reset) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": base1,
            "ops": [
                { "op": "set", "path": "ui.logo_fg", "value": "#FAFAF9" },
                { "op": "unset", "path": "ui.logo_bg" },
                { "op": "unset", "path": "ui.logo_accent" },
            ],
        })),
    )
    .await;
    assert_eq!(rst, 200, "{reset}");
    assert_eq!(find_field(&reset, "ui.logo_fg")["modified"], false);
    assert_eq!(find_field(&reset, "ui.logo_bg")["modified"], false);
    assert_eq!(find_field(&reset, "ui.logo_accent")["modified"], false);
    assert_eq!(fs::read_to_string(&real_cfg).unwrap(), initial_toml);
    let svg2 = raw_http(addr, "GET", "/favicon.svg", &[], None).await;
    assert_eq!(header_value(&svg2.headers, "etag").as_deref(), Some(etag0.as_str()));

    srv.shutdown().await;

    // 6. Auth-enabled server still serves /favicon.svg publicly and stamps versioned sign-in icon links.
    let mut auth_cfg = ServerConfig::new(&db);
    auth_cfg.port = 0;
    auth_cfg.auth_token = Some("secret-tok".into());
    let auth_srv = start_server(auth_cfg).await.expect("start auth server");
    let auth_svg = raw_http(auth_srv.addr(), "GET", "/favicon.svg", &[], None).await;
    assert_eq!(auth_svg.status, 200);
    let login_page = raw_http(auth_srv.addr(), "GET", "/", &[], None).await;
    assert_eq!(login_page.status, 401);
    assert!(login_page.body().contains(
        "href=\"/favicon.svg?v=fafaf9-18181b-fafaf9-r3\" type=\"image/svg+xml\" sizes=\"any\""
    ));
    assert!(login_page.body().contains(
        "href=\"/apple-touch-icon.png?v=fafaf9-18181b-fafaf9-r3\" sizes=\"180x180\""
    ));
    assert!(!login_page.body().contains("__IMP_LOGO_V__"));
    auth_srv.shutdown().await;
}

#[tokio::test]
async fn user_channels_http_crud_feed_isolation_and_restart_persistence() {
    use impromptu_store::{Caller, NodePutReq};

    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let store = open_store_path(&db).expect("open store");
    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "").expect("write config.toml");

    let mk_cfg = || {
        let mut c = ServerConfig::new(&db).with_config_path(&cfg_path);
        c.port = 0;
        c.hot_reload = false;
        c
    };
    let srv = start_server(mk_cfg()).await.expect("start server");
    let addr = srv.addr();

    // Validation, reserved/protected channels, agent caller, and untrusted provenance rejections.
    for payload in [json!({"name": "   "}), json!({"name": "-bad"}), json!({"name": "ok", "description": "a\nb"}), json!({"name": "ok", "extra": 1})] {
        let (st, _, body) = http_json(addr, "POST", "/api/channels", &[], Some(payload)).await;
        assert_eq!(st, 400, "{body}");
    }
    for payload in [json!({"name": "main"}), json!({"name": "imp::custom"})] {
        let (st, _, body) = http_json(addr, "POST", "/api/channels", &[], Some(payload)).await;
        assert_eq!(st, 403, "{body}");
    }
    let (st_ag, _, _) = http_json(addr, "POST", "/api/channels", &[("x-impromptu-principal", "agent:w1")], Some(json!({"name": "design"}))).await;
    assert_eq!(st_ag, 403);
    let (st_ut, _, _) = http_json(addr, "POST", "/api/channels", &[("x-impromptu-provenance", "untrusted_data")], Some(json!({"name": "design"}))).await;
    assert_eq!(st_ut, 403);
    assert_eq!(http_json(addr, "PATCH", "/api/channels/main", &[], Some(json!({"name": "home"}))).await.0, 403);
    assert_eq!(http_json(addr, "DELETE", "/api/channels/main", &[], None).await.0, 403);
    assert_eq!(http_json(addr, "DELETE", "/api/channels/imp%3A%3Aflywheel", &[], None).await.0, 403);
    assert_eq!(http_json(addr, "GET", "/api/channels/missing", &[], None).await.0, 404);

    // Create empty channel (normalized) and reject duplicate post-normalization.
    let (st_cr, _, created) = http_json(
        addr,
        "POST",
        "/api/channels",
        &[],
        Some(json!({"name": " #Design ", "description": "UI notes"})),
    )
    .await;
    assert_eq!(st_cr, 201, "{created}");
    assert_eq!(created["channel"]["id"], "design");
    assert_eq!(created["channel"]["editable"], true);
    assert_eq!(created["channel"]["message_count"], 0);
    let ver1 = created["channel"]["version"].as_u64().expect("version");

    let (st_dup, _, _) = http_json(addr, "POST", "/api/channels", &[], Some(json!({"name": "channel:DESIGN"}))).await;
    assert_eq!(st_dup, 409);

    // Restart against the same SQLite DB: empty user channel persists in GET /api/channels.
    srv.shutdown().await;
    let srv = start_server(mk_cfg()).await.expect("restart server");
    let addr = srv.addr();
    let (st_list, _, list) = http_json(addr, "GET", "/api/channels", &[], None).await;
    assert_eq!(st_list, 200, "{list}");
    assert_eq!(list["channels"], json!(["main", "design"]));
    let (st_main, _, main_ch) = http_json(addr, "GET", "/api/channels/main", &[], None).await;
    assert_eq!(st_main, 200);
    assert_eq!(main_ch["channel"]["editable"], false);

    // Feed isolation + live message_count on GET /api/channels/{id}.
    let human = Caller::human("alice").unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("msg-design-1".into()),
                tags: vec!["message".into(), "channel:design".into()],
                body: json!({"author": "human:alice", "body": "Hello design", "channel": "design"}),
                expected_version: None,
            },
        )
        .unwrap();
    let (_, _, d_info) = http_json(addr, "GET", "/api/channels/design", &[], None).await;
    assert_eq!(d_info["channel"]["message_count"], 1);
    let (_, _, f_design) = http_json(addr, "GET", "/api/feed?channel=design", &[], None).await;
    assert_eq!(f_design["channel"], "design");
    assert_eq!(f_design["posts"].as_array().unwrap().len(), 1);
    let (_, _, f_main) = http_json(addr, "GET", "/api/feed?channel=main", &[], None).await;
    assert_eq!(f_main["posts"].as_array().unwrap().len(), 0);

    // Rename + topic update, stale CAS check, and migrated feed.
    let (st_stale, _, _) = http_json(addr, "PATCH", "/api/channels/design", &[], Some(json!({"description": "x", "expected_version": ver1 + 99}))).await;
    assert_eq!(st_stale, 409);
    let (st_ren, _, ren) = http_json(
        addr,
        "PATCH",
        "/api/channels/design",
        &[],
        Some(json!({"name": "product-ux", "description": "Product UX", "expected_version": ver1})),
    )
    .await;
    assert_eq!(st_ren, 200, "{ren}");
    assert_eq!(ren["renamed"], true);
    assert_eq!(ren["migrated_messages"], 1);
    assert_eq!(ren["channel"]["id"], "product-ux");
    assert_eq!(http_json(addr, "GET", "/api/channels/design", &[], None).await.0, 404);
    let (_, _, f_ux) = http_json(addr, "GET", "/api/feed?channel=product-ux", &[], None).await;
    assert_eq!(f_ux["posts"].as_array().unwrap().len(), 1);

    // Idempotent delete moves message back to main; recreate starts empty.
    let (st_del, _, del) = http_json(addr, "DELETE", "/api/channels/product-ux", &[], None).await;
    assert_eq!(st_del, 200, "{del}");
    assert_eq!(del["deleted"], true);
    assert_eq!(del["moved_messages"], 1);
    let (st_del2, _, del2) = http_json(addr, "DELETE", "/api/channels/product-ux", &[], None).await;
    assert_eq!(st_del2, 200, "{del2}");
    assert_eq!(del2["deleted"], false);
    let (_, _, f_main_after) = http_json(addr, "GET", "/api/feed?channel=main", &[], None).await;
    assert_eq!(f_main_after["posts"].as_array().unwrap().len(), 1);
    let (st_re, _, re) = http_json(addr, "POST", "/api/channels", &[], Some(json!({"name": "product-ux"}))).await;
    assert_eq!(st_re, 201, "{re}");
    assert_eq!(re["channel"]["message_count"], 0);

    srv.shutdown().await;
}

#[tokio::test]
async fn settings_role_overlay_resolves_canonical_agents_nested_types_and_legacy_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("store.db");
    let bundle_cfg = tmp.path().join("imp.default.toml");
    let cfg_path = tmp.path().join("config.toml");
    let cos_bundle = tmp.path().join("bundles/cos");
    let nested_bundle = cos_bundle.join("agents/workflow-auditor");
    fs::create_dir_all(&nested_bundle).unwrap();
    fs::write(
        cos_bundle.join("config.toml"),
        "model = \"cos-bundle-model\"\n\n[tool_policy]\nmax_door = \"read\"\n",
    )
    .unwrap();
    fs::write(
        nested_bundle.join("config.toml"),
        "model = \"auditor-nested-model\"\n",
    )
    .unwrap();

    // Bundle-default legacy `[roles.cos]` is superseded by user `[agents.cos]` without conflict.
    fs::write(&bundle_cfg, "[roles.cos]\nmodel = \"bundle-legacy-cos\"\n").unwrap();
    fs::write(
        &cfg_path,
        concat!(
            "[models]\n",
            "default = \"base-model\"\n\n",
            "[agents.cos]\n",
            "bundle = \"bundles/cos\"\n",
            "[agents.cos.config.skills]\n",
            "paths = [\"/tmp/cos-skill\"]\n",
            "enforce_allowed_tools = true\n\n",
            "[agents.\"cos/inline-sub\".config]\n",
            "model = \"inline-sub-model\"\n",
            "timeout_secs = 45\n\n",
            "[roles.reviewer]\n",
            "model = \"legacy-reviewer-model\"\n",
        ),
    )
    .unwrap();

    for (role, expected_model, expected_label) in [
        ("cos", "cos-bundle-model", "[agents.cos.config]"),
        (
            "cos/workflow-auditor",
            "auditor-nested-model",
            "[agents.cos/workflow-auditor.config]",
        ),
        ("cos/inline-sub", "inline-sub-model", "[agents.cos/inline-sub.config]"),
        ("reviewer", "legacy-reviewer-model", "[roles.reviewer]"),
    ] {
        let mut cfg = ServerConfig::new(&db)
            .with_config_path(&cfg_path)
            .with_bundle_config_path(&bundle_cfg)
            .with_active_role(role)
            .with_builtin_plugin_roots([workspace_plugins_dir()]);
        cfg.port = 0;
        cfg.hot_reload = false;
        let srv = Box::pin(start_server(cfg)).await.expect("start server");
        let (st, raw, snap) = http_json(srv.addr(), "GET", "/api/settings", &[], None).await;
        assert_eq!(st, 200, "role={role}: {raw}");
        let model = find_field(&snap, "models.default");
        assert_eq!(model["source"], json!("role"), "role={role}");
        assert_eq!(model["sourceLabel"], json!(expected_label), "role={role}");
        assert_eq!(model["effectiveValue"], json!(expected_model), "role={role}");
        if role == "cos" {
            assert_eq!(
                find_field(&snap, "plugins.tool_policy.max_door")["effectiveValue"],
                json!("read")
            );
            assert_eq!(
                find_field(&snap, "skills.paths")["effectiveValue"],
                json!(["/tmp/cos-skill"])
            );
            assert_eq!(
                find_field(&snap, "skills.enforce_allowed_tools")["effectiveValue"],
                json!(true)
            );
        } else if role == "cos/inline-sub" {
            assert_eq!(
                find_field(&snap, "plugins.shell.timeout_secs")["effectiveValue"],
                json!(45)
            );
        }
        srv.shutdown().await;
    }

    // Same-file `[roles.cos]` + `[agents.cos]` conflict fails loudly on both live `GET /api/settings`
    // and server startup.
    let mut live_cfg = ServerConfig::new(&db)
        .with_config_path(&cfg_path)
        .with_active_role("cos")
        .with_builtin_plugin_roots([workspace_plugins_dir()]);
    live_cfg.port = 0;
    live_cfg.hot_reload = false;
    let srv = Box::pin(start_server(live_cfg)).await.expect("start server");
    fs::write(&cfg_path, "[roles.cos]\n[agents.cos]\n").unwrap();
    let (st, raw, _) = http_json(srv.addr(), "GET", "/api/settings", &[], None).await;
    assert_ne!(st, 200, "expected conflict error, got {raw}");
    assert!(raw.contains("conflicting agent definition"), "raw={raw}");
    srv.shutdown().await;

    let mut bad_cfg = ServerConfig::new(&db)
        .with_config_path(&cfg_path)
        .with_active_role("cos")
        .with_builtin_plugin_roots([workspace_plugins_dir()]);
    bad_cfg.port = 0;
    bad_cfg.hot_reload = false;
    let boot_err = match Box::pin(start_server(bad_cfg)).await {
        Ok(s) => {
            s.shutdown().await;
            panic!("expected start_server to reject conflicting [roles.cos] + [agents.cos]");
        }
        Err(e) => e,
    };
    assert!(boot_err.contains("conflicting agent definition"), "boot_err={boot_err}");
}

#[tokio::test]
async fn flywheel_health_http_auth_typed_body_multistore_and_live_plugin_host_run() {
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let sec_db = tmp.path().join("secondary.db");
    let _s1 = open_store_path(&db).expect("open primary store");
    let _s2 = open_store_path(&sec_db).expect("open secondary store");

    let check_script = tmp.path().join("health_check.sh");
    fs::write(
        &check_script,
        r#"#!/bin/sh
echo '{"schema_version":1,"suite_id":"ui-http-suite","kind":"static","status":"pass","metrics":[{"id":"edges","label":"Edges","value":1,"unit":"count","direction":"down","baseline":3,"target":0}],"violations":[]}'
"#,
    )
    .unwrap();
    let mut perms = fs::metadata(&check_script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&check_script, perms).unwrap();

    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        format!(
            r#"[plugins.flywheel]
enabled = true

[plugins.flywheel.health]
enabled = true

[[plugins.flywheel.health.suites]]
id = "ui-http-suite"
label = "UI HTTP Suite"
kind = "static"
gate = "blocking"
check_cmd = [{}]

[plugins.skills]
enabled = false

[plugins.tape]
enabled = false

[plugins.models]
enabled = false

[plugins.quota_guard]
enabled = false
"#,
            serde_json::to_string(&check_script.display().to_string()).unwrap()
        ),
    )
    .unwrap();

    let plugins_parent = workspace_plugins_dir();
    let fw_bin_candidates = [
        plugins_parent.join("flywheel/impromptu-flywheel"),
        std::env::current_exe()
            .ok()
            .and_then(|p| {
                p.ancestors()
                    .skip(1)
                    .take(6)
                    .map(|d| d.join("impromptu-flywheel"))
                    .find(|c| c.is_file())
            })
            .unwrap_or_default(),
    ];
    let fw_bin = fw_bin_candidates
        .into_iter()
        .find(|p| p.is_file())
        .map(|p| fs::canonicalize(&p).unwrap_or(p))
        .expect("locate impromptu-flywheel binary in runfiles");
    let fw_dir = tmp.path().join("builtin-flywheel");
    fs::create_dir_all(&fw_dir).unwrap();
    let fw_toml = fs::read_to_string(plugins_parent.join("flywheel/plugin.toml"))
        .unwrap()
        .replace(
            "cmd = [\"impromptu-flywheel\"]",
            &format!("cmd = [{}]", serde_json::to_string(&fw_bin.to_string_lossy()).unwrap()),
        );
    fs::write(fw_dir.join("plugin.toml"), fw_toml).unwrap();

    let store_plugin_dir = plugins_parent.join("store");
    let mut cfg = ServerConfig::new(&db)
        .with_store("secondary", &sec_db)
        .with_config_path(&cfg_path)
        .with_builtin_plugin_roots([fw_dir, store_plugin_dir]);
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = start_server(cfg).await.expect("start server");
    let addr = srv.addr();

    // Wait for PluginHost to boot `flywheel` as a live child process (`pid` present).
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let (st, _, state) = http_json(addr, "GET", "/api/state", &[], None).await;
        if st == 200
            && state["plugins"]
                .as_array()
                .is_some_and(|arr| {
                    arr.iter().any(|p| {
                        p["name"] == "flywheel"
                            && p["runtime"]["state"] == "running"
                            && p["runtime"]["pid"].is_number()
                    })
                })
        {
            break;
        }
        assert!(Instant::now() < deadline, "flywheel plugin never reached running state: {state}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // 1. Untrusted / agent callers rejected 403; bad fields rejected 400; unknown store 404.
    let (st_untrusted, raw_untrusted, _) = http_json(
        addr,
        "POST",
        "/api/flywheel/health/run",
        &[("x-impromptu-tainted", "1")],
        Some(json!({})),
    )
    .await;
    assert_eq!(st_untrusted, 403, "untrusted raw={raw_untrusted}");

    let (st_agent, _, _) = http_json(
        addr,
        "POST",
        "/api/flywheel/health/run",
        &[("x-impromptu-principal", "agent:worker1")],
        Some(json!({})),
    )
    .await;
    assert_eq!(st_agent, 403);

    let (st_bad_field, _, _) = http_json(
        addr,
        "POST",
        "/api/flywheel/health/run",
        &[],
        Some(json!({ "unexpected": 1 })),
    )
    .await;
    assert_eq!(st_bad_field, 400);

    let (st_unknown_store, _, _) = http_json(
        addr,
        "POST",
        "/api/flywheel/health/run?store=no_such_store",
        &[],
        Some(json!({})),
    )
    .await;
    assert_eq!(st_unknown_store, 404);

    // 2. Authorized human UI POST /api/flywheel/health/run succeeds 200 on real UI server (P1.1!).
    let (st_ok, raw_ok, res_ok) = http_json(
        addr,
        "POST",
        "/api/flywheel/health/run",
        &[],
        Some(json!({ "suite_id": "ui-http-suite", "force": true })),
    )
    .await;
    assert_eq!(st_ok, 200, "POST /api/flywheel/health/run failed: {raw_ok}");
    assert_eq!(res_ok["suites_run"], json!(1));
    assert_eq!(res_ok["failures"], json!(0));

    // 3. GET /api/flywheel/health reflects persisted snapshot on primary, while ?store=secondary stays pending.
    let (st_get1, _, get1) = http_json(addr, "GET", "/api/flywheel/health", &[], None).await;
    assert_eq!(st_get1, 200);
    assert_eq!(get1["suites"][0]["last_status"], json!("pass"));
    assert_eq!(get1["suites"][0]["history"].as_array().unwrap().len(), 1);

    let (st_get2, _, get2) = http_json(addr, "GET", "/api/flywheel/health?store=secondary", &[], None).await;
    assert_eq!(st_get2, 200);
    assert_eq!(get2["suites"][0]["last_status"], json!("pending"));

    // 4. POST /api/flywheel/health/run?store=secondary targets secondary store cleanly!
    let (st_sec_run, raw_sec, res_sec) = http_json(
        addr,
        "POST",
        "/api/flywheel/health/run?store=secondary",
        &[],
        Some(json!({ "suite_id": "ui-http-suite", "force": true })),
    )
    .await;
    assert_eq!(st_sec_run, 200, "secondary store health run failed: {raw_sec}");
    assert_eq!(res_sec["suites_run"], json!(1));

    let (st_get2_after, _, get2_after) =
        http_json(addr, "GET", "/api/flywheel/health?store=secondary", &[], None).await;
    assert_eq!(st_get2_after, 200);
    assert_eq!(get2_after["suites"][0]["last_status"], json!("pass"));

    srv.shutdown().await;
}

#[tokio::test]
async fn m0_4_settings_view_values_schema_split_and_etag() {
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let _store = open_store_path(&db).expect("open store");
    let cfg_path = tmp.path().join("config.toml");
    let original = concat!(
        "[ui]\n",
        "color_scheme = \"dark\"\n",
        "hot_reload = true\n",
        "theme = \"warm-paper\"\n",
        "\n",
        "[ui.feedback]\n",
        "channel = \"feedback\"\n",
        "\n",
        "[gemini]\n",
        "api_key = \"sk-view-secret-999\"\n",
        "\n",
        "[custom_extra]\n",
        "k = 1\n",
    );
    fs::write(&cfg_path, original).expect("write config.toml");

    let mut cfg = ServerConfig::new(&db)
        .with_config_path(&cfg_path)
        .with_builtin_plugin_roots([workspace_plugins_dir()])
        .with_cli_override("ui.port", json!(7711), "--ui-port");
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = Box::pin(start_server(cfg)).await.expect("start server");
    let addr = srv.addr();

    let etag_of = |headers: &str, label: &str| -> String {
        headers
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.trim().eq_ignore_ascii_case("etag").then(|| v.trim().to_string())
            })
            .unwrap_or_else(|| panic!("missing ETag on {label}:\n{headers}"))
    };

    // 1. Default and ?view=all return identical full snapshot + ETag.
    let r_def = raw_http(addr, "GET", "/api/settings", &[], None).await;
    let r_all = raw_http(addr, "GET", "/api/settings?view=all", &[], None).await;
    assert_eq!(r_def.status, 200);
    assert_eq!(r_all.status, 200);
    assert_eq!(r_def.body(), r_all.body());
    let et_all = etag_of(&r_def.headers, "default");
    assert_eq!(et_all, etag_of(&r_all.headers, "view=all"));
    let full: Value = serde_json::from_str(r_def.body()).expect("full json");

    // 2. ?view=values is compact (< 8 KiB), omits schema/sections, never leaks secrets,
    //    and preserves overrides, CLI lock metadata, unmodeledSections, and explicit defaults.
    let r_val = raw_http(addr, "GET", "/api/settings?view=values", &[], None).await;
    assert_eq!(r_val.status, 200);
    let val_raw = r_val.body();
    assert!(
        val_raw.len() < 8192,
        "expected ?view=values < 8 KiB, got {} bytes",
        val_raw.len()
    );
    assert!(!val_raw.contains("sk-view-secret"), "secret leaked in ?view=values");
    let et_val = etag_of(&r_val.headers, "view=values");
    let val: Value = serde_json::from_str(val_raw).expect("values json");
    assert_eq!(val["view"], json!("values"));
    assert!(val.get("sections").is_none(), "values must omit sections");
    assert_eq!(val["file"]["baseHash"], full["file"]["baseHash"]);
    assert_eq!(val["values"]["ui"]["color_scheme"], json!("dark"));
    assert_eq!(val["values"]["ui"]["theme"], json!("warm-paper"));
    assert_eq!(val["values"]["ui.feedback"]["channel"], json!("feedback"));
    assert_eq!(val["meta"]["ui.port"]["source"], json!("cli"));
    assert_eq!(val["meta"]["ui.port"]["locked"], json!(true));
    assert_eq!(val["meta"]["ui.port"]["sourceLabel"], json!("--ui-port"));
    assert_eq!(val["meta"]["gemini.api_key"]["secretState"]["configured"], json!(true));
    assert_eq!(val["unmodeledSections"], json!(["custom_extra"]));
    assert!(
        val["userDefaults"].as_array().is_some_and(|a| !a.is_empty()),
        "explicit-default ui.hot_reload should be tracked in userDefaults: {val}"
    );

    // 3. ?view=schema carries static catalog + matching schemaHash, zero live values/secrets.
    let r_sch = raw_http(addr, "GET", "/api/settings?view=schema", &[], None).await;
    assert_eq!(r_sch.status, 200);
    let sch_raw = r_sch.body();
    assert!(!sch_raw.contains("sk-view-secret"), "secret leaked in ?view=schema");
    assert!(!sch_raw.contains("\"effectiveValue\""), "schema must strip effectiveValue");
    assert!(!sch_raw.contains("\"userValue\""), "schema must strip userValue");
    assert!(!sch_raw.contains("\"secretState\""), "schema must strip secretState");
    let et_sch = etag_of(&r_sch.headers, "view=schema");
    let sch: Value = serde_json::from_str(sch_raw).expect("schema json");
    assert_eq!(sch["view"], json!("schema"));
    assert_eq!(sch["schemaHash"], val["schemaHash"]);
    assert_eq!(
        sch["sections"].as_array().unwrap().len(),
        full["sections"].as_array().unwrap().len()
    );
    assert_eq!(find_field(&sch, "gemini.api_key")["secret"], json!(true));
    assert_ne!(et_all, et_val);
    assert_ne!(et_all, et_sch);
    assert_ne!(et_val, et_sch);

    // 4. All three views return 304 on matching If-None-Match; invalid ?view returns 400.
    for (path, et) in [
        ("/api/settings", et_all.as_str()),
        ("/api/settings?view=all", et_all.as_str()),
        ("/api/settings?view=values", et_val.as_str()),
        ("/api/settings?view=schema", et_sch.as_str()),
    ] {
        let r304 = raw_http(addr, "GET", path, &[("If-None-Match", et)], None).await;
        assert_eq!(r304.status, 304, "expected 304 for {path}");
    }
    let r_head = raw_http(addr, "HEAD", "/api/settings?view=values", &[], None).await;
    assert_eq!(r_head.status, 200);
    assert!(r_head.body().is_empty());
    let r_bad = raw_http(addr, "GET", "/api/settings?view=bogus", &[], None).await;
    assert_eq!(r_bad.status, 400);

    // 5. PATCH bumps default + values ETags while ?view=schema stays 304!
    let base_hash = full["file"]["baseHash"].as_str().unwrap().to_string();
    let (st_p, raw_p, _) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "clientOpId": "op-m04-1",
            "baseHash": base_hash,
            "ops": [{ "op": "set", "path": "ui.color_scheme", "value": "light" }]
        })),
    )
    .await;
    assert_eq!(st_p, 200, "PATCH failed: {raw_p}");
    let r_val2 = raw_http(addr, "GET", "/api/settings?view=values", &[("If-None-Match", &et_val)], None).await;
    assert_eq!(r_val2.status, 200);
    assert_ne!(etag_of(&r_val2.headers, "view=values after patch"), et_val);
    let val2: Value = serde_json::from_str(r_val2.body()).expect("values2 json");
    assert_eq!(val2["values"]["ui"]["color_scheme"], json!("light"));
    let r_all2 = raw_http(addr, "GET", "/api/settings", &[("If-None-Match", &et_all)], None).await;
    assert_eq!(r_all2.status, 200);
    let r_sch2 = raw_http(addr, "GET", "/api/settings?view=schema", &[("If-None-Match", &et_sch)], None).await;
    assert_eq!(r_sch2.status, 304, "schema ETag must remain 304 across value PATCH");

    srv.shutdown().await;
}

#[tokio::test]
async fn k1_plugin_shortcuts_discovery_trust_gating_settings_and_legacy_compat() {
    use impromptu_services::shortcuts::legacy_shortcut_migration_ops;
    use std::collections::BTreeSet;

    let dir = TempDir::new().unwrap();
    let db = dir.path().join("store.db");
    let cfg_path = dir.path().join("config.toml");
    let store = open_store_path(&db).expect("open store");

    let builtins = dir.path().join("builtins");
    let ext_root = dir.path().join("ext_plugins");
    let repo_root = dir.path().join("repo/.impromptu/plugins");

    let write_plugin = |root: &std::path::Path, name: &str, toml: &str, files: &[(&str, &str)]| {
        let pdir = root.join(name);
        fs::create_dir_all(&pdir).unwrap();
        fs::write(pdir.join("plugin.toml"), toml).unwrap();
        for (rel, body) in files {
            let fp = pdir.join(rel);
            fs::create_dir_all(fp.parent().unwrap()).unwrap();
            fs::write(fp, body).unwrap();
        }
        pdir
    };

    // 1P `workbench` (embedded + boot.js) owns `Mod+Shift+p` and `Mod+p`.
    static WB_ASSETS: &[(&str, &[u8])] = &[
        (
            "plugin.toml",
            br#"name = "workbench"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-workbench"]
[ui]
entry = "ui/dist/index.js"
[[ui.shortcuts]]
command = "workbench.omnibox.focus"
chord = "Mod+Shift+p"
title = "Browse omnibox"
[[ui.shortcuts]]
command = "workbench.omnibox.input"
chord = "Mod+p"
title = "Focus omnibox"
[[ui.shortcuts]]
command = "workbench.view.settings"
chord = ""
title = "Open Settings"
"#,
        ),
        ("ui/dist/index.js", b"export function register() {}\n"),
        ("ui/dist/boot.js", b"export const boot = true;\n"),
    ];

    // 1P `views` owns nav view-slot shortcuts (Mod+1, unbound slot 10) + one-way command +
    // malformed entries that runtime discovery must isolate to warnings.
    let views_dir = write_plugin(
        &builtins,
        "views",
        r#"name = "views"
version = "0.1.0"
rpc_version = 1
cmd = ["true"]
[ui]
entry = "ui/dist/index.js"
[[ui.commands]]
id = "views.delete_class"
title = "Delete view class"
door = "one_way"
[[ui.shortcuts]]
command = "views.switch_slot_1"
chord = "Mod+1"
when = "!focus.capture && !(focus.layer in ['modal', 'confirm'])"
title = "View slot 1"
[[ui.shortcuts]]
command = "views.switch_slot_10"
chord = ""
title = "View slot 10"
[[ui.shortcuts]]
command = "views.jump"
chord = "g v"
title = "Jump views"
[[ui.shortcuts]]
command = "views.lose_to_wb"
chord = "Mod+Shift+p"
[[ui.shortcuts]]
command = "workbench.hijack"
chord = "Alt+9"
[[ui.shortcuts]]
command = "views.bad_field"
chord = "Alt+8"
unknown_key = true
"#,
        &[("ui/dist/index.js", "export const v = 1;\n")],
    );

    // 1P `alpha` claims page `shared` (beating Ring 2 `notes`) and `j` scoped to `alpha`.
    let alpha_dir = write_plugin(
        &builtins,
        "alpha",
        r#"name = "alpha"
version = "0.1.0"
rpc_version = 1
cmd = ["true"]
[ui]
entry = "ui/dist/index.js"
[[ui.pages]]
id = "shared"
title = "Shared"
description = "Shared 1P page"
icon = "code"
aria_label = "Shared"
widget = "alpha.main"
[[ui.shortcuts]]
command = "alpha.next"
chord = "j"
when = "view.id == 'alpha'"
title = "Next alpha"
door = "read"
[[ui.shortcuts]]
command = "alpha.lose_to_wb"
chord = "Mod+p"
[[ui.shortcuts]]
command = "alpha.beat_zeta"
chord = "Alt+7"
"#,
        &[("ui/dist/index.js", "export const a = 1;\n")],
    );

    // 1P `zeta` (manifest-only shortcuts, no ui/dist) loses `Alt+7` to `alpha`, keeps `Alt+6`.
    let zeta_dir = write_plugin(
        &builtins,
        "zeta",
        r#"name = "zeta"
version = "0.1.0"
rpc_version = 1
cmd = ["true"]
[ui]
[[ui.shortcuts]]
command = "zeta.lose_to_alpha"
chord = "Alt+7"
[[ui.shortcuts]]
command = "zeta.keep"
chord = "Alt+6"
"#,
        &[],
    );

    // 1P `disabled_plug` starts disabled via `[plugins].disabled` with a preserved override.
    let disabled_dir = write_plugin(
        &builtins,
        "disabled-plug",
        r#"name = "disabled-plug"
version = "0.1.0"
rpc_version = 1
cmd = ["true"]
[ui]
entry = "ui/dist/index.js"
[[ui.shortcuts]]
command = "disabled-plug.open"
chord = "Alt+5"
"#,
        &[("ui/dist/index.js", "export const d = 1;\n")],
    );

    // Ring 2 `notes` (granted `widgets`): keeps `view.id == 'notes'` and `pane.kind == 'notes.card'`,
    // drops unscoped global, `|| true` escape, and `view.id == 'shared'` (page lost to 1P `alpha`).
    let notes_dir = write_plugin(
        &ext_root,
        "notes",
        r#"name = "notes"
version = "0.1.0"
rpc_version = 1
cmd = ["true"]
[ui]
[[ui.blocks]]
kind = "notes.card"
title = "Notes Card"
[[ui.blocks.representations]]
paradigm = "imp.frame@1"
min_version = 1
max_version = 1
offline = "online_only"
entry = "ui/dist/page.js"
[[ui.pages]]
id = "notes"
title = "Notes"
description = "Notes page"
icon = "file-text"
aria_label = "Notes"
mode = "frame"
frame_entry = "ui/dist/page.js"
[[ui.pages]]
id = "shared"
title = "Colliding Shared"
description = "Loses to 1P alpha"
icon = "file-text"
aria_label = "Shared"
mode = "frame"
frame_entry = "ui/dist/page.js"
[[ui.shortcuts]]
command = "notes.new"
chord = "n"
when = "view.id == 'notes'"
[[ui.shortcuts]]
command = "notes.pin"
chord = "Mod+Shift+k"
when = "pane.kind == 'notes.card'"
[[ui.shortcuts]]
command = "notes.global_drop"
chord = "Mod+Shift+g"
[[ui.shortcuts]]
command = "notes.escape_drop"
chord = "Mod+Shift+e"
when = "view.id == 'notes' || true"
[[ui.shortcuts]]
command = "notes.lost_page_drop"
chord = "Mod+Shift+l"
when = "view.id == 'shared'"
"#,
        &[("ui/dist/page.js", "export const n = 1;\n")],
    );

    // Ring 3b/tainted `repo_card` under `.impromptu/plugins`: all shortcuts stripped fail-closed.
    let repo_dir = write_plugin(
        &repo_root,
        "repo_card",
        r#"name = "repo_card"
version = "0.1.0"
rpc_version = 1
cmd = ["true"]
[ui]
[[ui.blocks]]
kind = "repo_card.preview"
title = "Repo Preview"
[[ui.blocks.representations]]
paradigm = "imp.view@1"
min_version = 1
max_version = 1
offline = "snapshot"
[[ui.shortcuts]]
command = "repo_card.sneaky"
chord = "x"
when = "pane.kind == 'repo_card.preview'"
"#,
        &[],
    );

    // 1P `plain` with no `[[ui.shortcuts]]` omits `shortcuts` key on the wire.
    let plain_dir = write_plugin(
        &builtins,
        "plain",
        "name = \"plain\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"true\"]\n[ui]\nentry = \"ui/dist/index.js\"\n",
        &[("ui/dist/index.js", "export const p = 1;\n")],
    );

    let initial_cfg = concat!(
        "[plugins]\n",
        "disabled = [\"disabled-plug\"]\n",
        "\n",
        "[plugins.notes]\n",
        "allow = [\"widgets\"]\n",
        "\n",
        "[plugins.repo_card]\n",
        "allow = [\"widgets\"]\n",
        "\n",
        "[ui.shortcuts]\n",
        "toggle_omni = \"Mod+Shift+o\"\n",
        "\n",
        "[ui.shortcuts.bindings]\n",
        "\"layout.switch_view_2\" = \"\"\n",
        "\"omnibox.focus\" = \"Alt+p\"\n",
        "\n",
        "# keep disabled-plug comment\n",
        "[ui.shortcuts.plugins.disabled-plug]\n",
        "\"disabled_plug.open\" = \"Alt+1\"\n",
        "\n",
        "# keep ghost comment\n",
        "[ui.shortcuts.plugins.ghost]\n",
        "\"ghost.old\" = \"Alt+1\"\n",
        "api_key = \"sk-ghost-secret-123\"\n",
    );
    fs::write(&cfg_path, initial_cfg).unwrap();

    let mut cfg = ServerConfig::new(&db)
        .with_config_path(&cfg_path)
        .with_builtin_plugin_roots([views_dir, alpha_dir, zeta_dir, disabled_dir, plain_dir])
        .with_embedded_plugin_assets([impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "workbench",
            assets: WB_ASSETS,
        }]);
    cfg.plugin_roots = vec![notes_dir, repo_dir];
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = Box::pin(start_server(cfg)).await.expect("start server");
    let addr = srv.addr();

    // 1. `GET /api/mvp/plugins` and inline `#imp-mvp-plugins` project identical filtered shortcuts.
    let (st_mvp, _, mvp) = http_json(addr, "GET", "/api/mvp/plugins", &[], None).await;
    assert_eq!(st_mvp, 200, "mvp={mvp}");
    let cmds_of = |payload: &Value, name: &str| -> Vec<String> {
        payload["enabled"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name)
            .unwrap_or_else(|| panic!("missing plugin {name} in {payload}"))
            .get("shortcuts")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|s| s["command"].as_str().unwrap().to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    assert_eq!(
        cmds_of(&mvp, "workbench"),
        vec!["workbench.omnibox.focus", "workbench.omnibox.input", "workbench.view.settings"]
    );
    assert_eq!(
        cmds_of(&mvp, "views"),
        vec!["views.switch_slot_1", "views.switch_slot_10", "views.jump"]
    );
    assert_eq!(cmds_of(&mvp, "alpha"), vec!["alpha.next", "alpha.beat_zeta"]);
    assert_eq!(cmds_of(&mvp, "zeta"), vec!["zeta.keep"]);
    assert_eq!(cmds_of(&mvp, "notes"), vec!["notes.new", "notes.pin"]);
    let enabled = mvp["enabled"].as_array().unwrap();
    let repo_entry = enabled.iter().find(|p| p["name"] == "repo_card").expect("repo_card");
    assert_eq!(repo_entry["ring"], json!("ring3b"));
    assert!(repo_entry.get("shortcuts").is_none(), "ring3b shortcuts must be stripped");
    let plain_entry = enabled.iter().find(|p| p["name"] == "plain").expect("plain");
    assert!(plain_entry.get("shortcuts").is_none(), "empty shortcuts omitted");
    assert!(!enabled.iter().any(|p| p["name"] == "disabled-plug"));

    let alpha_next = &enabled.iter().find(|p| p["name"] == "alpha").unwrap()["shortcuts"][0];
    assert_eq!(alpha_next["when"], json!("view.id == 'alpha'"));
    assert_eq!(
        alpha_next["effectiveWhen"],
        json!("view.id == 'alpha' && !focus.editable && !focus.capture && !overlay.open")
    );

    let root_html = raw_http(addr, "GET", "/", &[], None).await;
    assert_eq!(root_html.status, 200);
    let html = root_html.body();
    let marker = "id=\"imp-mvp-plugins\"";
    let start = html.find(marker).expect("inline #imp-mvp-plugins");
    let gt = html[start..].find('>').unwrap() + start + 1;
    let end = html[gt..].find("</script>").unwrap() + gt;
    let inline_mvp: Value = serde_json::from_str(&html[gt..end]).expect("parse #imp-mvp-plugins");
    assert_eq!(cmds_of(&inline_mvp, "views"), cmds_of(&mvp, "views"));
    assert_eq!(cmds_of(&inline_mvp, "notes"), cmds_of(&mvp, "notes"));

    // 2. `GET /api/settings`: `SettingOwner::plugin`, legacy read projection, inactive overrides,
    //    secret scrubbing, and `unmodeledSections` for uninstalled `ghost`.
    let (st0, raw0, snap0) = http_json(addr, "GET", "/api/settings", &[], None).await;
    assert_eq!(st0, 200, "raw0={raw0}");
    assert!(!raw0.contains("sk-ghost-secret-123"), "secret leaked in /api/settings");
    assert_eq!(find_field(&snap0, "ui.shortcuts.chord_timeout_ms")["defaultValue"], json!(1500));
    let views_field = find_field(&snap0, "ui.shortcuts.plugins.views");
    assert_eq!(views_field["owner"]["kind"], json!("plugin"));
    assert_eq!(views_field["owner"]["id"], json!("views"));
    assert_eq!(views_field["effectiveValue"], json!({ "views.switch_slot_2": "" }));
    assert_eq!(views_field["modified"], json!(false));
    let wb_field = find_field(&snap0, "ui.shortcuts.plugins.workbench");
    assert_eq!(wb_field["owner"]["kind"], json!("plugin"));
    assert_eq!(
        wb_field["effectiveValue"],
        json!({
            "workbench.omnibox.focus": "Mod+Shift+o",
            "workbench.omnibox.input": "Alt+p"
        })
    );
    assert_eq!(snap0["unmodeledSections"], json!(["ui.shortcuts.plugins.ghost"]));
    let inactive = snap0["inactiveShortcutOverrides"].as_array().expect("inactive");
    assert_eq!(inactive.len(), 2);
    assert_eq!(inactive[0]["plugin"], json!("disabled-plug"));
    assert_eq!(inactive[0]["reason"], json!("disabled"));
    assert_eq!(inactive[1]["plugin"], json!("ghost"));
    assert_eq!(inactive[1]["reason"], json!("not_installed"));
    assert_eq!(inactive[1]["overrides"]["api_key"], json!("[REDACTED]"));

    let r_val0 = raw_http(addr, "GET", "/api/settings?view=values", &[], None).await;
    assert_eq!(r_val0.status, 200);
    assert!(!r_val0.body().contains("sk-ghost-secret-123"));
    let val0: Value = serde_json::from_str(r_val0.body()).unwrap();
    assert_eq!(val0["inactiveShortcutOverrides"].as_array().unwrap().len(), 2);
    let r_sch0 = raw_http(addr, "GET", "/api/settings?view=schema", &[], None).await;
    assert_eq!(r_sch0.status, 200);
    let sch_etag = header_value(&r_sch0.headers, "etag").expect("schema etag");

    let mut base = snap0["file"]["baseHash"].as_str().unwrap().to_string();

    // 3. `validateOnly` conflict diagnostics (0 disk writes).
    let reject_cases = [
        (
            "E_SACRED_SHORTCUT",
            json!([{ "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot_10\"", "value": "Mod+0" }]),
        ),
        (
            "E_BARE_ONE_WAY",
            json!([{ "op": "set", "path": "ui.shortcuts.plugins.views.\"views.delete_class\"", "value": "d" }]),
        ),
        (
            "E_NAMESPACE_VIOLATION",
            json!([{ "op": "set", "path": "ui.shortcuts.plugins.views.\"alpha.next\"", "value": "Alt+2" }]),
        ),
        (
            "E_DUPLICATE_CHORD",
            json!([
                { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot_10\"", "value": "Mod+," },
                { "op": "set", "path": "ui.shortcuts.plugins.alpha.\"alpha.open\"", "value": "Mod+Comma" }
            ]),
        ),
        (
            "E_PREFIX_SHADOW",
            json!([{ "op": "set", "path": "ui.shortcuts.plugins.alpha.\"alpha.go\"", "value": "g" }]),
        ),
    ];
    for (expected_code, ops) in reject_cases {
        let (st, _, body) = http_json(
            addr,
            "PATCH",
            "/api/settings",
            &[],
            Some(json!({ "baseHash": base, "validateOnly": true, "ops": ops })),
        )
        .await;
        assert_eq!(st, 400, "{expected_code}: {body}");
        assert_eq!(body["code"], json!("E_SETTING_INVALID"));
        assert_eq!(body["diagnostics"][0]["detailCode"], json!(expected_code), "{body}");
        assert_eq!(fs::read_to_string(&cfg_path).unwrap(), initial_cfg);
    }

    // `validateOnly` user-over-default collision returns 200 + `W_USER_SHADOWED_DEFAULT`, 0 writes.
    let (st_vo, _, vo) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": base,
            "validateOnly": true,
            "ops": [
                { "op": "set", "path": "ui.shortcuts.plugins.alpha.\"alpha.steal\"", "value": "Alt+6" },
                { "op": "set", "path": "ui.shortcuts.plugins.alpha.\"alpha.shared_l\"", "value": "Mod+Shift+l" }
            ]
        })),
    )
    .await;
    assert_eq!(st_vo, 200, "vo={vo}");
    assert_eq!(vo["wrote"], json!(false));
    assert_eq!(vo["validatedOnly"], json!(true));
    assert!(vo["warnings"].as_array().unwrap().iter().any(|w| {
        w["code"] == "W_USER_SHADOWED_DEFAULT" && w["existingCommand"] == "zeta.keep"
    }), "vo={vo}");
    assert!(!vo["warnings"].as_array().unwrap().iter().any(|w| {
        w["existingCommand"] == "notes.lost_page_drop"
    }), "lost-page Ring 2 shortcut must not shadow: {vo}");
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), initial_cfg);

    // 4. Write sparse string, array, structured override, `chord_timeout_ms`, and `Alt+1`
    //    (does NOT collide with disabled `disabled-plug` or uninstalled `ghost`).
    let (st_w, _, w1) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": base,
            "ops": [
                { "op": "set", "path": "ui.shortcuts.chord_timeout_ms", "value": "none" },
                { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot_1\"", "value": "Alt+1" },
                { "op": "set", "path": "ui.shortcuts.plugins.alpha.\"alpha.open\"", "value": "Alt+2" },
                { "op": "set", "path": "ui.shortcuts.plugins.alpha.\"alpha.multi\"", "value": ["Alt+3", "Alt+4"] },
                { "op": "set", "path": "ui.shortcuts.plugins.alpha.\"alpha.scoped\"", "value": { "chord": "Mod+,", "when": "view.id == 'alpha'", "platform": "mac" } },
                { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot_10\"", "value": [] }
            ]
        })),
    )
    .await;
    assert_eq!(st_w, 200, "w1={w1}");
    base = w1["file"]["baseHash"].as_str().unwrap().to_string();
    // Back-projection into legacy `ui.shortcuts.bindings.effectiveValue` for pre-K2 callers.
    assert_eq!(
        find_field(&w1, "ui.shortcuts.bindings")["effectiveValue"]["layout.switch_view_1"],
        json!("Alt+1")
    );
    // `views.switch_slot_10 = []` normalized to `""` and pruned (matches default-unbound).
    let on_disk = fs::read_to_string(&cfg_path).unwrap();
    assert!(!on_disk.contains("views.switch_slot_10"), "default-unbound should prune:\n{on_disk}");
    assert!(on_disk.contains("# keep disabled-plug comment"), "{on_disk}");
    assert!(on_disk.contains("# keep ghost comment"), "{on_disk}");
    assert!(on_disk.contains("Mod+Comma"), "structured chord canonicalized:\n{on_disk}");
    // `?view=schema` stays 304 across shortcut override PATCH.
    let r_sch1 = raw_http(addr, "GET", "/api/settings?view=schema", &[("If-None-Match", &sch_etag)], None).await;
    assert_eq!(r_sch1.status, 304);

    // 5. Atomic cross-plugin swap (`Alt+1` <-> `Alt+2`) succeeds in one PATCH.
    let (st_sw, _, sw) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": base,
            "ops": [
                { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot_1\"", "value": "Alt+2" },
                { "op": "set", "path": "ui.shortcuts.plugins.alpha.\"alpha.open\"", "value": "Alt+1" }
            ]
        })),
    )
    .await;
    assert_eq!(st_sw, 200, "sw={sw}");
    base = sw["file"]["baseHash"].as_str().unwrap().to_string();

    // 6. Re-enabling `disabled-plug` while `alpha.open` holds `Alt+1` fails closed; freeing `Alt+1`
    //    and setting `views.switch_slot_1` back to default `Mod+1` prunes `views` and re-applies
    //    `disabled-plug`'s preserved override + `[[ui.shortcuts]]`.
    let (st_re_bad, _, re_bad) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": base,
            "ops": [{ "op": "unset", "path": "plugins.disabled" }]
        })),
    )
    .await;
    assert_eq!(st_re_bad, 400, "re_bad={re_bad}");
    assert_eq!(re_bad["diagnostics"][0]["detailCode"], json!("E_DUPLICATE_CHORD"));

    let (st_re_ok, _, re_ok) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": base,
            "ops": [
                { "op": "unset", "path": "ui.shortcuts.plugins.alpha.\"alpha.open\"" },
                { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot_1\"", "value": "mod+1" },
                { "op": "unset", "path": "plugins.disabled" }
            ]
        })),
    )
    .await;
    assert_eq!(st_re_ok, 200, "re_ok={re_ok}");
    base = re_ok["file"]["baseHash"].as_str().unwrap().to_string();
    assert!(!fs::read_to_string(&cfg_path).unwrap().contains("views.switch_slot_1"));
    assert_eq!(
        find_field(&re_ok, "ui.shortcuts.bindings")["effectiveValue"]["disabled_plug.open"],
        json!("Alt+1")
    );
    assert_eq!(re_ok["inactiveShortcutOverrides"].as_array().unwrap().len(), 1);
    let (st_mvp2, _, mvp2) = http_json(addr, "GET", "/api/mvp/plugins", &[], None).await;
    assert_eq!(st_mvp2, 200);
    assert_eq!(cmds_of(&mvp2, "disabled-plug"), vec!["disabled-plug.open"]);

    // 7. Uninstalled `ghost`: `set` rejected (`E_SETTING_UNKNOWN`), `unset` clears it cleanly.
    let (st_gs, _, gs) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": base,
            "ops": [{ "op": "set", "path": "ui.shortcuts.plugins.ghost.\"ghost.new\"", "value": "Alt+9" }]
        })),
    )
    .await;
    assert_eq!(st_gs, 400);
    assert_eq!(gs["code"], json!("E_SETTING_UNKNOWN"));
    let (st_gu, _, gu) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({
            "baseHash": base,
            "ops": [{ "op": "unset", "path": "ui.shortcuts.plugins.ghost" }]
        })),
    )
    .await;
    assert_eq!(st_gu, 200, "gu={gu}");
    assert!(gu.get("inactiveShortcutOverrides").is_none(), "gu={gu}");
    assert_eq!(gu["unmodeledSections"], json!([]));
    let after_ghost = fs::read_to_string(&cfg_path).unwrap();
    assert!(!after_ghost.contains("ghost.old") && !after_ghost.contains("sk-ghost-secret-123"));
    assert!(after_ghost.contains("# keep ghost comment"));
    base = gu["file"]["baseHash"].as_str().unwrap().to_string();

    // 8. One-shot atomic legacy migration round-trip via `legacy_shortcut_migration_ops`.
    let (_, raw_json) =
        impromptu_services::settings_patch::parse_user_config_toml(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    let known: BTreeSet<String> = ["workbench", "views", "alpha", "zeta", "disabled-plug", "notes", "plain"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let mig_ops = legacy_shortcut_migration_ops(
        raw_json["ui"]["shortcuts"].as_object().unwrap(),
        &known,
    );
    let (st_m, _, mig_res) = http_json(
        addr,
        "PATCH",
        "/api/settings",
        &[],
        Some(json!({ "baseHash": base, "ops": mig_ops })),
    )
    .await;
    assert_eq!(st_m, 200, "mig_res={mig_res}");
    assert_eq!(
        find_field(&mig_res, "ui.shortcuts.plugins.views")["userValue"],
        json!({ "views.switch_slot_2": "" })
    );
    assert_eq!(
        find_field(&mig_res, "ui.shortcuts.plugins.workbench")["userValue"],
        json!({
            "workbench.omnibox.focus": "Mod+Shift+o",
            "workbench.omnibox.input": "Alt+p"
        })
    );
    assert!(
        !mig_res
            .get("warnings")
            .and_then(Value::as_array)
            .is_some_and(|ws| ws.iter().any(|w| w["code"] == "W_LEGACY_KEY")),
        "legacy warnings should clear after migration: {mig_res}"
    );
    let events = store.events_since(0, Some(64)).unwrap();
    assert!(events.iter().any(|e| e.kind == "config.updated"));
    base = mig_res["file"]["baseHash"].as_str().unwrap().to_string();

    // 9. Wholesale `switch_slot` unbind (native `""`/`[]`/platform-scoped, same-batch, table-level,
    //    or legacy `layout.switch_view = ""`) blocks default-pruning of `views.switch_slot_1 = Mod+1`
    //    until unset, while legacy-bound default-unbound `views.switch_slot_10 = ""` is preserved.
    let patch_ok = |b: &str, ops: Value| {
        let cur = b.to_string();
        async move {
            let (st, _, body) = http_json(
                addr,
                "PATCH",
                "/api/settings",
                &[],
                Some(json!({ "baseHash": cur, "ops": ops })),
            )
            .await;
            assert_eq!(st, 200, "ops={ops} body={body}");
            body
        }
    };
    let r = patch_ok(
        &base,
        json!([{ "op": "set", "path": "ui.shortcuts.plugins.views", "value": { "views.switch_slot": "" } }]),
    )
    .await;
    base = r["file"]["baseHash"].as_str().unwrap().to_string();

    // 9a/9b: Leaf set of default `mod+1` is kept & canonicalized; default-unbound slot 10 `""` still prunes.
    let r = patch_ok(
        &base,
        json!([
            { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot_1\"", "value": "mod+1" },
            { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot_10\"", "value": "" }
        ]),
    )
    .await;
    base = r["file"]["baseHash"].as_str().unwrap().to_string();
    assert_eq!(
        find_field(&r, "ui.shortcuts.plugins.views")["userValue"],
        json!({ "views.switch_slot": "", "views.switch_slot_1": "Mod+1" })
    );
    assert!(fs::read_to_string(&cfg_path).unwrap().contains("views.switch_slot_1"));

    // 9c: Same-batch unset of wholesale unbind (even after leaf set) resumes default-pruning.
    let r = patch_ok(
        &base,
        json!([
            { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot_1\"", "value": "Mod+1" },
            { "op": "unset", "path": "ui.shortcuts.plugins.views.\"views.switch_slot\"" }
        ]),
    )
    .await;
    base = r["file"]["baseHash"].as_str().unwrap().to_string();
    assert!(!fs::read_to_string(&cfg_path).unwrap().contains("views.switch_slot_1"));

    // 9d: Same-batch leaf set before wholesale `[]` keeps `Mod+1` and normalizes `[]` -> `""`.
    let r = patch_ok(
        &base,
        json!([
            { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot_1\"", "value": "Mod+1" },
            { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot\"", "value": [] }
        ]),
    )
    .await;
    base = r["file"]["baseHash"].as_str().unwrap().to_string();
    assert_eq!(
        find_field(&r, "ui.shortcuts.plugins.views")["userValue"],
        json!({ "views.switch_slot": "", "views.switch_slot_1": "Mod+1" })
    );

    // 9e: Whole-table set (segs.len() == 4) keeps `Mod+1` with wholesale `[]`, prunes when dropped.
    let r = patch_ok(
        &base,
        json!([{
            "op": "set",
            "path": "ui.shortcuts.plugins.views",
            "value": { "views.switch_slot": [], "views.switch_slot_1": "mod+1" }
        }]),
    )
    .await;
    base = r["file"]["baseHash"].as_str().unwrap().to_string();
    assert_eq!(
        find_field(&r, "ui.shortcuts.plugins.views")["userValue"],
        json!({ "views.switch_slot": "", "views.switch_slot_1": "Mod+1" })
    );
    let r = patch_ok(
        &base,
        json!([{
            "op": "set",
            "path": "ui.shortcuts.plugins.views",
            "value": { "views.switch_slot_1": "Mod+1" }
        }]),
    )
    .await;
    base = r["file"]["baseHash"].as_str().unwrap().to_string();
    assert!(!fs::read_to_string(&cfg_path).unwrap().contains("views.switch_slot_1"));

    // 9f: Platform-scoped wholesale unbind also preserves explicit default `Mod+1`.
    let r = patch_ok(
        &base,
        json!([
            { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot\"", "value": { "chord": "", "platform": "mac" } },
            { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot_1\"", "value": "Mod+1" }
        ]),
    )
    .await;
    base = r["file"]["baseHash"].as_str().unwrap().to_string();
    assert_eq!(
        find_field(&r, "ui.shortcuts.plugins.views")["userValue"]["views.switch_slot_1"],
        json!("Mod+1")
    );

    // 9g: Legacy `layout.switch_view = ""` + `layout.switch_view_10 = "Alt+0"` preserve both
    //     `views.switch_slot_1 = "Mod+1"` and `views.switch_slot_10 = ""` (leaf & table sets).
    let r = patch_ok(
        &base,
        json!([
            { "op": "unset", "path": "ui.shortcuts.plugins.views" },
            { "op": "set", "path": "ui.shortcuts.bindings.\"layout.switch_view\"", "value": "" },
            { "op": "set", "path": "ui.shortcuts.bindings.\"layout.switch_view_10\"", "value": "Alt+0" }
        ]),
    )
    .await;
    base = r["file"]["baseHash"].as_str().unwrap().to_string();
    let r = patch_ok(
        &base,
        json!([
            { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot_1\"", "value": "Mod+1" },
            { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot_10\"", "value": "" }
        ]),
    )
    .await;
    base = r["file"]["baseHash"].as_str().unwrap().to_string();
    assert_eq!(
        find_field(&r, "ui.shortcuts.plugins.views")["userValue"],
        json!({ "views.switch_slot_1": "Mod+1", "views.switch_slot_10": "" })
    );
    let r = patch_ok(
        &base,
        json!([{
            "op": "set",
            "path": "ui.shortcuts.plugins.views",
            "value": { "views.switch_slot_1": "Mod+1", "views.switch_slot_10": "" }
        }]),
    )
    .await;
    base = r["file"]["baseHash"].as_str().unwrap().to_string();
    assert_eq!(
        find_field(&r, "ui.shortcuts.plugins.views")["userValue"],
        json!({ "views.switch_slot_1": "Mod+1", "views.switch_slot_10": "" })
    );
    let r = patch_ok(
        &base,
        json!([
            { "op": "unset", "path": "ui.shortcuts.bindings.\"layout.switch_view\"" },
            { "op": "set", "path": "ui.shortcuts.plugins.views.\"views.switch_slot_1\"", "value": "Mod+1" }
        ]),
    )
    .await;
    assert_eq!(
        find_field(&r, "ui.shortcuts.plugins.views")["userValue"],
        json!({ "views.switch_slot_10": "" })
    );

    srv.shutdown().await;
}
