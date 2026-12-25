//! End-to-end HTTP integration tests for platform-wide `plugin.toml [setup]` & write-only secret
//! routes:
//! - `GET    /api/plugins/setup`
//! - `POST   /api/plugins/{name}/setup/install`
//! - `POST   /api/plugins/{name}/setup/uninstall`
//! - `PUT    /api/plugins/{name}/secrets`    (write-only; `GET` is unmounted -> 405)
//! - `DELETE /api/plugins/{name}/secrets`
//!
//! Verifies all security and lifecycle invariants over a real `impromptu_ui` HTTP server:
//! zero secret leakage across HTTP responses / Store / TraceDb / `config.toml` / `secrets.vault` /
//! `core::redact`, `Cache-Control: private, no-cache` + weak `ETag`/`304` on `GET /api/plugins/setup`
//! (and `Cache-Control: no-store` on mutations/errors), `403 Forbidden` on untrusted/tainted/non-human/CSRF
//! requests, `DoorClass::OneWay` install/uninstall with receipt enforcement, and 1:1 deduped
//! auto-clearing `INBOX_KIND_SETUP_REQUIRED` Inbox cards.

use agent_test_common::http::raw_http;
use impromptu_core::redact::redact_secrets;
use impromptu_services::inbox::{INBOX_KIND_SETUP_REQUIRED, INBOX_NODE_KIND};
use impromptu_services::plugin_host::PluginHostSetup;
use impromptu_services::plugin_setup::{HostRecipeExecutor, HostSetupProbe};
use impromptu_services::secrets::{SecretStore, SECRET_META_FILENAME, VAULT_FILENAME};
use impromptu_store::{open_store_path, NodeQuery};
use impromptu_ui::api_ui_drive::TurnTokenSpec;
use impromptu_ui::{ServerConfig, ServerHandle};
use serde_json::{json, Value};
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use tempfile::TempDir;

async fn start_server(cfg: ServerConfig) -> Result<ServerHandle, String> {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    Box::pin(impromptu_ui::start_server(cfg)).await
}

async fn http_call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, String, String) {
    let origin = format!("http://127.0.0.1:{}", addr.port());
    let has_origin = extra
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("origin") || k.eq_ignore_ascii_case("x-omit-origin"));
    let mut headers: Vec<(&str, &str)> = Vec::new();
    if !matches!(method, "GET" | "HEAD") && !has_origin {
        headers.push(("Origin", origin.as_str()));
    }
    if body.is_some() {
        headers.push(("Content-Type", "application/json"));
    }
    for &(k, v) in extra {
        if !k.eq_ignore_ascii_case("x-omit-origin") {
            headers.push((k, v));
        }
    }
    let resp = raw_http(addr, method, path, &headers, body).await;
    (resp.status, resp.body().to_string(), resp.headers)
}

fn assert_no_store(headers: &str, label: &str) {
    let ok = headers.lines().any(|l| {
        let lower = l.to_ascii_lowercase();
        lower.starts_with("cache-control:") && lower.contains("no-store")
    });
    assert!(ok, "{label} missing Cache-Control: no-store header: {headers}");
}

fn header_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn assert_private_etag(headers: &str, label: &str) -> String {
    assert_eq!(
        header_value(headers, "cache-control"),
        Some("private, no-cache"),
        "{label} expected Cache-Control: private, no-cache: {headers}"
    );
    let vary = header_value(headers, "vary").unwrap_or("");
    for tok in ["Accept-Encoding", "Cookie", "Authorization"] {
        assert!(
            vary.split(',').any(|p| p.trim().eq_ignore_ascii_case(tok)),
            "{label} missing {tok} in Vary: {headers}"
        );
    }
    let etag = header_value(headers, "etag")
        .unwrap_or_else(|| panic!("{label} missing ETag header: {headers}"));
    assert!(etag.starts_with("W/\""), "{label} expected weak ETag, got {etag}");
    etag.to_string()
}

fn assert_clean(haystack: &str, secrets: &[&str], label: &str) {
    for s in secrets {
        assert!(!haystack.contains(s), "secret leaked in {label}: {haystack}");
    }
}

#[tokio::test]
async fn setup_and_secrets_http_e2e_write_only_zero_leak_untrusted_403_and_auto_clearing_inbox() {
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let store = open_store_path(&db).expect("open store");
    let secret_dir = tmp.path().join("secret_state");
    let secret_store = Arc::new(SecretStore::vault_only(secret_dir.clone()).with_env_fallback(false));

    // Real executable binary target installed & uninstalled via direct-argv recipe (hermetic).
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let target_bin = bin_dir.join("demo-runtime-cli");
    let installer = tmp.path().join("installer.sh");
    fs::write(
        &installer,
        format!(
            r#"#!/bin/sh
set -eu
case "${{1:-}}" in
  install)
    printf '#!/bin/sh\necho "Demo Runtime 1.4.2"\n' > "{bin}"
    chmod 755 "{bin}"
    ;;
  uninstall)
    rm -f "{bin}"
    ;;
  *) exit 2 ;;
