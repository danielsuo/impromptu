//! Store-backed Tmux engine construction, persistence, and cross-pane selection hooks.

use crate::server::ActiveStore;
use crate::tmux_ui::layouts::{validate_state_chrome_specs, ChromeMode, DEFAULT_LAYOUT_TMUX};
use impromptu_store::{opt_trimmed, Handle, Store};
use impromptu_swarm::{actor_get, agent_list, MESSAGE_TAG};
use impromptu_tmux::{Event, HookOutcome, TmuxCmd, TmuxEngine, TmuxState};
use serde_json::{json, Value};
use tokio::sync::watch;

fn panes_for_kinds(state: &TmuxState, kinds: &[&str]) -> Vec<String> {
    let mut ids = Vec::new();
    for s in &state.sessions {
        for w in &s.windows {
            for p in w.root.panes() {
                if kinds.contains(&p.kind.as_str()) {
                    ids.push(p.id.clone());
                }
            }
        }
    }
    ids
}

fn pane_spec_by_id(state: &TmuxState, id: &str) -> Option<Value> {
    state
        .sessions
        .iter()
        .flat_map(|s| &s.windows)
        .flat_map(|w| w.root.panes())
        .into_iter()
        .find(|p| p.id == id)
        .map(|p| p.spec.clone())
}

fn resolve_agent_active_node(store: &Store, agent_id: &str) -> Option<String> {
    if let Ok(Some(row)) = actor_get(store, agent_id) {
        if let Some(nid) = opt_trimmed(row.working_on.as_deref()) {
            if store.node_get(&nid).ok().flatten().is_some_and(|n| !n.deleted) {
                return Some(nid);
            }
        }
    }
    let dst = Handle::Agent(agent_id.to_string()).as_str();
    let edges = store.edge_list(None, Some(&dst)).ok()?;
    let mut fallback = None;
    for edge in edges {
        let Ok(Some(node)) = store.node_get(&edge.src) else { continue };
        if node.deleted || node.has_tag(MESSAGE_TAG) || node.has_tag("note") {
            continue;
        }
        if !matches!(node.body["status"].as_str(), Some("resolved" | "done")) {
            return Some(node.id);
        }
        if fallback.is_none() {
            fallback = Some(node.id);
        }
    }
    fallback
}

fn resolve_node_active_agent(store: &Store, node_id: &str) -> Option<String> {
    if let Ok(rows) = agent_list(store, None, None) {
        let mut best: Option<(bool, i64, String)> = None;
        for row in rows {
            let working = opt_trimmed(row.working_on.as_deref());
            if working.as_deref() != Some(node_id) {
                continue;
            }
            let replace = match &best {
                None => true,
                Some((b_off, b_upd, b_id)) => {
                    (!row.offline, row.updated_at, row.short_id()) > (!*b_off, *b_upd, b_id.as_str())
                }
            };
            if replace {
                best = Some((row.offline, row.updated_at, row.short_id().to_string()));
            }
        }
        if let Some((_, _, id)) = best {
            return Some(id);
        }
    }
    if let Ok(edges) = store.edge_list(Some(node_id), None) {
        let mut fallback = None;
        for edge in edges {
            let Some(aid) = edge.dst.strip_prefix("agent:") else { continue };
            if actor_get(store, aid).ok().flatten().is_some() {
                return Some(aid.to_string());
            }
            if fallback.is_none() {
                fallback = Some(aid.to_string());
            }
        }
        if fallback.is_some() {
            return fallback;
        }
    }
    let node = store.node_get(node_id).ok().flatten()?;
    if actor_get(store, node.owner.as_str()).ok().flatten().is_some() {
        return Some(node.owner);
    }
    None
}

pub(crate) fn is_settings_window(w: &impromptu_tmux::Window) -> bool {
    w.name.trim().eq_ignore_ascii_case("settings")
        || { let p = w.root.panes(); !p.is_empty() && p.iter().all(|p| p.kind == "settings") }
}

pub(crate) fn dedup_settings_windows_in_engine(eng: &mut TmuxEngine) -> Vec<Event> {
    let mut events = Vec::new();
    for sess in eng.state().sessions.clone() {
        let mut wins: Vec<_> = sess.windows.iter().filter(|w| is_settings_window(w)).collect();
        if wins.len() <= 1 {
            continue;
        }
        let keep_idx = wins
            .iter()
            .position(|w| w.root.panes().iter().any(|p| p.kind == "settings"))
            .unwrap_or(0);
        let keep_id = wins.remove(keep_idx).id.clone();
        for dup in wins {
            if dup.id != keep_id {
                if let Ok(evs) = eng.run(TmuxCmd::KillWindow { target: dup.id.clone() }) {
                    events.extend(evs);
                }
            }
        }
    }
    events
}

