//! UI server background usage-backfill daemon and Store `Model` metadata bridge calling
//! [`impromptu_telemetry::backfill`].

use crate::server::ActiveStore;
use crate::trace_rpc::{rpc_since_seq, TraceEntry};
use impromptu_services::plugin_host::PluginHost;
use impromptu_models::Model;
use impromptu_core::config::traces_db_path_for_store;
use impromptu_store::{Store, TableQuery};
use impromptu_telemetry::backfill::{
    backfill_usage_to_store_with_models, load_backfill_cursor, BackfillModelMeta,
};
use impromptu_telemetry::ingest::MAX_TRACE_SCAN_ROWS;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const BACKFILL_INTERVAL: Duration = Duration::from_secs(60);

fn model_usage_meta_map(store: &Store) -> HashMap<String, BackfillModelMeta> {
    let mut out = HashMap::new();
    for m in store.table_query::<Model>(TableQuery::new()).unwrap_or_default() {
        let meta_typed = m.typed_meta();
        let endpoint = meta_typed
            .surface
            .or_else(|| m.surface.clone())
            .unwrap_or_else(|| m.provider.clone());
        let bucket_key = meta_typed
            .bucket_key
            .or_else(|| {
                m.bucket_id.as_deref().filter(|b| !b.is_empty()).map(|b| {
                    let p = if !endpoint.is_empty() { endpoint.as_str() } else { m.provider.as_str() };
                    if p.is_empty() { b.to_string() } else { format!("{p}:{b}") }
                })
            })
            .unwrap_or_default();
        if !m.id.is_empty() {
            out.insert(
                m.id,
                BackfillModelMeta {
                    provider: m.provider,
                    endpoint,
                    bucket_key,
                },
            );
        }
    }
    out
}

pub fn backfill_usage_to_store(
    store: &Store,
    store_path: &Path,
    trace_entries: &[(u64, TraceEntry)],
) -> Result<usize, String> {
    let caller = impromptu_store::Caller::new("usage-backfill");
    if let Err(e) = impromptu_telemetry::migrate_legacy_usage_from_primary(store, &caller) {
        eprintln!("[ui] legacy usage migration failed for {}: {e}", store_path.display());
    }
    if let Err(e) = impromptu_models::migrate_legacy_quota_from_primary(store, &caller) {
        eprintln!("[ui] legacy quota migration failed for {}: {e}", store_path.display());
    }
    let models = model_usage_meta_map(store);
    backfill_usage_to_store_with_models(store, store_path, trace_entries, &models)
}

async fn backfill_active_store(active: &ActiveStore, host: &PluginHost) -> Result<usize, String> {
    let sp = active.store_path.clone();
    let cursor = load_backfill_cursor(&sp);
    let mut trace_entries = Vec::new();
    if traces_db_path_for_store(&sp).is_file() {
        let mut seq_cursor = cursor.trace_seq as i64;
        while trace_entries.len() < MAX_TRACE_SCAN_ROWS {
            let Some(batch) = rpc_since_seq(host, &sp, seq_cursor, None, 5000, false).await else {
                break;
            };
            if batch.is_empty() {
                break;
            }
            let full = batch.len() == 5000;
            if let Some(last) = batch.last() {
                seq_cursor = seq_cursor.max(last.seq);
            }
            for e in batch {
                if let Ok(seq_u64) = u64::try_from(e.seq) {
                    trace_entries.push((seq_u64, e));
                }
            }
            if !full {
                break;
            }
        }
    }
    let store = active.store.clone();
    tokio::task::spawn_blocking(move || backfill_usage_to_store(&store, &sp, &trace_entries))
        .await
        .map_err(|e| format!("backfill join: {e}"))?
}

pub(crate) fn spawn_usage_backfill(
    mut active_rx: watch::Receiver<ActiveStore>,
    plugin_host: Arc<PluginHost>,
    stop: CancellationToken,
) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(BACKFILL_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let active = active_rx.borrow().clone();
            if let Err(e) = backfill_active_store(&active, &plugin_host).await {
                eprintln!("[ui] usage backfill skipped for {}: {e}", active.store_path.display());
            }
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = active_rx.changed() => {},
                _ = tick.tick() => {},
            }
        }
    });
}
