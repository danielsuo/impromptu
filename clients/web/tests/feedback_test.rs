//! `[ui.feedback]` settings validation, routing discovery, and retired `/api/feedback*` route
//! checks on `StaticUiHost`.

use crate::common::{json, StaticUi};
use impromptu_ui::settings::{
    extract_ui_feedback_routing, load_ui_feedback_routing, validate_feedback_destination,
    validate_feedback_github_repo, validate_ui_settings_value, FeedbackDestination,
    FeedbackRoutingConfig, DEFAULT_FEEDBACK_GITHUB_REPO,
};
use impromptu_ui::static_host::{StaticUiConfig, StaticUiHost, StaticUiHostError};

#[tokio::test]
async fn feedback_settings_validation_and_retired_routes_return_404() {
    assert!(validate_ui_settings_value(&json!({
        "feedback": {
            "channel": "imp::flywheel",
            "timeout_secs": 30,
            "default_destination": "github",
            "github_repo": "danielsuo/impromptu"
        }
    }))
    .is_ok());
    assert!(validate_ui_settings_value(&json!({
        "feedback": {
            "default_destination": "  IMPROMPTU ",
            "github_repo": "  acme-org/my_repo.v2  "
        }
    }))
    .is_ok());
    assert!(validate_ui_settings_value(&json!({
        "feedback": {
            "default_destination": null,
            "github_repo": null
        }
    }))
    .is_ok());
    assert!(validate_ui_settings_value(&json!({
        "feedback": {"timeout_secs": 0}
    }))
    .is_err());

    for bad_dest in ["", "   ", "local", "self-solve", "github\n", "github\0", "slack"] {
        assert!(
            validate_feedback_destination(bad_dest).is_err(),
            "expected invalid default_destination {bad_dest:?} to fail"
        );
        assert!(
            validate_ui_settings_value(&json!({"feedback": {"default_destination": bad_dest}}))
                .is_err(),
            "expected invalid ui.feedback.default_destination {bad_dest:?} to fail"
        );
    }
    assert!(validate_ui_settings_value(&json!({"feedback": {"default_destination": 7}})).is_err());

    for bad_repo in [
        "",
        "   ",
        "impromptu",
        "danielsuo/",
        "/impromptu",
        "a/b/c",
        "https://github.com/danielsuo/impromptu",
        "javascript:alert(1)/x",
        "../impromptu",
        "danielsuo/..",
        "danielsuo/.",
        "danielsuo/a..b",
        "danielsuo/impromptu.git",
        "danielsuo/impromptu.GIT",
        "danielsuo/impromptu?labels=x",
        "danielsuo/impromptu#frag",
        "danielsuo/impromptu\n",
        "-bad/repo",
        "bad-/repo",
        "bad--owner/repo",
        "bad_owner/repo",
        "owner/.hidden",
        "owner/has space",
        "owner@evil.com/repo",
    ] {
        assert!(
            validate_feedback_github_repo(bad_repo).is_err(),
            "expected invalid github_repo {bad_repo:?} to fail"
        );
        assert!(
            validate_ui_settings_value(&json!({"feedback": {"github_repo": bad_repo}})).is_err(),
            "expected invalid ui.feedback.github_repo {bad_repo:?} to fail"
        );
        assert!(
            matches!(
                StaticUiHost::builder(StaticUiConfig {
                    feedback_github_repo: Some(bad_repo.into()),
                    ..StaticUiConfig::default()
                })
                .build(),
                Err(StaticUiHostError::InvalidConfig(_))
            ),
            "expected StaticUiHost to reject invalid github_repo {bad_repo:?}"
        );
    }
    assert!(validate_ui_settings_value(&json!({"feedback": {"github_repo": true}})).is_err());
    assert!(validate_feedback_github_repo(&format!("{}/repo", "a".repeat(40))).is_err());
    assert!(validate_feedback_github_repo(&format!("owner/{}", "r".repeat(101))).is_err());
    assert_eq!(
        validate_feedback_github_repo(&format!("{}/{}", "a".repeat(39), "r".repeat(100))).unwrap(),
        format!("{}/{}", "a".repeat(39), "r".repeat(100))
    );

    let u = StaticUi::start().await;
    assert_eq!(u.http("POST", "/api/feedback", &[], Some("{}")).await.status, 404);
    assert_eq!(u.http("POST", "/api/feedback/promote", &[], Some("{}")).await.status, 404);
    u.end().await;
}

