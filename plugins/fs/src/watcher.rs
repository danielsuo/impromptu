//! General `notify`-backed filesystem watcher, debounced `fs.changed` event emitter,
//! and `watched_paths` `Store` table synchronization.

use crate::contract::{
    ListWatchesArgs, ListWatchesResult, UnwatchArgs, UnwatchResult, WatchArgs, WatchResult,
    EVENT_FS_CHANGED, TABLE_WATCHED_PATHS, TOOL_FS_LIST_WATCHES, TOOL_FS_UNWATCH, TOOL_FS_WATCH,
};
use crate::fs::resolve_unjailed_path;
use crate::policy::SafeFs;
use impromptu_core::config::{resolve_path, try_load_config_section};
use impromptu_core::err_if;
use impromptu_core::plugin::{EmitMsg, PluginPeerSlot};
use impromptu_store::rpc::{
    StoreTableDeleteParams, StoreTablePutParams, METHOD_STORE_TABLE_DELETE, METHOD_STORE_TABLE_PUT,
};
use impromptu_core::{Func, Output};
use impromptu_turn::{schema_for, FuncToolExt};
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

const DEFAULT_DEBOUNCE_MS: u64 = 120;
const IGNORE_SEGMENTS: &[&str] = &[".git", ".jj", "target", "node_modules", "__pycache__"];

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, impromptu_turn::JsonSchema)]
pub struct WatchEntry {
    pub id: String,
    pub path: String,
    pub recursive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, impromptu_turn::JsonSchema)]
pub struct FsChangeBatch {
    pub path: String,
    pub paths: Vec<String>,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub ts_ms: i64,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct FsWatchConfig {
    pub watch_paths: Vec<String>,
    pub hot_reload: bool,
    pub debounce_ms: Option<u64>,
}

impl FsWatchConfig {
    pub fn parse_watch_paths_env(raw: &str) -> Result<Vec<String>, String> {
        if raw.trim_start().starts_with('[') {
            serde_json::from_str::<Vec<String>>(raw)
                .map_err(|e| format!("invalid IMP_FS_WATCH_PATHS JSON array: {e}"))
        } else {
            Ok(raw
                .split(['\n', ','])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect())
        }
    }

    fn load_from_env_and_config_with_warnings(
        cfg_path: Option<&Path>,
        env: &std::collections::BTreeMap<String, String>,
    ) -> (Self, Vec<String>) {
        use impromptu_core::plugin::env_or_process;
        let mut warnings = Vec::new();
        let mut cfg = match cfg_path {
            Some(p) => match try_load_config_section::<Self>(p, "fs") {
                Ok(v) => v,
                Err(e) => {
                    warnings.push(format!("invalid [fs] config in '{}': {e}", p.display()));
                    Self::default()
                }
            },
            None => Self::default(),
        };
        if let Some(raw) = env_or_process(env, "IMP_FS_WATCH_PATHS") {
            match Self::parse_watch_paths_env(&raw) {
                Ok(extra) => cfg.watch_paths.extend(extra),
                Err(e) => warnings.push(e),
            }
        }
        if let Some(v) = env_or_process(env, "IMP_FS_HOT_RELOAD") {
            let t = v.trim().to_ascii_lowercase();
            if matches!(t.as_str(), "1" | "true" | "yes") {
                cfg.hot_reload = true;
            }
        }
        if let Some(v) = env_or_process(env, "IMP_FS_DEBOUNCE_MS") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                match trimmed.parse::<u64>() {
                    Ok(ms) => cfg.debounce_ms = Some(ms),
                    Err(e) => {
                        warnings.push(format!("invalid IMP_FS_DEBOUNCE_MS '{trimmed}': {e}"));
                    }
                }
            }
        }
        (cfg, warnings)
    }

    pub fn try_from_env_and_config(cfg_path: Option<&Path>) -> Result<Self, String> {
        let (cfg, warnings) =
            Self::load_from_env_and_config_with_warnings(cfg_path, &Default::default());
        if let Some(first) = warnings.into_iter().next() {
            return Err(first);
        }
        Ok(cfg)
    }

    pub fn from_env_and_config(cfg_path: Option<&Path>) -> Self {
        Self::from_env_map_and_config(cfg_path, &Default::default())
    }

    pub fn from_env_map_and_config(
        cfg_path: Option<&Path>,
        env: &std::collections::BTreeMap<String, String>,
    ) -> Self {
        let (cfg, warnings) = Self::load_from_env_and_config_with_warnings(cfg_path, env);
        for w in warnings {
            eprintln!("[fs] warning: {w}");
        }
        cfg
    }

    pub fn debounce(&self) -> Duration {
        Duration::from_millis(self.debounce_ms.unwrap_or(DEFAULT_DEBOUNCE_MS).clamp(20, 5_000))
    }
}

