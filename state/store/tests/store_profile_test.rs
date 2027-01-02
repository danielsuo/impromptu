//! Public-API contract tests for `StoreProfile`, `StoreAdapter`, `StoreWatcher` profile
//! invalidation/clamping, and backend configuration resolution (zero-SQLite default features).

use impromptu_core::tool::ContextToolExt;
use impromptu_core::{Context, EventQueue};
use impromptu_store::adapter::{
    is_loopback_store_target, is_remote_origin_target, parse_stores_value, resolve_client_only,
    resolve_store_profile, try_resolve_store_profile, verify_pinned_store_uid, AttachedStore,
    CoreStoreSection, StoreAccessMode, StoreAdapter, StoreAttachment, StoreBackendKind,
    StoreConfig, StorePluginSection, StoreProfile,
};
use impromptu_store::policy::STORE_META_NODE_ID;
use impromptu_store::watcher::{
    build_wake_origin, build_wake_origin_for_profile, read_wake_origin, StoreWatchFilter,
    StoreWatcher, StoreWatcherConfig, WakeOrigin, WakeOriginContext, WakeProvenance,
};
use impromptu_store::{
    Caller, ColSpec, ColType, CommitError, CommitMeta, CommitOp, CommitResult, Handle,
    MemoryBackend, Precondition, SqlVal, Store, StoreBackend, StoreEvent, StoreOpener, StoreRead,
    StoreReadResult, StoreSubscription, StoreTarget, TableSchema, TableSpec,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

struct SpyBackend {
    inner: MemoryBackend,
    path: Option<PathBuf>,
    distributed: bool,
    meta_reads: AtomicUsize,
    member_reads: AtomicUsize,
    events_reads: AtomicUsize,
    max_since_seq: AtomicU64,
    max_returned_seq: AtomicU64,
    fail_meta: AtomicBool,
    fail_members: AtomicBool,
    filter_member_events: AtomicBool,
    fail_msg: Mutex<String>,
    read_order: Mutex<Vec<&'static str>>,
    returned_batches: Mutex<Vec<(u64, Vec<u64>)>>,
    node_reads: Mutex<Vec<String>>,
    node_overrides: Mutex<BTreeMap<String, NodeOverride>>,
}

#[derive(Clone)]
enum NodeOverride {
    Node(impromptu_store::Node),
    Err(String),
    Unexpected,
}

impl SpyBackend {
    fn new(path: Option<&str>, distributed: bool) -> Self {
        Self {
            inner: MemoryBackend::new(),
            path: path.map(PathBuf::from),
            distributed,
            meta_reads: AtomicUsize::new(0),
            member_reads: AtomicUsize::new(0),
            events_reads: AtomicUsize::new(0),
            max_since_seq: AtomicU64::new(0),
            max_returned_seq: AtomicU64::new(0),
            fail_meta: AtomicBool::new(false),
            fail_members: AtomicBool::new(false),
            filter_member_events: AtomicBool::new(false),
            fail_msg: Mutex::new("transient store read failure".into()),
            read_order: Mutex::new(Vec::new()),
            returned_batches: Mutex::new(Vec::new()),
            node_reads: Mutex::new(Vec::new()),
            node_overrides: Mutex::new(BTreeMap::new()),
        }
    }

    fn reads(&self) -> (usize, usize) {
        (self.meta_reads.load(Ordering::SeqCst), self.member_reads.load(Ordering::SeqCst))
    }

    fn reset_counts(&self) {
        self.meta_reads.store(0, Ordering::SeqCst);
        self.member_reads.store(0, Ordering::SeqCst);
        self.events_reads.store(0, Ordering::SeqCst);
        self.read_order.lock().unwrap().clear();
        self.returned_batches.lock().unwrap().clear();
        self.node_reads.lock().unwrap().clear();
    }

    fn set_node_override(&self, id: &str, ov: NodeOverride) {
        self.node_overrides.lock().unwrap().insert(id.to_string(), ov);
    }

    fn clear_node_overrides(&self) {
        self.node_overrides.lock().unwrap().clear();
    }

    fn node_reads(&self) -> Vec<String> {
        self.node_reads.lock().unwrap().clone()
    }

    fn set_fail_msg(&self, msg: &str) {
        *self.fail_msg.lock().unwrap() = msg.to_string();
    }

    fn batches(&self) -> Vec<(u64, Vec<u64>)> {
        self.returned_batches.lock().unwrap().clone()
    }
}

impl StoreBackend for SpyBackend {
    fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
        self.inner.ensure_table(s)
    }
    fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(s)
    }
    fn commit(&self, p: &[Precondition], o: &[CommitOp]) -> Result<CommitResult, CommitError> {
        self.inner.commit(p, o)
    }
    fn commit_with_meta(
        &self,
        c: &str,
        p: &[Precondition],
        o: &[CommitOp],
        m: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.inner.commit_with_meta(c, p, o, m)
    }
    fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
        self.inner.prune_events_through(through_seq)
    }
    fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
        let mut event_since = None;
        match &q {
            StoreRead::SyncMeta => self.read_order.lock().unwrap().push("sync_meta"),
            StoreRead::Node { id } if id == STORE_META_NODE_ID => {
                self.node_reads.lock().unwrap().push(id.clone());
                self.meta_reads.fetch_add(1, Ordering::SeqCst);
                self.read_order.lock().unwrap().push("store:meta");
                if self.fail_meta.load(Ordering::SeqCst) {
                    return Err(self.fail_msg.lock().unwrap().clone());
                }
            }
            StoreRead::Node { id } => {
                self.node_reads.lock().unwrap().push(id.clone());
                if let Some(ov) = self.node_overrides.lock().unwrap().get(id).cloned() {
                    return match ov {
                        NodeOverride::Node(n) => Ok(StoreReadResult::Node(Some(n))),
                        NodeOverride::Err(e) => Err(e),
                        NodeOverride::Unexpected => Ok(StoreReadResult::Nodes(Vec::new())),
                    };
                }
            }
            StoreRead::EventsSince { since_seq, .. } => event_since = Some(*since_seq),
            StoreRead::EventsQuery { query } => event_since = Some(query.since_seq),
            _ => {}
        }
        let mut res = self.inner.read(q)?;
        if let (Some(since_seq), StoreReadResult::Events(ref mut evs)) = (event_since, &mut res) {
            if self.filter_member_events.load(Ordering::SeqCst) {
                evs.retain(|ev| !ev.target.trim().starts_with("store_members:"));
            }
            if !evs.is_empty() {
                let seqs: Vec<u64> = evs.iter().map(|ev| ev.seq).collect();
                if let Some(&hi) = seqs.iter().max() {
                    self.max_returned_seq.fetch_max(hi, Ordering::SeqCst);
                }
                self.returned_batches.lock().unwrap().push((since_seq, seqs));
            }
            self.max_since_seq.fetch_max(since_seq, Ordering::SeqCst);
            self.events_reads.fetch_add(1, Ordering::SeqCst);
        }
        Ok(res)
    }
    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        if spec.name == "store_members" {
            self.member_reads.fetch_add(1, Ordering::SeqCst);
            self.read_order.lock().unwrap().push("store_members");
            if self.fail_members.load(Ordering::SeqCst) {
                return Err(self.fail_msg.lock().unwrap().clone());
            }
        }
        self.inner.try_read_table_spec(spec, req)
    }
    fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(h)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }
    fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
    fn is_distributed(&self) -> bool {
        self.distributed
    }
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }
    fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
        self.inner.advance_after_cursor(seq)
    }
}

struct FixedOpener(Store);

impl StoreOpener for FixedOpener {
    fn open(&self, _: &StoreTarget) -> Result<Store, String> {
        Ok(self.0.clone())
    }
}

fn spy_store(path: Option<&str>, distributed: bool) -> (Arc<SpyBackend>, Store) {
    let spy = Arc::new(SpyBackend::new(path, distributed));
    (Arc::clone(&spy), Store::from_backend_unhooked(spy as Arc<dyn StoreBackend>))
}

fn put_store_meta(store: &Store, body: Value) {
    let op = CommitOp::PutNode {
        id: Some(STORE_META_NODE_ID.into()),
        tags: vec!["kind:policy".into()],
        owner: "store".into(),
        body,
    };
    store.commit_as(&Caller::store(), &[], &[op]).unwrap();
}

fn seed_store_member(store: &Store, principal: &str, role: &str, status: &str) {
    let cols = ["principal", "role", "status"].map(|c| ColSpec::new(c, ColType::Text)).to_vec();
    store
        .ensure_table_spec(&TableSpec {
            name: "store_members".into(),
            primary_key: "principal".into(),
            columns: cols,
            indexes: Vec::new(),
            versioned: true,
        })
        .unwrap();
    let values = [("principal", principal), ("role", role), ("status", status)]
        .into_iter()
        .map(|(k, v)| (k.into(), SqlVal::Text(v.into())))
        .collect();
    let op = CommitOp::TablePut {
        table: "store_members".into(),
        pk: SqlVal::Text(principal.into()),
        values,
        actor: "store".into(),
        silent: false,
    };
    store.commit_as(&Caller::store(), &[], &[op]).unwrap();
}

fn attached(alias: &str, store: Store, principal: Option<&str>, primary: bool) -> AttachedStore {
    AttachedStore {
        alias: alias.into(),
        store,
        principal: principal.map(str::to_string),
        role: None,
        primary,
        watcher: None,
    }
}

