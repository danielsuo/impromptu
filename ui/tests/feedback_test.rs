//! `[ui.feedback]` settings validation and retired `/api/feedback*` route checks on `StaticUiHost`.

use crate::common::{json, StaticUi};
use impromptu_ui::settings::validate_ui_settings_value;

#[tokio::test]
async fn feedback_settings_validation_and_retired_routes_return_404() {
    assert!(validate_ui_settings_value(&json!({
        "feedback": {"channel": "imp::flywheel", "timeout_secs": 30}
    }))
    .is_ok());
    assert!(validate_ui_settings_value(&json!({
        "feedback": {"timeout_secs": 0}
    }))
    .is_err());

    let u = StaticUi::start().await;
    assert_eq!(u.http("POST", "/api/feedback", &[], Some("{}")).await.status, 404);
    assert_eq!(u.http("POST", "/api/feedback/promote", &[], Some("{}")).await.status, 404);
    u.end().await;
}
