//! Non-browser `StaticUiHost`, `ui_construct`, `ui://` emit, and config boundary tests (`ui:ui_test`).

#[allow(dead_code)]
mod common;

use common::{json, StaticUi, Value};
use impromptu_core::state::{AttachedBackend, StoreBackend};
use impromptu_core::{Context, Event, Input};
use impromptu_store::adapter::AttachedStore;
use impromptu_store::{MemoryBackend, Store};
use impromptu_turn::ContextTurnExt;
use impromptu_ui::{
    parse_ui_uri, register_attached_backend_resolver, resolve_ui_auth_token, ui_config_hot_reload,
    validate_auth_dir_outside_stores, ServerConfig, Ui, UI_CONSTRUCT_TOOL_NAME,
};
use std::path::Path;
use std::sync::Arc;

fn resolve_attached_store(ctx: &Context) -> Option<AttachedBackend> {
    ctx.extensions
        .get::<AttachedStore>()
        .as_deref()
        .map(AttachedStore::to_attached_backend)
}

#[tokio::test]
async fn ui_construct_and_ui_emit_prefer_attached_backend_and_forked_child_store() {
    register_attached_backend_resolver(resolve_attached_store);

    let parent = Store::from_backend(Arc::new(MemoryBackend::new()));
    let child = Store::from_backend(Arc::new(MemoryBackend::new()));
    let uri_path = Path::new("customdb:///projects/p/instances/i/databases/d");

    let mut parent_ctx =
        Context::with_model(Arc::new(agent_test_common::MockModel::scripted(Vec::new())));
    parent_ctx.extensions.insert(AttachedStore {
        alias: "default".into(),
        store: parent.clone(),
        principal: Some("agent:lead".into()),
        role: None,
        primary: true,
        watcher: None,
    });

    let ui = Ui::new(ServerConfig::new(uri_path));
    ui.register_agent_ui_context(uri_path, None, None, &mut parent_ctx);
    assert!(
        parent_ctx
            .turn_state()
            .tool_specs
            .iter()
            .any(|t| t["name"] == UI_CONSTRUCT_TOOL_NAME),
        "ui_construct must register against AttachedStore on custom URI without SQLite fallback"
    );

    // Forked child replaces AttachedStore with its own handle & principal: neither `ui://` nor
    // `ui_construct` may write through the parent's store handle.
    let mut child_ctx = parent_ctx.clone();
    child_ctx.extensions.insert(AttachedStore {
        alias: "default".into(),
        store: child.clone(),
        principal: Some("agent:worker-child".into()),
        role: None,
        primary: true,
        watcher: None,
    });

    let parent_seq_before = parent.head_seq().unwrap();
    child_ctx
        .emit(
            Event::new("notify", json!({"msg": "from child"})),
            Some(&["ui://human:alice"]),
        )
        .await
        .expect("child ui:// emit");
    assert_eq!(parent.head_seq().unwrap(), parent_seq_before, "parent store must stay untouched");
    assert!(child.head_seq().unwrap() > 0, "child store must receive ui:// event");

    let tool = child_ctx
        .funcs
        .iter()
        .find(|f| f.name == UI_CONSTRUCT_TOOL_NAME)
        .expect("ui_construct func")
        .clone();
    let mut inp = Input::new(
        UI_CONSTRUCT_TOOL_NAME,
        Event::new(
            "tool",
            json!({
                "stage": "shell",
                "title": "Child Shell",
                "status_text": "Building",
            }),
        ),
        0,
    );
    inp.ctx = Some(Arc::new(child_ctx.clone()));
    let out = tool.invoke(inp, child_ctx.state_fn()).await.expect("ui_construct call");
    let res: Value = serde_json::from_str(out.as_text().unwrap_or("")).expect("json reply");
    assert_eq!(res["ok"], json!(true), "reply={res}");
    let sid = res["session_id"].as_str().expect("session_id");
    assert_eq!(parent.head_seq().unwrap(), parent_seq_before, "parent store must stay untouched");
    let node = child.node_get(sid).unwrap().expect("persisted in child store");
    assert!(node.has_tag("ui_construction"));
    assert_eq!(node.body["title"], json!("Child Shell"));
    assert_eq!(node.owner, "agent:worker-child");

    // Direct `AttachedBackend` (without `AttachedStore`) also works on `:memory:`.
    let mem = Store::from_backend(Arc::new(MemoryBackend::new()));
    let mut mem_ctx = Context::default();
    mem_ctx.extensions.insert(AttachedBackend::new(
        "default",
        Arc::clone(mem.backend()) as Arc<dyn StoreBackend>,
        true,
    ));
    Ui::auto_disabled().register_agent_ui_context(Path::new(":memory:"), None, None, &mut mem_ctx);
    assert!(mem_ctx.funcs.iter().any(|f| f.name == UI_CONSTRUCT_TOOL_NAME));
}

