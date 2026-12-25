use super::*;

/// Transparent [`StoreBackend`] decorator updating [`DomainRevTable`] synchronously on every
/// in-process commit (including silent `ui_read_markers` and `plugins` writes) without touching
/// `core/` or adding any synthetic plugin-graph node.
struct DomainRevBackend {
    inner: Arc<dyn StoreBackend>,
    table: Arc<DomainRevTable>,
}

/// Wraps `store`'s backend with [`DomainRevBackend`], preserving its exact `ProtectedWrites`,
/// `StoreHooks`, and default `Caller`.
pub(crate) fn wrap_store_with_rev_table(store: &Store, table: Arc<DomainRevTable>) -> Store {
    let wrapped: Arc<dyn StoreBackend> = Arc::new(DomainRevBackend {
        inner: Arc::clone(store.backend()),
        table,
    });
    let mut out = Store::from_backend_unhooked(wrapped)
        .with_protected_writes(store.protected_writes().clone());
    if let Some(hooks) = store.hooks() {
        out = out.with_hooks(Arc::clone(hooks));
    }
    if store.has_explicit_caller() {
        out = out.with_caller(store.default_caller().clone());
    }
    out
}

impl StoreBackend for DomainRevBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        // Serialize against `reconcile_store_sync` so additive in-process DDL updates
        // `schema_version` before a concurrent reconcile can mistake it for an external reset.
        let _gate = lock_or_recover(&self.table.reconcile_gate);
        let r = self.inner.ensure_table(schema);
        if r.is_ok() {
            self.table.on_in_process_ddl(self.inner.as_ref());
        }
        r
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        let _gate = lock_or_recover(&self.table.reconcile_gate);
        let r = self.inner.ensure_table_spec(spec);
        if r.is_ok() {
            self.table.on_in_process_ddl(self.inner.as_ref());
        }
        r
    }

    fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
        let pre_db = self.table.capture_db_stamp();
        let res = self.inner.commit(pre, ops)?;
        let post_db = self.table.capture_db_stamp();
        self.table
            .on_in_process_commit(&*self.inner, "", ops, &res, (pre_db, post_db));
        Ok(res)
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        pre: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        let pre_db = self.table.capture_db_stamp();
        let res = self.inner.commit_with_meta(caller, pre, ops, meta)?;
        let post_db = self.table.capture_db_stamp();
        self.table
            .on_in_process_commit(&*self.inner, caller, ops, &res, (pre_db, post_db));
        Ok(res)
    }

    fn commit_as_caller(
        &self,
        caller: &str,
        pre: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        let pre_db = self.table.capture_db_stamp();
        let res = self.inner.commit_as_caller(caller, pre, ops, delegated_tags)?;
        let post_db = self.table.capture_db_stamp();
        self.table
            .on_in_process_commit(&*self.inner, caller, ops, &res, (pre_db, post_db));
        Ok(res)
    }

    fn lookup_commit_dedupe(
        &self,
        caller: &str,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        self.inner
            .lookup_commit_dedupe(caller, client_op_id, request_hash)
    }

    fn reserve_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        let pre = self.table.capture_db_stamp();
        let r = self
            .inner
            .reserve_op(caller, client_op_id, boot_id, request_hash);
        if r.is_ok() {
            self.table
                .on_in_process_aux_write(pre, self.table.capture_db_stamp());
        }
        r
    }

    fn complete_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        let pre = self.table.capture_db_stamp();
        let r = self
            .inner
            .complete_op(caller, client_op_id, boot_id, completion);
        if r.is_ok() {
            self.table
                .on_in_process_aux_write(pre, self.table.capture_db_stamp());
        }
        r
    }

    fn fail_op_unknown(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        let pre = self.table.capture_db_stamp();
        let r = self.inner.fail_op_unknown(caller, client_op_id, boot_id);
        if r.is_ok() {
            self.table
                .on_in_process_aux_write(pre, self.table.capture_db_stamp());
        }
        r
    }

    fn op_status(
        &self,
        caller: &str,
        client_op_id: &str,
        current_boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, String> {
        self.inner.op_status(caller, client_op_id, current_boot_id)
    }

    fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
        let pre = self.table.capture_db_stamp();
        let r = self.inner.prune_events_through(through_seq)?;
        self.table
            .on_in_process_prune(self.inner.as_ref(), pre, self.table.capture_db_stamp());
        Ok(r)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        self.inner.read(req)
    }

    fn active_nodes_page(&self, after_id: Option<&str>, limit: usize) -> Result<Vec<Node>, String> {
        self.inner.active_nodes_page(after_id, limit)
    }

    fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
        self.inner.query_tagged_page(req)
    }

    fn query_incoming_tree(&self, req: &IncomingTreeQuery) -> Result<IncomingTreeResult, String> {
        self.inner.query_incoming_tree(req)
    }

    fn try_read_table(
        &self,
        schema: &TableSchema,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.inner.try_read_table(schema, req)
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.inner.try_read_table_spec(spec, req)
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }

    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &impromptu_store::WatchFilter,
    ) -> StoreSubscription {
        self.inner.subscribe_filtered(handles, filter)
    }

    fn deleted_node_tags(&self, id: &str) -> Option<Vec<String>> {
        self.inner.deleted_node_tags(id)
    }

    fn isolate_edge_kind(&self, kind: &str) {
        self.inner.isolate_edge_kind(kind);
    }

    fn isolated_edge_kinds(&self) -> Vec<String> {
        self.inner.isolated_edge_kinds()
    }

    fn path(&self) -> Option<&Path> {
        self.inner.path()
    }

    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }

    fn after_cursor(&self) -> Result<u64, String> {
        self.inner.after_cursor()
    }

    fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
        let pre = self.table.capture_db_stamp();
        let r = self.inner.advance_after_cursor(seq)?;
        self.table
            .on_in_process_aux_write(pre, self.table.capture_db_stamp());
        Ok(r)
    }

    fn is_distributed(&self) -> bool {
        self.inner.is_distributed()
    }

    fn is_remote_rpc(&self) -> bool {
        self.inner.is_remote_rpc()
    }

    fn simulate_scratch(
        &self,
        tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        self.inner.simulate_scratch(tables, req)
    }

    fn simulate_scratch_empty(
        &self,
        tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        self.inner.simulate_scratch_empty(tables, req)
    }

    fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        self.inner.file_action(path, action)
    }

    fn open_sibling(&self, filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
        self.inner.open_sibling(filename)
    }

    fn drop_table(&self, table: &str) -> Result<bool, String> {
        let pre = self.table.capture_db_stamp();
        let r = self.inner.drop_table(table)?;
        if r {
            self.table.on_in_process_drop_table(
                self.inner.as_ref(),
                pre,
                self.table.capture_db_stamp(),
            );
        }
        Ok(r)
    }

    fn export(
        &self,
        req: impromptu_store::StoreExportRequest,
    ) -> Result<impromptu_store::StoreExportResult, String> {
        self.inner.export(req)
    }

    fn cancel_reconnect(&self) {
        self.inner.cancel_reconnect();
    }
}