pub(crate) const TMUX_STATE_KIND: &str = "ui_tmux_state";
pub(crate) const TMUX_STATE_NODE_ID: &str = "ui_tmux_state_default";

pub(crate) fn is_tmux_state_event(ev: &impromptu_store::StoreEvent) -> bool {
    (ev.kind == "node.put"
        && (ev.target == TMUX_STATE_NODE_ID
            || ev
                .payload
                .get("tags")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(TMUX_STATE_KIND)))))
        || (ev.kind == "node.deleted" && ev.target == TMUX_STATE_NODE_ID)
}

type SavedTmuxStateSlot = std::sync::Arc<std::sync::Mutex<Option<(u64, Vec<u8>)>>>;

#[derive(Clone)]
pub(crate) struct TmuxStatePersister {
    tx: watch::Sender<Option<TmuxState>>,
    dirty: std::sync::Arc<std::sync::atomic::AtomicBool>,
    dirty_seq: std::sync::Arc<std::sync::atomic::AtomicU64>,
    last_saved: SavedTmuxStateSlot,
}

impl TmuxStatePersister {
    pub(crate) fn new() -> (Self, watch::Receiver<Option<TmuxState>>) {
        let (tx, rx) = watch::channel(None);
        (
            Self {
                tx,
                dirty: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                dirty_seq: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
                last_saved: std::sync::Arc::new(std::sync::Mutex::new(None)),
            },
            rx,
        )
    }

    pub(crate) fn mark_dirty(&self, state: &TmuxState) {
        self.dirty_seq.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.dirty.store(true, std::sync::atomic::Ordering::Release);
        let _ = self.tx.send(Some(state.clone()));
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.dirty.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn seed_persisted(&self, store_generation: u64, state: &TmuxState) {
        if let Ok(bytes) = serde_json::to_vec(state) {
            if let Ok(mut g) = self.last_saved.lock() {
                *g = Some((store_generation, bytes));
            }
        }
    }

    pub(crate) fn save_if_changed(
        &self,
        store_generation: u64,
        store: &Store,
        state: &TmuxState,
    ) -> Result<bool, String> {
        let state_bytes = serde_json::to_vec(state)
            .map_err(|e| format!("serialize TmuxState for Store: {e}"))?;
        if let Ok(g) = self.last_saved.lock() {
            if let Some((saved_gen, saved_bytes)) = g.as_ref() {
                if *saved_gen == store_generation && *saved_bytes == state_bytes {
                    return Ok(false);
                }
            }
        }
        let state_json: Value = serde_json::from_slice(&state_bytes)
            .map_err(|e| format!("reparse TmuxState JSON for Store: {e}"))?;
        commit_tmux_state_json_to_store(store, state_json)?;
        if let Ok(mut g) = self.last_saved.lock() {
            *g = Some((store_generation, state_bytes));
        }
        Ok(true)
    }
}

fn commit_tmux_state_json_to_store(store: &Store, state_json: Value) -> Result<(), String> {
    let body = json!({
        "schema_version": 1,
        "state": state_json,
    });
    let caller = impromptu_store::human_caller();
    store
        .commit_as(
            &caller,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some(TMUX_STATE_NODE_ID.into()),
                tags: vec![TMUX_STATE_KIND.into()],
                owner: caller.principal.clone(),
                body,
            }],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub(crate) fn save_tmux_state_to_store(store: &Store, state: &TmuxState) -> Result<(), String> {
    let state_json = serde_json::to_value(state)
        .map_err(|e| format!("serialize TmuxState for Store: {e}"))?;
    commit_tmux_state_json_to_store(store, state_json)
}

pub(crate) fn load_tmux_state_from_store(store: &Store) -> Option<TmuxState> {
    let node = match store.node_get(TMUX_STATE_NODE_ID) {
        Ok(Some(n)) if !n.deleted && n.has_tag(TMUX_STATE_KIND) => n,
        _ => return None,
    };
    let raw = node.body.get("state")?.clone();
    let mut state: TmuxState = match serde_json::from_value(raw) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[impromptu-ui] ignoring corrupt persisted TmuxState: {e}");
            return None;
        }
    };
    if let Err(e) = state.validate_and_normalize() {
        eprintln!("[impromptu-ui] ignoring invalid persisted TmuxState: {e}");
        return None;
    }
    Some(state)
}