#[derive(Debug, Clone)]
struct RawFsSignal {
    kind: &'static str,
    paths: Vec<PathBuf>,
}

struct WatchState {
    watcher: RecommendedWatcher,
    watches: BTreeMap<String, WatchEntry>,
}

type ChangeCallback = Arc<dyn Fn(FsChangeBatch) + Send + Sync>;

struct Inner {
    state: Mutex<WatchState>,
    root_dir: Option<PathBuf>,
    policy: Mutex<Option<SafeFs>>,
    debounce: Duration,
    peer: Mutex<Option<PluginPeerSlot>>,
    on_change: Mutex<Option<ChangeCallback>>,
}

#[derive(Clone)]
pub struct FsWatcherManager {
    inner: Arc<Inner>,
}

fn should_ignore_path(p: &Path) -> bool {
    if p.components().any(|c| {
        c.as_os_str().to_str().is_some_and(|s| IGNORE_SEGMENTS.contains(&s))
    }) {
        return true;
    }
    let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name == ".DS_Store"
        || name.ends_with('~')
        || name.ends_with(".swp")
        || name.ends_with(".swo")
        || name.ends_with(".tmp")
}

fn event_kind_label(kind: &EventKind) -> Option<&'static str> {
    match kind {
        EventKind::Create(_) => Some("create"),
        EventKind::Modify(_) => Some("modify"),
        EventKind::Remove(_) => Some("remove"),
        EventKind::Access(_) => None,
        EventKind::Any | EventKind::Other => Some("change"),
    }
}

fn watch_id_for(canon_path: &Path) -> String {
    format!("watch:{}", canon_path.to_string_lossy())
}

fn match_watch<'a>(
    changed: &Path,
    watches: &'a BTreeMap<String, WatchEntry>,
) -> Option<&'a WatchEntry> {
    let norm = std::fs::canonicalize(changed).unwrap_or_else(|_| changed.to_path_buf());
    watches
        .values()
        .filter(|w| {
            let wp = Path::new(&w.path);
            norm == wp || (w.recursive && norm.starts_with(wp)) || (!w.recursive && norm.parent() == Some(wp))
        })
        .max_by_key(|w| w.path.len())
}

async fn store_put_watch(slot: PluginPeerSlot, entry: WatchEntry) {
    let Some(peer) = slot.wait().await else { return };
    let params = StoreTablePutParams {
        table: TABLE_WATCHED_PATHS.into(),
        pk: Some(json!(entry.id)),
        row: json!({
            "id": entry.id,
            "path": entry.path,
            "recursive": entry.recursive,
            "label": entry.label,
            "updated_ms": entry.updated_ms,
        }),
        ..Default::default()
    };
    let _ = peer
        .call_typed::<StoreTablePutParams, Value>(
            METHOD_STORE_TABLE_PUT,
            &params,
            Some(Duration::from_secs(5)),
            Some(slot.stop.clone()),
        )
        .await;
}

async fn store_delete_watch(slot: PluginPeerSlot, watch_id: String) {
    let Some(peer) = slot.wait().await else { return };
    let params = StoreTableDeleteParams {
        table: TABLE_WATCHED_PATHS.into(),
        pk: json!(watch_id),
        ..Default::default()
    };
    let _ = peer
        .call_typed::<StoreTableDeleteParams, Value>(
            METHOD_STORE_TABLE_DELETE,
            &params,
            Some(Duration::from_secs(5)),
            Some(slot.stop.clone()),
        )
        .await;
}