/// Spawns a background tailer reconciling out-of-process SQLite commits, remote UDS Store
/// notifications, on-disk config edits, sibling `telemetry.db` updates, and `frontend_gen` asset
/// hot-reload ticks into [`DomainRevHub`]. When idle (`db_file_stamp` unchanged), executes zero
/// SQLite queries.
pub(crate) fn spawn_domain_rev_tailer(
    rev_hub: Arc<DomainRevHub>,
    mut mounted_rx: watch::Receiver<Vec<MountedStore>>,
    mut frontend_rx: watch::Receiver<u64>,
    mut plugin_status_rx: watch::Receiver<u64>,
    cfg: ServerConfig,
    stop: CancellationToken,
) {
    let poll = Duration::from_millis(cfg.poll_ms.clamp(50, 500));
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(poll);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Consume immediate first tick; stores were already seeded during startup.
        ticker.tick().await;
        let mut last_fe = *frontend_rx.borrow_and_update();
        let mut last_ps = *plugin_status_rx.borrow_and_update();
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => break,
                Ok(()) = frontend_rx.changed() => {
                    let cur = *frontend_rx.borrow_and_update();
                    if cur != last_fe {
                        last_fe = cur;
                        rev_hub.bump_core_all(&[CoreDomain::Shell, CoreDomain::Plugins]);
                    }
                }
                Ok(()) = plugin_status_rx.changed() => {
                    let cur = *plugin_status_rx.borrow_and_update();
                    if cur != last_ps {
                        last_ps = cur;
                        rev_hub.bump_core_all(&[CoreDomain::Plugins]);
                    }
                }
                Ok(()) = mounted_rx.changed() => {
                    let stores = mounted_rx.borrow_and_update().clone();
                    for m in stores {
                        let tbl = rev_hub.get_or_register(&m.store_id, &m.store_path);
                        if !tbl.is_in_memory_fresh(true, true) {
                            let c = cfg.clone();
                            let st = m.store.clone();
                            let _ = blocking(move || {
                                tbl.reconcile_store_sync(&st, Some(&c));
                                Ok(())
                            }).await;
                        }
                    }
                }
                _ = ticker.tick() => {
                    let stores = mounted_rx.borrow().clone();
                    for m in stores {
                        let tbl = rev_hub.get_or_register(&m.store_id, &m.store_path);
                        if !tbl.is_in_memory_fresh(true, true) {
                            let c = cfg.clone();
                            let st = m.store.clone();
                            let _ = blocking(move || {
                                tbl.reconcile_store_sync(&st, Some(&c));
                                Ok(())
                            }).await;
                        }
                    }
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Weak ETag format & O(1) pre-query `If-None-Match` short-circuit
// ---------------------------------------------------------------------------

/// Parsed components of `W/"<domain>:<uid>:<viewer>:<domain_rev>:<viewer_rev>:<qhash>"`.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedDomainRevEtag {
    pub(crate) domain: String,
    pub(crate) uid: String,
    pub(crate) viewer: String,
    pub(crate) domain_rev: u64,
    pub(crate) viewer_rev: u64,
    pub(crate) qhash: String,
}

fn sanitize_etag_domain(domain: &str) -> String {
    let mut out = String::with_capacity(domain.len());
    for b in domain.bytes() {
        // RFC 9110 `etagc` excludes CTL, SP, DQUOTE, and DEL; also escape `%` and `\` cleanly.
        if (0x21..=0x7e).contains(&b) && !matches!(b, b'"' | b'\\' | b'%') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    if out.is_empty() {
        "0".to_string()
    } else {
        out
    }
}

fn sanitize_uid_token(raw: &str) -> String {
    let out: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(*c, '-' | '_'))
        .take(12)
        .collect();
    if out.is_empty() {
        "0".to_string()
    } else {
        out
    }
}

/// Encodes `W/"<domain>:<uid>:<viewer>:<domain_rev>:<viewer_rev>:<qhash>"`.
pub(crate) fn format_domain_rev_etag(
    domain: &str,
    store_uid: &str,
    viewer_scope: &str,
    domain_rev: u64,
    viewer_rev: u64,
    qhash: &str,
) -> String {
    let dom = sanitize_etag_domain(domain);
    let uid = sanitize_uid_token(store_uid);
    format!("W/\"{dom}:{uid}:{viewer_scope}:{domain_rev}:{viewer_rev}:{qhash}\"")
}

/// Parses a weak or strong `DomainRevTable` ETag back into its 6 typed components.
#[cfg(test)]
pub(crate) fn parse_domain_rev_etag(raw: &str) -> Option<ParsedDomainRevEtag> {
    let trimmed = raw.trim();
    let quoted = trimmed.strip_prefix("W/").unwrap_or(trimmed);
    let inner = quoted.strip_prefix('"')?.strip_suffix('"')?;
    let mut it = inner.rsplitn(6, ':');
    let qhash = it.next()?;
    let viewer_rev: u64 = it.next()?.parse().ok()?;
    let domain_rev: u64 = it.next()?.parse().ok()?;
    let viewer = it.next()?;
    let uid = it.next()?;
    let domain = it.next()?;
    if domain.is_empty() || uid.is_empty() || viewer.is_empty() || qhash.is_empty() {
        return None;
    }
    Some(ParsedDomainRevEtag {
        domain: domain.to_string(),
        uid: uid.to_string(),
        viewer: viewer.to_string(),
        domain_rev,
        viewer_rev,
        qhash: qhash.to_string(),
    })
}

/// Deterministic 16-hex query/store/schema parameter digest for weak ETags.
pub(crate) fn compute_domain_qhash(
    store_id: &str,
    store_uid: &str,
    schema_version: u64,
    params: &[(&str, &str)],
) -> String {
    let mut h = Sha256::new();
    h.update(b"imp-drev-qhash-v1\0");
    for s in [store_id, store_uid] {
        h.update((s.len() as u32).to_le_bytes());
        h.update(s.as_bytes());
    }
    h.update(schema_version.to_le_bytes());
    h.update((params.len() as u32).to_le_bytes());
    for (k, v) in params {
        h.update((k.len() as u32).to_le_bytes());
        h.update(k.as_bytes());
        h.update((v.len() as u32).to_le_bytes());
        h.update(v.as_bytes());
    }
    hex::encode(&h.finalize()[..8])
}

/// Builds a `304 Not Modified` response with standard private cache headers and zero body bytes.
pub(crate) fn build_domain_not_modified(weak_etag: &str, include_now_ms: bool) -> Response {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::NOT_MODIFIED;
    let h = resp.headers_mut();
    h.insert(header::VARY, HeaderValue::from_static(PRIVATE_API_VARY));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(PRIVATE_API_CACHE_CONTROL),
    );
    if let Ok(v) = HeaderValue::from_str(weak_etag) {
        h.insert(header::ETAG, v);
    }
    if include_now_ms {
        h.insert(
            HeaderName::from_static(SERVER_NOW_MS_HEADER),
            HeaderValue::from(epoch_now_ms()),
        );
    }
    resp
}

