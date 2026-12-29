use super::*;

#[test]
fn bounded_fallback_cache_evicts_keys_in_lockstep_and_dedups() {
    let mut cache = BoundedFallbackCache::new(3);
    let mk = |k: &str, cur: &str| CachedEvent {
        idempotency_key: Some(k.into()),
        source_id: "s1".into(),
        cursor: Some(cur.into()),
        event: Event::new("external", json!({"k": k, "cursor": cur})),
        cached_ms: 100,
    };
    assert_eq!(cache.push(mk("k1", "1")), CachePushOutcome::Cached);
    assert_eq!(cache.push(mk("k2", "2")), CachePushOutcome::Cached);
    assert_eq!(cache.push(mk("k3", "3")), CachePushOutcome::Cached);
    assert_eq!(cache.push(mk("k2", "2")), CachePushOutcome::Deduplicated);
    assert_eq!(cache.stats().len, 3);
    assert_eq!(cache.stats().seen_keys_len, 3);

    // Evicts k1 in lockstep from both VecDeque and seen_keys.
    assert_eq!(cache.push(mk("k4", "4")), CachePushOutcome::Cached);
    assert_eq!(cache.stats().evicted_total, 1);
    assert_eq!(cache.stats().len, 3);
    assert_eq!(cache.stats().seen_keys_len, 3);
    // k1 was evicted, so pushing k1 again is accepted and evicts k2.
    assert_eq!(cache.push(mk("k1", "5")), CachePushOutcome::Cached);
    assert_eq!(cache.stats().len, 3);
    assert_eq!(cache.stats().seen_keys_len, 3);

    // Drain skipping <= acked_cursor "3" leaves only k4 (4) and k1 (5), and clears seen_keys.
    let replayed = cache.drain_for_source("s1", Some("3"));
    let cursors: Vec<_> = replayed.iter().filter_map(|e| e.cursor.as_deref()).collect();
    assert_eq!(cursors, vec!["4", "5"]);
    assert_eq!(cache.stats().len, 0);
    assert_eq!(cache.stats().seen_keys_len, 0);
}

