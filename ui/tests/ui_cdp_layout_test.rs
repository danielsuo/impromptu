//! Sharded Chrome CDP layout & Channels UI integration tests (`ui:ui_cdp_layout_test`).

#[path = "store_common.rs"]
mod store_common;
pub(crate) use store_common::common;

mod boot_sequence_test;
mod channels_layout_test;
mod channels_live_test;
mod channels_mobile_test;
mod feed_scroll_test;
mod mobile_topbar_forehead_test;
mod select_styles_test;