/// Request descriptor for [`precheck_domain_rev`].
pub(crate) struct DomainRevQuery<'a> {
    /// Canonical primary domain label encoded in the ETag (`tasks`, `feed:main`, `thread:r`, `boot`).
    pub(crate) domain: &'a str,
    /// Additional domains whose revisions fold monotonically into `domain_rev` (empty for single-domain routes).
    pub(crate) extra_domains: &'a [&'a str],
    /// Viewer overlay domain keys summed into `viewer_rev` (defaults to `&[domain]` when empty).
    pub(crate) viewer_domains: &'a [&'a str],
    /// Canonical query parameters folded into `qhash`.
    pub(crate) params: &'a [(&'a str, &'a str)],
    /// Also fence against sibling `telemetry.db` stamp (`quota` / `boot`).
    pub(crate) check_telemetry: bool,
    /// Also fence against on-disk `config.toml` mtime/len (`settings` / `models` / `plugins` / `boot`).
    pub(crate) check_cfg: bool,
    /// Also fence against sibling `blobs/` directory mutations (`file_delete` / external `rm`).
    pub(crate) check_blobs: bool,
    /// Include `plugins` enable/disable gate revision in `qhash` (for plugin-gated routes like `/api/tasks`).
    pub(crate) fence_plugins: bool,
    /// Include `channel_registry_rev` in `qhash` (for `/api/feed`, which embeds visible channel IDs).
    pub(crate) fence_channel_registry: bool,
    /// Include `stalled_actor_rev` in `qhash` (for `/api/tasks` list stall diagnostics).
    pub(crate) fence_stalled_actors: bool,
    /// Emit `X-Imp-Server-Now-Ms` header on `304` responses.
    pub(crate) emit_now_ms: bool,
}