pub(crate) fn spawn_tmux_state_persister(
    mut rx: watch::Receiver<Option<TmuxState>>,
    persister: TmuxStatePersister,
    active: watch::Receiver<ActiveStore>,
    engine: std::sync::Arc<std::sync::Mutex<TmuxEngine>>,
    stop: tokio_util::sync::CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                changed = rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    // Coalesce bursty drag/resize/nav mutations into a single Store commit.
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        _ = tokio::time::sleep(std::time::Duration::from_millis(250)) => {}
                    }
                    let snap_seq = persister.dirty_seq.load(std::sync::atomic::Ordering::Acquire);
                    let snapshot = rx.borrow_and_update().clone();
                    if let Some(st) = snapshot {
                        let (store, store_gen) = {
                            let act = active.borrow();
                            (act.store.clone(), act.generation)
                        };
                        let p = persister.clone();
                        let res = tokio::task::spawn_blocking(move || p.save_if_changed(store_gen, &store, &st)).await;
                        match res {
                            Ok(Ok(_)) => {
                                if persister.dirty_seq.load(std::sync::atomic::Ordering::Acquire) == snap_seq {
                                    persister.dirty.store(false, std::sync::atomic::Ordering::Release);
                                }
                            }
                            Ok(Err(e)) => eprintln!("[impromptu-ui] failed to persist TmuxState: {e}"),
                            Err(e) => eprintln!("[impromptu-ui] failed to join TmuxState persist task: {e}"),
                        }
                    }
                }
            }
        }
        // Final deterministic flush on graceful shutdown / hot-restart exec().
        if persister.is_dirty() {
            let snapshot = engine.lock().ok().map(|g| g.state().clone());
            if let Some(st) = snapshot {
                let (store, store_gen) = {
                    let act = active.borrow();
                    (act.store.clone(), act.generation)
                };
                let p = persister.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if let Err(e) = p.save_if_changed(store_gen, &store, &st) {
                        eprintln!("[impromptu-ui] final TmuxState flush failed: {e}");
                    }
                })
                .await;
            }
        }
    })
}

fn is_persisted_tmux_event(kind: &str) -> bool {
    kind.starts_with("session.")
        || kind.starts_with("window.")
        || kind.starts_with("pane.")
        || kind.starts_with("layout.")
        || kind.starts_with("popup.")
        || kind.starts_with("floating.")
        || kind.starts_with("binding.")
}

pub(crate) fn build_impromptu_engine_from_script_with_store(
    script: &str,
    store_rx: Option<watch::Receiver<ActiveStore>>,
) -> Result<TmuxEngine, String> {
    build_impromptu_engine_from_script_with_store_and_persister(script, store_rx, None)
}

pub(crate) fn build_impromptu_engine_from_script_with_store_and_persister(
    script: &str,
    store_rx: Option<watch::Receiver<ActiveStore>>,
    persister: Option<TmuxStatePersister>,
) -> Result<TmuxEngine, String> {
    let mut eng = TmuxEngine::from_script(script)?;
    validate_state_chrome_specs(eng.state())?;
    let _ = dedup_settings_windows_in_engine(&mut eng);
    register_impromptu_hooks(&mut eng, store_rx, persister);
    Ok(eng)
}


pub(crate) fn build_impromptu_engine_with_store(
    store_rx: watch::Receiver<ActiveStore>,
    persister: Option<TmuxStatePersister>,
) -> TmuxEngine {
    let (store, generation) = {
        let act = store_rx.borrow();
        (act.store.clone(), act.generation)
    };
    if let Some(restored) = load_tmux_state_from_store(&store) {
        if let Some(ref p) = persister {
            p.seed_persisted(generation, &restored);
        }
        if let Ok(mut eng) = TmuxEngine::from_state(restored) {
            let _ = dedup_settings_windows_in_engine(&mut eng);
            register_impromptu_hooks(&mut eng, Some(store_rx), persister);
            return eng;
        }
    }
    build_impromptu_engine_from_script_with_store_and_persister(
        DEFAULT_LAYOUT_TMUX,
        Some(store_rx),
        persister,
    )
    .expect("embedded ui/layouts/default.tmux must parse and apply cleanly")
}

