//! Sharded Chrome CDP layout & Channels UI integration tests (`ui:ui_cdp_layout_test`).

#[path = "store_common.rs"]
mod store_common;
pub(crate) use store_common::common;

mod boot_sequence_test;
mod channels_layout_test;
mod feed_scroll_test;
