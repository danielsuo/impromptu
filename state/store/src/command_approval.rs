//! Fail-closed human approval & server-stamped provenance verification for `door == one_way`
//! `agent_command` execution (pure backend verification re-exported from [`impromptu_core::state`]).

use crate::Store;
use impromptu_core::state::{AgentCommandError, AgentCommandNode};
pub use impromptu_core::state::{verify_one_way_approval_backend, BackendOneWayApprovalVerifier};

/// Fail-closed verification of human approval for `door == one_way` commands against `store`.
pub fn verify_one_way_approval(
    store: &Store,
    cmd: &AgentCommandNode,
    server_now_ms: i64,
) -> Result<(), AgentCommandError> {
    verify_one_way_approval_backend(store.backend().as_ref(), cmd, server_now_ms)
}

/// Default [`impromptu_core::state::OneWayApprovalVerifier`] delegating to
/// [`verify_one_way_approval`] over [`crate::command_loop::store_for_command_backend`].
#[derive(Debug, Clone, Copy, Default)]
pub struct StoreOneWayApprovalVerifier;

impl impromptu_core::state::OneWayApprovalVerifier for StoreOneWayApprovalVerifier {
    fn verify_one_way_approval(
        &self,
        store: &std::sync::Arc<dyn impromptu_core::state::StoreBackend>,
        cmd: &AgentCommandNode,
        server_now_ms: i64,
    ) -> Result<(), AgentCommandError> {
        let resolved = crate::command_loop::store_for_command_backend(store);
        verify_one_way_approval(&resolved, cmd, server_now_ms)
    }
}