impl FsWatcherManager {
    pub fn new(root_dir: Option<PathBuf>, debounce: Duration) -> Result<Self, String> {
        Self::new_with_stop(root_dir, debounce, tokio_util::sync::CancellationToken::new())
    }

    pub fn new_with_stop(
        root_dir: Option<PathBuf>,
        debounce: Duration,
        stop: tokio_util::sync::CancellationToken,
    ) -> Result<Self, String> {
        let (tx, mut rx) = mpsc::unbounded_channel::<RawFsSignal>();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(ev) = res else { return };
            let Some(kind) = event_kind_label(&ev.kind) else { return };
            let paths: Vec<PathBuf> =
                ev.paths.into_iter().filter(|p| !should_ignore_path(p)).collect();
            if !paths.is_empty() {
                let _ = tx.send(RawFsSignal { kind, paths });
            }
        })
        .map_err(|e| format!("failed to initialize file watcher: {e}"))?;
        let _ = watcher.configure(Config::default());

        let mgr = Self {
            inner: Arc::new(Inner {
                state: Mutex::new(WatchState { watcher, watches: BTreeMap::new() }),
                root_dir,
                policy: Mutex::new(None),
                debounce: debounce.clamp(Duration::from_millis(20), Duration::from_secs(5)),
                peer: Mutex::new(None),
                on_change: Mutex::new(None),
            }),
        };

        let inner = mgr.inner.clone();
        tokio::spawn(async move {
            Self::run_debounce_loop(inner, &mut rx, stop).await;
        });
        Ok(mgr)
    }

    pub fn set_peer(&self, slot: PluginPeerSlot) {
        *crate::lock_or_recover(&self.inner.peer) = Some(slot.clone());
        let watches = self.list_watches();
        tokio::spawn(async move {
            for w in watches {
                store_put_watch(slot.clone(), w).await;
            }
        });
    }

    pub fn set_on_change(&self, cb: ChangeCallback) {
        *crate::lock_or_recover(&self.inner.on_change) = Some(cb);
    }

    async fn run_debounce_loop(
        inner: Arc<Inner>,
        rx: &mut mpsc::UnboundedReceiver<RawFsSignal>,
        stop: tokio_util::sync::CancellationToken,
    ) {
        loop {
            let first = tokio::select! {
                _ = stop.cancelled() => break,
                maybe = rx.recv() => match maybe {
                    Some(sig) => sig,
                    None => break,
                }
            };
            let mut batch: Vec<RawFsSignal> = vec![first];
            let sleep = tokio::time::sleep(inner.debounce);
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = &mut sleep => break,
                    maybe = rx.recv() => match maybe {
                        Some(sig) => batch.push(sig),
                        None => break,
                    }
                }
            }
            Self::flush_batch(&inner, batch);
        }
    }

    fn flush_batch(inner: &Arc<Inner>, batch: Vec<RawFsSignal>) {
        let watches = crate::lock_or_recover(&inner.state).watches.clone();
        let mut grouped: BTreeMap<(Option<String>, &'static str), BTreeSet<String>> = BTreeMap::new();
        for sig in batch {
            for p in sig.paths {
                let wid = match_watch(&p, &watches).map(|w| w.id.clone());
                grouped.entry((wid, sig.kind)).or_default().insert(p.to_string_lossy().into());
            }
        }
        let ts_ms = now_ms();
        let peer_opt = crate::lock_or_recover(&inner.peer).clone();
        let cb_opt = crate::lock_or_recover(&inner.on_change).clone();
        for ((watch_id, kind), paths_set) in grouped {
            let paths: Vec<String> = paths_set.into_iter().collect();
            let Some(primary) = paths.first().cloned() else { continue };
            let label = watch_id.as_ref().and_then(|id| watches.get(id)).and_then(|w| w.label.clone());
            let ev = FsChangeBatch {
                path: primary,
                paths,
                kind: kind.to_string(),
                watch_id,
                label,
                ts_ms,
            };
            if let Some(ref cb) = cb_opt {
                cb(ev.clone());
            }
            if let Some(ref slot) = peer_opt {
                if let Ok(payload) = serde_json::to_value(&ev) {
                    slot.try_emit(EmitMsg {
                        kind: EVENT_FS_CHANGED.into(),
                        payload,
                        parts: Vec::new(),
                        priority: 0,
                        ..Default::default()
                    });
                }
            }
        }
    }

    pub fn set_policy(&self, policy: Option<SafeFs>) {
        *crate::lock_or_recover(&self.inner.policy) = policy;
    }

    pub fn with_policy(self, policy: SafeFs) -> Self {
        self.set_policy(Some(policy));
        self
    }

    pub fn watch(&self, raw_path: &str, recursive: bool, label: Option<&str>) -> Result<WatchEntry, String> {
        if let Some(ref pol) = *crate::lock_or_recover(&self.inner.policy) {
            pol.check_watch_path(raw_path)?;
        }
        let resolved = resolve_unjailed_path(self.inner.root_dir.as_deref(), raw_path)?;
        err_if(!resolved.exists(), format!("watch path '{raw_path}' does not exist"))?;
        let canon = std::fs::canonicalize(&resolved)
            .map_err(|e| format!("watch path '{raw_path}': {e}"))?;
        let id = watch_id_for(&canon);
        let entry = WatchEntry {
            id: id.clone(),
            path: canon.to_string_lossy().into(),
            recursive,
            label: label.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
            updated_ms: now_ms(),
        };
        {
            let mut st = crate::lock_or_recover(&self.inner.state);
            let mode = if recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
            st.watcher
                .watch(&canon, mode)
                .map_err(|e| format!("failed to watch '{}': {e}", canon.display()))?;
            st.watches.insert(id, entry.clone());
        }
        if let Some(slot) = crate::lock_or_recover(&self.inner.peer).clone() {
            tokio::spawn(store_put_watch(slot, entry.clone()));
        }
        Ok(entry)
    }

    pub fn unwatch(&self, path: Option<&str>, watch_id: Option<&str>) -> Result<Option<WatchEntry>, String> {
        let target_id = if let Some(id) = watch_id.map(str::trim).filter(|s| !s.is_empty()) {
            id.to_string()
        } else if let Some(raw) = path.map(str::trim).filter(|s| !s.is_empty()) {
            let resolved = resolve_unjailed_path(self.inner.root_dir.as_deref(), raw)?;
            let canon = std::fs::canonicalize(&resolved).unwrap_or(resolved);
            watch_id_for(&canon)
        } else {
            return Err("fs_unwatch requires either 'path' or 'watch_id'".into());
        };
        let removed = {
            let mut st = crate::lock_or_recover(&self.inner.state);
            let removed = st.watches.remove(&target_id);
            if let Some(ref entry) = removed {
                let _ = st.watcher.unwatch(Path::new(&entry.path));
            }
            removed
        };
        if let Some(ref entry) = removed {
            if let Some(slot) = crate::lock_or_recover(&self.inner.peer).clone() {
                tokio::spawn(store_delete_watch(slot, entry.id.clone()));
            }
        }
        Ok(removed)
    }

    pub fn list_watches(&self) -> Vec<WatchEntry> {
        crate::lock_or_recover(&self.inner.state).watches.values().cloned().collect()
    }

    pub fn apply_startup_config(&self, cfg: &FsWatchConfig, cfg_path: Option<&Path>) {
        let base_dir = cfg_path.and_then(Path::parent);
        for raw in &cfg.watch_paths {
            let p = Path::new(raw);
            let resolved = if p.is_absolute() {
                p.to_path_buf()
            } else if let Some(b) = base_dir {
                b.join(p)
            } else {
                resolve_path(raw).unwrap_or_else(|| p.to_path_buf())
            };
            if resolved.exists() {
                if let Err(e) = self.watch(&resolved.to_string_lossy(), true, Some("config")) {
                    eprintln!("[fs] warning: watch '{}': {e}", resolved.display());
                }
            }
        }
        if cfg.hot_reload {
            if let Some(p) = cfg_path.filter(|p| p.exists()) {
                if let Err(e) = self.watch(&p.to_string_lossy(), false, Some("hot_reload:config")) {
                    eprintln!("[fs] warning: hot_reload config watch: {e}");
                }
            }
        }
    }
}

