//! Transport-drop reconnection loop and subscription recovery for [`McpManager`].

use crate::config::{compute_backoff_delay_ms, McpReconnectConfig, McpServerConfig};
use crate::manager::{ConnectedServer, McpManager, SHUTDOWN_UNSUBSCRIBE_TIMEOUT};
use crate::transport::{McpNotification, McpTransport, McpTransportDrop};
use impromptu_host::config::redact::redact_secrets;
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub(super) struct ReconnectTask {
    pub(super) epoch: u64,
    pub(super) cancel: CancellationToken,
    pub(super) handle: JoinHandle<()>,
}

struct DropReconnectPlan {
    srv_cfg: McpServerConfig,
    policy: McpReconnectConfig,
    expected_epoch: u64,
    old_conn: Option<ConnectedServer>,
}

struct ReconnectCommitCtx<'a> {
    expected_epoch: u64,
    attempt: u32,
    req_timeout: Duration,
    tok: &'a CancellationToken,
}

impl McpManager {
    pub(super) fn cancel_reconnect_task(&self, server: &str) {
        if let Some(t) = self
            .reconnect_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(server)
        {
            t.cancel.cancel();
            t.handle.abort();
        }
    }

    pub(super) fn cancel_all_reconnect_tasks(&self) {
        let drained: Vec<ReconnectTask> = {
            let mut map = self
                .reconnect_tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let keys: Vec<String> = map.keys().cloned().collect();
            keys.into_iter().filter_map(|k| map.remove(&k)).collect()
        };
        for t in drained {
            t.cancel.cancel();
            t.handle.abort();
        }
    }

    fn remove_reconnect_task_if_epoch(&self, server: &str, expected_epoch: u64) {
        let mut map = self
            .reconnect_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if map.get(server).is_some_and(|t| t.epoch == expected_epoch) {
            map.remove(server);
        }
    }

    async fn prepare_drop_reconnect(&self, drop_ev: &McpTransportDrop) -> Option<DropReconnectPlan> {
        let mut guard = self.state.write().await;
        let srv_cfg = guard.config.servers.get(&drop_ev.server)?.clone();
        if !srv_cfg.enabled {
            return None;
        }
        let current_epoch = guard.server_epochs.get(&drop_ev.server).copied().unwrap_or(0);
        if current_epoch != drop_ev.epoch {
            return None;
        }
        let conn_ep = guard.servers.get(&drop_ev.server).map(|c| c.epoch)?;
        if conn_ep != drop_ev.epoch || guard.reconnecting.contains(&drop_ev.server) {
            return None;
        }
        let policy = guard.config.effective_reconnect(&srv_cfg);
        if !policy.enabled || policy.max_retries == 0 {
            let old = guard.servers.remove(&drop_ev.server);
            guard
                .errors
                .insert(drop_ev.server.clone(), redact_secrets(&drop_ev.reason));
            self.sync_tool_index(&mut guard);
            drop(guard);
            if let Some(prev) = old {
                prev.transport.shutdown().await;
            }
            return None;
        }
        let old = guard.servers.remove(&drop_ev.server);
        guard.reconnecting.insert(drop_ev.server.clone());
        guard.reconnect_attempts.insert(drop_ev.server.clone(), 0);
        guard.errors.insert(
            drop_ev.server.clone(),
            format!("disconnected ({}); reconnecting...", redact_secrets(&drop_ev.reason)),
        );
        self.sync_tool_index(&mut guard);
        Some(DropReconnectPlan {
            srv_cfg,
            policy,
            expected_epoch: current_epoch,
            old_conn: old,
        })
    }

    pub(super) async fn handle_transport_drop(self: &Arc<Self>, drop_ev: McpTransportDrop) {
        let Some(plan) = self.prepare_drop_reconnect(&drop_ev).await else {
            return;
        };
        if let Some(prev) = plan.old_conn {
            prev.transport.shutdown().await;
        }
        let tok = CancellationToken::new();
        let tok_c = tok.clone();
        let weak: Weak<Self> = Arc::downgrade(self);
        let server_name = drop_ev.server.clone();
        let server_name_map = drop_ev.server;

        let mut map = self
            .reconnect_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = map.remove(&server_name_map) {
            prev.cancel.cancel();
            prev.handle.abort();
        }
        let expected_epoch = plan.expected_epoch;
        let handle = self.rt_handle.spawn(run_reconnect_loop(
            weak,
            server_name,
            plan.srv_cfg,
            plan.policy,
            expected_epoch,
            drop_ev.reason,
            tok_c,
        ));
        map.insert(
            server_name_map,
            ReconnectTask {
                epoch: expected_epoch,
                cancel: tok,
                handle,
            },
        );
    }

