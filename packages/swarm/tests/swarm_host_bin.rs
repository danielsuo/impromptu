//! Test-only NDJSON subprocess entrypoint wiring `Swarm` + OOP domain tools with
//! `DefaultPluginStoreHost` (mirroring `imp/src/builtins.rs` in-process injection and
//! `packages/automations/tests/cron_host_bin.rs`) for env-isolated armed-UDS and multi-store
//! `oop_parity_test` suites.

#![forbid(unsafe_code)]

use impromptu_core::state::{EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE};
use impromptu_store::tools::DefaultPluginStoreHost;
use impromptu_swarm::store_util::build_oop_store_plugin_with_host;
use impromptu_swarm::{
    attach_oop_swarm_domain_tools_with_host, Swarm, EVENT_CRON_TICK,
    EVENT_REVIEW_CHANGES_REQUESTED, EVENT_TASK_APPROVED, EVENT_TASK_UNBLOCKED, EVENT_WAKE_DISPATCH,
    SWARM_NAME,
};
use std::sync::Arc;

const SWARM_CONSUMED: &[&str] = &[
    EVENT_STORE_COMMIT_BEFORE,
    EVENT_STORE_COMMIT_AFTER,
    EVENT_CRON_TICK,
    EVENT_TASK_UNBLOCKED,
    EVENT_TASK_APPROVED,
    EVENT_REVIEW_CHANGES_REQUESTED,
    EVENT_WAKE_DISPATCH,
];

#[tokio::main]
async fn main() {
    let builder = build_oop_store_plugin_with_host(
        SWARM_NAME,
        env!("CARGO_PKG_VERSION"),
        SWARM_CONSUMED,
        Swarm::from_config_and_host,
    );
    let builder = attach_oop_swarm_domain_tools_with_host(builder, Arc::new(DefaultPluginStoreHost));
    if let Err(err) = builder.serve_stdio().await {
        eprintln!("[swarm_host_bin] fatal: {err}");
        std::process::exit(1);
    }
}
