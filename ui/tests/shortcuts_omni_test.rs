//! TOML `[ui.shortcuts]` defaults and validation tests.

use crate::common::{json, StaticUi};
use impromptu_ui::settings::validate_ui_settings_value;

#[tokio::test]
async fn shortcuts_toml_config_defaults_and_validation() {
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

    let bad_err = validate_ui_settings_value(&json!({"shortcuts": {"toggle_omni": "BadMod+k"}}))
        .unwrap_err();
    assert!(bad_err.contains("invalid modifier"), "err={bad_err}");
    let dup_err = validate_ui_settings_value(
        &json!({"shortcuts": {"toggle_omni": "Mod+Shift+p", "open_settings": "Mod+Shift+p"}}),
    )
    .unwrap_err();
    assert!(dup_err.contains("duplicate"), "err={dup_err}");

    let u = StaticUi::start().await;
    assert_eq!(u.http("GET", "/api/config", &[], None).await.status, 404);
    u.end().await;
}