pub(crate) fn watcher_tools(mgr: FsWatcherManager) -> [Func; 3] {
    let m1 = mgr.clone();
    let watch = Func::tool_typed(
        TOOL_FS_WATCH,
        "Watch a file or directory for changes and emit debounced fs.changed events.",
        move |a: WatchArgs, _| {
            let m = m1.clone();
            async move {
                let entry = m.watch(&a.path, a.recursive.unwrap_or(true), a.label.as_deref())?;
                let res = WatchResult { ok: true, watch: entry };
                Ok(Output::text(
                    serde_json::to_string_pretty(&res).map_err(|e| e.to_string())?,
                ))
            }
        },
    )
    .with_door(impromptu_turn::DoorClass::TwoWay);

    let m2 = mgr.clone();
    let unwatch = Func::tool(
        json!({
            "name": TOOL_FS_UNWATCH,
            "description": "Stop watching a previously watched path or watch_id.",
            "parameters": schema_for::<UnwatchArgs>(),
        }),
        move |inp| {
            let m = m2.clone();
            async move {
                let a: UnwatchArgs = if inp.event.payload.is_null() {
                    UnwatchArgs::default()
                } else {
                    serde_json::from_value(inp.event.payload)
                        .map_err(|e| format!("invalid {TOOL_FS_UNWATCH} args: {e}"))?
                };
                let removed = m.unwatch(a.path.as_deref(), a.watch_id.as_deref())?;
                let res = UnwatchResult { ok: true, removed: removed.is_some(), watch: removed };
                Ok(Output::text(
                    serde_json::to_string_pretty(&res).map_err(|e| e.to_string())?,
                ))
            }
        },
    )
    .with_door(impromptu_turn::DoorClass::TwoWay);

    let list = Func::tool(
        json!({
            "name": TOOL_FS_LIST_WATCHES,
            "description": "List active filesystem watches registered with the fs plugin.",
            "parameters": schema_for::<ListWatchesArgs>(),
        }),
        move |inp| {
            let m = mgr.clone();
            async move {
                let _a: ListWatchesArgs = if inp.event.payload.is_null() {
                    ListWatchesArgs::default()
                } else {
                    serde_json::from_value(inp.event.payload)
                        .map_err(|e| format!("invalid {TOOL_FS_LIST_WATCHES} args: {e}"))?
                };
                let watches = m.list_watches();
                let res = ListWatchesResult { count: watches.len(), watches };
                Ok(Output::text(
                    serde_json::to_string_pretty(&res).map_err(|e| e.to_string())?,
                ))
            }
        },
    )
    .with_door(impromptu_turn::DoorClass::Read);

    [watch, unwatch, list]
}

pub(crate) fn watcher_tool_decls() -> Vec<impromptu_core::plugin::ToolDecl> {
    use impromptu_core::plugin::ToolDecl;
    use impromptu_turn::DoorClass;
    vec![
        ToolDecl {
            name: TOOL_FS_WATCH.into(),
            description: "Watch a file or directory for changes and emit debounced fs.changed events."
                .into(),
            parameters: schema_for::<WatchArgs>(),
            timeout_ms: None,
            door: Some(DoorClass::TwoWay.as_str().to_string()),
            ..Default::default()
        },
        ToolDecl {
            name: TOOL_FS_UNWATCH.into(),
            description: "Stop watching a previously watched path or watch_id.".into(),
            parameters: schema_for::<UnwatchArgs>(),
            timeout_ms: None,
            door: Some(DoorClass::TwoWay.as_str().to_string()),
            ..Default::default()
        },
        ToolDecl {
            name: TOOL_FS_LIST_WATCHES.into(),
            description: "List active filesystem watches registered with the fs plugin.".into(),
            parameters: schema_for::<ListWatchesArgs>(),
            timeout_ms: None,
            door: Some(DoorClass::Read.as_str().to_string()),
            ..Default::default()
        },
    ]
}