impl<'a> DomainRevQuery<'a> {
    pub(crate) const fn simple(domain: &'a str) -> Self {
        Self {
            domain,
            extra_domains: &[],
            viewer_domains: &[],
            params: &[],
            check_telemetry: false,
            check_cfg: false,
            check_blobs: false,
            fence_plugins: false,
            fence_channel_registry: false,
            fence_stalled_actors: false,
            emit_now_ms: false,
        }
    }
}

/// Captured pre-query revision stamp to attach to the `200 OK` response on cache miss (avoiding
/// mid-flight write TOCTOU).
#[derive(Debug, Clone)]
pub(crate) struct DomainRevStamp {
    pub(crate) etag: String,
    pub(crate) schema_version: u64,
    pub(crate) domain_rev: u64,
}

pub(crate) enum DomainRevCheck {
    NotModified(Response),
    Proceed {
        table: Arc<DomainRevTable>,
        stamp: DomainRevStamp,
    },
}

/// Computes the current [`DomainRevStamp`] from in-memory atomics (`0` SQLite/RPC calls).
pub(crate) fn snapshot_domain_rev_stamp(
    table: &DomainRevTable,
    cfg: &ServerConfig,
    headers: &HeaderMap,
    auth: Option<&AuthContext>,
    spec: &DomainRevQuery<'_>,
) -> DomainRevStamp {
    let meta = table.meta_snapshot();
    let viewer_scope = compute_viewer_etag_scope(cfg, headers, auth);
    let principal = resolve_viewer_principal(cfg, headers, auth);
    let principal_hash = viewer_principal_hash(&principal);
    let domain_rev = table.domain_rev(spec.domain);
    let extra_sum: u64 = spec
        .extra_domains
        .iter()
        .fold(0u64, |acc, d| acc.saturating_add(table.domain_rev(d)));
    let viewer_rev = if spec.viewer_domains.is_empty() {
        table.viewer_rev_by_hash(&principal_hash, spec.domain)
    } else {
        table.viewer_rev_sum_by_hash(&principal_hash, spec.viewer_domains)
    };
    let mut all_params: Vec<(&str, &str)> = Vec::with_capacity(spec.params.len() + 4);
    all_params.extend_from_slice(spec.params);
    let extra_buf;
    if !spec.extra_domains.is_empty() {
        extra_buf = extra_sum.to_string();
        all_params.push(("__dep_rev", &extra_buf));
    }
    let plug_buf;
    if spec.fence_plugins {
        plug_buf = table.plugins_gate_rev().to_string();
        all_params.push(("__plug_rev", &plug_buf));
    }
    let chreg_buf;
    if spec.fence_channel_registry {
        chreg_buf = table.channel_registry_rev().to_string();
        all_params.push(("__chreg_rev", &chreg_buf));
    }
    let stall_buf;
    if spec.fence_stalled_actors {
        stall_buf = table.stalled_actor_rev().to_string();
        all_params.push(("__stall_rev", &stall_buf));
    }
    let qhash = compute_domain_qhash(
        table.store_id(),
        &meta.store_uid,
        table.ddl_reset_gen(),
        &all_params,
    );
    let etag = format_domain_rev_etag(
        spec.domain,
        &meta.store_uid,
        &viewer_scope,
        domain_rev,
        viewer_rev,
        &qhash,
    );
    DomainRevStamp {
        etag,
        schema_version: meta.schema_version,
        domain_rev,
    }
}