fn sync_channel_pane_selection(
    state: &impromptu_tmux::TmuxState,
    payload: &Value,
    cmds: &mut Vec<TmuxCmd>,
    out_evs: &mut Vec<Event>,
) {
    let has_channel_tag = payload.get("channel_tag").is_some();
    let explicit_channel_tag = opt_trimmed(payload.get("channel_tag").and_then(Value::as_str))
        .map(|s| s.trim_start_matches('#').to_string())
        .filter(|s| !s.is_empty());
    let has_thread_root = payload.get("thread_root_id").is_some();
    let explicit_thread_root = opt_trimmed(payload.get("thread_root_id").and_then(Value::as_str));
    if !has_channel_tag && !has_thread_root {
        return;
    }
    for pid in panes_for_kinds(state, &["channels", "channel-feed", "thread"]) {
        let mut map = pane_spec_by_id(state, &pid)
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        if has_channel_tag {
            match explicit_channel_tag {
                Some(ref ch) => {
                    map.insert("channel_tag".into(), json!(ch));
                }
                None => {
                    map.remove("channel_tag");
                }
            }
        }
        if has_thread_root {
            match explicit_thread_root {
                Some(ref tr) => {
                    map.insert("thread_root_id".into(), json!(tr));
                }
                None => {
                    map.remove("thread_root_id");
                }
            }
        }
        cmds.push(TmuxCmd::SetPaneSpec { target: pid, spec: Value::Object(map) });
    }
    let mut sel = serde_json::Map::new();
    if let Some(ref ch) = explicit_channel_tag {
        sel.insert("channel_tag".into(), json!(ch));
    }
    if let Some(ref tr) = explicit_thread_root {
        sel.insert("thread_root_id".into(), json!(tr));
    }
    out_evs.push(Event::new("selection.changed", Value::Object(sel)).with_priority(5));
}

fn handle_pane_select_hook(
    state: &impromptu_tmux::TmuxState,
    payload: &Value,
    store: Option<&Store>,
) -> HookOutcome {
    let mut cmds = Vec::new();
    let mut out_evs = Vec::new();
    let explicit_aid = opt_trimmed(payload.get("agent_id").and_then(Value::as_str));
    let explicit_nid = opt_trimmed(payload.get("node_id").and_then(Value::as_str));
    let explicit_pid = opt_trimmed(payload.get("project_id").and_then(Value::as_str));
    let explicit_mid = opt_trimmed(payload.get("model_id").and_then(Value::as_str));
    let has_thread = payload.get("thread_id").is_some();
    let explicit_tid = opt_trimmed(payload.get("thread_id").and_then(Value::as_str));
    let has_tag_filter = payload.get("tag_filter").is_some();
    let explicit_tag_filter = opt_trimmed(payload.get("tag_filter").and_then(Value::as_str));
    let explicit_tag = opt_trimmed(payload.get("tag").and_then(Value::as_str));

    let aid = explicit_aid.or_else(|| {
        let nid = explicit_nid.as_deref()?;
        store.and_then(|s| resolve_node_active_agent(s, nid))
    });
    let nid = explicit_nid.or_else(|| {
        let aid = aid.as_deref()?;
        store.and_then(|s| resolve_agent_active_node(s, aid))
    });

    let direct_specs: &[(&Option<String>, &str, &[&str])] = &[
        (&explicit_pid, "project_id", &["projects", "project-detail"]),
        (&aid, "agent_id", &["agents", "agent-manager", "agent-detail", "trajectory", "skills"]),
        (&nid, "node_id", &["node-detail"]),
        (&explicit_tag, "tag", &["tags"]),
        (&explicit_mid, "model_id", &["model-agents"]),
    ];
    for (val, key, kinds) in direct_specs {
        if let Some(ref v) = val {
            for target in panes_for_kinds(state, kinds) {
                let mut map = pane_spec_by_id(state, &target)
                    .and_then(|s| s.as_object().cloned())
                    .unwrap_or_default();
                map.insert((*key).into(), json!(v));
                cmds.push(TmuxCmd::SetPaneSpec { target, spec: Value::Object(map) });
            }
        }
    }
    if nid.is_some() || has_tag_filter {
        for pid in panes_for_kinds(state, &["nodes"]) {
            let mut map = pane_spec_by_id(state, &pid)
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            if let Some(ref n) = nid {
                map.insert("node_id".into(), json!(n));
            }
            if has_tag_filter {
                match explicit_tag_filter {
                    Some(ref tf) => {
                        map.insert("tag_filter".into(), json!(tf));
                    }
                    None => {
                        map.remove("tag_filter");
                    }
                }
            }
            cmds.push(TmuxCmd::SetPaneSpec { target: pid, spec: Value::Object(map) });
        }
    }
    if aid.is_some()
        || nid.is_some()
        || has_thread
        || explicit_pid.is_some()
        || explicit_mid.is_some()
    {
        if aid.is_some() || nid.is_some() || has_thread {
            for pid in panes_for_kinds(state, &["conversation"]) {
                let mut map = pane_spec_by_id(state, &pid)
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                if let Some(ref a) = aid {
                    map.insert("agent_id".into(), json!(a));
                }
                if let Some(ref n) = nid {
                    map.insert("node_id".into(), json!(n));
                }
                if has_thread {
                    match explicit_tid {
                        Some(ref t) => {
                            map.insert("thread_id".into(), json!(t));
                        }
                        None => {
                            map.remove("thread_id");
                        }
                    }
                }
                cmds.push(TmuxCmd::SetPaneSpec { target: pid, spec: Value::Object(map) });
            }
        }
        let mut sel = serde_json::Map::new();
        for (k, v) in [
            ("agent_id", &aid),
            ("node_id", &nid),
            ("thread_id", &explicit_tid),
            ("project_id", &explicit_pid),
            ("model_id", &explicit_mid),
        ] {
            if let Some(val) = v {
                sel.insert(k.into(), json!(val));
            }
        }
        out_evs.push(Event::new("selection.changed", Value::Object(sel)).with_priority(5));
    }
    sync_channel_pane_selection(state, payload, &mut cmds, &mut out_evs);
    HookOutcome { cmds, events: out_evs }
}

