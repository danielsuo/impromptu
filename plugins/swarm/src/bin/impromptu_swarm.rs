//! Out-of-process `impromptu-swarm` JSON-RPC plugin hosting Store-scope [`Swarm`] coordination
//! rules over stdio with zero direct database access.

use impromptu_store::{EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE};
use impromptu_swarm::store_util::build_oop_store_plugin_with_host;
use impromptu_swarm::{
    Swarm, EVENT_CRON_TICK, EVENT_REVIEW_CHANGES_REQUESTED, EVENT_TASK_APPROVED,
    EVENT_TASK_UNBLOCKED, EVENT_WAKE_DISPATCH, SWARM_NAME,
};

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
    #[cfg(feature = "store")]
    let builder = impromptu_swarm::attach_oop_swarm_domain_tools(builder);
    if let Err(err) = builder.serve_stdio().await {
        eprintln!("[impromptu-swarm] fatal: {err}");
        std::process::exit(1);
    }
}
