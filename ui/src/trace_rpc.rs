//! Trace DB DTOs and `core::rpc` client wrappers talking to `impromptu-tape` via `PluginHost`.

use impromptu_services::plugin_host::{PluginHost, PluginRunState};
use impromptu_tape::rpc::{
    TapeLatestSeqParams, TapeLatestSeqResult, TapeSinceSeqParams, METHOD_TAPE_LATEST_SEQ,
    METHOD_TAPE_SINCE_SEQ,
};
use impromptu_store::{redact_store_path, redact_uri_passwords_in_text};
use impromptu_tape::traces_db_path_for_store;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const TRACE_RPC_TIMEOUT: Duration = Duration::from_secs(5);
const TRACE_RPC_WARN_INTERVAL_MS: u64 = 30_000;
static LAST_TRACE_RPC_WARN_MS: AtomicU64 = AtomicU64::new(0);

fn warn_trace_rpc_failure(method: &str, err: &str) {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let prev = LAST_TRACE_RPC_WARN_MS.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev) >= TRACE_RPC_WARN_INTERVAL_MS
        && LAST_TRACE_RPC_WARN_MS
            .compare_exchange(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        eprintln!(
            "[ui/trace_rpc] {method} failed while traces.db exists: {}",
            redact_uri_passwords_in_text(err)
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct TraceFileStamp {
    pub(crate) dev: u64,
    pub(crate) ino: u64,
    pub(crate) len: u64,
    pub(crate) mtime_ns: u128,
}

fn read_trace_file_stamp(path: &Path) -> Option<TraceFileStamp> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let (dev, ino) = (0, 0);
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some(TraceFileStamp { dev, ino, len: meta.len(), mtime_ns })
}

pub(crate) type TraceFilesStamp = (Option<TraceFileStamp>, Option<TraceFileStamp>);

pub(crate) fn trace_files_stamp(store_path: &Path) -> TraceFilesStamp {
    let db_path = traces_db_path_for_store(store_path);
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
    (read_trace_file_stamp(&db_path), read_trace_file_stamp(&wal_path))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TraceEntry {
    pub seq: i64,
    pub agent_id: String,
    pub turn: u64,
    pub step: u32,
    pub kind: String,
    pub payload: Value,
    pub created_at: i64,
}

impl impromptu_telemetry::ingest::TraceUsageSource for TraceEntry {
    fn created_at(&self) -> i64 {
        self.created_at
    }
    fn agent_id(&self) -> &str {
        &self.agent_id
    }
    fn kind(&self) -> &str {
        &self.kind
    }
    fn payload(&self) -> &Value {
        &self.payload
    }
}

fn tape_plugin_stopped_in_host(host: &PluginHost) -> bool {
    matches!(host.status("tape").map(|s| s.state), Some(PluginRunState::Stopped))
}

fn tape_plugin_disabled_after_call(host: &PluginHost) -> bool {
    matches!(host.status("tape").map(|s| s.state), None | Some(PluginRunState::Stopped))
}

pub(crate) async fn rpc_latest_seq(host: &PluginHost, store_path: &Path) -> Option<i64> {
    if tape_plugin_stopped_in_host(host) || !traces_db_path_for_store(store_path).is_file() {
        return None;
    }
    let params = serde_json::to_value(TapeLatestSeqParams {
        store_path: Some(redact_store_path(store_path)),
    })
    .ok()?;
    let val = match host
        .call_rpc("tape", METHOD_TAPE_LATEST_SEQ, params, Some(TRACE_RPC_TIMEOUT))
        .await
    {
        Ok(v) => v,
        Err(err) => {
            if !tape_plugin_disabled_after_call(host) {
                warn_trace_rpc_failure(METHOD_TAPE_LATEST_SEQ, &err);
            }
            return None;
        }
    };
    match serde_json::from_value::<TapeLatestSeqResult>(val) {
        Ok(r) => Some(r.seq),
        Err(err) => {
            warn_trace_rpc_failure(METHOD_TAPE_LATEST_SEQ, &err.to_string());
            None
        }
    }
}

pub(crate) async fn rpc_since_seq(
    host: &PluginHost,
    store_path: &Path,
    since_seq: i64,
    agent_id: Option<&str>,
    limit: usize,
    tail: bool,
) -> Option<Vec<TraceEntry>> {
    if tape_plugin_stopped_in_host(host) || !traces_db_path_for_store(store_path).is_file() {
        return None;
    }
    let params = serde_json::to_value(TapeSinceSeqParams {
        store_path: Some(redact_store_path(store_path)),
        since_seq,
        agent_id: agent_id.map(str::to_string),
        limit,
        tail,
    })
    .ok()?;
    let val = match host
        .call_rpc("tape", METHOD_TAPE_SINCE_SEQ, params, Some(TRACE_RPC_TIMEOUT))
        .await
    {
        Ok(v) => v,
        Err(err) => {
            if !tape_plugin_disabled_after_call(host) {
                warn_trace_rpc_failure(METHOD_TAPE_SINCE_SEQ, &err);
            }
            return None;
        }
    };
    let Some(entries) = val.get("entries") else {
        warn_trace_rpc_failure(METHOD_TAPE_SINCE_SEQ, "missing 'entries' field in response");
        return None;
    };
    match serde_json::from_value(entries.clone()) {
        Ok(rows) => Some(rows),
        Err(err) => {
            warn_trace_rpc_failure(METHOD_TAPE_SINCE_SEQ, &err.to_string());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_files_stamp_tracks_db_and_wal_mutations() {
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("store.db");
        let traces_path = traces_db_path_for_store(&store_path);
        let wal_path = PathBuf::from(format!("{}-wal", traces_path.display()));

        assert_eq!(trace_files_stamp(&store_path), (None, None));
        std::fs::write(&traces_path, b"sqlite-header").unwrap();
        let s1 = trace_files_stamp(&store_path);
        assert!(s1.0.is_some() && s1.1.is_none());

        std::fs::write(&wal_path, b"wal-frame-1").unwrap();
        let s2 = trace_files_stamp(&store_path);
        assert_ne!(s2, s1);
        assert!(s2.1.is_some());

        std::fs::write(&wal_path, b"wal-frame-1-appended").unwrap();
        let s3 = trace_files_stamp(&store_path);
        assert_ne!(s3, s2);
    }

    #[tokio::test]
    async fn trace_rpc_reconciles_cold_start_and_stays_silent_when_tape_disabled() {
        use impromptu_core::plugin::PluginSpec;
        use impromptu_services::plugin_host::{DesiredPluginEntry, DesiredPluginSource, EmitSink, PluginHostConfig};
        use std::sync::atomic::AtomicUsize;
        use std::sync::Arc;

        struct CountingSource {
            reconciles: Arc<AtomicUsize>,
            entries: Vec<DesiredPluginEntry>,
        }
        impl DesiredPluginSource for CountingSource {
            fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
                self.reconciles.fetch_add(1, Ordering::SeqCst);
                Ok(self.entries.clone())
            }
            fn ensure_tables(&self, _spec: &PluginSpec) -> Result<(), String> {
                Ok(())
            }
        }
        struct NoopSink;
        impl EmitSink for NoopSink {
            fn emit_plugin_event(
                &self,
                _plugin: &str,
                _event: impromptu_core::Event,
            ) -> Result<(), String> {
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("store.db");
        std::fs::write(traces_db_path_for_store(&store_path), b"sqlite-placeholder").unwrap();

        let reconciles = Arc::new(AtomicUsize::new(0));
        let host = PluginHost::new(
            PluginHostConfig {
                agent_id: "trace-rpc-test".into(),
                lock_path: Some(dir.path().join("plugin_host.lock")),
                ..Default::default()
            },
            Arc::new(CountingSource { reconciles: reconciles.clone(), entries: Vec::new() }),
            Arc::new(NoopSink),
            None,
        );

        // Cold start: status("tape") is None, so rpc_latest_seq MUST still invoke call_rpc
        // (triggering lazy reconcile_once) rather than bypassing cold-start reconciliation,
        // and MUST stay silent (no LAST_TRACE_RPC_WARN_MS advance) when tape is absent.
        assert!(host.status("tape").is_none());
        let warn_before = LAST_TRACE_RPC_WARN_MS.load(Ordering::Relaxed);
        let latest = rpc_latest_seq(&host, &store_path).await;
        assert!(latest.is_none());
        assert!(
            reconciles.load(Ordering::SeqCst) >= 1,
            "cold-start rpc_latest_seq must trigger lazy PluginHost reconcile_once()"
        );
        assert_eq!(
            LAST_TRACE_RPC_WARN_MS.load(Ordering::Relaxed),
            warn_before,
            "disabled/absent tape must not spam warn_trace_rpc_failure"
        );
    }
}