pub(crate) fn attach_tmux_persister(eng: &mut TmuxEngine, persister: TmuxStatePersister) {
    eng.on("*", -100, move |state, ev| {
        if is_persisted_tmux_event(&ev.kind) {
            persister.mark_dirty(state);
        }
        Ok(HookOutcome::default())
    });
}

fn register_impromptu_hooks(
    eng: &mut TmuxEngine,
    store_rx: Option<watch::Receiver<ActiveStore>>,
    persister: Option<TmuxStatePersister>,
) {
    eng.on("pane.select", 20, move |state, ev| {
        let store = store_rx.as_ref().map(|rx| rx.borrow().store.clone());
        Ok(handle_pane_select_hook(state, &ev.payload, store.as_ref()))
    });

    eng.on("pane.split", 20, |state, ev| {
        let Some(new_id) = ev.payload.get("pane").and_then(|v| v.as_str()) else {
            return Ok(HookOutcome::default());
        };
        let pane_of = |id: &str| {
            state
                .sessions
                .iter()
                .flat_map(|s| &s.windows)
                .flat_map(|w| w.root.panes())
                .into_iter()
                .find(|p| p.id == id)
        };
        let Some(np) = pane_of(new_id) else {
            return Ok(HookOutcome::default());
        };
        let kind = np.kind.as_str();
        let from_id = ev.payload.get("from").and_then(|v| v.as_str()).unwrap_or("");
        let win_has_chrome_param = state
            .sessions
            .iter()
            .flat_map(|s| &s.windows)
            .find(|w| w.root.panes().iter().any(|p| p.id == new_id))
            .and_then(ChromeMode::from_window_params)
            .is_some();
        let np_omits_chrome = match &np.spec {
            Value::Null => true,
            Value::Object(m) => m.get("chrome").is_none_or(Value::is_null),
            _ => false,
        };
        let mut existing_map = np.spec.as_object().cloned().unwrap_or_default();
        let mut inherited_chrome = false;
        if !win_has_chrome_param && np_omits_chrome {
            if let Some(src_mode) = pane_of(from_id)
                .and_then(|p| ChromeMode::from_spec(&p.spec))
                .filter(|m| *m != ChromeMode::Pane)
            {
                existing_map.insert("chrome".into(), Value::String(src_mode.as_str().into()));
                inherited_chrome = true;
            }
        }
        let flush_inherited = |map: serde_json::Map<String, Value>| {
            if inherited_chrome {
                HookOutcome {
                    cmds: vec![TmuxCmd::SetPaneSpec {
                        target: new_id.into(),
                        spec: Value::Object(map),
                    }],
                    events: vec![],
                }
            } else {
                HookOutcome::default()
            }
        };
        let needs_agent = matches!(kind, "skills" | "agent-detail" | "trajectory");
        let needs_node = matches!(kind, "node-detail");
        let needs_project = matches!(kind, "projects" | "project-detail");
        let needs_model = kind == "model-agents";
        let has_domain_spec = match &np.spec {
            Value::Null => false,
            Value::Object(m) => m.keys().any(|k| !matches!(k.as_str(), "chrome" | "surface")),
            _ => true,
        };
        if (!needs_agent && !needs_node && !needs_project && !needs_model && kind != "conversation")
            || has_domain_spec
        {
            return Ok(flush_inherited(existing_map));
        }
        if kind == "conversation" {
            let mut map = existing_map;
            let base_len = map.len();
            for (k, fallbacks) in [
                ("agent_id", &["agents", "agent-detail", "conversation"][..]),
                ("node_id", &["nodes", "node-detail", "conversation"][..]),
            ] {
                if let Some(v) = pane_of(from_id).and_then(|p| p.spec.get(k)).cloned().or_else(|| {
                    panes_for_kinds(state, fallbacks)
                        .into_iter()
                        .find_map(|id| pane_of(&id).and_then(|p| p.spec.get(k).cloned()))
                }) {
                    map.insert(k.into(), v);
                }
            }
            if map.len() == base_len {
                return Ok(flush_inherited(map));
            }
            return Ok(HookOutcome {
                cmds: vec![TmuxCmd::SetPaneSpec { target: new_id.into(), spec: Value::Object(map) }],
                events: vec![],
            });
        }
        let fallback_kinds: &[&str] = if needs_agent {
            &["agents", "agent-detail", "skills", "trajectory"]
        } else if needs_project {
            &["projects", "project-detail"]
        } else if needs_model {
            &["models", "model-agents", "usage-quota"]
        } else {
            &["nodes", "node-detail"]
        };
        let key = if needs_agent {
            "agent_id"
        } else if needs_project {
            "project_id"
        } else if needs_model {
            "model_id"
        } else {
            "node_id"
        };
        let val = pane_of(from_id).and_then(|p| p.spec.get(key)).cloned().or_else(|| {
            panes_for_kinds(state, fallback_kinds)
                .into_iter()
                .find_map(|id| pane_of(&id).and_then(|p| p.spec.get(key).cloned()))
        });
        let Some(val) = val else {
            return Ok(flush_inherited(existing_map));
        };
        let mut map = existing_map;
        map.insert(key.into(), val);
        Ok(HookOutcome {
            cmds: vec![TmuxCmd::SetPaneSpec { target: new_id.into(), spec: Value::Object(map) }],
            events: vec![],
        })
    });

    for ev_kind in ["window.created", "window.cloned"] {
        eng.on(ev_kind, 20, |state, ev| {
            let Some(new_wid) = ev.payload.get("window").and_then(|v| v.as_str()) else {
                return Ok(HookOutcome::default());
            };
            let Some(sess) = state.sessions.iter().find(|s| s.windows.iter().any(|w| w.id == new_wid)) else {
                return Ok(HookOutcome::default());
            };
            let Some(new_win) = sess.windows.iter().find(|w| w.id == new_wid) else {
                return Ok(HookOutcome::default());
            };
            if !is_settings_window(new_win) {
                return Ok(HookOutcome::default());
            }
            let Some(other) = sess.windows.iter().find(|w| w.id != new_wid && is_settings_window(w)) else {
                return Ok(HookOutcome::default());
            };
            let new_has_settings = new_win.root.panes().iter().any(|p| p.kind == "settings");
            let other_has_settings = other.root.panes().iter().any(|p| p.kind == "settings");
            let (keep, kill_id) = if new_has_settings && !other_has_settings {
                (new_win, other.id.clone())
            } else {
                (other, new_wid.to_string())
            };
            let mut cmds = vec![
                TmuxCmd::KillWindow { target: kill_id },
                TmuxCmd::SelectWindow { target: keep.id.clone() },
            ];
            if let Some(sp) = keep.root.panes().into_iter().find(|p| p.kind == "settings") {
                cmds.push(TmuxCmd::SelectPane { target: sp.id.clone() });
            }
            Ok(HookOutcome { cmds, events: vec![] })
        });
    }

    if let Some(persister) = persister {
        eng.on("*", -100, move |state, ev| {
            if is_persisted_tmux_event(&ev.kind) {
                persister.mark_dirty(state);
            }
            Ok(HookOutcome::default())
        });
    }
}