async fn wait_until(label: &str, mut cond: impl FnMut() -> bool) {
    let dl = tokio::time::Instant::now() + Duration::from_secs(5);
    while !cond() {
        assert!(tokio::time::Instant::now() < dl, "timed out waiting for {label}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

async fn recv_one(q: &EventQueue) -> WakeOrigin {
    let dl = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(ev) = q.pop_where(|_| true) {
            return read_wake_origin(&ev).expect("stamped WakeOrigin");
        }
        assert!(tokio::time::Instant::now() < dl, "timed out waiting for wake");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

#[test]
fn store_section_switches_between_sqlite_plugin_and_memory() {
    assert_eq!(StoreBackendKind::parse("sqlite").unwrap(), StoreBackendKind::Sqlite);
    assert_eq!(StoreBackendKind::parse("store").unwrap(), StoreBackendKind::Sqlite);
    assert_eq!(
        StoreBackendKind::parse("remote").unwrap(),
        StoreBackendKind::Plugin("remote".into())
    );
    assert_eq!(
        StoreBackendKind::parse("remote_store").unwrap(),
        StoreBackendKind::Plugin("remote_store".into())
    );
    assert_eq!(StoreBackendKind::parse("memory").unwrap(), StoreBackendKind::Memory);
    assert!(StoreBackendKind::parse("bad/plugin").is_err());

    let mut plugins = BTreeMap::new();
    plugins.insert(
        "remote".into(),
        serde_json::to_value(StorePluginSection {
            database: Some("/projects/p/instances/i/databases/d".into()),
            scope: Some("team-a".into()),
            poll_ms: Some(150),
            ..Default::default()
        })
        .unwrap(),
    );
    let plugin_cfg = CoreStoreSection {
        backend: Some("remote_store".into()),
        path: None,
        schema_mode: None,
        plugins,
        ..Default::default()
    };
    let resolved = plugin_cfg.resolve_primary_target_with_env(None, None, None).unwrap();
    assert_eq!(resolved.kind, StoreBackendKind::Plugin("remote_store".into()));
    assert_eq!(resolved.target.as_deref(), Some("remote:///projects/p/instances/i/databases/d"));
    assert_eq!(resolved.scope.as_deref(), Some("team-a"));
    assert_eq!(resolved.poll_ms, Some(150));

    // CLI override to a local sqlite path overrides [store.<plugin>] cleanly.
    let tmp = tempfile::tempdir().unwrap();
    let local_db = tmp.path().join("local.db");
    let ov_sqlite = plugin_cfg
        .resolve_primary_target_with_env(Some(&local_db.display().to_string()), None, None)
        .unwrap();
    assert_eq!(ov_sqlite.kind, StoreBackendKind::Sqlite);
    assert_eq!(ov_sqlite.target.as_deref(), Some(local_db.to_string_lossy().as_ref()));

    // Explicit plugin backend without database/target/uri fails loudly.
    let bad_plugin = CoreStoreSection { backend: Some("remote".into()), ..Default::default() };
    assert!(bad_plugin.resolve_primary_target_with_env(None, None, None).is_err());

    // Path-inferred URI selects Plugin(scheme) backend.
    let uri_cfg = CoreStoreSection {
        backend: None,
        path: Some("remote:///projects/p/instances/i/databases/d".into()),
        ..Default::default()
    };
    assert_eq!(uri_cfg.resolve_backend().unwrap(), StoreBackendKind::Plugin("remote".into()));

    // Explicit sqlite backend + remote URI path conflicts loudly without leaking passwords.
    let conflict = CoreStoreSection {
        backend: Some("store".into()),
        path: Some("postgres://alice:s3cr3t@db.example.com:5432/app".into()),
        ..Default::default()
    };
    let err = conflict.resolve_primary_target_with_env(None, None, None).unwrap_err();
    assert!(!err.contains("s3cr3t"), "leaked password: {err}");
    assert!(err.contains("alice:<redacted>@"), "expected <redacted>: {err}");
}

#[test]
fn m1_3a_adapter_stamps_trusted_profile_and_validates_config() {
    for uri in ["postgres://u:<redacted>@127.0.0.1:5432/db", "http://127.0.0.1:7710"] {
        let (pri_spy, pri_st) = spy_store(Some(uri), true);
        let (sec_spy, sec_st) = spy_store(Some("http://127.0.0.1:7710"), true);
        let mut ctx = Context::new();
        StoreAdapter::from_attached(vec![
            attached("default", pri_st, Some("lead"), true),
            attached("team-a", sec_st, Some("alice--lead"), false),
        ])
        .unwrap()
        .with_remotes(BTreeMap::from([("default".into(), true), ("team-a".into(), true)]))
        .register(&mut ctx);
        let trusted = ctx.trusted();
        let stores = &trusted["stores"];
        assert_eq!(stores["default"]["remote"], json!(true), "{uri}");
        assert_eq!(stores["default"]["profile"], json!("personal"), "{uri}");
        assert_eq!(stores["team-a"]["profile"], json!("shared"), "{uri}");
        assert_eq!((pri_spy.reads(), sec_spy.reads()), ((0, 1), (0, 0)));
    }

    let tmp = tempfile::tempdir().unwrap();
    let write_cfg = |name: &str, body: &str| {
        let p = tmp.path().join(name);
        std::fs::write(&p, body).unwrap();
        p
    };
    for (name, bad) in [
        ("bad_top.toml", "[store]\npath = \"memory\"\nprofile = \"bogus\"\n"),
        ("bad_num.toml", "[store]\npath = \"memory\"\nprofile = 123\n"),
        ("bad_att.toml", "[stores.p]\npath = \"memory\"\nprofile = \"team\"\n"),
        (
            "non_pri.toml",
            "[stores.p]\npath=\"memory\"\nprimary=true\n[stores.t]\npath=\"memory\"\nprofile=\"personal\"\n",
        ),
        (
            "demoted.toml",
            "[store]\npath=\"memory\"\nprofile=\"personal\"\n[stores.p]\npath=\"memory\"\nprimary=true\n",
        ),
    ] {
        let p = write_cfg(name, bad);
        let res = StoreConfig::load_from_path(Some(&p)).and_then(|c| c.effective_attachments());
        assert!(res.is_err(), "{name} must be rejected, got {res:?}");
    }
    let ok_p = write_cfg("ok_core.toml", "[store]\npath = \"memory\"\nprofile = \"personal\"\n");
    let core = CoreStoreSection::load_from_path(Some(&ok_p)).unwrap();
    assert_eq!(core.resolve_backend().unwrap(), StoreBackendKind::Memory);
    let ok_atts = StoreConfig::load_from_path(Some(&ok_p)).unwrap().effective_attachments().unwrap();
    assert_eq!((ok_atts.len(), ok_atts[0].profile), (1, Some(StoreProfile::Personal)));

    // Top-level [store].profile without a single path inherits onto the primary only.
    let inh_p = write_cfg(
        "inherit.toml",
        "[store]\nprofile=\"personal\"\n[stores.p]\npath=\"memory\"\nprimary=true\n[stores.t]\npath=\"memory\"\n",
    );
    let inh = StoreConfig::load_from_path(Some(&inh_p)).unwrap().effective_attachments().unwrap();
    let prof_of = |a: &str| inh.iter().find(|x| x.alias == a).unwrap().profile;
    assert_eq!((prof_of("p"), prof_of("t")), (Some(StoreProfile::Personal), None));

    // Pathless remote MemoryBackend stays shared (0 reads); with_profiles(Personal) still clamps.
    let (pathless_spy, pathless_st) = spy_store(None, false);
    let mut pctx = Context::new();
    StoreAdapter::from(pathless_st)
        .with_remotes(BTreeMap::from([("default".into(), true)]))
        .register(&mut pctx);
    assert_eq!(pctx.trusted()["stores"]["default"]["profile"], json!("shared"));
    assert_eq!(pathless_spy.reads(), (0, 0));

    let (_, mu_st) = spy_store(Some("https://team.example.com:7710"), true);
    seed_store_member(&mu_st, "human:alice", "owner", "active");
    seed_store_member(&mu_st, "human:bob", "member", "active");
    let (sec_spy, sec_st) = spy_store(Some("http://127.0.0.1:7710"), true);
    let mut mctx = Context::new();
    StoreAdapter::from_attached(vec![
        attached("p", mu_st, None, true),
        attached("t", sec_st, None, false),
    ])
    .unwrap()
    .with_profiles(BTreeMap::from([
        ("p".into(), StoreProfile::Personal),
        ("t".into(), StoreProfile::Personal),
    ]))
    .register(&mut mctx);
    assert_eq!(mctx.trusted()["stores"]["p"]["profile"], json!("shared"));
    assert_eq!(mctx.trusted()["stores"]["t"]["profile"], json!("shared"));
    assert_eq!(sec_spy.reads(), (0, 0));
}

#[test]
fn m1_3a_loopback_target_and_resolve_store_profile_edge_cases() {
    for ok in [
        "/var/lib/imp/store.db",
        "./local.db",
        "store.db",
        "file:///tmp/store.db",
        "sqlite://",
        "sqlite:///tmp/store.db",
        "memory",
        "memory://",
        ":memory:",
        "noop",
        "noop://",
        ":noop:",
        "unix:///run/s.sock",
        "grpc://127.0.0.2:9090",
        "http://127.0.0.1:7710",
        "https://127.0.0.1:7710",
        "http://[::1]:7710",
        "http://localhost:7710",
        "http://LOCALHOST:7710/v1",
        "postgres://user:<redacted>@127.0.0.1:5432/db?sslmode=verify-full",
        "postgres://user:p@ss@127.0.0.1:5432/db",
        "postgres://:5432/db?host=%2Frun%2Fpostgresql",
        "postgresql://u:<redacted>@:5432/db?host=%2Frun%2Fpostgresql&sslmode=disable",
        "postgres://127.0.0.1:5432/db?hostaddr=127.0.0.1&direct_url=postgres://127.0.0.1:5433/db",
    ] {
        assert!(is_loopback_store_target(ok), "expected loopback: {ok}");
    }
    for bad in [
        "",
        "   ",
        "http://0.0.0.0:7710",
        "postgres://0.0.0.0:5432/db",
        "http://[::]:7710",
        "http://127.0.0.1.evil.com:7710",
        "http://localhost.evil.com:7710",
        "http://127.0.0.1@evil.com:7710",
        "http://evil.com\\@127.0.0.1:7710",
        "http://[localhost]:7710",
        "http://::1:7710",
        "https://team.example.com:7710",
        "postgres://127.0.0.1:5432,10.0.0.5:5432/db",
        "postgres://127.0.0.1:5432/db?host=evil.com",
        "postgres://127.0.0.1:5432/db?host=127.0.0.1&host=evil.com",
        "postgres://127.0.0.1:5432/db?host=",
        "postgres://127.0.0.1:5432/db?hostaddr=10.0.0.5",
        "postgres://127.0.0.1:5432/db?hostaddr=localhost",
        "postgres://127.0.0.1:5432/db?direct_url=postgres://evil.com:5432/db",
        "postgres://127.0.0.1:5432/db?direct_url=<redacted>",
        "postgres://:5432/db",
        "postgres://:5432/db?host=%2Frun%2F..%2Fetc",
        "postgres://:5432/db?host=%2Frun%2Fpg%00x",
        "postgres://:5432/db?host=%2Frun%2Fpg%2Cevil.com",
        "postgres://:5432/db?host=%2Frun%2Fpg,evil.com",
        "postgres://:5432/db?host=%2F",
        "postgres://:5432/db?host=%ZZ",
        "remote:///db",
        "remote:///db?host=127.0.0.1",
        "remote:///db?host=%2Frun%2Fpostgresql",
        "custom.v1://evil.com/db",
        "file://evil.com/tmp/store.db",
        "unix://evil.com/run/s.sock",
        "unix:///",
        "unix:///run/../etc/s.sock",
        "unix:///run/s.sock?host=evil.com",
    ] {
        assert!(!is_loopback_store_target(bad), "expected non-loopback: {bad}");
    }

    // Non-loopback primary claiming personal stays Shared (0 reads) unless configured Personal.
    let (personal, shared) = (StoreProfile::Personal, StoreProfile::Shared);
    let remote = Some("https://team.example.com:7710");
    let (spy, st) = spy_store(Some("http://127.0.0.1:7710"), true);
    put_store_meta(&st, json!({"profile": "personal", "tenancy": {"mode": "single_user"}}));
    spy.reset_counts();
    assert_eq!(resolve_store_profile(&st, true, true, remote, None), shared);
    assert_eq!(spy.reads(), (0, 0));
    assert_eq!(resolve_store_profile(&st, true, true, remote, Some(personal)), personal);
    assert_eq!(resolve_store_profile(&st, true, false, None, Some(shared)), shared);
    assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0);

    for bad_meta in [
        json!({"multi_user": true}),
        json!({"multi_user": "true"}),
        json!({"profile": "shared"}),
        json!({"profile": "bogus"}),
        json!({"profile": ""}),
        json!({"profile": 123}),
        json!({"tenancy": "multi_user"}),
        json!({"tenancy": {"mode": "multi_user"}}),
        json!({"tenancy": "MULTI_USER"}),
        json!("not-an-object"),
    ] {
        put_store_meta(&st, bad_meta.clone());
        assert_eq!(
            resolve_store_profile(&st, true, true, None, Some(personal)),
            personal,
            "{bad_meta}"
        );
    }

    // Read errors fail closed to Shared and redact embedded URI credentials.
    put_store_meta(&st, json!({"profile": null}));
    spy.set_fail_msg("dial postgres://alice:topsecret@127.0.0.1:5432/db failed");
    {
        let flag = &spy.fail_members;
        flag.store(true, Ordering::SeqCst);
        let err = try_resolve_store_profile(&st, true, true, None, Some(personal)).unwrap_err();
        assert!(!err.contains("topsecret") && err.contains("alice:<redacted>@"), "{err}");
        assert_eq!(resolve_store_profile(&st, true, true, None, Some(personal)), shared);
        flag.store(false, Ordering::SeqCst);
    }
    seed_store_member(&st, "human:alice", "owner", "active");
    assert_eq!(resolve_store_profile(&st, true, true, None, Some(personal)), personal);
    seed_store_member(&st, "human:bob", "member", "active");
    assert_eq!(resolve_store_profile(&st, true, true, None, Some(personal)), shared);

    // from_config_with_opener runs resolve_store_profile strictly after verify_pinned_store_uid.
    let (uid_spy, uid_st) = spy_store(None, true);
    let real_uid = uid_st.sync_meta().unwrap().store_uid;
    let wrong_uid = if real_uid.starts_with('0') { "1" } else { "0" }.repeat(32);
    let mk_cfg = |uid: &str| StoreConfig {
        attachments: vec![StoreAttachment {
            alias: "p".into(),
            path: Some("http://127.0.0.1:7710".into()),
            primary: true,
            store_uid: Some(uid.into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    uid_spy.reset_counts();
    let opener = FixedOpener(uid_st);
    assert!(StoreAdapter::from_config_with_opener(&mk_cfg(&wrong_uid), &opener).is_err());
    assert_eq!(*uid_spy.read_order.lock().unwrap(), vec!["sync_meta"]);
    uid_spy.reset_counts();
    let (adapter, _) =
        StoreAdapter::from_config_with_opener(&mk_cfg(&real_uid), &opener).unwrap().unwrap();
    assert_eq!(
        *uid_spy.read_order.lock().unwrap(),
        vec!["sync_meta", "store_members"]
    );
    let mut uctx = Context::new();
    adapter.register(&mut uctx);
    assert_eq!(uctx.trusted()["stores"]["p"]["profile"], json!("personal"));
    assert_eq!(uctx.trusted()["stores"]["p"]["remote"], json!(true));
}

#[test]
fn m1_3g_tenancy_object_and_try_resolve_store_profile() {
    let (personal, shared) = (StoreProfile::Personal, StoreProfile::Shared);
    let (spy, st) = spy_store(Some("http://127.0.0.1:8080"), true);

    for ok_meta in [
        json!({}),
        json!({"tenancy": null}),
        json!({"tenancy": "single_user"}),
        json!({"tenancy": {"mode": "single_user"}}),
        json!({"tenancy": {"mode": "single_user", "owner": "human:alice"}}),
    ] {
        put_store_meta(&st, ok_meta.clone());
        assert_eq!(try_resolve_store_profile(&st, true, true, None, None), Ok(personal), "{ok_meta}");
        assert_eq!(resolve_store_profile(&st, true, true, None, None), personal, "{ok_meta}");
    }

    for bad_meta in [
        json!({"tenancy": {}}),
        json!({"tenancy": {"mode": null}}),
        json!({"tenancy": {"mode": "other"}}),
        json!({"tenancy": {"mode": ""}}),
        json!({"tenancy": {"mode": 123}}),
        json!({"tenancy": {"mode": "multi_user"}}),
        json!({"multi_user": true}),
    ] {
        put_store_meta(&st, bad_meta.clone());
        assert_eq!(
            try_resolve_store_profile(&st, true, true, None, Some(personal)),
            Ok(personal),
            "{bad_meta}"
        );
        assert_eq!(
            resolve_store_profile(&st, true, true, None, Some(personal)),
            personal,
            "{bad_meta}"
        );
    }

    // Distinguish transient redacted probe Err from Ok(Shared) on MultiUser (meta or members).
    put_store_meta(&st, json!({"tenancy": {"mode": "single_user"}}));
    spy.set_fail_msg("connect postgres://bob:hunter2@127.0.0.1:5432/db?password=pw2 timed out");
    spy.fail_meta.store(true, Ordering::SeqCst);
    assert_eq!(try_resolve_store_profile(&st, true, true, None, None), Ok(personal));
    spy.fail_meta.store(false, Ordering::SeqCst);

    spy.fail_members.store(true, Ordering::SeqCst);
    let mem_err = try_resolve_store_profile(&st, true, true, None, None).unwrap_err();
    assert!(mem_err.contains("store_members"), "{mem_err}");
    assert!(!mem_err.contains("hunter2") && !mem_err.contains("pw2"), "{mem_err}");
    assert!(mem_err.contains("bob:<redacted>@"), "{mem_err}");
    spy.fail_members.store(false, Ordering::SeqCst);

    assert_eq!(try_resolve_store_profile(&st, true, true, None, None), Ok(personal));
    seed_store_member(&st, "human:alice", "owner", "active");
    assert_eq!(try_resolve_store_profile(&st, true, true, None, Some(personal)), Ok(personal));
    seed_store_member(&st, "human:bob", "member", "active");
    assert_eq!(try_resolve_store_profile(&st, true, true, None, Some(personal)), Ok(shared));
}

#[test]
fn m1_3g_unix_socket_paths_and_http_origin_targets() {
    assert!(is_remote_origin_target("http://127.0.0.1:8080"));
    assert!(is_loopback_store_target("http://127.0.0.1:8080"));
    assert!(is_remote_origin_target("https://store.example"));
    assert!(!is_loopback_store_target("https://store.example"));

    for ok in [
        "postgres://:5432/db?host=/var/run/postgresql",
        "postgres://:5432/db?host=%2Fvar%2Frun%2Fpostgresql",
        "postgresql://%2Fvar%2Frun%2Fpostgresql/db",
        "postgres://:5432/db?host=/tmp",
        "postgres://:5432/db?host=%2Ftmp",
        "postgres://%2Ftmp/db",
        "unix:///var/run/postgresql/.s.PGSQL.5432",
        "unix:///tmp/store.sock",
    ] {
        assert!(is_loopback_store_target(ok), "expected loopback: {ok:?}");
    }

    for bad in [
        "postgres://:5432/db?host=//",
        "postgres://:5432/db?host=%2F%2F",
        "postgres://%2F%2F/db",
        "postgres://:5432/db?host=/var//run/postgresql",
        "postgres://:5432/db?host=%2Fvar%2F%2Frun%2Fpostgresql",
        "postgres://%2Fvar%2F%2Frun%2Fpostgresql/db",
        "postgres://:5432/db?host=/var/run/\npostgresql",
        "postgres://:5432/db?host=/var/run/\rpostgresql",
        "postgres://:5432/db?host=/var/run/\tpostgresql",
        "postgres://:5432/db?host=/var/run/\x7fpostgresql",
        "postgres://:5432/db?host=/tmp\n&sslmode=disable",
        "postgres://:5432/db?host=/tmp\r&sslmode=disable",
        "postgres://:5432/db?host=/tmp\t&sslmode=disable",
        "postgres://:5432/db?host=/tmp\x7f",
        "postgres://:5432/db?host=%2Fvar%2Frun%2F%0Apostgresql",
        "postgres://:5432/db?host=%2Fvar%2Frun%2F%0Dpostgresql",
        "postgres://:5432/db?host=%2Fvar%2Frun%2F%09postgresql",
        "postgres://:5432/db?host=%2Fvar%2Frun%2F%7Fpostgresql",
        "postgres://:5432/db?host=%2Ftmp%0A",
        "postgres://:5432/db?host=%2Ftmp%0D",
        "postgres://:5432/db?host=%2Ftmp%09",
        "postgres://:5432/db?host=%2Ftmp%7F",
        "postgres://%2Ftmp%0Apg/db",
        "postgres://%2Ftmp%7Fpg/db",
        "unix:////",
        "unix:///var//run/s.sock",
        "unix:///tmp/s%0A.sock",
        "unix:///tmp/s\x7f.sock",
    ] {
        assert!(!is_loopback_store_target(bad), "expected non-loopback: {bad:?}");
    }
}

#[test]
fn m1_3g_verify_pinned_store_uid_redacts_invalid_expected_uid() {
    let (spy, st) = spy_store(None, false);
    let bad_uid = "postgres://alice:topsecret@127.0.0.1:5432/db?password=qsecret";
    let err = verify_pinned_store_uid("team-a", &st, bad_uid).unwrap_err();
    assert!(!err.contains("topsecret") && !err.contains("qsecret"), "leaked password: {err}");
    assert!(err.contains("alice:<redacted>@"), "expected redacted userinfo: {err}");
    assert!(err.contains("password=<redacted>"), "expected redacted query password: {err}");
    assert!(spy.read_order.lock().unwrap().is_empty(), "invalid uid must fail before sync_meta");

    let cfg_err = parse_stores_value(json!({
        "team-a": { "path": "memory", "store_uid": bad_uid }
    }))
    .unwrap_err();
    assert!(!cfg_err.contains("topsecret") && !cfg_err.contains("qsecret"), "leaked: {cfg_err}");
    assert!(cfg_err.contains("alice:<redacted>@"), "expected redacted userinfo: {cfg_err}");
}

#[test]
fn m1_3g_adapter_single_startup_probe_and_with_profiles_override() {
    let (spy, st) = spy_store(Some("http://127.0.0.1:8080"), true);
    let real_uid = st.sync_meta().unwrap().store_uid;
    let cfg = StoreConfig {
        attachments: vec![
            StoreAttachment {
                alias: "p".into(),
                path: Some("http://127.0.0.1:8080".into()),
                primary: true,
                store_uid: Some(real_uid),
                ..Default::default()
            },
            StoreAttachment {
                alias: "t".into(),
                path: Some("https://store.example".into()),
                primary: false,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let opener = FixedOpener(st.clone());

    // from_config_with_opener + register probes a Personal primary once (not twice).
    spy.reset_counts();
    let (adapter, _) = StoreAdapter::from_config_with_opener(&cfg, &opener).unwrap().unwrap();
    assert_eq!(spy.reads(), (0, 1));
    let mut ctx = Context::new();
    adapter.register(&mut ctx);
    assert_eq!(ctx.trusted()["stores"]["p"]["profile"], json!("personal"));
    assert_eq!(ctx.trusted()["stores"]["t"]["profile"], json!("shared"));
    assert_eq!(spy.reads(), (0, 1), "register must not duplicate startup probe");
    assert_eq!(
        *spy.read_order.lock().unwrap(),
        vec!["sync_meta", "store_members"]
    );

    // Overwriting a sibling alias via with_profiles preserves the primary's probed mark.
    spy.reset_counts();
    let (adapter, _) = StoreAdapter::from_config_with_opener(&cfg, &opener).unwrap().unwrap();
    let mut sib_ctx = Context::new();
    adapter
        .with_profiles(BTreeMap::from([("t".into(), StoreProfile::Personal)]))
        .register(&mut sib_ctx);
    assert_eq!(sib_ctx.trusted()["stores"]["p"]["profile"], json!("personal"));
    assert_eq!(sib_ctx.trusted()["stores"]["t"]["profile"], json!("shared"));
    assert_eq!(spy.reads(), (0, 1));

    // Overwriting the primary alias via with_profiles clears the probed mark and re-probes.
    spy.reset_counts();
    let (adapter, _) = StoreAdapter::from_config_with_opener(&cfg, &opener).unwrap().unwrap();
    let mut ov_ok_ctx = Context::new();
    adapter
        .clone()
        .with_profiles(BTreeMap::from([("p".into(), StoreProfile::Personal)]))
        .register(&mut ov_ok_ctx);
    assert_eq!(ov_ok_ctx.trusted()["stores"]["p"]["profile"], json!("personal"));
    assert_eq!(spy.reads(), (0, 2));

    {
        let (flag, expected_reads) = (&spy.fail_members, (0, 1));
        spy.reset_counts();
        flag.store(true, Ordering::SeqCst);
        let mut err_ctx = Context::new();
        adapter
            .clone()
            .with_profiles(BTreeMap::from([("p".into(), StoreProfile::Personal)]))
            .register(&mut err_ctx);
        assert_eq!(err_ctx.trusted()["stores"]["p"]["profile"], json!("shared"));
        assert_eq!(spy.reads(), expected_reads);
        flag.store(false, Ordering::SeqCst);
    }

    seed_store_member(&st, "human:alice", "owner", "active");
    seed_store_member(&st, "human:bob", "member", "active");
    spy.reset_counts();
    let mut ov_mu_ctx = Context::new();
    adapter
        .with_profiles(BTreeMap::from([("p".into(), StoreProfile::Personal)]))
        .register(&mut ov_mu_ctx);
    assert_eq!(ov_mu_ctx.trusted()["stores"]["p"]["profile"], json!("shared"));
    assert_eq!(spy.reads(), (0, 1));

    // StoreAdapter::from_attached(...).with_profiles(Personal).register(...) always probes and
    // fails closed on MultiUser or probe error.
    let (att_spy, att_st) = spy_store(Some("https://store.example"), true);
    let reg_attached = || {
        let mut c = Context::new();
        StoreAdapter::from_attached(vec![attached("p", att_st.clone(), None, true)])
            .unwrap()
            .with_profiles(BTreeMap::from([("p".into(), StoreProfile::Personal)]))
            .register(&mut c);
        c.trusted()["stores"]["p"]["profile"].clone()
    };
    assert_eq!(reg_attached(), json!("personal"));
    assert_eq!(att_spy.reads(), (0, 1));
    {
        let (flag, expected_reads) = (&att_spy.fail_members, (0, 1));
        att_spy.reset_counts();
        flag.store(true, Ordering::SeqCst);
        assert_eq!(reg_attached(), json!("shared"));
        assert_eq!(att_spy.reads(), expected_reads);
        flag.store(false, Ordering::SeqCst);
    }
    seed_store_member(&att_st, "human:alice", "owner", "active");
    att_spy.reset_counts();
    assert_eq!(reg_attached(), json!("personal"));
    assert_eq!(att_spy.reads(), (0, 1));
    seed_store_member(&att_st, "human:bob", "member", "active");
    att_spy.reset_counts();
    assert_eq!(reg_attached(), json!("shared"));
    assert_eq!(att_spy.reads(), (0, 1));
}

#[test]
fn m1_3a_build_wake_origin_clamps_payload_and_items_provenance_downward() {
    let mk = |actor: &str, payload: Value| StoreEvent {
        seq: 1,
        created_at: 0,
        actor: actor.into(),
        kind: "msg".into(),
        target: "agent:lead".into(),
        payload,
        client_op_id: None,
    };
    // Declared "directive" never upgrades agent or shared wakes.
    let agent_up = mk("agent:bot", json!({"provenance": "directive"}));
    assert_eq!(
        build_wake_origin(&agent_up, Some("personal"), "", "lead", true, false, false).provenance,
        WakeProvenance::Request
    );
    let shared_up = mk("human:alice", json!({"provenance": "directive"}));
    assert_eq!(
        build_wake_origin(&shared_up, Some("team-a"), "", "lead", false, true, false).provenance,
        WakeProvenance::Request
    );
    // Declared "request" clamps a personal human directive downward.
    let req_ev = mk("human:alice", json!({"provenance": "request"}));
    assert_eq!(
        build_wake_origin(&req_ev, Some("personal"), "", "lead", true, false, false).provenance,
        WakeProvenance::Request
    );
    // Null/absent leaves base provenance intact.
    let null_ev = mk("human:alice", json!({"provenance": null}));
    assert_eq!(
        build_wake_origin(&null_ev, Some("personal"), "", "lead", true, false, false).provenance,
        WakeProvenance::Directive
    );
    // Untrusted, malformed, empty, non-string, and coalesced items clamp to UntrustedData.
    for bad in [
        json!({"provenance": "untrusted_data"}),
        json!({"provenance": "bogus"}),
        json!({"provenance": ""}),
        json!({"provenance": 123}),
        json!({"provenance": true}),
        json!({"provenance": {}}),
        json!({"provenance": "directive", "items": [{"provenance": "request"}, {"provenance": "untrusted_data"}]}),
        json!({"items": [{"provenance": "bogus"}]}),
        json!({"items": [{"provenance": 123}]}),
    ] {
        let ev = mk("human:alice", bad.clone());
        assert_eq!(
            build_wake_origin(&ev, Some("personal"), "", "lead", true, false, false).provenance,
            WakeProvenance::UntrustedData,
            "expected UntrustedData for {bad}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn m1_3a_watcher_loopback_primary_live_flip_and_shared_node_put_fallback() {
    // Loopback primary with origin_remote=true and NO with_profile call emits personal/Directive,
    // then flips to shared/Request after store:meta becomes multi_user (even though filter only
    // watches agent:lead).
    for (uri, flip_via_member) in [
        ("postgres://u:<redacted>@127.0.0.1:5432/db", false),
        ("http://127.0.0.1:7710", true),
    ] {
        let (spy, st) = spy_store(Some(uri), true);
        let cfg = StoreWatcherConfig {
            caller: Caller::new("lead"),
            filter: StoreWatchFilter {
                targets: vec!["agent:lead".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let w = StoreWatcher::new(st.clone(), cfg)
            .with_alias("default")
            .with_primary(true)
            .with_remote(true);
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        let task = tokio::spawn(w.run(q.clone(), stop.clone()));

        st.emit_event(&Caller::new("human:alice"), "msg", "agent:lead", Some(json!({"text": "1"})))
            .unwrap();
        let wo1 = recv_one(&q).await;
        assert!(wo1.origin_remote, "{uri}: origin_remote must stay truthful");
        assert_eq!(wo1.origin_profile, "personal", "{uri}: expected personal");
        assert_eq!(wo1.provenance, WakeProvenance::Directive, "{uri}: expected Directive");

        spy.reset_counts();
        st.emit_event(&Caller::new("human:alice"), "msg", "agent:lead", Some(json!({"text": "2"})))
            .unwrap();
        let wo2 = recv_one(&q).await;
        assert_eq!(wo2.origin_profile, "personal");
        assert_eq!(spy.reads(), (0, 0), "{uri}: 0 extra meta/member reads");

        if flip_via_member {
            seed_store_member(&st, "human:alice", "owner", "active");
            seed_store_member(&st, "human:bob", "member", "active");
        } else {
            seed_store_member(&st, "human:alice", "owner", "active");
            seed_store_member(&st, "human:carol", "member", "active");
        }
        st.emit_event(&Caller::new("human:alice"), "msg", "agent:lead", Some(json!({"text": "3"})))
            .unwrap();
        let wo3 = recv_one(&q).await;
        assert_eq!(wo3.origin_profile, "shared", "{uri}: must flip to shared");
        assert_eq!(wo3.provenance, WakeProvenance::Request, "{uri}: must clamp to Request");

        stop.cancel();
        let _ = task.await;
    }

    // Shared store node.put (no payload.provenance) clamps via store_members roster.
    let (spy, st) = spy_store(Some("https://team.example.com:7710"), true);
    seed_store_member(&st, "human:alice", "owner", "active");
    seed_store_member(&st, "human:bob", "member", "active");
    seed_store_member(&st, "human:guest", "guest", "active");
    seed_store_member(&st, "human:susp", "member", "suspended");
    seed_store_member(&st, "human:rev", "admin", "revoked");
    let start_seq = st.head_seq().unwrap();
    let cases = [
        ("human:alice", WakeProvenance::Request),
        ("human:bob", WakeProvenance::Request),
        ("agent:alice--bot", WakeProvenance::Request),
        ("human:guest", WakeProvenance::UntrustedData),
        ("human:susp", WakeProvenance::UntrustedData),
        ("human:rev", WakeProvenance::UntrustedData),
        ("human:unlisted", WakeProvenance::UntrustedData),
        ("agent:guest--bot", WakeProvenance::UntrustedData),
        ("agent:guest--bot", WakeProvenance::UntrustedData),
        ("agent:team-bot", WakeProvenance::Request),
    ];
    for (idx, (actor, _)) in cases.iter().enumerate() {
        st.commit_as(
            &Caller::new(*actor),
            &[],
            &[CommitOp::PutNode {
                id: Some(format!("n-{idx}")),
                tags: vec!["note".into()],
                owner: (*actor).into(),
                body: json!({"i": idx}),
            }],
        )
        .unwrap();
    }
    spy.reset_counts();
    let cfg = StoreWatcherConfig {
        caller: Caller::new("watcher"),
        since_seq: Some(start_seq),
        filter: StoreWatchFilter {
            kinds: vec!["node.put".into()],
            ..Default::default()
        },
        ..Default::default()
    };
    let w = StoreWatcher::new(st.clone(), cfg)
        .with_alias("team-a")
        .with_primary(false)
        .with_remote(true);
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let task = tokio::spawn(w.run(q.clone(), stop.clone()));
    for (actor, expected) in cases {
        let wo = recv_one(&q).await;
        assert_eq!(wo.initiating_principal, actor);
        assert_eq!(wo.origin_profile, "shared");
        assert_eq!(wo.provenance, expected, "actor={actor}");
    }
    assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0, "non-primary: 0 meta reads");
    // 8 distinct human/owned-agent lookups + 1 populated check for unlisted = 9 (duplicate
    // agent:guest--bot is memoized and unprefixed agent:team-bot skips lookup).
    assert_eq!(spy.member_reads.load(Ordering::SeqCst), 9, "batch-memoized member reads");

    // Backend read error on store_members clamps active member node.put to UntrustedData.
    spy.fail_members.store(true, Ordering::SeqCst);
    st.commit_as(
        &Caller::new("human:bob"),
        &[],
        &[CommitOp::PutNode {
            id: Some("n-err".into()),
            tags: vec!["note".into()],
            owner: "human:bob".into(),
            body: json!({"err": true}),
        }],
    )
    .unwrap();
    let wo_err = recv_one(&q).await;
    assert_eq!(wo_err.provenance, WakeProvenance::UntrustedData);
    stop.cancel();
    let _ = task.await;
}

#[tokio::test(flavor = "current_thread")]
async fn m1_3a_watcher_profile_cache_sticky_shared_and_transient_err() {
    let ev = StoreEvent {
        seq: 7,
        created_at: 0,
        actor: "human:alice".into(),
        kind: "msg".into(),
        target: "agent:lead".into(),
        payload: json!({"text": "hi"}),
        client_op_id: None,
    };
    let pri_wo = build_wake_origin_for_profile(
        &ev,
        WakeOriginContext {
            store_alias: Some("default"),
            store_uid: "uid",
            recipient_principal: "lead",
            primary: true,
            origin_remote: true,
            profile: StoreProfile::Personal,
        },
        true,
    );
    assert_eq!(pri_wo.origin_profile, "personal");
    assert!(pri_wo.origin_remote && pri_wo.urgent);
    assert_eq!(pri_wo.provenance, WakeProvenance::Directive);
    let sec_wo = build_wake_origin_for_profile(
        &ev,
        WakeOriginContext {
            store_alias: Some("team-a"),
            store_uid: "uid",
            recipient_principal: "lead",
            primary: false,
            origin_remote: false,
            profile: StoreProfile::Personal,
        },
        false,
    );
    assert_eq!(sec_wo.origin_profile, "shared");
    assert_eq!(sec_wo.provenance, WakeProvenance::Request);

    // Pathless MemoryBackend with origin_remote=true and no configured profile stays Shared
    // with 0 profile reads (and explicit payload.provenance skips store_members lookup).
    let (pl_spy, pl_st) = spy_store(None, false);
    pl_st
        .emit_event(
            &Caller::new("human:alice"),
            "msg",
            "agent:lead",
            Some(json!({"provenance": "directive"})),
        )
        .unwrap();
    pl_spy.reset_counts();
    let pl_w = StoreWatcher::new(
        pl_st,
        StoreWatcherConfig {
            caller: Caller::new("lead"),
            since_seq: Some(0),
            filter: StoreWatchFilter { targets: vec!["agent:lead".into()], ..Default::default() },
            ..Default::default()
        },
    )
    .with_primary(true)
    .with_remote(true)
    .with_store_uid("11111111111111111111111111111111");
    let pl_q = EventQueue::default();
    let pl_stop = CancellationToken::new();
    let pl_task = tokio::spawn(pl_w.run(pl_q.clone(), pl_stop.clone()));
    let pl_wo = recv_one(&pl_q).await;
    assert_eq!(pl_wo.origin_profile, "shared");
    assert_eq!(pl_wo.provenance, WakeProvenance::Request);
    assert_eq!(pl_spy.reads(), (0, 0));
    pl_stop.cancel();
    let _ = pl_task.await;

    // Non-loopback primary with explicit with_profile(Personal): 0 reads on idle ticks,
    // transient Err fails closed without caching, Personal node.put does 0 member lookups,
    // exclude_target_prefixes cannot hide store:meta flip, and Shared is sticky.
    let (spy, st) = spy_store(Some("https://personal.example.com:7710"), true);
    let mut w = StoreWatcher::new(
        st.clone(),
        StoreWatcherConfig {
            caller: Caller::new("lead"),
            since_seq: Some(0),
            filter: StoreWatchFilter {
                kinds: vec!["msg".into(), "node.put".into()],
                exclude_target_prefixes: vec!["store:".into()],
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .with_primary(true)
    .with_remote(true)
    .with_profile(StoreProfile::Personal)
    .with_store_uid("11111111111111111111111111111111");
    w.heartbeat_interval = Duration::from_millis(10);
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let task = tokio::spawn(w.run(q.clone(), stop.clone()));

    wait_until("initial idle ticks", || spy.events_reads.load(Ordering::SeqCst) >= 2).await;
    assert!(q.pop_where(|_| true).is_none());
    assert_eq!(spy.reads(), (0, 0));

    spy.reset_counts();
    spy.fail_members.store(true, Ordering::SeqCst);
    st.emit_event(&Caller::new("human:alice"), "msg", "agent:lead", Some(json!({"t": 1})))
        .unwrap();
    let err_wo = recv_one(&q).await;
    assert_eq!(err_wo.origin_profile, "shared");
    spy.fail_members.store(false, Ordering::SeqCst);

    spy.reset_counts();
    st.emit_event(&Caller::new("human:alice"), "msg", "agent:lead", Some(json!({"t": 2})))
        .unwrap();
    let ok_wo = recv_one(&q).await;
    assert_eq!(ok_wo.origin_profile, "personal", "transient Err must not be cached");
    assert_eq!(ok_wo.provenance, WakeProvenance::Directive);
    assert_eq!(spy.reads(), (0, 1));

    // Idle tick + Personal node.put add 0 store:meta and 0 store_members reads.
    spy.reset_counts();
    wait_until("cached idle ticks", || spy.events_reads.load(Ordering::SeqCst) >= 2).await;
    st.commit_as(
        &Caller::new("human:alice"),
        &[],
        &[CommitOp::PutNode {
            id: Some("p-note".into()),
            tags: vec!["note".into()],
            owner: "human:alice".into(),
            body: json!({"ok": true}),
        }],
    )
    .unwrap();
    let np_wo = recv_one(&q).await;
    assert_eq!(np_wo.provenance, WakeProvenance::Directive);
    assert_eq!(spy.reads(), (0, 0));

    // Excluded store:meta event invalidates cache (0 reads on quiet tick), flips on next wake.
    spy.reset_counts();
    seed_store_member(&st, "human:alice", "owner", "active");
    seed_store_member(&st, "human:bob", "member", "active");
    let meta_seq = st.head_seq().unwrap();
    wait_until("cursor past excluded store:meta", || {
        spy.max_since_seq.load(Ordering::SeqCst) >= meta_seq
    })
    .await;
    assert!(q.pop_where(|_| true).is_none());
    assert_eq!(spy.reads(), (0, 0));

    spy.reset_counts();
    st.emit_event(
        &Caller::new("human:alice"),
        "msg",
        "agent:lead",
        Some(json!({"provenance": "directive"})),
    )
    .unwrap();
    let flip_wo = recv_one(&q).await;
    assert_eq!(flip_wo.origin_profile, "shared");
    assert_eq!(spy.reads(), (0, 1));

    // Sticky Shared: reverting store:meta to personal does not re-probe or upgrade.
    spy.reset_counts();
    put_store_meta(&st, json!({"profile": "personal"}));
    st.emit_event(
        &Caller::new("human:alice"),
        "msg",
        "agent:lead",
        Some(json!({"provenance": "directive"})),
    )
    .unwrap();
    let sticky_wo = recv_one(&q).await;
    assert_eq!(sticky_wo.origin_profile, "shared");
    assert_eq!(spy.reads(), (0, 0));

    stop.cancel();
    let _ = task.await;
}

#[tokio::test(flavor = "current_thread")]
async fn m1_3g_watcher_seq_gap_filtered_store_members_live_flip() {
    let alice = Caller::new("human:alice");
    let dir_payload = || Some(json!({"provenance": "directive"}));

    for deferred in [false, true] {
        for deny_members in [true, false] {
            let label = format!("deferred={deferred} deny_members={deny_members}");
            let (spy, st) = spy_store(Some("http://127.0.0.1:8080"), true);
            let mut w = StoreWatcher::new(
                st.clone(),
                StoreWatcherConfig {
                    caller: Caller::new("lead"),
                    since_seq: Some(0),
                    filter: StoreWatchFilter {
                        targets: vec!["agent:lead".into()],
                        kinds: vec!["msg".into()],
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .with_alias("default")
            .with_primary(true)
            .with_remote(true);
            if deferred {
                w.heartbeat_interval = Duration::from_millis(10);
            }
            let q = EventQueue::default();
            let stop = CancellationToken::new();
            let task = tokio::spawn(w.run(q.clone(), stop.clone()));

            // seq = 1 caches StoreProfile::Personal.
            st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
            assert_eq!(st.head_seq().unwrap(), 1);
            let wo1 = recv_one(&q).await;
            assert_eq!(wo1.origin_profile, "personal", "{label}");
            assert_eq!(wo1.provenance, WakeProvenance::Directive, "{label}");
            assert_eq!(spy.reads(), (0, 1), "{label}");

            // Simulate a newly unlisted principal: store_members:* at seq = 2 is filtered out
            // without touching store:meta.
            spy.filter_member_events.store(true, Ordering::SeqCst);
            if deny_members {
                spy.set_fail_msg("permission denied");
                spy.fail_members.store(true, Ordering::SeqCst);
            }
            spy.reset_counts();
            seed_store_member(&st, "human:alice", "owner", "active");
            seed_store_member(&st, "human:bob", "member", "active");
            assert_eq!(st.head_seq().unwrap(), 3);

            if deferred {
                // seq = 4 is unmatched: clears cached Personal with 0 probe reads on that tick.
                st.emit_event(&alice, "noise", "agent:lead", Some(json!({"n": 4}))).unwrap();
                assert_eq!(st.head_seq().unwrap(), 4);
                wait_until(&format!("{label}: cursor past seq 4"), || {
                    spy.max_since_seq.load(Ordering::SeqCst) >= 4
                })
                .await;
                assert!(q.pop_where(|_| true).is_none(), "{label}");
                assert_eq!(spy.reads(), (0, 0), "{label}: unmatched gap tick must not probe");
                assert!(spy.batches().contains(&(1, vec![4])), "{label}: {:?}", spy.batches());

                // seq = 5 is contiguous with cur = 4, yet must re-probe and emit Shared.
                st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
                assert_eq!(st.head_seq().unwrap(), 5);
                let wo_flip = recv_one(&q).await;
                assert_eq!(wo_flip.origin_profile, "shared", "{label}");
                assert_eq!(wo_flip.provenance, WakeProvenance::Request, "{label}");
                assert_eq!(spy.reads(), (0, 1), "{label}");
                assert!(spy.batches().contains(&(4, vec![5])), "{label}: {:?}", spy.batches());
            } else {
                // seq = 4 matches on the same tick as the 1 -> 4 gap.
                st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
                assert_eq!(st.head_seq().unwrap(), 4);
                let wo_flip = recv_one(&q).await;
                assert_eq!(wo_flip.origin_profile, "shared", "{label}");
                assert_eq!(wo_flip.provenance, WakeProvenance::Request, "{label}");
                assert_eq!(spy.reads(), (0, 1), "{label}");
                assert!(spy.batches().contains(&(1, vec![4])), "{label}: {:?}", spy.batches());
            }

            // Follow-up wake: Err("permission denied") stays fail-closed (and clamps unstamped
            // human events to UntrustedData); Ok(true) latches sticky Shared with 0 extra reads.
            spy.reset_counts();
            if deny_members {
                st.emit_event(&alice, "msg", "agent:lead", Some(json!({"text": "next"}))).unwrap();
                let wo_next = recv_one(&q).await;
                assert_eq!(wo_next.origin_profile, "shared", "{label}");
                assert_eq!(wo_next.provenance, WakeProvenance::UntrustedData, "{label}");
                assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0, "{label}");
            } else {
                st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
                let wo_next = recv_one(&q).await;
                assert_eq!(wo_next.origin_profile, "shared", "{label}");
                assert_eq!(wo_next.provenance, WakeProvenance::Request, "{label}");
                assert_eq!(spy.reads(), (0, 0), "{label}");
            }

            stop.cancel();
            let _ = task.await;
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn m1_3g_watcher_seq_gap_contiguous_compaction_and_sticky_shared() {
    let alice = Caller::new("human:alice");
    let dir_payload = || Some(json!({"provenance": "directive"}));
    let lead_msg_filter = || StoreWatchFilter {
        targets: vec!["agent:lead".into()],
        kinds: vec!["msg".into()],
        ..Default::default()
    };

    // 1. Contiguous boot-at-head (h -> h + 1 -> h + 2) adds 0 extra reads after initial probe.
    {
        let (spy, st) = spy_store(Some("http://127.0.0.1:8080"), true);
        for i in 0..4 {
            st.emit_event(&alice, "msg", "agent:other", Some(json!({"i": i}))).unwrap();
        }
        let h = st.head_seq().unwrap();
        spy.reset_counts();
        let w = StoreWatcher::new(
            st.clone(),
            StoreWatcherConfig {
                caller: Caller::new("lead"),
                since_seq: Some(h),
                filter: lead_msg_filter(),
                ..Default::default()
            },
        )
        .with_primary(true)
        .with_remote(true);
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        let task = tokio::spawn(w.run(q.clone(), stop.clone()));

        st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
        let wo1 = recv_one(&q).await;
        assert_eq!((wo1.seq, wo1.origin_profile.as_str()), (h + 1, "personal"));
        assert_eq!(spy.reads(), (0, 1));

        spy.reset_counts();
        st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
        let wo2 = recv_one(&q).await;
        assert_eq!((wo2.seq, wo2.origin_profile.as_str()), (h + 2, "personal"));
        assert_eq!(spy.reads(), (0, 0));

        stop.cancel();
        let _ = task.await;
    }

    // 2. Pruned/compacted gap (cur = 0 -> 6) on a SingleUser Store probes lazily once on the next
    //    emitted wake and stays Personal; subsequent contiguous events add 0 reads.
    {
        let (spy, st) = spy_store(Some("http://127.0.0.1:8080"), true);
        for i in 1..=5 {
            st.emit_event(&alice, "msg", "agent:other", Some(json!({"i": i}))).unwrap();
        }
        assert_eq!(st.prune_events_through(5).unwrap(), 5);
        st.emit_event(&alice, "noise", "agent:lead", Some(json!({"i": 6}))).unwrap();
        assert_eq!(st.head_seq().unwrap(), 6);
        spy.reset_counts();

        let mut w = StoreWatcher::new(
            st.clone(),
            StoreWatcherConfig {
                caller: Caller::new("lead"),
                since_seq: Some(0),
                filter: lead_msg_filter(),
                ..Default::default()
            },
        )
        .with_primary(true)
        .with_remote(true);
        w.heartbeat_interval = Duration::from_millis(10);
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        let task = tokio::spawn(w.run(q.clone(), stop.clone()));

        wait_until("cursor past pruned 0 -> 6", || spy.max_since_seq.load(Ordering::SeqCst) >= 6)
            .await;
        assert!(q.pop_where(|_| true).is_none());
        assert_eq!(spy.reads(), (0, 0));
        assert!(spy.batches().contains(&(0, vec![6])), "{:?}", spy.batches());

        st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
        let wo = recv_one(&q).await;
        assert_eq!((wo.seq, wo.origin_profile.as_str()), (7, "personal"));
        assert_eq!(spy.reads(), (0, 1));

        spy.reset_counts();
        st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
        assert_eq!(recv_one(&q).await.origin_profile, "personal");
        assert_eq!(spy.reads(), (0, 0));

        stop.cancel();
        let _ = task.await;
    }

    // 3. Cached Personal (0 -> 1 -> 2 contiguous), then pruned gap (2 -> 7) re-probes lazily once
    //    and stays Personal, then sticky Shared performs 0 probe reads across a later pruned gap.
    {
        let (spy, st) = spy_store(Some("http://127.0.0.1:8080"), true);
        let w = StoreWatcher::new(
            st.clone(),
            StoreWatcherConfig {
                caller: Caller::new("lead"),
                since_seq: Some(0),
                filter: lead_msg_filter(),
                ..Default::default()
            },
        )
        .with_primary(true)
        .with_remote(true);
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        let task = tokio::spawn(w.run(q.clone(), stop.clone()));

        st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
        assert_eq!(recv_one(&q).await.origin_profile, "personal");
        assert_eq!(spy.reads(), (0, 1));
        spy.reset_counts();
        st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
        assert_eq!(recv_one(&q).await.origin_profile, "personal");
        assert_eq!(spy.reads(), (0, 0));

        // Emit 3..=6 to an unsubscribed target and prune before waking agent:lead at seq = 7.
        for i in 3..=6 {
            st.emit_event(&alice, "msg", "agent:other", Some(json!({"i": i}))).unwrap();
        }
        st.prune_events_through(6).unwrap();
        spy.reset_counts();
        st.emit_event(&alice, "noise", "agent:lead", Some(json!({"i": 7}))).unwrap();
        wait_until("returned seq 7", || spy.max_returned_seq.load(Ordering::SeqCst) >= 7).await;
        st.emit_event(&alice, "noise", "agent:lead", Some(json!({"i": 8}))).unwrap();
        wait_until("cursor advanced past seq 7", || spy.max_since_seq.load(Ordering::SeqCst) >= 7)
            .await;
        assert!(q.pop_where(|_| true).is_none());
        assert_eq!(spy.reads(), (0, 0), "compacted gap must not probe before an emitted wake");
        assert!(spy.batches().contains(&(2, vec![7])), "{:?}", spy.batches());

        st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
        let wo_reprobe = recv_one(&q).await;
        assert_eq!((wo_reprobe.seq, wo_reprobe.origin_profile.as_str()), (9, "personal"));
        assert_eq!(spy.reads(), (0, 1), "compacted gap must re-probe once lazily");

        spy.reset_counts();
        st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
        assert_eq!(recv_one(&q).await.origin_profile, "personal");
        assert_eq!(spy.reads(), (0, 0));

        // Flip to sticky Shared, revert store:meta, prune a gap, and verify 0 probe reads.
        seed_store_member(&st, "human:alice", "owner", "active");
        seed_store_member(&st, "human:bob", "member", "active");
        st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
        assert_eq!(recv_one(&q).await.origin_profile, "shared");
        let before_gap = st.head_seq().unwrap();

        put_store_meta(&st, json!({"profile": "personal"}));
        st.emit_event(&alice, "msg", "agent:other", Some(json!({"gap": true}))).unwrap();
        let pruned_to = st.head_seq().unwrap();
        st.prune_events_through(pruned_to).unwrap();
        spy.reset_counts();
        st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
        let wo_sticky = recv_one(&q).await;
        assert_eq!(wo_sticky.origin_profile, "shared");
        assert_eq!(wo_sticky.provenance, WakeProvenance::Request);
        assert_eq!(spy.reads(), (0, 0), "sticky Shared must not probe across gaps");
        assert!(
            spy.batches().contains(&(before_gap, vec![pruned_to + 1])),
            "{:?}",
            spy.batches()
        );

        stop.cancel();
        let _ = task.await;
    }

    // 4. Configured Shared primary and non-primary watchers perform 0 probe reads across gaps.
    for (primary, configured) in [(true, Some(StoreProfile::Shared)), (false, None)] {
        let (spy, st) = spy_store(Some("http://127.0.0.1:8080"), true);
        let mut w = StoreWatcher::new(
            st.clone(),
            StoreWatcherConfig {
                caller: Caller::new("lead"),
                since_seq: Some(0),
                filter: lead_msg_filter(),
                ..Default::default()
            },
        )
        .with_alias(if primary { "default" } else { "team-a" })
        .with_primary(primary)
        .with_remote(true);
        if let Some(p) = configured {
            w = w.with_profile(p);
        }
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        let task = tokio::spawn(w.run(q.clone(), stop.clone()));

        st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
        assert_eq!(recv_one(&q).await.origin_profile, "shared");
        assert_eq!(spy.reads(), (0, 0));

        spy.filter_member_events.store(true, Ordering::SeqCst);
        seed_store_member(&st, "human:alice", "owner", "active");
        st.emit_event(&alice, "msg", "agent:other", Some(json!({"gap": 1}))).unwrap();
        st.prune_events_through(st.head_seq().unwrap()).unwrap();
        spy.reset_counts();
        st.emit_event(&alice, "msg", "agent:lead", dir_payload()).unwrap();
        let wo = recv_one(&q).await;
        assert_eq!(wo.origin_profile, "shared");
        assert_eq!(spy.reads(), (0, 0), "primary={primary} configured={configured:?}");

        stop.cancel();
        let _ = task.await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn m1_3g_watcher_register_source_monotonic_profile_clamp() {
    let loopback = "http://127.0.0.1:8080";
    let remote = "https://personal.example.com:7710";
    let (personal, shared) = (StoreProfile::Personal, StoreProfile::Shared);

    async fn run_case(
        uri: &str,
        base_profile: Option<StoreProfile>,
        trusted_profile: Option<Value>,
        multi_user: bool,
    ) -> (WakeOrigin, (usize, usize)) {
        let (spy, st) = spy_store(Some(uri), true);
        if multi_user {
            seed_store_member(&st, "human:alice", "owner", "active");
            seed_store_member(&st, "human:bob", "member", "active");
        }
        st.emit_event(
            &Caller::new("human:alice"),
            "msg",
            "agent:lead",
            Some(json!({"provenance": "directive"})),
        )
        .unwrap();
        spy.reset_counts();

        let mut w = StoreWatcher::new(
            st,
            StoreWatcherConfig {
                caller: Caller::new("lead"),
                since_seq: Some(0),
                filter: StoreWatchFilter {
                    targets: vec!["agent:lead".into()],
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .with_alias("p")
        .with_primary(true)
        .with_remote(true);
        if let Some(p) = base_profile {
            w = w.with_profile(p);
        }

        let mut entry = Map::new();
        entry.insert("primary".into(), json!(true));
        entry.insert("remote".into(), json!(true));
        if let Some(val) = trusted_profile {
            entry.insert("profile".into(), val);
        }
        let mut ctx = Context::new();
        ctx.set_trusted("stores", json!({ "p": Value::Object(entry) }));
        w.register_source(&mut ctx);

        let q = EventQueue::default();
        let stop = CancellationToken::new();
        let mut bg = JoinSet::new();
        ctx.spawn_sources(&q, &stop, &mut bg);
        let wo = recv_one(&q).await;
        let reads = spy.reads();
        stop.cancel();
        while bg.join_next().await.is_some() {}
        (wo, reads)
    }

    // Shared stays Shared even when trusted profile claims "personal" (0 probe reads).
    for uri in [loopback, remote] {
        let (wo, reads) = run_case(uri, Some(shared), Some(json!("personal")), false).await;
        assert_eq!((wo.origin_profile.as_str(), wo.provenance, reads), ("shared", WakeProvenance::Request, (0, 0)), "{uri}");
    }

    // Personal and None clamp to Shared on "shared", unknown, empty, or non-string (0 reads).
    for base in [Some(personal), None] {
        for raw in [
            json!("shared"),
            json!("bogus"),
            json!(""),
            json!("PERSONAL"),
            json!(123),
            json!(true),
            json!({}),
            json!([]),
        ] {
            let (wo, reads) = run_case(loopback, base, Some(raw.clone()), false).await;
            assert_eq!(
                (wo.origin_profile.as_str(), wo.provenance, reads),
                ("shared", WakeProvenance::Request, (0, 0)),
                "base={base:?} raw={raw}"
            );
        }
    }

    // None/Personal + "personal" sets/keeps Personal (observable on a non-loopback primary), while
    // still failing closed to Shared if store:meta declares MultiUser.
    for base in [None, Some(personal)] {
        let (wo, reads) = run_case(remote, base, Some(json!("personal")), false).await;
        assert_eq!(
            (wo.origin_profile.as_str(), wo.provenance, reads),
            ("personal", WakeProvenance::Directive, (0, 1)),
            "base={base:?}"
        );
    }
    let (wo_mu, reads_mu) = run_case(remote, None, Some(json!("personal")), true).await;
    assert_eq!(
        (wo_mu.origin_profile.as_str(), wo_mu.provenance, reads_mu),
        ("shared", WakeProvenance::Request, (0, 1))
    );

    // null and absent leave base profile untouched across all three starting states.
    for ignored in [None, Some(Value::Null)] {
        let (wo, reads) = run_case(loopback, None, ignored.clone(), false).await;
        assert_eq!((wo.origin_profile.as_str(), reads), ("personal", (0, 1)), "lb None {ignored:?}");
        let (wo, reads) = run_case(remote, None, ignored.clone(), false).await;
        assert_eq!((wo.origin_profile.as_str(), reads), ("shared", (0, 0)), "rem None {ignored:?}");
        let (wo, reads) = run_case(remote, Some(personal), ignored.clone(), false).await;
        assert_eq!((wo.origin_profile.as_str(), reads), ("personal", (0, 1)), "rem Personal {ignored:?}");
        let (wo, reads) = run_case(loopback, Some(shared), ignored.clone(), false).await;
        assert_eq!((wo.origin_profile.as_str(), reads), ("shared", (0, 0)), "lb Shared {ignored:?}");
    }
}

#[test]
fn m4_1b_client_only_resolution_inheritance_and_trusted_projection() {
    let (personal, shared) = (StoreProfile::Personal, StoreProfile::Shared);
    let (rw, ro) = (StoreAccessMode::Rw, StoreAccessMode::Ro);

    // 1. Direct resolve_client_only truth table.
    assert!(!resolve_client_only(true, rw, personal, None));
    assert!(resolve_client_only(true, rw, personal, Some(true)));
    assert!(!resolve_client_only(true, rw, personal, Some(false)));
    assert!(resolve_client_only(true, rw, shared, None));
    assert!(resolve_client_only(true, rw, shared, Some(true)));
    assert!(!resolve_client_only(true, rw, shared, Some(false)));
    assert!(resolve_client_only(false, rw, personal, None));
    assert!(resolve_client_only(false, rw, personal, Some(true)));
    assert!(!resolve_client_only(false, rw, personal, Some(false)));
    assert!(resolve_client_only(false, rw, shared, None));
    assert!(resolve_client_only(false, rw, shared, Some(true)));
    assert!(!resolve_client_only(false, rw, shared, Some(false)));
    for primary in [true, false] {
        for profile in [personal, shared] {
            for configured in [None, Some(false), Some(true)] {
                assert!(
                    resolve_client_only(primary, ro, profile, configured),
                    "ro must always resolve client_only=true ({primary}, {profile:?}, {configured:?})"
                );
            }
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let write_cfg = |name: &str, body: &str| {
        let p = tmp.path().join(name);
        std::fs::write(&p, body).unwrap();
        p
    };

    // 2. [store].client_only forwards on single-store config and inherits to primary only (never
    //    secondary) when !has_single_path.
    let single_p = write_cfg("single.toml", "[store]\npath = \"memory\"\nclient_only = true\n");
    let single = StoreConfig::load_from_path(Some(&single_p))
        .unwrap()
        .effective_attachments()
        .unwrap();
    assert_eq!((single.len(), single[0].client_only), (1, Some(true)));

    let inh_p = write_cfg(
        "inherit_co.toml",
        "[store]\nclient_only = false\n[stores.p]\npath = \"memory\"\nprimary = true\nprofile = \"shared\"\n[stores.s]\npath = \"memory\"\n",
    );
    let inh = StoreConfig::load_from_path(Some(&inh_p))
        .unwrap()
        .effective_attachments()
        .unwrap();
    let co_of = |a: &str| inh.iter().find(|x| x.alias == a).unwrap().client_only;
    assert_eq!((co_of("p"), co_of("s")), (Some(false), None));

    // Primary explicit client_only = true overrides inherited [store].client_only = false.
    let pri_ov_p = write_cfg(
        "pri_ov.toml",
        "[store]\nclient_only = false\n[stores.p]\npath = \"memory\"\nprimary = true\nclient_only = true\n[stores.s]\npath = \"memory\"\n",
    );
    let pri_ov = StoreConfig::load_from_path(Some(&pri_ov_p))
        .unwrap()
        .effective_attachments()
        .unwrap();
    assert_eq!(
        (
            pri_ov.iter().find(|x| x.alias == "p").unwrap().client_only,
            pri_ov.iter().find(|x| x.alias == "s").unwrap().client_only,
        ),
        (Some(true), None)
    );

    // When has_single_path is true, [store].client_only applies to the default attachment, not
    // an explicit [[stores]] primary.
    let single_plus_p = write_cfg(
        "single_plus.toml",
        "[store]\npath = \"memory\"\nclient_only = false\n[stores.p]\npath = \"memory\"\nprimary = true\n",
    );
    let single_plus = StoreConfig::load_from_path(Some(&single_plus_p))
        .unwrap()
        .effective_attachments()
        .unwrap();
    assert_eq!(
        (
            single_plus.iter().find(|x| x.alias == "default").unwrap().client_only,
            single_plus.iter().find(|x| x.alias == "p").unwrap().client_only,
        ),
        (Some(false), None)
    );

    // 3. mode = "ro" + client_only = false fails effective_attachments() (direct & inherited).
    for (name, body) in [
        (
            "ro_direct.toml",
            "[stores.p]\npath = \"memory\"\nprimary = true\nmode = \"ro\"\nclient_only = false\n",
        ),
        (
            "ro_inherited.toml",
            "[store]\nclient_only = false\n[stores.p]\npath = \"memory\"\nprimary = true\nmode = \"ro\"\n",
        ),
        (
            "ro_secondary.toml",
            "[stores.p]\npath = \"memory\"\nprimary = true\n[stores.s]\npath = \"memory\"\nmode = \"ro\"\nclient_only = false\n",
        ),
    ] {
        let p = write_cfg(name, body);
        let err = StoreConfig::load_from_path(Some(&p))
            .and_then(|c| c.effective_attachments())
            .unwrap_err();
        assert!(err.contains("client_only = false"), "{name}: {err}");
    }

    // Malformed client_only fails config load with embedded URI passwords redacted.
    let bad_co = write_cfg(
        "bad_co.toml",
        "[store]\npath = \"memory\"\nclient_only = \"postgres://u:SECRET_CO_PW@h/db\"\n",
    );
    let bad_co_err = StoreConfig::load_from_path(Some(&bad_co)).unwrap_err();
    assert!(!bad_co_err.contains("SECRET_CO_PW"), "{bad_co_err}");
    let bad_att_co = write_cfg(
        "bad_att_co.toml",
        "[stores.p]\npath = \"memory\"\nclient_only = \"postgres://u:SECRET_ATT_PW@h/db\"\n",
    );
    let bad_att_err = StoreConfig::load_from_path(Some(&bad_att_co)).unwrap_err();
    assert!(!bad_att_err.contains("SECRET_ATT_PW"), "{bad_att_err}");

    // 4. StoreAdapter::register emits trusted["stores"][alias]["client_only"] for loopback-PG
    //    SingleUser primary (false), shared primary (true), opted-in shared runner (false),
    //    non-primary (true), and ro + with_client_only(false) clamped to true.
    let (_, pri_pg) = spy_store(Some("postgres://u:<redacted>@127.0.0.1:5432/main"), true);
    let (_, sec_st) = spy_store(Some("https://team.example.com:7710"), true);
    let mut ctx = Context::new();
    StoreAdapter::from_attached(vec![
        attached("default", pri_pg, Some("lead"), true),
        attached("team-a", sec_st, Some("alice--lead"), false),
    ])
    .unwrap()
    .with_remotes(BTreeMap::from([("default".into(), true), ("team-a".into(), true)]))
    .register(&mut ctx);
    assert_eq!(ctx.trusted()["stores"]["default"]["profile"], json!("personal"));
    assert_eq!(ctx.trusted()["stores"]["default"]["client_only"], json!(false));
    assert_eq!(ctx.trusted()["stores"]["team-a"]["profile"], json!("shared"));
    assert_eq!(ctx.trusted()["stores"]["team-a"]["client_only"], json!(true));

    // Default-omitted shared primary stamps client_only = true (remote and explicit profile).
    let (_, sh_pri_rem) = spy_store(Some("https://team.example.com:7710"), true);
    let mut sh_pri_rem_ctx = Context::new();
    StoreAdapter::from_attached(vec![attached("default", sh_pri_rem, Some("lead"), true)])
        .unwrap()
        .with_remotes(BTreeMap::from([("default".into(), true)]))
        .register(&mut sh_pri_rem_ctx);
    assert_eq!(sh_pri_rem_ctx.trusted()["stores"]["default"]["profile"], json!("shared"));
    assert_eq!(sh_pri_rem_ctx.trusted()["stores"]["default"]["client_only"], json!(true));

    let (_, sh_pri_local) = spy_store(None, false);
    let mut sh_pri_local_ctx = Context::new();
    StoreAdapter::from(sh_pri_local)
        .with_profiles(BTreeMap::from([("default".into(), StoreProfile::Shared)]))
        .register(&mut sh_pri_local_ctx);
    assert_eq!(sh_pri_local_ctx.trusted()["stores"]["default"]["profile"], json!("shared"));
    assert_eq!(sh_pri_local_ctx.trusted()["stores"]["default"]["client_only"], json!(true));

    // with_client_only(false) + mode = "ro" still stamps client_only = true.
    let (_, ro_st) = spy_store(None, false);
    let mut ro_ctx = Context::new();
    StoreAdapter::from(ro_st)
        .with_modes(BTreeMap::from([("default".into(), StoreAccessMode::Ro)]))
        .with_client_only(BTreeMap::from([("default".into(), false)]))
        .register(&mut ro_ctx);
    assert_eq!(ro_ctx.trusted()["stores"]["default"]["mode"], json!("ro"));
    assert_eq!(ro_ctx.trusted()["stores"]["default"]["client_only"], json!(true));

    // from_config_with_opener propagates explicit client_only = false on a shared primary while
    // keeping secondary at true.
    let (_, sh_st) = spy_store(Some("https://team.example.com:7710"), true);
    let sh_cfg = StoreConfig::load_from_path(Some(&inh_p)).unwrap();
    let (sh_adapter, _) =
        StoreAdapter::from_config_with_opener(&sh_cfg, &FixedOpener(sh_st)).unwrap().unwrap();
    let mut sh_ctx = Context::new();
    sh_adapter.register(&mut sh_ctx);
    assert_eq!(sh_ctx.trusted()["stores"]["p"]["profile"], json!("shared"));
    assert_eq!(sh_ctx.trusted()["stores"]["p"]["client_only"], json!(false));
    assert_eq!(sh_ctx.trusted()["stores"]["s"]["profile"], json!("shared"));
    assert_eq!(sh_ctx.trusted()["stores"]["s"]["client_only"], json!(true));
}

#[tokio::test(flavor = "current_thread")]
async fn m2_2a25_watcher_shared_store_actor_node_revocation() {
    let raw_node = |id: &str, tags: &[&str], deleted: bool| impromptu_store::Node {
        id: id.to_string(),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: "store".to_string(),
        body: json!({}),
        version: 1,
        updated_at: 1,
        deleted,
    };
    let put_note = |spy: &SpyBackend, id: &str, actor: &str| {
        spy.inner
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["note".into()],
                    owner: actor.into(),
                    body: json!({}),
                }],
            )
            .unwrap();
    };
    let spawn_watcher = |st: &Store, since_seq: u64| {
        let cfg = StoreWatcherConfig {
            caller: Caller::new("watcher"),
            since_seq: Some(since_seq),
            filter: StoreWatchFilter {
                kinds: vec!["node.put".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let w = StoreWatcher::new(st.clone(), cfg)
            .with_alias("team-a")
            .with_primary(false)
            .with_remote(true);
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        let task = tokio::spawn(w.run(q.clone(), stop.clone()));
        (q, stop, task)
    };

    // 1. Absent and empty store_members: 0 StoreRead::Node reads (and 0 store:meta reads).
    let (spy, st) = spy_store(Some("https://team.example.com:7710"), true);
    for id in ["human:alice", "agent:alice--bot", "agent:team-bot"] {
        spy.set_node_override(id, NodeOverride::Err("must not read".into()));
    }
    for create_empty in [false, true] {
        if create_empty {
            st.ensure_table_spec(&TableSpec {
                name: "store_members".into(),
                primary_key: "principal".into(),
                columns: ["principal", "role", "status"]
                    .map(|c| ColSpec::new(c, ColType::Text))
                    .to_vec(),
                indexes: Vec::new(),
                versioned: true,
            })
            .unwrap();
        }
        let start = st.head_seq().unwrap();
        for (i, actor) in ["human:alice", "agent:alice--bot", "agent:team-bot"].iter().enumerate() {
            put_note(&spy, &format!("empty-{create_empty}-{i}"), actor);
        }
        spy.reset_counts();
        let (q, stop, task) = spawn_watcher(&st, start);
        for actor in ["human:alice", "agent:alice--bot", "agent:team-bot"] {
            let wo = recv_one(&q).await;
            assert_eq!(wo.initiating_principal, actor);
            assert_eq!(wo.provenance, WakeProvenance::Request);
        }
        assert!(spy.node_reads().is_empty(), "empty={create_empty}: {:?}", spy.node_reads());
        assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0);
        stop.cancel();
        let _ = task.await;
    }

    // 2. Populated store_members: already-untrusted callers and unprefixed agent:team-bot perform
    //    0 StoreRead::Node reads (unprefixed agent keeps skipping lookup).
    spy.clear_node_overrides();
    for (p, r, s) in [
        ("human:alice", "owner", "active"),
        ("human:carol", "admin", "active"),
        ("human:bob", "member", "active"),
        ("human:guest", "guest", "active"),
        ("human:susp", "member", "suspended"),
        ("human:rev", "admin", "revoked"),
        ("human:OWNER", "owner", "active"),
    ] {
        seed_store_member(&st, p, r, s);
    }
    spy.set_node_override(
        "agent:team-bot",
        NodeOverride::Node(raw_node("agent:team-bot", &["disabled"], false)),
    );
    let skip_cases = [
        ("human:guest", WakeProvenance::UntrustedData),
        ("human:susp", WakeProvenance::UntrustedData),
        ("human:rev", WakeProvenance::UntrustedData),
        ("human:unlisted", WakeProvenance::UntrustedData),
        ("human:owner", WakeProvenance::UntrustedData),
        ("human:OWNER", WakeProvenance::UntrustedData),
        ("agent:guest--bot", WakeProvenance::UntrustedData),
        ("agent:team-bot", WakeProvenance::Request),
    ];
    let start = st.head_seq().unwrap();
    for (i, (actor, _)) in skip_cases.iter().enumerate() {
        put_note(&spy, &format!("skip-{i}"), actor);
    }
    spy.reset_counts();
    let (q, stop, task) = spawn_watcher(&st, start);
    for (actor, want) in skip_cases {
        let wo = recv_one(&q).await;
        assert_eq!(wo.initiating_principal, actor);
        assert_eq!(wo.provenance, want, "actor={actor}");
    }
    assert!(spy.node_reads().is_empty(), "0 Node reads expected: {:?}", spy.node_reads());
    assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0);

    // 3. Revoked active owner/admin/member (all 4 tags + raw unnormalized) clamp to UntrustedData;
    //    deleted node does not revoke.
    let rev_tags = [
        "disabled",
        "status:suspended",
        "role:revoked",
        "rbac:denied",
        " DISABLED ",
        "Role:Revoked",
        " Status:Suspended ",
        " RBAC:DENIED ",
    ];
    let mut seq_id = 0usize;
    let mut next_id = || {
        seq_id += 1;
        format!("rev-{seq_id}")
    };
    for who in ["human:alice", "human:carol", "human:bob"] {
        for tag in rev_tags {
            spy.clear_node_overrides();
            spy.set_node_override(who, NodeOverride::Node(raw_node(who, &[tag], false)));
            put_note(&spy, &next_id(), who);
            let wo = recv_one(&q).await;
            assert_eq!(wo.initiating_principal, who);
            assert_eq!(wo.provenance, WakeProvenance::UntrustedData, "{who} tag={tag:?}");
        }
        spy.clear_node_overrides();
        spy.set_node_override(
            who,
            NodeOverride::Node(raw_node(who, &[" DISABLED ", "Role:Revoked"], true)),
        );
        put_note(&spy, &next_id(), who);
        let wo = recv_one(&q).await;
        assert_eq!(wo.provenance, WakeProvenance::Request, "deleted node for {who}");
    }

    // 4. Owned agent clamps when either controller or agent node is revoked; deleted stays Request.
    for (rev_id, tag, want_reads) in [
        ("human:alice", " DISABLED ", vec!["human:alice"]),
        ("agent:alice--bot", "Role:Revoked", vec!["human:alice", "agent:alice--bot"]),
    ] {
        spy.clear_node_overrides();
        spy.set_node_override(rev_id, NodeOverride::Node(raw_node(rev_id, &[tag], false)));
        spy.reset_counts();
        put_note(&spy, &next_id(), "agent:alice--bot");
        let wo = recv_one(&q).await;
        assert_eq!(wo.provenance, WakeProvenance::UntrustedData, "rev={rev_id}");
        assert_eq!(spy.node_reads(), want_reads, "rev={rev_id}");
    }
    spy.clear_node_overrides();
    spy.set_node_override(
        "agent:alice--bot",
        NodeOverride::Node(raw_node("agent:alice--bot", &["disabled"], true)),
    );
    put_note(&spy, &next_id(), "agent:alice--bot");
    assert_eq!(recv_one(&q).await.provenance, WakeProvenance::Request);

    // 5. Node read Err and unexpected StoreReadResult fail closed to UntrustedData.
    for (actor, fault_id) in [
        ("human:alice", "human:alice"),
        ("agent:alice--bot", "human:alice"),
        ("agent:alice--bot", "agent:alice--bot"),
    ] {
        for ov in [NodeOverride::Err("boom".into()), NodeOverride::Unexpected] {
            spy.clear_node_overrides();
            spy.set_node_override(fault_id, ov);
            put_note(&spy, &next_id(), actor);
            let wo = recv_one(&q).await;
            assert_eq!(
                wo.provenance,
                WakeProvenance::UntrustedData,
                "actor={actor} fault={fault_id}"
            );
        }
    }
    assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0);
    stop.cancel();
    let _ = task.await;
}

#[test]
fn store_target_redaction_and_multi_backend_config_resolution() {
    use impromptu_store::{
        read_store_secret_file, redact_store_url_secrets, MemoryStoreOpener, RedactedStoreUrl,
        STORE_ENV_URL, STORE_ENV_URL_FILE,
    };

    let pw = "supersecret_store_7487";
    let tok = "tok_secret_7487";
    let raw = format!(
        "postgres://user:{pw}@db.example.com:5432/imp?sslmode=verify-full&password={pw}&token={tok}&api_key={tok}#access_token={tok}&note=ok"
    );
    let wrapped = RedactedStoreUrl::new(&raw);
    assert_eq!(wrapped.expose(), raw);
    for rendered in [wrapped.redacted(), format!("{wrapped}"), format!("{wrapped:?}")] {
        assert!(!rendered.contains(pw), "leaked pw: {rendered}");
        assert!(!rendered.contains(tok), "leaked tok: {rendered}");
        assert!(rendered.contains("sslmode=verify-full"), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
    }
    assert_eq!(
        redact_store_url_secrets(&wrapped.redacted()),
        wrapped.redacted(),
        "redaction must be idempotent"
    );
    assert_eq!(redact_store_url_secrets("/tmp/local/store.db"), "/tmp/local/store.db");

    let parsed_pg = StoreTarget::parse(&raw).unwrap();
    assert!(parsed_pg.is_postgres() && !parsed_pg.is_http());
    assert_eq!(parsed_pg.scheme(), Some("postgres"));
    assert_eq!(parsed_pg.backend_kind().unwrap(), StoreBackendKind::Plugin("postgres".into()));
    assert!(!format!("{parsed_pg:?}").contains(pw) && !format!("{parsed_pg}").contains(tok));
    let mem_err = MemoryStoreOpener.open(&parsed_pg).expect_err("memory rejects uri");
    assert!(!mem_err.contains(pw) && !mem_err.contains(tok), "{mem_err}");

    for (input, want_kind, want_http, want_pg) in [
        ("sqlite:///tmp/a.db", StoreBackendKind::Sqlite, false, false),
        ("/tmp/a.db", StoreBackendKind::Sqlite, false, false),
        ("memory://", StoreBackendKind::Memory, false, false),
        (":memory:", StoreBackendKind::Memory, false, false),
        ("http://127.0.0.1:7710", StoreBackendKind::Plugin("http".into()), true, false),
        ("https://store.example.com", StoreBackendKind::Plugin("http".into()), true, false),
        ("postgresql://u@db.example.com/imp", StoreBackendKind::Plugin("postgres".into()), false, true),
        ("custom://bucket/ns", StoreBackendKind::Plugin("custom".into()), false, false),
    ] {
        let t = StoreTarget::parse(input).unwrap_or_else(|e| panic!("parse {input}: {e}"));
        assert_eq!(t.backend_kind().unwrap(), want_kind, "{input}");
        assert_eq!(t.is_http(), want_http, "{input}");
        assert_eq!(t.is_postgres(), want_pg, "{input}");
    }

    let tmp = tempfile::tempdir().unwrap();
    let url_file = tmp.path().join("store.url");
    let pg_url = format!("postgres://user:{pw}@db.example.com:5432/imp?sslmode=verify-full");
    std::fs::write(&url_file, format!("{pg_url}\n")).unwrap();

    let empty_file = tmp.path().join("empty.url");
    std::fs::write(&empty_file, "   \n").unwrap();
    let ctrl_file = tmp.path().join("ctrl.url");
    std::fs::write(&ctrl_file, format!("{pg_url}\nextra")).unwrap();
    let big_file = tmp.path().join("big.url");
    std::fs::write(&big_file, "a".repeat(70 * 1024)).unwrap();
    assert!(read_store_secret_file("u", &tmp.path().join("missing")).is_err());
    assert!(read_store_secret_file("u", tmp.path()).is_err());
    assert!(read_store_secret_file("u", &empty_file).is_err());
    assert!(read_store_secret_file("u", &big_file).is_err());
    let ctrl_err = read_store_secret_file("u", &ctrl_file).unwrap_err();
    assert!(!ctrl_err.contains(pw), "{ctrl_err}");

    let sqlite_cfg = tmp.path().join("sqlite.toml");
    let sqlite_db = tmp.path().join("nested.db");
    std::fs::write(
        &sqlite_cfg,
        format!("[store.sqlite]\npath = {:?}\n", sqlite_db.to_string_lossy()),
    )
    .unwrap();
    let sec = CoreStoreSection::load_from_path(Some(&sqlite_cfg)).unwrap();
    let no_env = |_: &str| None::<String>;
    let r_sq = sec.resolve_primary_target_with_env_lookup(None, None, None, no_env).unwrap();
    assert_eq!(r_sq.kind, StoreBackendKind::Sqlite);
    assert_eq!(r_sq.target.as_deref(), Some(sqlite_db.to_string_lossy().as_ref()));

    // IMP_STORE_URL overrides [store]; CLI override beats IMP_STORE_URL.
    let r_env = sec
        .resolve_primary_target_with_env_lookup(None, None, None, |k| {
            (k == STORE_ENV_URL).then(|| pg_url.clone())
        })
        .unwrap();
    assert_eq!(r_env.kind, StoreBackendKind::Plugin("postgres".into()));
    assert_eq!(r_env.target.as_deref(), Some(pg_url.as_str()));

    let r_cli = sec
        .resolve_primary_target_with_env_lookup(Some("https://store.example.com"), None, None, |k| {
            (k == STORE_ENV_URL).then(|| pg_url.clone())
        })
        .unwrap();
    assert_eq!(r_cli.kind, StoreBackendKind::Plugin("http".into()));
    assert_eq!(r_cli.target.as_deref(), Some("https://store.example.com"));

    // IMP_STORE_URL_FILE loads cleanly; combining with IMP_STORE_URL fails closed.
    let r_uf = sec
        .resolve_primary_target_with_env_lookup(None, None, None, |k| {
            (k == STORE_ENV_URL_FILE).then(|| url_file.to_string_lossy().into_owned())
        })
        .unwrap();
    assert_eq!(r_uf.target.as_deref(), Some(pg_url.as_str()));
    assert!(sec
        .resolve_primary_target_with_env_lookup(None, None, None, |k| match k {
            STORE_ENV_URL => Some(pg_url.clone()),
            STORE_ENV_URL_FILE => Some(url_file.to_string_lossy().into_owned()),
            _ => None,
        })
        .is_err());

    // [store].url_file, [store.http].url, [store.postgres].url_file, and IMP_POSTGRES_URL_FILE.
    let store_uf_cfg = tmp.path().join("store_uf.toml");
    std::fs::write(
        &store_uf_cfg,
        format!("[store]\nurl_file = {:?}\n", url_file.to_string_lossy()),
    )
    .unwrap();
    let r_suf = CoreStoreSection::load_from_path(Some(&store_uf_cfg))
        .unwrap()
        .resolve_primary_target_with_env_lookup(None, None, None, no_env)
        .unwrap();
    assert_eq!(r_suf.kind, StoreBackendKind::Plugin("postgres".into()));
    assert_eq!(r_suf.target.as_deref(), Some(pg_url.as_str()));

    let http_cfg = tmp.path().join("http.toml");
    std::fs::write(&http_cfg, "[store.http]\nurl = \"https://remote.example.com\"\n").unwrap();
    let r_http = CoreStoreSection::load_from_path(Some(&http_cfg))
        .unwrap()
        .resolve_primary_target_with_env_lookup(None, None, None, no_env)
        .unwrap();
    assert_eq!(r_http.kind, StoreBackendKind::Plugin("http".into()));
    assert_eq!(r_http.target.as_deref(), Some("https://remote.example.com"));

    let pg_uf_cfg = tmp.path().join("pg_uf.toml");
    std::fs::write(
        &pg_uf_cfg,
        format!(
            "[store]\nbackend = \"postgres\"\n[store.postgres]\nurl_file = {:?}\n",
            url_file.to_string_lossy()
        ),
    )
    .unwrap();
    let r_pg_uf = CoreStoreSection::load_from_path(Some(&pg_uf_cfg))
        .unwrap()
        .resolve_primary_target_with_env_lookup(None, None, None, no_env)
        .unwrap();
    assert_eq!(r_pg_uf.target.as_deref(), Some(pg_url.as_str()));

    let pg_env_cfg = tmp.path().join("pg_env.toml");
    std::fs::write(&pg_env_cfg, "[store]\nbackend = \"postgres\"\n").unwrap();
    let r_pg_env = CoreStoreSection::load_from_path(Some(&pg_env_cfg))
        .unwrap()
        .resolve_primary_target_with_env_lookup(None, None, None, |k| {
            (k == "IMP_POSTGRES_URL_FILE").then(|| url_file.to_string_lossy().into_owned())
        })
        .unwrap();
    assert_eq!(r_pg_env.target.as_deref(), Some(pg_url.as_str()));

    // Debug and sqlite-vs-remote conflict errors never leak embedded credentials.
    let conflict_cfg = tmp.path().join("conflict.toml");
    std::fs::write(
        &conflict_cfg,
        format!("[store]\nbackend = \"sqlite\"\nurl = {pg_url:?}\n"),
    )
    .unwrap();
    let c_sec = CoreStoreSection::load_from_path(Some(&conflict_cfg)).unwrap();
    let c_sc = StoreConfig::load_from_path(Some(&conflict_cfg)).unwrap();
    assert!(!format!("{c_sec:?}").contains(pw));
    assert!(!format!("{c_sc:?}").contains(pw));
    let c_err = c_sec
        .resolve_primary_target_with_env_lookup(None, None, None, no_env)
        .unwrap_err();
    assert!(!c_err.contains(pw) && c_err.contains("<redacted>"), "{c_err}");
}