/// Ensures `target`'s [`DomainRevTable`] reflects any out-of-process SQLite/config/telemetry writes
/// (zero `blocking(...)` and zero SQLite calls when in-memory fresh).
pub(crate) async fn ensure_rev_table_fresh(
    state: &AppState,
    target: &MountedStore,
    check_telemetry: bool,
    check_cfg: bool,
) -> Result<Arc<DomainRevTable>, ApiErr> {
    let table = state
        .rev_hub
        .get_or_register(&target.store_id, &target.store_path);
    let fresh = table.is_in_memory_fresh(check_telemetry, check_cfg)
        || (check_telemetry && table.try_reconcile_telemetry_only(check_cfg));
    if !fresh {
        let tbl = Arc::clone(&table);
        let store = target.store.clone();
        let cfg = state.cfg.clone();
        blocking(move || {
            tbl.reconcile_store_sync(&store, Some(&cfg));
            Ok(())
        })
        .await?;
    }
    let now_ms = impromptu_store::epoch_now_ms();
    table.tick_agent_stale_deadline(state.cfg.stale_after_secs, now_ms);
    if state.read_cache.tasks.consume_due_expiry(&target.store_path, now_ms) {
        table.bump_core_domains(&[CoreDomain::Tasks]);
    }
    if crate::flywheel_index::consume_due_defer_expiry(&target.store_path, now_ms) {
        crate::api_flywheel_health_hot::invalidate_enriched_health_cache(&target.store_path);
        table.bump_core_domains(&[CoreDomain::Flywheel]);
    }
    Ok(table)
}

