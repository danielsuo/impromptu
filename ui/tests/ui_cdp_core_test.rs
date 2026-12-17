//! Sharded Chrome CDP core UI integration tests (`ui:ui_cdp_core_test`).

#[path = "store_common.rs"]
mod store_common;
pub(crate) use store_common::common;

mod dynamic_plugins_test;
mod oop_test;
mod routes_test;
mod shortcuts_omni_test;
mod workspace_3win_test;