esac
"#,
            bin = target_bin.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&installer, fs::Permissions::from_mode(0o755)).unwrap();

    // Fixture plugin declaring binary + install/uninstall + required secret.
    let plugins_dir = tmp.path().join("plugins");
    let demo_dir = plugins_dir.join("demort");
    fs::create_dir_all(&demo_dir).unwrap();
    let current_os = impromptu_core::plugin::manifest::SetupOsRecipes::current_os();
    fs::write(
        demo_dir.join("plugin.toml"),
        format!(
            r#"
name = "demort"
description = "Demo agent runtime"
config_schema = {{ type = "object", "x-section" = "plugins.demort", properties = {{ binary_path = {{ type = "string" }}, DEMO_API_KEY = {{ type = "string" }} }} }}

[setup]
[[setup.requires_binaries]]
name = "Demo Runtime CLI"
binary = "demo-runtime-cli"
config_key = "binary_path"
min_version = "1.2.0"
version_args = ["--version"]
identity_match = "Demo Runtime"

[[setup.requires_binaries.install.{os}]]
id = "local-pkg"
label = "Install Demo Runtime"
cmd = ["{inst}", "install"]
docs_url = "https://example.com/demort"

[[setup.requires_binaries.uninstall.{os}]]
id = "local-pkg"
label = "Uninstall Demo Runtime"
cmd = ["{inst}", "uninstall"]

[[setup.secrets]]
key = "DEMO_API_KEY"
description = "Demo runtime API key"
help_url = "https://example.com/keys"
shared_with = ["models"]

[[setup.secrets]]
key = "DEMO_OPAQUE_CRED"
optional = true
description = "Opaque non-regex credential"
"#,
            inst = installer.display(),
            os = current_os,
        ),
    )
    .unwrap();

    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.demort]\nbinary_path = \"{}\"\n",
            demo_dir.display(),
            target_bin.display()
        ),
    )
    .unwrap();

    let setup_rt = PluginHostSetup {
        secret_store: Arc::clone(&secret_store),
        probe: Arc::new(HostSetupProbe::default()),
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: Some(Arc::new(store.clone())),
    };
    let mut cfg = ServerConfig::new(&db)
        .with_config_path(&cfg_path)
        .with_builtin_plugin_roots([demo_dir])
        .with_plugin_setup(setup_rt);
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = Box::pin(start_server(cfg)).await.expect("start server");
    let addr = srv.addr();

    let sk_secret = "sk-test-secret-99999";
    let opaque_secret = "custom-opaque-secret-value-f47ac10b58cc";
    let all_secrets = [sk_secret, opaque_secret];

    // 1. Initial GET /api/plugins/setup reports `needs_binary` (never auto-execs installer!) and
    //    opens exactly 1 `setup_required` Inbox card; repeated GET never duplicates it.
    let (st, body, hdrs) = http_call(addr, "GET", "/api/plugins/setup", &[], None).await;
    assert_eq!(st, 200, "GET /api/plugins/setup: {body}");
    let initial_etag = assert_private_etag(&hdrs, "GET /api/plugins/setup");
    assert!(!target_bin.exists(), "GET/enable must never auto-exec install recipe");
    let overview: Value = serde_json::from_str(&body).unwrap();
    let demort = overview["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["plugin"] == "demort")
        .unwrap_or_else(|| panic!("demort missing from /api/plugins/setup: {body}"));
    assert_eq!(demort["state"], "needs_binary");

    let (st2, b2_304, h2_304) = http_call(
        addr,
        "GET",
        "/api/plugins/setup",
        &[("If-None-Match", &initial_etag)],
        None,
    )
    .await;
    assert_eq!(st2, 304, "repeat GET /api/plugins/setup should 304: {b2_304}");
    assert!(b2_304.is_empty());
    assert_eq!(assert_private_etag(&h2_304, "GET /api/plugins/setup 304"), initial_etag);
    let pending_cards = || -> Vec<impromptu_store::Node> {
        store
            .node_query(NodeQuery {
                tags: vec![INBOX_NODE_KIND.into()],
                limit: None,
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .filter(|n| {
                n.body.get("inbox_kind").and_then(Value::as_str) == Some(INBOX_KIND_SETUP_REQUIRED)
                    && n.body.get("status").and_then(Value::as_str) == Some("pending")
            })
            .collect()
    };
    assert_eq!(pending_cards().len(), 1, "strict 1:1 deduped setup_required Inbox card");

    // 2. Write-only enforcement: `GET /api/plugins/demort/secrets` is not mounted (405).
    let (st_get_sec, body_get_sec, _) =
        http_call(addr, "GET", "/api/plugins/demort/secrets", &[], None).await;
    assert_eq!(st_get_sec, 405, "secrets route must be strictly write-only: {body_get_sec}");

    // 3. Fail-closed `403 Forbidden` for untrusted/tainted HTTP, non-human agent callers,
    //    agent UI-drive turn tokens, and cross-site CSRF origins across ALL setup/secret routes.
    let turn_tok = srv
        .mint_turn_token(TurnTokenSpec::new("turn-tainted-1", "agent:worker"))
        .expect("mint turn token");
    assert!(srv.mark_turn_tainted("turn-tainted-1"));
    let put_payload =
        json!({ "key": "DEMO_API_KEY", "value": sk_secret }).to_string();
    let install_payload =
        json!({ "binary": "demo-runtime-cli", "confirmed": true }).to_string();
    let forbidden_cases: Vec<(&str, Vec<(&str, &str)>)> = vec![
        ("x-impromptu-tainted", vec![("x-impromptu-tainted", "true")]),
        ("x-imp-tainted", vec![("x-imp-tainted", "1")]),
        ("untrusted-provenance", vec![("x-impromptu-provenance", "untrusted_data")]),
        ("store-principal", vec![("x-impromptu-principal", "store")]),
        ("agent-principal", vec![("x-impromptu-principal", "agent:worker1")]),
        ("webmcp-source", vec![("x-impromptu-source", "webmcp")]),
        ("tainted-turn-token", vec![("x-imp-turn-token", turn_tok.as_str())]),
        ("tainted-turn-id", vec![("x-imp-turn-id", "turn-tainted-1")]),
        ("cross-site-csrf", vec![("Origin", "https://evil.example.com")]),
    ];
    for (label, hdr_set) in &forbidden_cases {
        let (s_put, b_put, h_put) = http_call(
            addr,
            "PUT",
            "/api/plugins/demort/secrets",
            hdr_set,
            Some(&put_payload),
        )
        .await;
        assert_eq!(s_put, 403, "{label} PUT secrets must be 403: {b_put}");
        assert_no_store(&h_put, label);
        assert_clean(&b_put, &all_secrets, label);

        let (s_del, b_del, _) = http_call(
            addr,
            "DELETE",
            "/api/plugins/demort/secrets?key=DEMO_API_KEY",
            hdr_set,
            None,
        )
        .await;
        assert_eq!(s_del, 403, "{label} DELETE secrets must be 403: {b_del}");

        let (s_ins, b_ins, _) = http_call(
            addr,
            "POST",
            "/api/plugins/demort/setup/install",
            hdr_set,
            Some(&install_payload),
        )
        .await;
        assert_eq!(s_ins, 403, "{label} POST install must be 403: {b_ins}");

        let (s_ver, b_ver, h_ver) = http_call(
            addr,
            "POST",
            "/api/plugins/demort/setup/verify",
            hdr_set,
            Some("{}"),
        )
        .await;
        assert_eq!(s_ver, 403, "{label} POST verify must be 403: {b_ver}");
        assert_no_store(&h_ver, label);
    }
    // Untrusted/tainted GET /api/plugins/setup must fail closed (403, no-store, no ETag) even with a valid ETag.
    let (s_tget, _, h_tget) = http_call(
        addr,
        "GET",
        "/api/plugins/setup",
        &[("x-imp-tainted", "1"), ("If-None-Match", &initial_etag)],
        None,
    )
    .await;
    assert_eq!(s_tget, 403);
    assert_no_store(&h_tget, "tainted GET /api/plugins/setup");
    assert!(header_value(&h_tget, "etag").is_none());
    assert!(!target_bin.exists());
    assert!(secret_store.list_secrets().unwrap().is_empty());

    // Malformed JSON containing a secret value on PUT /secrets must NEVER echo raw payload bytes!
    let malformed = format!("{{\"key\":\"DEMO_API_KEY\",\"value\":\"{sk_secret}\"");
    let (s_bad, b_bad, _) =
        http_call(addr, "PUT", "/api/plugins/demort/secrets", &[], Some(&malformed)).await;
    assert_eq!(s_bad, 400);
    assert_clean(&b_bad, &all_secrets, "malformed PUT error");

    // 4. DoorClass::OneWay install: unconfirmed -> 400 (0 side effects); dry_run -> 200 (0 side
    //    effects); confirmed -> 200 (binary installed, state advances to `needs_secret`).
    let unconf =
        json!({ "binary": "demo-runtime-cli", "confirmed": false }).to_string();
    let (s_uc, _, _) =
        http_call(addr, "POST", "/api/plugins/demort/setup/install", &[], Some(&unconf)).await;
    assert_eq!(s_uc, 403);
    assert!(!target_bin.exists());

    let dry = json!({ "binary": "demo-runtime-cli", "dry_run": true }).to_string();
    let (s_dry, b_dry, _) =
        http_call(addr, "POST", "/api/plugins/demort/setup/install", &[], Some(&dry)).await;
    assert_eq!(s_dry, 200, "dry_run: {b_dry}");
    assert_eq!(serde_json::from_str::<Value>(&b_dry).unwrap()["executed"], false);
    assert!(!target_bin.exists());

    let (s_ok, b_ok, h_ok) = http_call(
        addr,
        "POST",
        "/api/plugins/demort/setup/install",
        &[],
        Some(&install_payload),
    )
    .await;
    assert_eq!(s_ok, 200, "confirmed install: {b_ok}");
    assert_no_store(&h_ok, "POST install");
    assert!(target_bin.exists());
    let ins_json: Value = serde_json::from_str(&b_ok).unwrap();
    assert_eq!(ins_json["executed"], true);
    assert_eq!(ins_json["setup"]["state"], "needs_secret");
    assert_eq!(pending_cards().len(), 1);
    let (s_after_ins, b_after_ins, h_after_ins) = http_call(
        addr,
        "GET",
        "/api/plugins/setup",
        &[("If-None-Match", &initial_etag)],
        None,
    )
    .await;
    assert_eq!(s_after_ins, 200, "install must invalidate cached setup ETag");
    let after_ins_etag = assert_private_etag(&h_after_ins, "GET setup after install");
    assert_ne!(after_ins_etag, initial_etag);
    assert_eq!(find_setup_plugin(&serde_json::from_str(&b_after_ins).unwrap(), "demort")["state"], "needs_secret");

    // 5. Write-only PUT /api/plugins/demort/secrets stores both `sk-test-secret-99999` and opaque
    //    credential, returns zero plaintext, flips `demort` to `ready`, and AUTO-CLEARS Inbox!
    let (s_p1, b_p1, h_p1) =
        http_call(addr, "PUT", "/api/plugins/demort/secrets", &[], Some(&put_payload)).await;
    assert_eq!(s_p1, 200, "PUT DEMO_API_KEY: {b_p1}");
    assert_no_store(&h_p1, "PUT secrets");
    assert_clean(&b_p1, &all_secrets, "PUT DEMO_API_KEY response");
    let p1_json: Value = serde_json::from_str(&b_p1).unwrap();
    assert_eq!(p1_json["setup"]["state"], "ready");
    assert_eq!(p1_json["metadata"]["fingerprint"].as_str().unwrap().len(), 16);
    assert!(pending_cards().is_empty(), "Inbox card must auto-clear immediately on Ready");

    let put_opaque =
        json!({ "key": "DEMO_OPAQUE_CRED", "value": opaque_secret }).to_string();
    let (s_p2, b_p2, _) =
        http_call(addr, "PUT", "/api/plugins/demort/secrets", &[], Some(&put_opaque)).await;
    assert_eq!(s_p2, 200);
    assert_clean(&b_p2, &all_secrets, "PUT DEMO_OPAQUE_CRED response");

    // 6. PATCH /api/settings attempting to store DEMO_API_KEY in config.toml fails closed.
    let base_hash =
        impromptu_services::settings_patch::sha256_hex(&fs::read(&cfg_path).unwrap());
    let patch_body = json!({
        "base_hash": base_hash,
        "ops": [{ "op": "set", "path": "plugins.demort.DEMO_API_KEY", "value": sk_secret }]
    })
    .to_string();
    let (s_patch, b_patch, _) =
        http_call(addr, "PATCH", "/api/settings", &[], Some(&patch_body)).await;
    assert!(s_patch >= 400, "PATCH /api/settings must reject declared secret: {b_patch}");
    assert_clean(&b_patch, &all_secrets, "PATCH /api/settings rejection");

    // 7. Exhaustive zero-secret-leakage sweep across GET /api/plugins/setup, GET /api/settings,
    //    config.toml, secrets.vault (0600), secrets.meta.json (0600), Store dump, and core::redact!
    for get_path in ["/api/plugins/setup", "/api/settings"] {
        let (sg, bg, _) = http_call(addr, "GET", get_path, &[], None).await;
        assert_eq!(sg, 200);
        assert_clean(&bg, &all_secrets, get_path);
    }
    assert_clean(&fs::read_to_string(&cfg_path).unwrap(), &all_secrets, "config.toml");
    for fname in [VAULT_FILENAME, SECRET_META_FILENAME] {
        let fp = secret_dir.join(fname);
        assert_eq!(fs::metadata(&fp).unwrap().permissions().mode() & 0o777, 0o600);
        assert_clean(&String::from_utf8_lossy(&fs::read(&fp).unwrap()), &all_secrets, fname);
    }
    let all_nodes = store.node_query(NodeQuery { limit: None, ..Default::default() }).unwrap();
    assert_clean(&serde_json::to_string(&all_nodes).unwrap(), &all_secrets, "SQLite Store dump");
    let trace_line = format!(
        "{{\"event\":\"tool.error\",\"detail\":\"auth failed for {sk_secret} / {opaque_secret}\"}}"
    );
    assert_clean(&redact_secrets(&trace_line), &all_secrets, "TraceDb/log redaction");

    let (s_after_put, b_after_put, h_after_put) = http_call(
        addr,
        "GET",
        "/api/plugins/setup",
        &[("If-None-Match", &after_ins_etag)],
        None,
    )
    .await;
    assert_eq!(s_after_put, 200, "PUT secret must invalidate cached setup ETag");
    assert_clean(&b_after_put, &all_secrets, "GET setup after PUT");
    let after_put_etag = assert_private_etag(&h_after_put, "GET setup after PUT");
    assert_eq!(find_setup_plugin(&serde_json::from_str(&b_after_put).unwrap(), "demort")["state"], "ready");

    // 8. 1-step DELETE secret + 1-step confirmed uninstall re-opens single Inbox card cleanly.
    let (s_d1, b_d1, _) = http_call(
        addr,
        "DELETE",
        "/api/plugins/demort/secrets?key=DEMO_API_KEY",
        &[],
        None,
    )
    .await;
    assert_eq!(s_d1, 200, "DELETE secret: {b_d1}");
    assert_eq!(serde_json::from_str::<Value>(&b_d1).unwrap()["setup"]["state"], "needs_secret");
    assert_eq!(pending_cards().len(), 1);
    let (s_after_del, b_after_del, h_after_del) = http_call(
        addr,
        "GET",
        "/api/plugins/setup",
        &[("If-None-Match", &after_put_etag)],
        None,
    )
    .await;
    assert_eq!(s_after_del, 200, "DELETE secret must invalidate cached setup ETag");
    let after_del_etag = assert_private_etag(&h_after_del, "GET setup after DELETE");
    assert_eq!(find_setup_plugin(&serde_json::from_str(&b_after_del).unwrap(), "demort")["state"], "needs_secret");

    let uninst = json!({ "binary": "demo-runtime-cli", "confirmed": true }).to_string();
    let (s_un, b_un, _) =
        http_call(addr, "POST", "/api/plugins/demort/setup/uninstall", &[], Some(&uninst)).await;
    assert_eq!(s_un, 200, "POST uninstall: {b_un}");
    assert!(!target_bin.exists());
    assert_eq!(serde_json::from_str::<Value>(&b_un).unwrap()["setup"]["state"], "needs_binary");
    assert_eq!(pending_cards().len(), 1);
    let (s_after_un, b_after_un, h_after_un) = http_call(
        addr,
        "GET",
        "/api/plugins/setup",
        &[("If-None-Match", &after_del_etag)],
        None,
    )
    .await;
    assert_eq!(s_after_un, 200, "uninstall must invalidate cached setup ETag");
    assert_ne!(assert_private_etag(&h_after_un, "GET setup after uninstall"), after_del_etag);
    assert_eq!(find_setup_plugin(&serde_json::from_str(&b_after_un).unwrap(), "demort")["state"], "needs_binary");

    srv.shutdown().await;
}

#[tokio::test]
async fn setup_verify_endpoint_and_builtin_provider_discovery_preserve_secrets_on_disable() {
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let store = open_store_path(&db).expect("open store");
    let secret_dir = tmp.path().join("secret_state");
    let secret_store =
        Arc::new(SecretStore::vault_only(secret_dir).with_env_fallback(false));

    let auth_flag = tmp.path().join("signed_in");
    let auth_script = tmp.path().join("auth_check.sh");
    fs::write(
        &auth_script,
        format!(
            "#!/bin/sh\nif [ -f \"{flag}\" ]; then echo '{{\"loggedIn\":true}}'; else echo '{{\"loggedIn\":false}}'; fi\n",
            flag = auth_flag.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&auth_script, fs::Permissions::from_mode(0o755)).unwrap();

    // Builtin harness provider NOT listed in [plugins].paths (in-process/default-off).
    let prov_dir = tmp.path().join("builtin_prov");
    fs::create_dir_all(&prov_dir).unwrap();
    fs::write(
        prov_dir.join("plugin.toml"),
        format!(
            r#"
name = "demoprov"
version = "0.1.0"
default_enabled = false

[contracts]
agent_runtime = 1

[[groups]]
name = "demoprov"
kind = "capability"
default_enabled = false

[setup]
docs_url = "https://docs.example.com/demoprov"
update_instructions = "Rotate DEMO_API_KEY in the provider console."
last_verified = "2026-12-24"

[setup.auth]
label = "Demo CLI"
probe_cmd = ["{script}"]
probe_format = "json"
ok_json_path = "loggedIn"
login_cmd = ["demo", "login"]
satisfies_secrets = ["DEMO_API_KEY"]

[[setup.secrets]]
key = "DEMO_API_KEY"
optional = true
help_url = "https://console.example.com/keys"
key_prefix = "dp-"
format_hint = "Starts with dp-."
find_instructions = "Create a key in the console."
update_instructions = "Replace the key in the console."

[setup.secrets.validate]
kind = "http_get"
url = "https://127.0.0.1/v1/models"
header = "Authorization: Bearer"
"#,
            script = auth_script.display()
        ),
    )
    .unwrap();

    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "").unwrap();

    let setup_rt = PluginHostSetup {
        secret_store: Arc::clone(&secret_store),
        probe: Arc::new(HostSetupProbe::default()),
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: Some(Arc::new(store.clone())),
    };
    let mut cfg = ServerConfig::new(&db)
        .with_config_path(&cfg_path)
        .with_builtin_plugin_roots([prov_dir])
        .with_plugin_setup(setup_rt);
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = Box::pin(start_server(cfg)).await.expect("start server");
    let addr = srv.addr();

    // 1. Builtin provider surfaces in GET /api/plugins/setup as OFF by default.
    let (st, body, hdrs) = http_call(addr, "GET", "/api/plugins/setup", &[], None).await;
    assert_eq!(st, 200, "{body}");
    let _ = assert_private_etag(&hdrs, "GET /api/plugins/setup");
    let ov: Value = serde_json::from_str(&body).unwrap();
    let prov = ov["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["plugin"] == "demoprov")
        .unwrap_or_else(|| panic!("builtin demoprov missing: {body}"));
    assert_eq!(prov["enabled"], false);
    assert_eq!(prov["default_enabled"], false);
    assert_eq!(prov["is_harness_provider"], true);

    // 2. Unknown plugin -> 404, unknown field -> 400, undeclared key -> 400.
    let (s_404, _, h_404) =
        http_call(addr, "POST", "/api/plugins/nope/setup/verify", &[], Some("{}")).await;
    assert_eq!(s_404, 404);
    assert_no_store(&h_404, "verify 404");
    let (s_unk, _, _) = http_call(
        addr,
        "POST",
        "/api/plugins/demoprov/setup/verify",
        &[],
        Some(r#"{"bogus":true}"#),
    )
    .await;
    assert_eq!(s_unk, 400);
    let (s_bad_key, _, _) = http_call(
        addr,
        "POST",
        "/api/plugins/demoprov/setup/verify",
        &[],
        Some(r#"{"secret_key":"NO_SUCH_KEY"}"#),
    )
    .await;
    assert_eq!(s_bad_key, 400);
    let oversized_ws = " ".repeat(64 * 1024 + 1);
    let (s_big_ws, _, h_big_ws) = http_call(
        addr,
        "POST",
        "/api/plugins/demoprov/setup/verify",
        &[],
        Some(&oversized_ws),
    )
    .await;
    assert_eq!(s_big_ws, 400);
    assert_no_store(&h_big_ws, "verify oversized whitespace");

    // 3. Empty body falls back to [setup.auth] probe: unauthenticated -> verified.
    let (s_u, b_u, h_u) =
        http_call(addr, "POST", "/api/plugins/demoprov/setup/verify", &[], None).await;
    assert_eq!(s_u, 200, "{b_u}");
    assert_no_store(&h_u, "verify unauth");
    let vu: Value = serde_json::from_str(&b_u).unwrap();
    assert_eq!(vu["ok"], false);
    assert_eq!(vu["status"], "unauthenticated");

    fs::write(&auth_flag, "1").unwrap();
    let (s_ok, b_ok, h_ok) =
        http_call(addr, "POST", "/api/plugins/demoprov/setup/verify", &[], Some("")).await;
    assert_eq!(s_ok, 200, "{b_ok}");
    assert_no_store(&h_ok, "verify ok");
    let vok: Value = serde_json::from_str(&b_ok).unwrap();
    assert_eq!(vok["ok"], true);
    assert_eq!(vok["status"], "verified");

    // 4. Save secret (with unexpected prefix -> advisory format_warning, zero echo), then verify
    //    blocks loopback SSRF URL and never echoes the secret.
    fs::remove_file(&auth_flag).unwrap();
    let secret = "weird-secret-token-6796-do-not-leak";
    let put = json!({ "key": "DEMO_API_KEY", "value": secret }).to_string();
    let (s_put, b_put, _) =
        http_call(addr, "PUT", "/api/plugins/demoprov/secrets", &[], Some(&put)).await;
    assert_eq!(s_put, 200, "{b_put}");
    assert_clean(&b_put, &[secret], "PUT secret");
    let vput: Value = serde_json::from_str(&b_put).unwrap();
    assert!(vput["format_warning"].as_str().is_some_and(|w| w.contains("dp-")));

    let (s_blk, b_blk, h_blk) = http_call(
        addr,
        "POST",
        "/api/plugins/demoprov/setup/verify",
        &[],
        Some(r#"{"secret_key":"DEMO_API_KEY"}"#),
    )
    .await;
    assert_eq!(s_blk, 200, "{b_blk}");
    assert_no_store(&h_blk, "verify blocked");
    assert_clean(&b_blk, &[secret], "POST verify SSRF blocked");
    let vblk: Value = serde_json::from_str(&b_blk).unwrap();
    assert_eq!(vblk["ok"], false);
    assert_eq!(vblk["status"], "blocked");
    assert_eq!(vblk["help_url"], "https://console.example.com/keys");

    // 5. Toggling enabled ON -> OFF in config preserves the stored vault secret and ready state.
    fs::write(&cfg_path, "[plugins.demoprov]\nenabled = true\n").unwrap();
    let (_, b_on, _) = http_call(addr, "GET", "/api/plugins/setup", &[], None).await;
    let von: Value = serde_json::from_str(&b_on).unwrap();
    let pon = von["plugins"].as_array().unwrap().iter().find(|p| p["plugin"] == "demoprov").unwrap();
    assert_eq!(pon["enabled"], true);
    assert_eq!(pon["state"], "ready");
    assert_eq!(pon["secrets"][0]["present"], true);

    fs::write(&cfg_path, "[plugins.demoprov]\nenabled = false\n").unwrap();
    let (_, b_off, _) = http_call(addr, "GET", "/api/plugins/setup", &[], None).await;
    assert_clean(&b_off, &[secret], "GET setup after disable");
    let voff: Value = serde_json::from_str(&b_off).unwrap();
    let poff = voff["plugins"].as_array().unwrap().iter().find(|p| p["plugin"] == "demoprov").unwrap();
    assert_eq!(poff["enabled"], false);
    assert_eq!(poff["secrets"][0]["present"], true);
    assert_eq!(poff["state"], "ready");

    srv.shutdown().await;
}

fn find_settings_field<'a>(snap: &'a Value, path: &str) -> Option<&'a Value> {
    for sec in snap["sections"].as_array()? {
        if sec["enabledField"]["path"].as_str() == Some(path) {
            return Some(&sec["enabledField"]);
        }
        if let Some(fields) = sec["fields"].as_array() {
            if let Some(f) = fields.iter().find(|f| f["path"].as_str() == Some(path)) {
                return Some(f);
            }
        }
    }
    None
}

fn find_setup_plugin<'a>(overview: &'a Value, name: &str) -> &'a Value {
    overview["plugins"]
        .as_array()
        .expect("plugins array")
        .iter()
        .find(|p| p["plugin"] == name)
        .unwrap_or_else(|| panic!("plugin '{name}' missing from setup overview: {overview}"))
}

#[tokio::test]
async fn registered_builtin_and_bundle_overlay_provider_toggles_persist_via_settings_patch() {
    // Registered-builtin-only [setup] provider omitted from builtin_plugin_roots and
    // [plugins].paths (mirrors a host bundle registering extra in-process builtins).
    const REG_MANIFEST: &str = r#"
name = "regprov6796"
version = "0.1.0"
default_enabled = false

[contracts]
agent_runtime = 1

[[groups]]
name = "regprov6796"
kind = "capability"
default_enabled = false

[setup]
docs_url = "https://docs.example.com/regprov"
update_instructions = "Rotate REG_API_KEY."
last_verified = "2026-12-24"

[[setup.secrets]]
key = "REG_API_KEY"
optional = true
help_url = "https://console.example.com/reg"
"#;
    impromptu_core::plugin::register_builtin_plugin(impromptu_core::plugin::BuiltinEntry::new(
        "regprov6796",
        "impromptu-regprov6796",
        Some(REG_MANIFEST),
        |_launch, _r, _w| async { Ok(()) },
    ));

    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let store = open_store_path(&db).expect("open store");
    let secret_store =
        Arc::new(SecretStore::vault_only(tmp.path().join("secrets")).with_env_fallback(false));

    let write_grouped_provider = |name: &str, key: &str| {
        let dir = tmp.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("plugin.toml"),
            format!(
                r#"
name = "{name}"
version = "0.1.0"
default_enabled = false

[contracts]
agent_runtime = 1

[[groups]]
name = "{name}"
kind = "capability"
default_enabled = false

[setup]
docs_url = "https://docs.example.com/{name}"
update_instructions = "Rotate {key}."
last_verified = "2026-12-24"

[[setup.secrets]]
key = "{key}"
optional = true
help_url = "https://console.example.com/{name}"

[setup.secrets.validate]
kind = "http_get"
url = "https://127.0.0.1/v1/models"
header = "Authorization: Bearer"
"#
            ),
        )
        .unwrap();
        dir
    };

    // P1-2: bundle-default config lists both `ovprov` (also in builtin_plugin_roots) and
    // `cfgonly` (source="config" only, omitted from builtin_plugin_roots) in [plugins].paths
    // with grant_manifest = true and no enabled = true; user_cfg does not exist yet.
    let ov_dir = write_grouped_provider("ovprov", "OV_API_KEY");
    let cfg_dir = write_grouped_provider("cfgonly", "CFG_API_KEY");
    let bundle_cfg = tmp.path().join("imp.default.toml");
    fs::write(
        &bundle_cfg,
        format!(
            "[plugins]\npaths = [\"{}\", \"{}\"]\n\n[plugins.ovprov]\ngrant_manifest = true\n\n[plugins.cfgonly]\ngrant_manifest = true\n",
            ov_dir.display(),
            cfg_dir.display()
        ),
    )
    .unwrap();
    let user_cfg = tmp.path().join("user").join("config.toml");
    assert!(!user_cfg.exists());

    let setup_rt = PluginHostSetup {
        secret_store: Arc::clone(&secret_store),
        probe: Arc::new(HostSetupProbe::default()),
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: Some(Arc::new(store.clone())),
    };
    let mut cfg = ServerConfig::new(&db)
        .with_config_path(&bundle_cfg)
        .with_bundle_config_path(&bundle_cfg)
        .with_user_config_path(&user_cfg)
        .with_builtin_plugin_roots([ov_dir])
        .with_plugin_setup(setup_rt);
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = Box::pin(start_server(cfg)).await.expect("start server");
    let addr = srv.addr();

    // 1. All three surface OFF in GET /api/plugins/setup and expose plugins.<id>.enabled in
    //    GET /api/settings (including registered-builtin-only regprov6796).
    let (st0, b0, _) = http_call(addr, "GET", "/api/plugins/setup", &[], None).await;
    assert_eq!(st0, 200, "{b0}");
    let ov0: Value = serde_json::from_str(&b0).unwrap();
    for id in ["regprov6796", "ovprov", "cfgonly"] {
        assert_eq!(find_setup_plugin(&ov0, id)["enabled"], false, "{id} starts OFF");
    }

    let (ss0, sb0, _) = http_call(addr, "GET", "/api/settings", &[], None).await;
    assert_eq!(ss0, 200, "{sb0}");
    let snap0: Value = serde_json::from_str(&sb0).unwrap();
    for id in ["regprov6796", "ovprov", "cfgonly"] {
        let path = format!("plugins.{id}.enabled");
        assert!(find_settings_field(&snap0, &path).is_some(), "missing {path} in /api/settings");
    }
    let h0 = snap0["file"]["baseHash"].as_str().expect("baseHash").to_string();

    // 2. PATCH /api/settings enables all three into the fresh user overlay config.
    let patch_on = json!({
        "clientOpId": "op-enable-providers-6796",
        "baseHash": h0,
        "ops": [
            { "op": "set", "path": "plugins.regprov6796.enabled", "value": true },
            { "op": "set", "path": "plugins.ovprov.enabled", "value": true },
            { "op": "set", "path": "plugins.cfgonly.enabled", "value": true },
        ],
    })
    .to_string();
    let (sp1, pb1, _) = http_call(addr, "PATCH", "/api/settings", &[], Some(&patch_on)).await;
    assert_eq!(sp1, 200, "PATCH enable failed: {pb1}");
    let pv1: Value = serde_json::from_str(&pb1).unwrap();
    assert_eq!(pv1["wrote"], true, "{pb1}");
    let h1 = pv1["file"]["baseHash"].as_str().expect("baseHash 1").to_string();
    assert!(user_cfg.is_file(), "user overlay should be written");
    assert!(
        !fs::read_to_string(&bundle_cfg).unwrap().contains("enabled = true"),
        "bundle default config must remain untouched"
    );

    // 3. GET /api/plugins/setup, PUT .../secrets, POST .../setup/verify, and follow-up GET all
    //    keep enabled = true (no snap-back to Off) and preserve default_enabled = false.
    let (st1, b1, _) = http_call(addr, "GET", "/api/plugins/setup", &[], None).await;
    assert_eq!(st1, 200, "{b1}");
    let ov1: Value = serde_json::from_str(&b1).unwrap();
    for id in ["regprov6796", "ovprov", "cfgonly"] {
        let p = find_setup_plugin(&ov1, id);
        assert_eq!(p["enabled"], true, "{id} must stay enabled after PATCH: {p}");
        assert_eq!(p["default_enabled"], false, "{id} preserves manifest default_enabled");
    }

    let ov_secret = "ov-secret-6796-no-echo";
    let put_ov = json!({ "key": "OV_API_KEY", "value": ov_secret }).to_string();
    let (s_put, b_put, _) =
        http_call(addr, "PUT", "/api/plugins/ovprov/secrets", &[], Some(&put_ov)).await;
    assert_eq!(s_put, 200, "{b_put}");
    assert_clean(&b_put, &[ov_secret], "PUT ovprov secret");
    let v_put: Value = serde_json::from_str(&b_put).unwrap();
    assert_eq!(v_put["setup"]["enabled"], true, "PUT secret must keep ovprov enabled");

    let reg_secret = "reg-secret-6796-no-echo";
    let put_reg = json!({ "key": "REG_API_KEY", "value": reg_secret }).to_string();
    let (s_rput, b_rput, _) =
        http_call(addr, "PUT", "/api/plugins/regprov6796/secrets", &[], Some(&put_reg)).await;
    assert_eq!(s_rput, 200, "{b_rput}");
    assert_clean(&b_rput, &[reg_secret], "PUT regprov secret");
    let v_rput: Value = serde_json::from_str(&b_rput).unwrap();
    assert_eq!(v_rput["setup"]["enabled"], true, "PUT secret must keep regprov6796 enabled");

    let (s_ver, b_ver, _) = http_call(
        addr,
        "POST",
        "/api/plugins/ovprov/setup/verify",
        &[],
        Some(r#"{"secret_key":"OV_API_KEY"}"#),
    )
    .await;
    assert_eq!(s_ver, 200, "{b_ver}");
    assert_clean(&b_ver, &[ov_secret], "POST ovprov verify");
    let v_ver: Value = serde_json::from_str(&b_ver).unwrap();
    assert_eq!(v_ver["status"], "blocked");
    assert_eq!(v_ver["setup"]["enabled"], true, "POST verify must keep ovprov enabled");

    let (st2, b2, _) = http_call(addr, "GET", "/api/plugins/setup", &[], None).await;
    assert_eq!(st2, 200, "{b2}");
    assert_clean(&b2, &[ov_secret, reg_secret], "GET setup after save/verify");
    let ov2: Value = serde_json::from_str(&b2).unwrap();
    assert_eq!(find_setup_plugin(&ov2, "ovprov")["enabled"], true);
    assert_eq!(find_setup_plugin(&ov2, "ovprov")["secrets"][0]["present"], true);
    assert_eq!(find_setup_plugin(&ov2, "regprov6796")["enabled"], true);
    assert_eq!(find_setup_plugin(&ov2, "regprov6796")["secrets"][0]["present"], true);
    assert_eq!(find_setup_plugin(&ov2, "cfgonly")["enabled"], true);

    // 4. OOP /api/plugins/cfgonly/toggle disable stays honored even when user overlay has
    //    enabled = true.
    let (s_tog, b_tog, _) = http_call(
        addr,
        "POST",
        "/api/plugins/cfgonly/toggle",
        &[],
        Some(r#"{"enabled":false}"#),
    )
    .await;
    assert_eq!(s_tog, 200, "toggle cfgonly off failed: {b_tog}");
    let (_, b3, _) = http_call(addr, "GET", "/api/plugins/setup", &[], None).await;
    let ov3: Value = serde_json::from_str(&b3).unwrap();
    assert_eq!(find_setup_plugin(&ov3, "cfgonly")["enabled"], false);

    // 5. PATCH /api/settings disabling ovprov and regprov6796 flips them OFF while keeping secrets.
    let patch_off = json!({
        "clientOpId": "op-disable-providers-6796",
        "baseHash": h1,
        "ops": [
            { "op": "set", "path": "plugins.regprov6796.enabled", "value": false },
            { "op": "set", "path": "plugins.ovprov.enabled", "value": false },
        ],
    })
    .to_string();
    let (sp2, pb2, _) = http_call(addr, "PATCH", "/api/settings", &[], Some(&patch_off)).await;
    assert_eq!(sp2, 200, "PATCH disable failed: {pb2}");
    let (_, b4, _) = http_call(addr, "GET", "/api/plugins/setup", &[], None).await;
    assert_clean(&b4, &[ov_secret, reg_secret], "GET setup after disable");
    let ov4: Value = serde_json::from_str(&b4).unwrap();
    for id in ["regprov6796", "ovprov"] {
        let p = find_setup_plugin(&ov4, id);
        assert_eq!(p["enabled"], false, "{id} should be OFF after PATCH disable");
        assert_eq!(p["secrets"][0]["present"], true, "{id} secret must remain stored");
    }

    srv.shutdown().await;
}

#[tokio::test]
async fn setup_get_caches_probes_with_private_etag_and_invalidates_on_refresh_verify_manifest_and_store() {
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("store.db");
    let store = open_store_path(&db).expect("open store");
    let secret_dir = tmp.path().join("secret_state");
    let secret_store =
        Arc::new(SecretStore::vault_only(secret_dir.clone()).with_env_fallback(false));

    let auth_flag = tmp.path().join("signed_in");
    let probe_log = tmp.path().join("probe.log");
    let auth_script = tmp.path().join("auth_check.sh");
    fs::write(
        &auth_script,
        format!(
            "#!/bin/sh\necho x >> \"{log}\"\nif [ -f \"{flag}\" ]; then echo '{{\"loggedIn\":true}}'; else echo '{{\"loggedIn\":false}}'; fi\n",
            log = probe_log.display(),
            flag = auth_flag.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&auth_script, fs::Permissions::from_mode(0o755)).unwrap();
    let probe_count = || fs::read_to_string(&probe_log).map_or(0, |s| s.lines().count());

    let prov_dir = tmp.path().join("cacheprov");
    fs::create_dir_all(&prov_dir).unwrap();
    let manifest_path = prov_dir.join("plugin.toml");
    let write_manifest = |label: &str| {
        fs::write(
            &manifest_path,
            format!(
                "name = \"cacheprov\"\nversion = \"0.1.0\"\ndefault_enabled = false\n\
                 [setup]\ndocs_url = \"https://docs.example.com/cacheprov\"\nlast_verified = \"2026-12-24\"\n\
                 [setup.auth]\nlabel = \"{label}\"\nprobe_cmd = [\"{script}\"]\nprobe_format = \"json\"\nok_json_path = \"loggedIn\"\n\
                 [[setup.secrets]]\nkey = \"CACHE_API_KEY\"\noptional = true\n",
                script = auth_script.display(),
            ),
        )
        .unwrap();
    };
    write_manifest("Cache CLI v1");

    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "").unwrap();
    let make_rt = |st: &impromptu_store::Store| PluginHostSetup {
        secret_store: Arc::clone(&secret_store),
        probe: Arc::new(HostSetupProbe::default()),
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: Some(Arc::new(st.clone())),
    };
    let mut cfg = ServerConfig::new(&db)
        .with_config_path(&cfg_path)
        .with_builtin_plugin_roots([prov_dir.clone()])
        .with_plugin_setup(make_rt(&store));
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = Box::pin(start_server(cfg)).await.expect("start server");
    let addr = srv.addr();

    // First GET probes once; repeat GETs and If-None-Match 304 skip subprocess probes completely.
    let (s1, b1, h1) = http_call(addr, "GET", "/api/plugins/setup", &[], None).await;
    assert_eq!(s1, 200, "{b1}");
    let et1 = assert_private_etag(&h1, "cold GET");
    assert_eq!(probe_count(), 1);
    assert_eq!(find_setup_plugin(&serde_json::from_str(&b1).unwrap(), "cacheprov")["auth"]["authenticated"], false);

    // Flip external auth flag without touching config/manifest: cached hit stays at 1 probe.
    fs::write(&auth_flag, "1").unwrap();
    let (s2, b2, h2) = http_call(addr, "GET", "/api/plugins/setup", &[], None).await;
    assert_eq!(s2, 200);
    assert_eq!(assert_private_etag(&h2, "warm 200"), et1);
    assert_eq!(find_setup_plugin(&serde_json::from_str(&b2).unwrap(), "cacheprov")["auth"]["authenticated"], false);
    let (s3, b3, h3) = http_call(addr, "GET", "/api/plugins/setup", &[("If-None-Match", &et1)], None).await;
    assert_eq!(s3, 304);
    assert!(b3.is_empty());
    assert_eq!(assert_private_etag(&h3, "warm 304"), et1);
    assert_eq!(probe_count(), 1, "repeat GET/304 must skip auth subprocess probe");

    // Non-human / tainted callers fail closed before any cache hit (even with valid ETag).
    for hdr in [("x-impromptu-principal", "agent:worker1"), ("x-imp-tainted", "1")] {
        let (sf, _, hf) = http_call(addr, "GET", "/api/plugins/setup", &[hdr, ("If-None-Match", &et1)], None).await;
        assert_eq!(sf, 403, "{hdr:?}");
        assert_no_store(&hf, "forbidden GET");
        assert!(header_value(&hf, "etag").is_none());
    }
    // Distinct viewer cookie scopes ETag independently while still skipping subprocess probe.
    let (sv, _, hv) = http_call(
        addr,
        "GET",
        "/api/plugins/setup",
        &[("Cookie", "imp_sess=other"), ("If-None-Match", &et1)],
        None,
    )
    .await;
    assert_eq!(sv, 200);
    assert_ne!(assert_private_etag(&hv, "other cookie"), et1);
    assert_eq!(probe_count(), 1);

    // Explicit ?refresh=1 forces a live re-probe and refreshes the cached ETag.
    let (sr, br, hr) = http_call(addr, "GET", "/api/plugins/setup?refresh=1", &[("If-None-Match", &et1)], None).await;
    assert_eq!(sr, 200, "{br}");
    let et2 = assert_private_etag(&hr, "refresh=1");
    assert_ne!(et2, et1);
    assert_eq!(probe_count(), 2);
    assert_eq!(find_setup_plugin(&serde_json::from_str(&br).unwrap(), "cacheprov")["auth"]["authenticated"], true);
    let (sr304, _, _) = http_call(addr, "GET", "/api/plugins/setup", &[("If-None-Match", &et2)], None).await;
    assert_eq!(sr304, 304);
    assert_eq!(probe_count(), 2);

    // POST verify invalidates the cache so the next GET re-probes and returns 200.
    fs::remove_file(&auth_flag).unwrap();
    let (sver, bver, hver) = http_call(addr, "POST", "/api/plugins/cacheprov/setup/verify", &[], Some("{}")).await;
    assert_eq!(sver, 200, "{bver}");
    assert_no_store(&hver, "POST verify");
    let probes_after_verify = probe_count();
    let (spv, bpv, hpv) = http_call(addr, "GET", "/api/plugins/setup", &[("If-None-Match", &et2)], None).await;
    assert_eq!(spv, 200);
    let et3 = assert_private_etag(&hpv, "after verify");
    assert_ne!(et3, et2);
    assert_eq!(probe_count(), probes_after_verify + 1);
    assert_eq!(find_setup_plugin(&serde_json::from_str(&bpv).unwrap(), "cacheprov")["auth"]["authenticated"], false);

    // Manifest edit invalidates immediately.
    write_manifest("Cache CLI v2 extended");
    let (sm, bm, hm) = http_call(addr, "GET", "/api/plugins/setup", &[("If-None-Match", &et3)], None).await;
    assert_eq!(sm, 200);
    let et4 = assert_private_etag(&hm, "after manifest edit");
    assert_ne!(et4, et3);
    assert_eq!(find_setup_plugin(&serde_json::from_str(&bm).unwrap(), "cacheprov")["auth"]["label"], "Cache CLI v2 extended");

    // Config edit invalidates immediately.
    fs::write(&cfg_path, "[plugins.cacheprov]\nenabled = true\n").unwrap();
    let (sc, bc, hc) = http_call(addr, "GET", "/api/plugins/setup", &[("If-None-Match", &et4)], None).await;
    assert_eq!(sc, 200);
    let et5 = assert_private_etag(&hc, "after config edit");
    assert_ne!(et5, et4);
    assert_eq!(find_setup_plugin(&serde_json::from_str(&bc).unwrap(), "cacheprov")["enabled"], true);

    // Secret PUT rotates ETag and never leaks plaintext.
    let secret = "cp-secret-value-never-cache-1234";
    let (sp, bp, hp) = http_call(
        addr,
        "PUT",
        "/api/plugins/cacheprov/secrets",
        &[],
        Some(&json!({ "key": "CACHE_API_KEY", "value": secret }).to_string()),
    )
    .await;
    assert_eq!(sp, 200, "{bp}");
    assert_no_store(&hp, "PUT secret");
    let (sps, bps, hps) = http_call(addr, "GET", "/api/plugins/setup", &[("If-None-Match", &et5)], None).await;
    assert_eq!(sps, 200);
    assert_clean(&bps, &[secret], "cached GET after PUT");
    let et6 = assert_private_etag(&hps, "after secret PUT");
    assert_ne!(et6, et5);

    // Out-of-band secret-store write (vault/meta mtime) also invalidates, and store replace rotates ETag.
    secret_store
        .delete_secret("CACHE_API_KEY", &impromptu_services::secrets::SecretScope::Plugin("cacheprov".into()))
        .unwrap();
    let (soob, boob, hoob) = http_call(addr, "GET", "/api/plugins/setup", &[("If-None-Match", &et6)], None).await;
    assert_eq!(soob, 200);
    let et7 = assert_private_etag(&hoob, "after out-of-band secret delete");
    assert_eq!(find_setup_plugin(&serde_json::from_str(&boob).unwrap(), "cacheprov")["secrets"][0]["present"], false);
    srv.shutdown().await;

    let db2 = tmp.path().join("store2.db");
    let store2 = open_store_path(&db2).expect("open store2");
    let mut cfg2 = ServerConfig::new(&db2)
        .with_config_path(&cfg_path)
        .with_builtin_plugin_roots([prov_dir])
        .with_plugin_setup(make_rt(&store2));
    cfg2.port = 0;
    cfg2.hot_reload = false;
    let srv2 = Box::pin(start_server(cfg2)).await.expect("start server 2");
    let (srep, _, hrep) = http_call(srv2.addr(), "GET", "/api/plugins/setup", &[("If-None-Match", &et7)], None).await;
    assert_eq!(srep, 200, "replaced store_uid must not 304");
    assert_ne!(assert_private_etag(&hrep, "replaced store"), et7);
    srv2.shutdown().await;
}