    async fn commit_reconnect_success(
        &self,
        server_name: &str,
        conn: ConnectedServer,
        ctx: ReconnectCommitCtx<'_>,
    ) {
        let uris: Vec<String> = self
            .state
            .read()
            .await
            .subscriptions
            .get(server_name)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        let resubscribed = resubscribe_uris(&conn.transport, &uris, ctx.req_timeout).await;
        let mut guard = self.state.write().await;
        let cur_ep = guard.server_epochs.get(server_name).copied().unwrap_or(0);
        if cur_ep != ctx.expected_epoch || ctx.tok.is_cancelled() {
            drop(guard);
            conn.transport.shutdown().await;
            self.remove_reconnect_task_if_epoch(server_name, ctx.expected_epoch);
            return;
        }
        guard.reconnecting.remove(server_name);
        guard.errors.remove(server_name);
        guard.servers.insert(server_name.to_string(), conn);
        self.sync_tool_index(&mut guard);
        drop(guard);
        let _ = self.notify_tx.send(McpNotification {
            server: server_name.to_string(),
            method: "notifications/tools/list_changed".into(),
            params: Some(json!({
                "reconnected": true,
                "attempts": ctx.attempt + 1,
                "resubscribed": resubscribed,
            })),
        });
        self.remove_reconnect_task_if_epoch(server_name, ctx.expected_epoch);
    }

    async fn commit_reconnect_exhausted(
        &self,
        server_name: &str,
        expected_epoch: u64,
        max_retries: u32,
        last_err: &str,
        tok: &CancellationToken,
    ) {
        let mut guard = self.state.write().await;
        let cur_ep = guard.server_epochs.get(server_name).copied().unwrap_or(0);
        if cur_ep != expected_epoch || tok.is_cancelled() {
            drop(guard);
            self.remove_reconnect_task_if_epoch(server_name, expected_epoch);
            return;
        }
        guard.reconnecting.remove(server_name);
        guard.servers.remove(server_name);
        self.sync_tool_index(&mut guard);
        guard.errors.insert(
            server_name.to_string(),
            format!(
                "reconnect exhausted after {} attempt(s): {}",
                max_retries,
                redact_secrets(last_err)
            ),
        );
        drop(guard);
        self.remove_reconnect_task_if_epoch(server_name, expected_epoch);
    }
}

async fn run_reconnect_loop(
    weak: Weak<McpManager>,
    server_name: String,
    srv_cfg: McpServerConfig,
    policy: McpReconnectConfig,
    expected_epoch: u64,
    initial_reason: String,
    tok: CancellationToken,
) {
    let mut last_err = initial_reason;
    for attempt in 0..policy.max_retries {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64 ^ (attempt as u64).wrapping_mul(0x9e37_79b9))
            .unwrap_or(attempt as u64);
        let delay_ms = compute_backoff_delay_ms(attempt, &policy, seed);
        tokio::select! {
            _ = tok.cancelled() => {
                if let Some(mgr) = weak.upgrade() {
                    mgr.remove_reconnect_task_if_epoch(&server_name, expected_epoch);
                }
                return;
            }
            _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
        }
        let Some(mgr) = weak.upgrade() else {
            return;
        };
        let cfg_opt = {
            let mut guard = mgr.state.write().await;
            let cur_ep = guard.server_epochs.get(&server_name).copied().unwrap_or(0);
            if cur_ep != expected_epoch || tok.is_cancelled() {
                drop(guard);
                mgr.remove_reconnect_task_if_epoch(&server_name, expected_epoch);
                return;
            }
            guard.reconnect_attempts.insert(server_name.clone(), attempt + 1);
            guard.config.clone()
        };
        match mgr.connect_one(&server_name, &srv_cfg, &cfg_opt, expected_epoch).await {
            Ok(conn) => {
                let req_timeout =
                    Duration::from_millis(cfg_opt.effective_request_timeout_ms(&srv_cfg));
                mgr.commit_reconnect_success(
                    &server_name,
                    conn,
                    ReconnectCommitCtx {
                        expected_epoch,
                        attempt,
                        req_timeout,
                        tok: &tok,
                    },
                )
                .await;
                return;
            }
            Err(e) => {
                last_err = e;
                let mut guard = mgr.state.write().await;
                let cur_ep = guard.server_epochs.get(&server_name).copied().unwrap_or(0);
                if cur_ep != expected_epoch || tok.is_cancelled() {
                    drop(guard);
                    mgr.remove_reconnect_task_if_epoch(&server_name, expected_epoch);
                    return;
                }
                guard.errors.insert(
                    server_name.clone(),
                    format!(
                        "reconnect attempt {}/{} failed: {}",
                        attempt + 1,
                        policy.max_retries,
                        redact_secrets(&last_err)
                    ),
                );
            }
        }
    }

    if let Some(mgr) = weak.upgrade() {
        mgr.commit_reconnect_exhausted(
            &server_name,
            expected_epoch,
            policy.max_retries,
            &last_err,
            &tok,
        )
        .await;
    }
}

pub(super) async fn best_effort_unsubscribe(transport: &McpTransport, uris: &BTreeSet<String>) {
    for uri in uris {
        let params = json!({ "uri": uri });
        let _ = transport
            .request("resources/unsubscribe", Some(params), SHUTDOWN_UNSUBSCRIBE_TIMEOUT)
            .await;
    }
}

pub(super) async fn resubscribe_uris(
    transport: &McpTransport,
    uris: &[String],
    timeout: Duration,
) -> Vec<String> {
    let mut ok = Vec::new();
    for uri in uris {
        let params = json!({ "uri": uri });
        if transport
            .request("resources/subscribe", Some(params), timeout)
            .await
            .is_ok()
        {
            ok.push(uri.clone());
        }
    }
    ok
}