/// Performs an `O(1)` pre-query `If-None-Match` check against [`DomainRevTable`] BEFORE entering
/// any route `blocking(...)` SQLite query or plugin RPC.
pub(crate) async fn precheck_domain_rev(
    state: &AppState,
    target: &MountedStore,
    method: &Method,
    headers: &HeaderMap,
    auth: Option<&AuthContext>,
    spec: &DomainRevQuery<'_>,
) -> Result<DomainRevCheck, ApiErr> {
    let table =
        ensure_rev_table_fresh(state, target, spec.check_telemetry, spec.check_cfg).await?;
    if spec.check_blobs {
        table.reconcile_blobs_fs();
    }
    let stamp = snapshot_domain_rev_stamp(&table, &state.cfg, headers, auth, spec);
    let is_read = *method == Method::GET || *method == Method::HEAD;
    if is_read
        && headers.contains_key(header::IF_NONE_MATCH)
        && if_none_match_weak(headers, &stamp.etag)
    {
        table.prequery_304_hits.fetch_add(1, Ordering::Relaxed);
        return Ok(DomainRevCheck::NotModified(build_domain_not_modified(
            &stamp.etag,
            spec.emit_now_ms,
        )));
    }
    Ok(DomainRevCheck::Proceed { table, stamp })
}

/// Runs a store-scoped JSON `GET`/`HEAD` route guarded by an `O(1)` pre-query [`DomainRevTable`]
/// `If-None-Match` short-circuit. On hit, returns `304 Not Modified` without spawning a blocking
/// worker or touching SQLite/plugin RPCs; on miss, emits `stamp.etag` captured before the read.
pub(crate) async fn domain_rev_json<T: serde::Serialize + Send + 'static>(
    s: &AppState,
    method: &Method,
    headers: &HeaderMap,
    auth: Option<&AuthContext>,
    store_id: Option<&str>,
    spec: &DomainRevQuery<'_>,
    f: impl FnOnce(&ServerConfig, &MountedStore) -> Result<(StatusCode, T), ApiErr> + Send + 'static,
) -> Result<Response, ApiErr> {
    let target = resolve_target_store(s, store_id)?;
    let (_table, stamp) = match precheck_domain_rev(s, &target, method, headers, auth, spec).await? {
        DomainRevCheck::NotModified(resp) => return Ok(resp),
        DomainRevCheck::Proceed { table, stamp } => (table, stamp),
    };
    let emit_now = spec.emit_now_ms;
    let cfg = s.cfg.clone();
    let (status, val) = blocking(move || f(&cfg, &target)).await?;
    if status != StatusCode::OK {
        return Ok(json_ok(status, val));
    }
    let etag = stamp.etag;
    let raw = serde_json::to_vec(&val).map_err(|e| format!("encode json: {e}"))?;
    let mut resp = build_private_weak_etag_response(
        method,
        headers,
        etag,
        axum::body::Bytes::from(raw),
        None,
    );
    if emit_now {
        resp.headers_mut().insert(
            HeaderName::from_static(SERVER_NOW_MS_HEADER),
            HeaderValue::from(epoch_now_ms()),
        );
    }
    Ok(resp)
}

/// Pre-query `DomainRevTable` check for `GET /api/quota/summary`.
pub(crate) async fn precheck_quota_summary(
    state: &AppState,
    target: &MountedStore,
    req: (&Method, &HeaderMap, Option<&AuthContext>),
    qparams: &[(&str, &str)],
    force: bool,
) -> Result<Result<DomainRevStamp, Response>, ApiErr> {
    let (method, headers, auth_ref) = req;
    let spec = DomainRevQuery {
        domain: "quota",
        extra_domains: &["models", "agents"],
        params: qparams,
        check_telemetry: true,
        check_cfg: true,
        fence_plugins: true,
        ..DomainRevQuery::simple("quota")
    };
    if !force {
        return match precheck_domain_rev(state, target, method, headers, auth_ref, &spec).await? {
            DomainRevCheck::NotModified(resp) => Ok(Err(resp)),
            DomainRevCheck::Proceed { stamp, .. } => Ok(Ok(stamp)),
        };
    }
    let tbl = ensure_rev_table_fresh(state, target, true, true).await?;
    Ok(Ok(snapshot_domain_rev_stamp(
        &tbl, &state.cfg, headers, auth_ref, &spec,
    )))
}