#[tokio::test]
async fn static_host_returns_404_for_retired_legacy_domain_api_routes() {
    let ui = StaticUi::start().await;
    assert_eq!(ui.get_json("/healthz", 200).await["ok"], json!(true));
    assert_eq!(ui.get_json("/readyz", 200).await["ok"], json!(true));
    assert_eq!(ui.get_json("/config.json", 200).await["role"], json!("ui"));

    for (method, path) in [
        ("GET", "/api/state"),
        ("POST", "/api/node"),
        ("POST", "/api/read"),
        ("GET", "/api/agents"),
        ("GET", "/api/workers"),
        ("GET", "/api/models"),
        ("GET", "/api/models/catalog"),
        ("GET", "/api/tasks"),
        ("GET", "/api/config"),
        ("POST", "/api/restart"),
        ("GET", "/api/events"),
        ("POST", "/api/feedback"),
        ("POST", "/api/update/check"),
        ("GET", "/api/cloud/state"),
        ("GET", "/api/ui/state"),
        ("GET", "/api/observatory/summary"),
    ] {
        let r = ui.http(method, path, &[], None).await;
        assert_eq!(r.status, 404, "retired legacy route {method} {path} must return 404");
    }
    ui.end().await;
}

#[test]
fn ui_uri_hot_reload_auth_token_and_auth_dir_boundaries() {
    assert_eq!(parse_ui_uri("ui://human:alice").unwrap(), "human:alice");
    assert!(parse_ui_uri("http://example.com").is_err());
    assert!(parse_ui_uri("ui://").is_err());

    let tmp = tempfile::tempdir().unwrap();
    let cfg_off = tmp.path().join("off.toml");
    std::fs::write(&cfg_off, "[ui]\nhot_reload = false\nauth_token = \"tok-cfg\"\n").unwrap();
    assert_eq!(ui_config_hot_reload(Some(&cfg_off)).unwrap(), Some(false));
    assert_eq!(
        resolve_ui_auth_token(Some("  tok-cli  "), Some(&cfg_off)).unwrap().as_deref(),
        Some("tok-cli")
    );
    let cfg_on = tmp.path().join("on.toml");
    std::fs::write(&cfg_on, "[ui]\nhot_reload = true\n").unwrap();
    assert_eq!(ui_config_hot_reload(Some(&cfg_on)).unwrap(), Some(true));
    let cfg_def = tmp.path().join("def.toml");
    std::fs::write(&cfg_def, "").unwrap();
    assert_eq!(ui_config_hot_reload(Some(&cfg_def)).unwrap(), None);

    let store_dir = tmp.path().join("store");
    let auth_ok = tmp.path().join("auth");
    std::fs::create_dir_all(&store_dir).unwrap();
    std::fs::create_dir_all(&auth_ok).unwrap();
    let db = store_dir.join("store.db");
    assert!(validate_auth_dir_outside_stores(&store_dir.join("auth"), [db.as_path()]).is_err());
    assert!(validate_auth_dir_outside_stores(&auth_ok, [db.as_path()]).is_ok());
}