#[tokio::test]
async fn source_watchdog_stall_recovery_and_periodic_reconcile_loop() {
    let wd = SourceWatchdog::new(SourceWatchdogConfig {
        stall_threshold_ms: 100,
        reconcile_interval_ms: 50,
        fallback_cache_cap: 8,
    });
    assert!(wd.register_or_heartbeat("poller-a", Some("10"), true, 1_000).is_none());
    for cur in ["10", "11", "12"] {
        wd.buffer_fallback(
            "poller-a",
            Some(cur.into()),
            Some(format!("poller-a:{cur}")),
            Event::new("external", json!({"cursor": cur})),
            1_010,
        );
    }

    let tick = wd.check_stalls(1_150);
    assert_eq!(tick.newly_stalled.len(), 1);
    assert!(matches!(tick.newly_stalled[0], WatchdogTransition::Stalled { age_ms: 150, .. }));
    assert_eq!(tick.needs_reconcile, vec!["poller-a".to_string()]);

    // Reconcile without reopen leaves stalled=true; immediate next check_stalls before
    // reconcile_interval_ms must NOT spin needs_reconcile.
    let stale_rec = wd.reconcile_source("poller-a", None, false, 1_150);
    assert!(stale_rec.state.stalled);
    let immediate_tick = wd.check_stalls(1_160);
    assert!(immediate_tick.newly_stalled.is_empty());
    assert!(
        immediate_tick.needs_reconcile.is_empty(),
        "stalled source must not spin needs_reconcile before reconcile_interval_ms: {immediate_tick:?}"
    );

    let rec = wd.reconcile_source("poller-a", None, true, 1_160);
    assert!(!rec.state.stalled);
    assert_eq!(rec.state.reconcile_count, 2);
    assert_eq!(rec.state.reopen_count, 1);
    let replayed: Vec<_> = rec.replayed.iter().filter_map(|e| e.cursor.as_deref()).collect();
    assert!(replayed.is_empty(), "buffered events already drained by stale_rec");
    assert_eq!(stale_rec.replayed.iter().filter_map(|e| e.cursor.as_deref()).collect::<Vec<_>>(), vec!["11", "12"]);

    // Verify background loop emits stall transition and invokes reconcile callback.
    let loop_wd = SourceWatchdog::new(SourceWatchdogConfig {
        stall_threshold_ms: 40,
        reconcile_interval_ms: 30,
        fallback_cache_cap: 8,
    });
    loop_wd.register_or_heartbeat("poller-b", Some("1"), false, 1);
    let emitted = Arc::new(Mutex::new(Vec::<Event>::new()));
    let reconciled = Arc::new(Mutex::new(Vec::<String>::new()));
    let (em_c, rec_c) = (emitted.clone(), reconciled.clone());
    let stop = tokio_util::sync::CancellationToken::new();
    let handle = spawn_source_watchdog_loop(
        loop_wd,
        Duration::from_millis(25),
        move |ev| em_c.lock().unwrap().push(ev),
        move |src| {
            let rec_c = rec_c.clone();
            async move {
                rec_c.lock().unwrap().push(src);
            }
        },
        stop.clone(),
    );
    for _ in 0..40 {
        if !emitted.lock().unwrap().is_empty() && !reconciled.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    stop.cancel();
    handle.await.unwrap();
    let evs = emitted.lock().unwrap();
    assert!(!evs.is_empty(), "expected stall event from watchdog loop");
    assert_eq!(evs[0].kind, "external");
    assert_eq!(evs[0].payload["event"], "source.stalled");
    assert_eq!(evs[0].payload["turn"], false);
    assert!(reconciled.lock().unwrap().iter().any(|s| s == "poller-b"));
}

struct WatchdogTestHarness {
    addr: SocketAddr,
    peer: RpcPeer,
    ev_rx: tokio::sync::mpsc::UnboundedReceiver<EmitMsg>,
    srv: tokio::task::JoinHandle<net::NetRes<()>>,
}

impl WatchdogTestHarness {
    async fn spawn(cfg: NetEventsConfig) -> Self {
        let (agent_write, plugin_read) = tokio::io::duplex(8192);
        let (plugin_write, agent_read) = tokio::io::duplex(8192);
        let (bound_tx, bound_rx) = tokio::sync::oneshot::channel();
        let srv = tokio::spawn(async move {
            net::run_plugin_io_with_bound(plugin_read, plugin_write, cfg, Some(bound_tx)).await
        });

        let (ev_tx, ev_rx) = tokio::sync::mpsc::unbounded_channel::<EmitMsg>();
        let mut host_reg = RpcRegistry::new();
        host_reg
            .register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
                let ev_tx = ev_tx.clone();
                async move {
                    let _ = ev_tx.send(msg);
                    Ok(())
                }
            })
            .unwrap();
        let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, host_reg);
        let addr = bound_rx.await.unwrap().expect("bound http addr");
        Self {
            addr,
            peer,
            ev_rx,
            srv,
        }
    }

    async fn hello(&self) {
        let _reply: HelloReply = self
            .peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    agent_id: "wd-agent".into(),
                    runtime_id: 1,
                    granted: vec!["events.emit".into()],
                    ..Default::default()
                },
                Some(Duration::from_secs(2)),
                None,
            )
            .await
            .unwrap();
    }

    async fn recv_matching(
        &mut self,
        timeout: Duration,
        label: &str,
        mut pred: impl FnMut(&EmitMsg) -> bool,
    ) -> EmitMsg {
        tokio::time::timeout(timeout, async {
            loop {
                match self.ev_rx.recv().await {
                    Some(ev) if pred(&ev) => return ev,
                    Some(_) => {}
                    None => panic!("event channel closed while waiting for {label}"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {label}"))
    }

    async fn shutdown(self) {
        self.peer
            .notify(
                METHOD_PLUGIN_SHUTDOWN,
                serde_json::to_value(ShutdownParams {
                    reason: "done".into(),
                })
                .unwrap(),
            )
            .await
            .unwrap();
        drop(self.peer);
        self.srv.await.unwrap().unwrap();
    }
}

#[tokio::test] // allow_core_test
async fn net_ndjson_watchdog_pre_hello_reconcile_replay() {
    // Use generous watchdog thresholds so the background loop never drains the pre-hello
    // fallback buffer or stalls `webhook-pre` before the explicit `net/reconcile` RPC.
    let cfg = NetEventsConfig {
        http_listen: Some("127.0.0.1:0".into()),
        bearer_token: Some("tok".into()),
        stall_threshold_ms: Some(60_000),
        reconcile_interval_ms: Some(60_000),
        fallback_cache_cap: Some(16),
        ..Default::default()
    };
    let mut h = WatchdogTestHarness::spawn(cfg).await;

    // Pre-hello ingress with both `source_id` and `source` + cursor "4": must buffer cleanly
    // without prematurely advancing acked cursor, then replay on explicit net/reconcile after hello.
    assert_eq!(
        http_status(
            h.addr,
            "/events",
            Some("Bearer tok"),
            br#"{"kind":"external","payload":{"source_id":"webhook-pre","source":"ignored-alias","cursor":"4","text":"before-hello"}}"#,
        )
        .await,
        200
    );

    h.hello().await;

    let pre_rec: Value = h
        .peer
        .call_typed(
            "net/reconcile",
            &json!({"source_id": "webhook-pre", "reopen": true}),
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(pre_rec["replayed"], 1, "pre-hello event must replay: {pre_rec}");
    assert_eq!(pre_rec["rebuffered"], 0, "unexpected rebuffer: {pre_rec}");
    assert_eq!(pre_rec["state"]["reconcile_count"], 1, "unexpected reconcile_count: {pre_rec}");
    assert_eq!(pre_rec["state"]["stall_count"], 0, "unexpected stall_count: {pre_rec}");
    assert_eq!(pre_rec["state"]["reopen_count"], 1, "unexpected reopen_count: {pre_rec}");
    assert_eq!(pre_rec["state"]["cursor"], "4");

    let replayed_ev = h
        .recv_matching(Duration::from_secs(2), "replayed pre-hello event", |ev| {
            assert_ne!(
                ev.payload["event"], "source.stalled",
                "unexpected source.stalled for webhook-pre: {ev:?}"
            );
            ev.payload["text"] == "before-hello"
        })
        .await;
    assert_eq!(replayed_ev.payload["source_id"], "webhook-pre");
    assert_eq!(replayed_ev.payload["cursor"], "4");

    let snap: WatchdogSnapshot = h
        .peer
        .call_typed("net/watchdog", &json!({}), Some(Duration::from_secs(2)), None)
        .await
        .unwrap();
    assert!(
        !snap.sources.iter().any(|s| s.source_id == "ignored-alias"),
        "alias source must not be registered when source_id is present: {snap:?}"
    );
    assert!(
        snap.sources
            .iter()
            .any(|s| s.source_id == "webhook-pre" && s.cursor.as_deref() == Some("4") && s.stall_count == 0),
        "expected webhook-pre at cursor 4 without stalls: {snap:?}"
    );

    h.shutdown().await;
}

#[tokio::test] // allow_core_test
async fn net_ndjson_watchdog_heartbeat_and_reconcile_rpcs() {
    // Seed `webhook-1` with `now_ms: 1` so it stalls on the first poll tick (~100ms), while
    // keeping `stall_threshold_ms` / `reconcile_interval_ms` large enough that post-recovery
    // heartbeat, HTTP ingress, and explicit `net/reconcile` never race a background stall tick.
    let cfg = NetEventsConfig {
        http_listen: Some("127.0.0.1:0".into()),
        bearer_token: Some("tok".into()),
        stall_threshold_ms: Some(200),
        reconcile_interval_ms: Some(60_000),
        fallback_cache_cap: Some(16),
        ..Default::default()
    };
    let mut h = WatchdogTestHarness::spawn(cfg).await;
    h.hello().await;

    // Seed stale heartbeat via RPC so watchdog detects stall and emits source.stalled.
    let hb: Value = h
        .peer
        .call_typed(
            "net/heartbeat",
            &json!({"source_id": "webhook-1", "cursor": "5", "had_event": true, "now_ms": 1}),
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(hb["ok"], true);

    let stalled_ev = h
        .recv_matching(Duration::from_secs(5), "source.stalled notification", |ev| {
            ev.payload["event"] == "source.stalled" && ev.payload["source_id"] == "webhook-1"
        })
        .await;
    assert_eq!(stalled_ev.kind, "external");
    assert_eq!(stalled_ev.payload["source_id"], "webhook-1");
    assert_eq!(stalled_ev.payload["turn"], false);

    // Recover via net/heartbeat and verify source.recovered notification.
    let rec_hb: Value = h
        .peer
        .call_typed(
            "net/heartbeat",
            &json!({"source_id": "webhook-1", "cursor": "6", "had_event": true}),
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(rec_hb["recovered"], true);
    let recovered_ev = h
        .recv_matching(Duration::from_secs(5), "source.recovered notification", |ev| {
            ev.payload["event"] == "source.recovered" && ev.payload["source_id"] == "webhook-1"
        })
        .await;
    assert_eq!(recovered_ev.payload["source_id"], "webhook-1");

    // HTTP ingress updates source cursor & reconciles cleanly.
    assert_eq!(
        http_status(
            h.addr,
            "/events",
            Some("Bearer tok"),
            br#"{"kind":"external","payload":{"source":"webhook-1","cursor":"7","text":"hi"}}"#,
        )
        .await,
        200
    );
    let rec: Value = h
        .peer
        .call_typed(
            "net/reconcile",
            &json!({"source_id": "webhook-1", "reopen": true}),
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(rec["state"]["cursor"], "7");
    assert_eq!(rec["state"]["reopen_count"], 1);

    let snap: WatchdogSnapshot = h
        .peer
        .call_typed("net/watchdog", &json!({}), Some(Duration::from_secs(2)), None)
        .await
        .unwrap();
    assert_eq!(snap.cache.capacity, 16);
    assert!(snap
        .sources
        .iter()
        .any(|s| s.source_id == "webhook-1" && s.cursor.as_deref() == Some("7")));

    h.shutdown().await;
}

#[tokio::test]
async fn net_vs_safe_net_capability_policy_decoupling_in_proc_and_oop() {
    use impromptu_core::plugin::{
        ConfigReloadParams,
        ConfigReloadResult,
        GroupConfigEntry,
        METHOD_CONFIG_RELOAD,
        METHOD_EVENT_HANDLE,
    };
    use impromptu_core::rpc::RpcRegistry;
    use net::{Net, SafeNet, EVENT_NET_REQUEST_BEFORE, NET_NAME, SAFE_NET_NAME};
    use std::collections::BTreeMap;

    // Spin up a local loopback HTTP /events receiver.
    let rx: Arc<std::sync::Mutex<Vec<Event>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let rx_c = rx.clone();
    let stop = tokio_util::sync::CancellationToken::new();
    let srv_cfg = NetEventsConfig {
        http_listen: Some("127.0.0.1:0".into()),
        ..Default::default()
    };
    let handle = net::start_listeners(
        &srv_cfg,
        ServerState {
            sink: Some(Arc::new(move |ev| {
                rx_c.lock().unwrap().push(ev);
            })),
            ..Default::default()
        },
        stop.clone(),
    )
    .await
    .unwrap();
    let local_url = format!("http://{}/events", handle.http_addr().unwrap());

    // 1. In-proc: Net + SafeNet (default-on) refuses loopback, RFC1918, metadata, deny_hosts,
    //    and non-allowlisted hosts on `net.request.before` before any HTTP packet reaches listener.
    let mut guarded = Context::new();
    Net::new(NetEventsConfig::default()).register(&mut guarded).unwrap();
    SafeNet::default().register(&mut guarded).unwrap();
    let blocked = guarded
        .emit(
            Event::new("external", json!({"n": 1})),
            Some(&[local_url.as_str()]),
        )
        .await;
    let err = blocked.expect_err("SafeNet must block loopback emit");
    assert!(err.contains("SafeNet"), "unexpected error: {err}");
    assert_eq!(rx.lock().unwrap().len(), 0, "SafeNet must veto before send");

    let s = SafeNet::default();
    assert!(s.check_target("http://169.254.169.254/latest/meta-data/").is_err());
    assert!(s.check_target("http://metadata.google.internal/computeMetadata/v1/").is_err());
    assert!(s.check_target("http://10.1.2.3:8080/hook").is_err());
    assert!(s.check_target("http://172.16.5.9/hook").is_err());
    assert!(s.check_target("http://192.168.1.20/hook").is_err());
    assert!(s.check_target("http://100.64.0.1/hook").is_err());
    assert!(s.check_target("http://[::ffff:127.0.0.1]:8080/hook").is_err());
    assert!(s.check_target("https://api.example.com/v1/hook").is_ok());

    let host_policy = SafeNet::default()
        .with_allow_hosts(["*.example.com", "127.0.0.1"])
        .with_deny_hosts(["evil.example.com"]);
    assert!(host_policy.check_target("https://hooks.example.com/x").is_ok());
    assert!(host_policy.check_target("https://evil.example.com/x").is_err());
    assert!(host_policy.check_target("https://other.org/x").is_err());
    assert!(host_policy.check_target(&local_url).is_ok());

    // 2. In-proc: Net alone (safe_net disabled) reaches localhost freely with zero code forks.
    let mut unguarded = Context::new();
    Net::new(NetEventsConfig::default()).register(&mut unguarded).unwrap();
    let ok = unguarded
        .emit(
            Event::new("external", json!({"n": 2})),
            Some(&[local_url.as_str()]),
        )
        .await
        .expect("Net alone reaches loopback");
    assert_eq!(ok[0].status, EmitStatus::Sent);
    assert_eq!(rx.lock().unwrap().len(), 1);

    // 3. OOP: default hello enables safe_net (blocks metadata & loopback); live config/reload
    //    with safe_net.enabled=false permits loopback both on event/handle and net/emit.
    let (h_r, p_w) = tokio::io::duplex(64 * 1024);
    let (p_r, h_w) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(async move {
        net::run_plugin_io_with_bound(p_r, p_w, NetEventsConfig::default(), None).await
    });
    let peer = RpcPeer::spawn(BufReader::new(h_r), h_w, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: 1,
                config: json!({ }),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    let ev_deny = peer
        .call(
            METHOD_EVENT_HANDLE,
            json!({"kind": EVENT_NET_REQUEST_BEFORE, "payload": {"url": "http://169.254.169.254/"}}),
            Some(Duration::from_secs(2)),
            None,
        )
        .await;
    assert!(ev_deny.is_err(), "default-on SafeNet must block metadata OOP");
    let emit_deny = peer
        .call(
            "net/emit",
            json!({"target": local_url, "kind": "external", "payload": {"n": 3}}),
            Some(Duration::from_secs(2)),
            None,
        )
        .await;
    assert!(emit_deny.is_err(), "default-on SafeNet must block loopback net/emit OOP");

    let mut groups = BTreeMap::new();
    groups.insert(
        NET_NAME.to_string(),
        GroupConfigEntry { enabled: true, config: json!({}) },
    );
    groups.insert(
        SAFE_NET_NAME.to_string(),
        GroupConfigEntry { enabled: false, config: json!({}) },
    );
    let reloaded: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams { config: Value::Null, group_configs: groups },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(reloaded.active_groups, vec!["net"]);

    peer.call(
        METHOD_EVENT_HANDLE,
        json!({"kind": EVENT_NET_REQUEST_BEFORE, "payload": {"url": local_url}}),
        Some(Duration::from_secs(2)),
        None,
    )
    .await
    .expect("safe_net disabled passes net.request.before");
    peer.call(
        "net/emit",
        json!({"target": local_url, "kind": "external", "payload": {"n": 4}}),
        Some(Duration::from_secs(2)),
        None,
    )
    .await
    .expect("safe_net disabled allows loopback net/emit");
    assert_eq!(rx.lock().unwrap().len(), 2);

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    srv.await.unwrap().unwrap();
    stop.cancel();
    handle.shutdown().await;
}