/// Coalesces `first` plus up to 64 queued `DomainRevDelta` events into viewer-filtered SSE
/// `event: domain_rev` JSON payloads (appending full resync frames on broadcast lag).
pub(crate) fn drain_sse_domain_rev_frames(
    first: DomainRevDelta,
    rev_hub: &DomainRevHub,
    rev_rx: &mut broadcast::Receiver<DomainRevDelta>,
    stores_filter: Option<&[String]>,
    viewer: (&str, &str),
) -> Vec<String> {
    const MAX_COALESCE: usize = 64;
    let (viewer_principal, viewer_hash) = viewer;
    let mut batch: Vec<DomainRevDelta> = Vec::with_capacity(4);
    let mut push_coalesced = |d: DomainRevDelta| {
        if stores_filter.is_some_and(|allowed| !allowed.iter().any(|a| a == &d.store_id)) {
            return;
        }
        if d.to_sse_json_for(viewer_principal, viewer_hash).is_none() {
            return;
        }
        if let Some(prev) = batch.iter_mut().find(|p| {
            p.store_id == d.store_id
                && p.store_uid == d.store_uid
                && p.viewer.is_some() == d.viewer.is_some()
        }) {
            prev.seq = prev.seq.max(d.seq);
            prev.resync |= d.resync;
            match (&mut prev.viewer, d.viewer) {
                (Some((_, pm)), Some((_, dm))) => {
                    for (k, v) in dm {
                        let e = pm.entry(k).or_insert(0);
                        *e = (*e).max(v);
                    }
                }
                (None, None) => {
                    for (k, v) in d.revs {
                        let e = prev.revs.entry(k).or_insert(0);
                        *e = (*e).max(v);
                    }
                }
                _ => {}
            }
        } else {
            batch.push(d);
        }
    };
    push_coalesced(first);
    let mut lagged = false;
    for _ in 0..MAX_COALESCE {
        match rev_rx.try_recv() {
            Ok(next) => push_coalesced(next),
            Err(broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed) => {
                break;
            }
            Err(broadcast::error::TryRecvError::Lagged(_)) => {
                lagged = true;
                break;
            }
        }
    }
    let mut out: Vec<String> = batch
        .into_iter()
        .filter_map(|d| d.to_sse_json_for(viewer_principal, viewer_hash))
        .collect();
    if lagged {
        out.extend(lagged_sse_domain_rev_frames(rev_hub, stores_filter, viewer));
    }
    out
}

/// Produces full viewer-filtered `resync: true` SSE `domain_rev` frames after a lagged subscriber.
pub(crate) fn lagged_sse_domain_rev_frames(
    rev_hub: &DomainRevHub,
    stores_filter: Option<&[String]>,
    viewer: (&str, &str),
) -> Vec<String> {
    let (viewer_principal, viewer_hash) = viewer;
    let mut out = Vec::new();
    for tbl in rev_hub.all_tables() {
        let sid = tbl.store_id();
        if stores_filter.is_some_and(|allowed| !allowed.iter().any(|a| a == sid)) {
            continue;
        }
        let meta = tbl.meta_snapshot();
        let resync = DomainRevDelta {
            store_id: sid.to_string(),
            store_uid: meta.store_uid.clone(),
            seq: meta.head_seq,
            revs: tbl.domain_revs_snapshot(&[]),
            viewer: None,
            resync: true,
            owner_only: false,
            private_owner: None,
        };
        if let Some(payload) = resync.to_sse_json_for(viewer_principal, viewer_hash) {
            out.push(payload);
        }
        let vrevs = tbl.viewer_revs_snapshot(viewer_hash);
        if !vrevs.is_empty() {
            let vframe = DomainRevDelta {
                store_id: sid.to_string(),
                store_uid: meta.store_uid,
                seq: meta.head_seq,
                revs: BTreeMap::new(),
                viewer: Some((viewer_hash.to_string(), vrevs)),
                resync: false,
                owner_only: false,
                private_owner: None,
            };
            if let Some(payload) = vframe.to_sse_json_for(viewer_principal, viewer_hash) {
                out.push(payload);
            }
        }
    }
    out
}