#[tokio::test]
async fn feedback_routing_defaults_and_overrides_flow_through_config_and_static_host() {
    let default_routing = FeedbackRoutingConfig::default();
    assert_eq!(default_routing.default_destination, FeedbackDestination::Github);
    assert_eq!(default_routing.default_destination.as_str(), "github");
    assert_eq!(default_routing.github_repo, DEFAULT_FEEDBACK_GITHUB_REPO);
    assert_eq!(DEFAULT_FEEDBACK_GITHUB_REPO, "danielsuo/impromptu");
    assert_eq!(extract_ui_feedback_routing(None).unwrap(), default_routing);
    assert_eq!(extract_ui_feedback_routing(Some(&json!({}))).unwrap(), default_routing);
    assert!(extract_ui_feedback_routing(Some(&json!("nope"))).is_err());
    assert!(extract_ui_feedback_routing(Some(&json!({"feedback": "nope"}))).is_err());

    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.toml");
    assert_eq!(load_ui_feedback_routing(Some(&missing)).unwrap(), default_routing);

    let custom_cfg = dir.path().join("custom.toml");
    std::fs::write(
        &custom_cfg,
        "[ui.feedback]\ndefault_destination = \" impromptu \"\ngithub_repo = \" acme/impromptu-fork \"\n",
    )
    .unwrap();
    let loaded = load_ui_feedback_routing(Some(&custom_cfg)).unwrap();
    assert_eq!(loaded.default_destination, FeedbackDestination::Impromptu);
    assert_eq!(loaded.github_repo, "acme/impromptu-fork");

    let bad_cfg = dir.path().join("bad.toml");
    std::fs::write(&bad_cfg, "[ui.feedback]\ngithub_repo = \"https://evil.example/a/b\"\n")
        .unwrap();
    assert!(load_ui_feedback_routing(Some(&bad_cfg)).is_err());

    // Default StaticUiHost advertises github + danielsuo/impromptu on /config.json and
    // /api/mvp/plugins while preserving boolean feedback_destination=false and clean /api/hello.
    let def = StaticUi::start().await;
    let def_cfg = def.get_json("/config.json", 200).await;
    assert_eq!(def_cfg["feedback_default_destination"], "github");
    assert_eq!(def_cfg["feedback_github_repo"], "danielsuo/impromptu");
    assert_eq!(def_cfg.get("feedback_channel"), None);
    let def_mvp = def.get_json("/api/mvp/plugins", 200).await;
    assert_eq!(def_mvp["feedback_destination"], false);
    assert_eq!(def_mvp["feedback_default_destination"], "github");
    assert_eq!(def_mvp["feedback_github_repo"], "danielsuo/impromptu");
    let def_hello = def.get_json("/api/hello", 200).await;
    assert_eq!(def_hello.get("feedback_default_destination"), None);
    assert_eq!(def_hello.get("feedback_github_repo"), None);
    def.end().await;

    // Explicit overrides propagate cleanly on both embedded host and IMP_UI_ASSETS_ROOT overlay.
    let overlay_root = dir.path().join("overlay");
    std::fs::create_dir_all(overlay_root.join("packages")).unwrap();
    for ov in [None, Some(overlay_root)] {
        let custom = StaticUi::start_with(
            |cfg| {
                cfg.ui_assets_root = ov.clone();
                cfg.feedback_channel = Some("imp::flywheel".into());
                cfg.feedback_default_destination = loaded.default_destination;
                cfg.feedback_github_repo = Some(format!("  {}  ", loaded.github_repo));
            },
            Vec::new(),
            Vec::new(),
        )
        .await;
        let c_cfg = custom.get_json("/config.json", 200).await;
        assert_eq!(c_cfg["feedback_channel"], "imp::flywheel");
        assert_eq!(c_cfg["feedback_default_destination"], "impromptu");
        assert_eq!(c_cfg["feedback_github_repo"], "acme/impromptu-fork");
        let c_mvp = custom.get_json("/api/mvp/plugins", 200).await;
        assert_eq!(c_mvp["feedback_destination"], true);
        assert_eq!(c_mvp["feedback_default_destination"], "impromptu");
        assert_eq!(c_mvp["feedback_github_repo"], "acme/impromptu-fork");
        let shell = custom.http("GET", "/shell.html", &[], None).await;
        assert_eq!(shell.status, 200);
        assert!(!shell.body().contains("acme/impromptu-fork"));
        custom.end().await;
    }
}
