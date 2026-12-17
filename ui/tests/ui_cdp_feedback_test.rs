//! Sharded Chrome CDP feedback UI integration tests (`ui:ui_cdp_feedback_test`).

#[path = "store_common.rs"]
mod store_common;
pub(crate) use store_common::common;

mod feedback_modal_test;
mod feedback_pane_test;
mod feedback_test;
