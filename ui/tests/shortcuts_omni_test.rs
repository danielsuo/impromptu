//! TOML `[ui.shortcuts]`, TypeScript shortcut dispatcher, and floating `W['omni']` CDP tests.

use crate::common::*;

#[tokio::test]
async fn shortcuts_toml_config_defaults_validation_and_state_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        "[ui.shortcuts]\ntoggle_omni = \"Ctrl+Shift+P\"\nopen_settings = \"Alt+s\"\n",
    )
    .unwrap();

    assert_eq!(impromptu_ui::ShortcutsConfig::default().toggle_omni, "Mod+Shift+p");
    assert_eq!(impromptu_ui::ShortcutsConfig::default().toggle_feedback, "Mod+Shift+f");

    let loaded = impromptu_ui::load_ui_shortcuts(Some(&cfg_p)).unwrap();
    assert_eq!(loaded.toggle_omni, "Ctrl+Shift+p");
    assert_eq!(loaded.toggle_feedback, "Mod+Shift+f");
    assert_eq!(loaded.open_settings, "Alt+s");
    assert_eq!(loaded.dismiss, "Escape");
    assert!(impromptu_ui::validate_shortcuts(&loaded).is_ok());

    let dup =
        impromptu_ui::ShortcutsConfig { open_settings: "Mod+Shift+p".into(), ..Default::default() };
    assert!(impromptu_ui::validate_shortcuts(&dup).is_err());

    let u = Ui::start_cfg("shortcuts.db", move |c| c.with_config_path(&cfg_p)).await;
    let st = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st["shortcuts"]["toggle_omni"], json!("Ctrl+Shift+p"));
    assert_eq!(st["shortcuts"]["toggle_feedback"], json!("Mod+Shift+f"));
    assert_eq!(st["shortcuts"]["open_settings"], json!("Alt+s"));
    assert_eq!(st["shortcuts"]["focus_tmux_cmd"], json!("Mod+;"));
    assert_eq!(st["shortcuts"]["dismiss"], json!("Escape"));

    let cfg_get = u.req("GET", "/api/config", None, 200).await;
    assert_eq!(cfg_get["config"]["ui"]["shortcuts"]["toggle_omni"], json!("Ctrl+Shift+p"));
    assert_eq!(cfg_get["config"]["ui"]["shortcuts"]["toggle_feedback"], json!("Mod+Shift+f"));
    assert_eq!(cfg_get["config"]["ui"]["shortcuts"]["next_window"], json!("Mod+]"));

    let bad_sc = u
        .req(
            "POST",
            "/api/config",
            Some(&json!({"config":{"ui":{"shortcuts":{"toggle_omni":"BadMod+k"}}}}).to_string()),
            400,
        )
        .await;
    assert!(bad_sc["error"].as_str().unwrap_or("").contains("invalid modifier"));

    let dup_sc = u
        .req(
            "POST",
            "/api/config",
            Some(&json!({"config":{"ui":{"shortcuts":{"toggle_omni":"Mod+Shift+p","open_settings":"Mod+Shift+p"}}}}).to_string()),
            400,
        )
        .await;
    assert!(dup_sc["error"].as_str().unwrap_or("").contains("duplicate"));

    u.end().await;
}

