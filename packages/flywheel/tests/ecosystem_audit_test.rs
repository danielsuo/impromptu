//! Deterministic offline unit & integration tests for the Flywheel Ecosystem Release &
//! New-Project Idea-Sweep Audit (`packages/flywheel/src/ecosystem_audit*`).

use axum::body::Body;
use axum::extract::RawQuery;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use flate2::write::GzEncoder;
use flate2::Compression;
use impromptu_core::state::{
    CommitMeta, CommitOp, CommitProvenance, GraphSchemaRegistry, NodeQuery, Precondition,
    StoreBackendExt, STORE_PRINCIPAL,
};
use impromptu_flywheel::ecosystem_audit::{
    build_request_url, decode_bounded_body, frame_untrusted_excerpt, parse_feed_bytes,
    parse_github_releases_json, parse_github_search_json, parse_retry_after_secs,
    parse_rss_or_atom, parse_timestamp_ms, sanitize_conditional_header, sanitize_untrusted_text,
    validate_feed_url, DEFAULT_TIMEOUT_SECS, MAX_CONDITIONAL_HEADER_BYTES, MAX_PARSED_ENTRIES,
    MAX_RESPONSE_BYTES_CAP, MAX_RETRY_AFTER_SECS, MAX_XML_ATTRS_PER_TAG, MAX_XML_DEPTH,
    MAX_XML_TOKENS, UNTRUSTED_FRAME_TAG,
};
use impromptu_flywheel::{
    default_ecosystem_sources, ecosystem_audit_suite_config, ecosystem_finding_node_id,
    ecosystem_watermark_node_id, is_ecosystem_interval_due, load_ecosystem_findings,
    load_ecosystem_watermark, register_flywheel_graph_schemas, run_ecosystem_audit_with_fetcher,
    run_health_suites, EcosystemAuditConfig, EcosystemAuditOptions, EcosystemError,
    EcosystemFeedFetcher, EcosystemFeedFormat, EcosystemFetchPolicy, EcosystemFetchRequest,
    EcosystemFetchResponse, EcosystemFindingStatus, EcosystemSourceConfig, EcosystemSweepMode,
    EcosystemWatermark, FlywheelConfig, HealthGateMode, HealthRunReq, HealthSeverity, HealthStatus,
    SafeEcosystemHttp, BUILTIN_ECOSYSTEM_AUDIT_CMD, ECOSYSTEM_AUDIT_SUITE_ID,
    FLYWHEEL_ECOSYSTEM_FINDING_TAG, FLYWHEEL_ECOSYSTEM_WATERMARK_TAG, RULE_ECOSYSTEM_NEW_PROJECT,
    RULE_ECOSYSTEM_NEW_RELEASE, RULE_ECOSYSTEM_SOURCE_ERROR,
};
use impromptu_store::{in_memory_store, Caller, ProtectedWrites, Store, StoreBackend};
use serde_json::json;
use std::collections::HashSet;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// 2026-12-29T00:00:00Z in epoch milliseconds.
const NOW_MS: i64 = 1_798_502_400_000;

fn make_store() -> (Store, Arc<dyn StoreBackend>) {
    let store = in_memory_store();
    store
        .install_hook_plugin(&ProtectedWrites::default())
        .expect("install ProtectedWrites");
    store
        .register_graph_schemas(register_flywheel_graph_schemas)
        .expect("register flywheel schemas");
    let arc: Arc<dyn StoreBackend> = store.clone().into();
    (store, arc)
}

async fn spawn_mock(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

fn gzip_bytes(data: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data).expect("write gz");
    enc.finish().expect("finish gz")
}

fn base_opts(now_ms: i64) -> EcosystemAuditOptions {
    EcosystemAuditOptions {
        now_ms,
        ..EcosystemAuditOptions::default()
    }
}

#[test]
fn defaults_schemas_config_validation_and_layer_merging() {
    // Stock FlywheelConfig omits default disabled ecosystem_audit on serialization.
    let def_fw = FlywheelConfig::default();
    assert!(!def_fw.ecosystem_audit.enabled);
    assert!(!def_fw.has_health_suites_configured());
    assert!(def_fw.effective_health_suites().is_empty());
    let serialized = serde_json::to_value(&def_fw).expect("serialize default");
    assert!(serialized.get("ecosystem_audit").is_none());

    // Graph schema registration is idempotent.
    let mut reg = GraphSchemaRegistry::default();
    register_flywheel_graph_schemas(&mut reg).expect("first");
    register_flywheel_graph_schemas(&mut reg).expect("second");
    assert!(reg.node_schema(FLYWHEEL_ECOSYSTEM_WATERMARK_TAG).is_some());
    assert!(reg.node_schema(FLYWHEEL_ECOSYSTEM_FINDING_TAG).is_some());

    // Default watchlist is valid, HTTPS-only, unique, covers both modes, and uses canonical URLs.
    let defaults = default_ecosystem_sources();
    assert!(!defaults.is_empty());
    let mut ids = HashSet::new();
    let mut has_releases = false;
    let mut has_radar = false;
    for src in &defaults {
        src.validate().expect("default source must validate");
        assert!(src.url.starts_with("https://"), "url={}", src.url);
        assert!(ids.insert(src.id.to_ascii_lowercase()));
        for area in &src.package_areas {
            assert!(!area.starts_with("plugins/"), "stale area={area}");
        }
        if src.format == EcosystemFeedFormat::GithubSearchJson {
            // GitHub `/search/repositories` rejects or silently returns 0 for parenthesized or
            // `OR`-joined `topic:` qualifiers; enforce a single bare `topic:` per default source.
            let built = build_request_url(src, NOW_MS, false).expect("build default radar url");
            let parsed = validate_feed_url(&built, false).expect("parse built radar url");
            let q = parsed
                .query_pairs()
                .find(|(k, _)| k == "q")
                .map(|(_, v)| v.into_owned())
                .expect("default radar url must carry q");
            assert!(!q.contains('(') && !q.contains(')'), "parens in q={q}");
            assert!(
                !q.split_whitespace().any(|tok| tok.eq_ignore_ascii_case("OR")),
                "OR in q={q}"
            );
            assert_eq!(q.matches("topic:").count(), 1, "expected single topic: in q={q}");
            assert!(q.contains("created:>=2026-11-29"), "q={q}");
            assert!(q.contains("stars:>=100"), "q={q}");
        }
        match src.mode {
            EcosystemSweepMode::Releases => has_releases = true,
            EcosystemSweepMode::NewProjects => has_radar = true,
        }
    }
    assert!(has_releases && has_radar);
    assert!(
        ecosystem_audit_suite_config()
            .timeout_secs
            .expect("default suite timeout")
            > (defaults.len() as u64) * DEFAULT_TIMEOUT_SECS,
        "default suite timeout must exceed sequential worst-case per-source timeouts"
    );
    assert!(defaults
        .iter()
        .any(|s| s.id == "goose" && s.url.contains("aaif-goose/goose")));
    assert!(defaults
        .iter()
        .any(|s| s.id == "opencode" && s.url.contains("anomalyco/opencode")));
    assert!(defaults
        .iter()
        .any(|s| s.id == "pi" && s.url.contains("earendil-works/pi")));

    // Strict bounds & validation failures (no silent defaults).
    for bad in [
        json!({ "ecosystem_audit": { "interval_secs": 0 } }),
        json!({ "ecosystem_audit": { "interval_secs": 299 } }),
        json!({ "ecosystem_audit": { "max_items_per_sweep": 0 } }),
        json!({ "ecosystem_audit": { "max_items_per_sweep": 201 } }),
        json!({ "ecosystem_audit": { "max_response_bytes": 0 } }),
        json!({ "ecosystem_audit": { "max_response_bytes": MAX_RESPONSE_BYTES_CAP + 1 } }),
        json!({ "ecosystem_audit": { "timeout_secs": 0 } }),
        json!({ "ecosystem_audit": { "timeout_secs": 121 } }),
        json!({ "ecosystem_audit": { "unknown_key": true } }),
        json!({ "ecosystem_audit": { "allow_http_loopback": true } }),
        json!({ "ecosystem_audit": { "sources": [{ "id": "", "url": "https://example.com/a" }] } }),
        json!({ "ecosystem_audit": { "sources": [
            { "id": "dup", "url": "https://example.com/a" },
            { "id": "DUP", "url": "https://example.com/b" }
        ] } }),
        json!({ "ecosystem_audit": { "sources": [{ "id": "http", "url": "http://example.com/a" }] } }),
        json!({ "ecosystem_audit": { "sources": [{ "id": "loop", "url": "http://127.0.0.1:8080/a" }] } }),
        json!({ "ecosystem_audit": { "sources": [{ "id": "meta", "url": "https://169.254.169.254/a" }] } }),
        json!({ "ecosystem_audit": { "sources": [{ "id": "priv", "url": "https://10.0.0.1/a" }] } }),
        json!({ "ecosystem_audit": { "sources": [{ "id": "age0", "url": "https://example.com/a", "max_age_days": 0 }] } }),
        json!({ "ecosystem_audit": { "sources": [{ "id": "agehi", "url": "https://example.com/a", "max_age_days": 366 }] } }),
        json!({ "ecosystem_audit": { "sources": [{ "id": "badkw", "url": "https://example.com/a", "keywords": [""] }] } }),
        json!({ "ecosystem_audit": { "include_default_sources": false, "sources": [{ "id": "zed", "enabled": false }] } }),
    ] {
        assert!(
            FlywheelConfig::from_value(&bad).is_err(),
            "expected config rejection for {bad}"
        );
    }

    // Stack-layer merge by id + disabled default tombstone + custom extension.
    let layer1 = json!({
        "ecosystem_audit": {
            "enabled": true,
            "sources": [
                { "id": "zed", "enabled": false },
                { "id": "custom", "url": "https://example.com/feed.xml", "tags": ["oss"] }
            ]
        }
    });
    let layer2 = json!({
        "ecosystem_audit": {
            "sources": [
                { "id": "custom", "name": "Custom Peer", "min_stars": 50 }
            ]
        }
    });
    let merged = FlywheelConfig::from_merged_layers(&[&layer1, &layer2]).expect("merge");
    let eff = merged.ecosystem_audit.effective_sources();
    assert!(!eff.iter().find(|s| s.id == "zed").expect("zed").enabled);
    let custom = eff.iter().find(|s| s.id == "custom").expect("custom");
    assert_eq!(custom.url, "https://example.com/feed.xml");
    assert_eq!(custom.display_name(), "Custom Peer");
    assert_eq!(custom.min_stars, Some(50));

    // Suite registration: advisory-only gate, no duplication when explicitly configured.
    let mut suite = ecosystem_audit_suite_config();
    assert!(suite.validate().is_ok());
    suite.gate = HealthGateMode::Blocking;
    assert!(suite.validate().is_err());
    suite.gate = HealthGateMode::Triage;
    assert!(suite.validate().is_err());
    suite.gate = HealthGateMode::Advisory;
    suite.check_cmd = vec![
        BUILTIN_ECOSYSTEM_AUDIT_CMD.into(),
        "--mode".into(),
        "new-projects".into(),
        "--max-items".into(),
        "10".into(),
        "--dry-run".into(),
    ];
    assert!(suite.validate().is_ok());
    suite.check_cmd.push("--bogus".into());
    assert!(suite.validate().is_err());

    let mut cfg_explicit = merged.clone();
    assert_eq!(cfg_explicit.effective_health_suites().len(), 1);
    let mut custom_suite = ecosystem_audit_suite_config();
    custom_suite.schedule_cron = Some("0 6 * * *".into());
    cfg_explicit.health.suites.push(custom_suite.clone());
    assert_eq!(cfg_explicit.effective_health_suites().len(), 1);

    // Interval scheduling respects absence of schedule_cron.
    let auto_suite = ecosystem_audit_suite_config();
    assert!(is_ecosystem_interval_due(&auto_suite, None, 3_600, NOW_MS));
    assert!(!is_ecosystem_interval_due(
        &auto_suite,
        Some(NOW_MS - 3_599_000),
        3_600,
        NOW_MS
    ));
    assert!(is_ecosystem_interval_due(
        &auto_suite,
        Some(NOW_MS - 3_600_000),
        3_600,
        NOW_MS
    ));
    assert!(!is_ecosystem_interval_due(&custom_suite, None, 3_600, NOW_MS));

    // Domain-separated finding IDs.
    assert_ne!(
        ecosystem_finding_node_id("ab", "c"),
        ecosystem_finding_node_id("a", "bc")
    );
    assert_ne!(
        ecosystem_finding_node_id("a", "b:c"),
        ecosystem_finding_node_id("a:b", "c")
    );
}

#[tokio::test]
async fn end_to_end_formats_idempotency_304_out_of_order_and_dry_run() {
    let seen_ua = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_query = Arc::new(Mutex::new(None::<String>));
    let atom_phase = Arc::new(AtomicUsize::new(0));

    let ua_c = Arc::clone(&seen_ua);
    let phase_c = Arc::clone(&atom_phase);
    let q_c = Arc::clone(&seen_query);

    let app = Router::new()
        .route(
            "/atom.xml",
            get(move |headers: HeaderMap| {
                let ua_c = Arc::clone(&ua_c);
                let phase_c = Arc::clone(&phase_c);
                async move {
                    if let Some(ua) = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()) {
                        ua_c.lock().expect("lock").push(ua.to_string());
                    }
                    let phase = phase_c.load(Ordering::SeqCst);
                    if phase == 0
                        && headers
                            .get(header::IF_NONE_MATCH)
                            .and_then(|v| v.to_str().ok())
                            == Some("\"atom-v1\"")
                    {
                        return (
                            StatusCode::NOT_MODIFIED,
                            [(header::ETAG, "\"atom-v1\"")],
                            String::new(),
                        )
                            .into_response();
                    }
                    let body = if phase == 0 {
                        r#"<?xml version="1.0" encoding="UTF-8"?>
                        <feed xmlns="http://www.w3.org/2005/Atom">
                          <entry>
                            <id>tag:example.com,2026:v2.0.0</id>
                            <title>v2.0.0</title>
                            <link rel="alternate" href="https://example.com/r/v2.0.0"/>
                            <updated>2026-12-29T00:00:00Z</updated>
                            <published>2026-12-28T12:00:00Z</published>
                            <category term="mcp"/>
                            <content type="html">&lt;p&gt;Adds &lt;b&gt;MCP&lt;/b&gt; &amp;amp; sandbox hooks.&lt;/p&gt;&lt;script&gt;alert(1)&lt;/script&gt;</content>
                          </entry>
                        </feed>"#
                    } else {
                        // Phase 1 adds an older/out-of-order entry AND a same-timestamp entry.
                        r#"<?xml version="1.0" encoding="UTF-8"?>
                        <feed xmlns="http://www.w3.org/2005/Atom">
                          <entry>
                            <id>tag:example.com,2026:v2.0.0</id>
                            <title>v2.0.0</title>
                            <link href="https://example.com/r/v2.0.0"/>
                            <published>2026-12-28T12:00:00Z</published>
                          </entry>
                          <entry>
                            <id>tag:example.com,2026:v1.9.9</id>
                            <title>v1.9.9 backport</title>
                            <link href="https://example.com/r/v1.9.9"/>
                            <published>2026-12-20T00:00:00Z</published>
                            <summary>Older timestamp backport with compaction fix</summary>
                          </entry>
                          <entry>
                            <id>tag:example.com,2026:v2.0.0-notes</id>
                            <title>v2.0.0 companion</title>
                            <link href="https://example.com/r/v2.0.0-notes"/>
                            <published>2026-12-28T12:00:00Z</published>
                          </entry>
                        </feed>"#
                    };
                    let etag = if phase == 0 { "\"atom-v1\"" } else { "\"atom-v2\"" };
                    (StatusCode::OK, [(header::ETAG, etag)], body.to_string()).into_response()
                }
            }),
        )
        .route(
            "/rss.xml",
            get(|| async {
                (
                    StatusCode::OK,
                    r#"<?xml version="1.0"?>
                    <rss version="2.0">
                      <channel>
                        <title>Peer Changelog</title>
                        <item>
                          <guid>chg-1</guid>
                          <title>Project Memory</title>
                          <link>https://example.com/changelog/1</link>
                          <pubDate>Mon, 28 Dec 2026 10:00:00 GMT</pubDate>
                          <description><![CDATA[<p>Shared memory &amp; skills</p>]]></description>
                        </item>
                      </channel>
                    </rss>"#,
                )
            }),
        )
        .route(
            "/releases.json",
            get(|| async {
                serde_json::to_string(&json!([
                    {
                        "id": 1,
                        "tag_name": "v0.9.0-draft",
                        "html_url": "https://github.com/acme/tool/releases/tag/v0.9.0-draft",
                        "draft": true
                    },
                    {
                        "id": 2,
                        "tag_name": "v0.9.0-alpha.1",
                        "html_url": "https://github.com/acme/tool/releases/tag/v0.9.0-alpha.1",
                        "prerelease": true
                    },
                    {
                        "id": 3,
                        "tag_name": "v0.8.0",
                        "name": "Release 0.8.0",
                        "html_url": "https://github.com/acme/tool/releases/tag/v0.8.0",
                        "published_at": "2026-12-27T08:00:00Z",
                        "body": "Adds worktree support and diff viewer."
                    }
                ]))
                .expect("json")
            }),
        )
        .route(
            "/search.json",
            get(move |RawQuery(rq): RawQuery| {
                let q_c = Arc::clone(&q_c);
                async move {
                    *q_c.lock().expect("lock") = rq;
                    serde_json::to_string(&json!({
                        "items": [
                            {
                                "full_name": "acme/new-harness",
                                "html_url": "https://github.com/acme/new-harness",
                                "description": "Fast multi-agent coding harness",
                                "stargazers_count": 250,
                                "created_at": "2026-12-20T00:00:00Z",
                                "language": "Rust",
                                "topics": ["coding-agent", "mcp"]
                            },
                            {
                                "full_name": "acme/too-few-stars",
                                "html_url": "https://github.com/acme/too-few-stars",
                                "description": "agent harness",
                                "stargazers_count": 10,
                                "created_at": "2026-12-20T00:00:00Z"
                            },
                            {
                                "full_name": "acme/too-old",
                                "html_url": "https://github.com/acme/too-old",
                                "description": "agent harness",
                                "stargazers_count": 5000,
                                "created_at": "2025-01-01T00:00:00Z"
                            },
                            {
                                "full_name": "acme/no-keyword",
                                "html_url": "https://github.com/acme/no-keyword",
                                "description": "sourdough recipe tracker",
                                "stargazers_count": 500,
                                "created_at": "2026-12-20T00:00:00Z"
                            },
                            {
                                "full_name": "acme/archived-agent",
                                "html_url": "https://github.com/acme/archived-agent",
                                "description": "agent harness",
                                "stargazers_count": 500,
                                "created_at": "2026-12-20T00:00:00Z",
                                "archived": true
                            }
                        ]
                    }))
                    .expect("json")
                }
            }),
        );

    let (base, server) = spawn_mock(app).await;
    let cfg = EcosystemAuditConfig {
        enabled: true,
        include_default_sources: false,
        sources: vec![
            EcosystemSourceConfig {
                id: "s-atom".into(),
                name: Some("Atom Peer".into()),
                mode: EcosystemSweepMode::Releases,
                format: EcosystemFeedFormat::AtomRss,
                url: format!("{base}/atom.xml"),
                ..EcosystemSourceConfig::default()
            },
            EcosystemSourceConfig {
                id: "s-rss".into(),
                mode: EcosystemSweepMode::Releases,
                format: EcosystemFeedFormat::AtomRss,
                url: format!("{base}/rss.xml"),
                ..EcosystemSourceConfig::default()
            },
            EcosystemSourceConfig {
                id: "s-gh-rel".into(),
                mode: EcosystemSweepMode::Releases,
                format: EcosystemFeedFormat::GithubReleasesJson,
                url: format!("{base}/releases.json"),
                ..EcosystemSourceConfig::default()
            },
            EcosystemSourceConfig {
                id: "s-radar".into(),
                mode: EcosystemSweepMode::NewProjects,
                format: EcosystemFeedFormat::GithubSearchJson,
                url: format!("{base}/search.json?q=topic:coding-agent&per_page=10"),
                min_stars: Some(100),
                max_age_days: Some(30),
                keywords: vec!["harness".into()],
                ..EcosystemSourceConfig::default()
            },
        ],
        ..EcosystemAuditConfig::default()
    };

    let (_store, backend) = make_store();
    let caller = Caller::new(STORE_PRINCIPAL);
    let fetcher = SafeEcosystemHttp::new(EcosystemFetchPolicy::loopback_for_tests());

    // 1. Dry-run previews 4 findings and performs strictly zero Store writes.
    let mut dry_opts = base_opts(NOW_MS);
    dry_opts.dry_run = true;
    let dry = run_ecosystem_audit_with_fetcher(Some(backend.as_ref()), &caller, &cfg, &dry_opts, &fetcher)
        .await
        .expect("dry run");
    assert_eq!(dry.findings.len(), 4);
    assert!(load_ecosystem_findings(backend.as_ref()).expect("f").is_empty());
    assert!(load_ecosystem_watermark(backend.as_ref(), "s-atom").expect("wm").is_none());

    // 2. Run 1 persists 4 findings (3 releases + 1 new project), 0 errors, 0 tasks/bindings.
    let r1 = run_ecosystem_audit_with_fetcher(
        Some(backend.as_ref()),
        &caller,
        &cfg,
        &base_opts(NOW_MS),
        &fetcher,
    )
    .await
    .expect("run 1");
    assert_eq!(r1.sources_checked, 4);
    assert_eq!(r1.sources_succeeded, 4);
    assert_eq!(r1.sources_failed, 0);
    assert_eq!(r1.findings.len(), 4);
    assert_eq!(r1.skipped_filtered, 3);
    assert_eq!(r1.health_report.status, HealthStatus::Pass);
    assert_eq!(r1.health_report.violations.len(), 4);
    for v in &r1.health_report.violations {
        assert_eq!(v.severity, HealthSeverity::Info);
        assert!(v.summary.contains(UNTRUSTED_FRAME_TAG));
        assert!(v.detail.contains(UNTRUSTED_FRAME_TAG));
        assert!(v.detail.contains("provenance=untrusted_data"));
    }
    assert!(r1
        .health_report
        .violations
        .iter()
        .any(|v| v.gate_id == RULE_ECOSYSTEM_NEW_RELEASE));
    assert!(r1
        .health_report
        .violations
        .iter()
        .any(|v| v.gate_id == RULE_ECOSYSTEM_NEW_PROJECT));

    // Verify User-Agent and augmented GitHub search query.
    assert!(seen_ua
        .lock()
        .expect("lock")
        .iter()
        .all(|u| u.starts_with("impromptu-flywheel-ecosystem-audit/")));
    let raw_q = seen_query.lock().expect("lock").clone().expect("query");
    assert!(raw_q.contains("created%3A%3E%3D2026-11-29"), "q={raw_q}");
    assert!(raw_q.contains("stars%3A%3E%3D100"), "q={raw_q}");

    // Verify finding provenance, tags, sanitization, and inferred package areas.
    let atom_f = r1
        .findings
        .iter()
        .find(|f| f.source_id == "s-atom")
        .expect("atom finding");
    assert_eq!(atom_f.provenance, CommitProvenance::UntrustedData);
    assert!(atom_f.advisory_only);
    assert_eq!(atom_f.status, EcosystemFindingStatus::Proposed);
    assert_eq!(atom_f.published_at.as_deref(), Some("2026-12-28T12:00:00Z"));
    assert!(!atom_f.summary.contains("alert(1)"));
    assert!(!atom_f.summary.contains("<script"));
    assert!(atom_f.candidate_package_areas.contains(&"packages/mcp".to_string()));
    assert!(atom_f.candidate_package_areas.contains(&"packages/shell".to_string()));
    let node = backend
        .node_get(&atom_f.finding_id)
        .expect("get")
        .expect("exists");
    assert!(node.tags.contains(&"provenance:untrusted_data".to_string()));
    assert!(node.tags.contains(&"advisory".to_string()));
    assert!(node.tags.contains(&"status:proposed".to_string()));
    assert!(backend
        .node_query(NodeQuery {
            tags: vec!["task".into()],
            ..NodeQuery::default()
        })
        .expect("tasks")
        .is_empty());

    let wm_before = load_ecosystem_watermark(backend.as_ref(), "s-atom")
        .expect("wm")
        .expect("exists");
    assert_eq!(wm_before.etag.as_deref(), Some("\"atom-v1\""));
    assert_eq!(wm_before.seen_item_ids, vec!["tag:example.com,2026:v2.0.0"]);

    // 3. Run 2 is 100% idempotent: 0 findings, atom returns 304 and preserves watermark.
    let r2 = run_ecosystem_audit_with_fetcher(
        Some(backend.as_ref()),
        &caller,
        &cfg,
        &base_opts(NOW_MS + 1_000),
        &fetcher,
    )
    .await
    .expect("run 2");
    assert_eq!(r2.findings.len(), 0);
    assert_eq!(r2.sources_not_modified, 1);
    assert_eq!(r2.skipped_seen, 3);
    let wm_after_304 = load_ecosystem_watermark(backend.as_ref(), "s-atom")
        .expect("wm")
        .expect("exists");
    assert_eq!(wm_after_304.seen_item_ids, wm_before.seen_item_ids);
    assert_eq!(wm_after_304.last_seen_id, wm_before.last_seen_id);
    assert_eq!(wm_after_304.last_published_at_ms, wm_before.last_published_at_ms);

    // 4. Even if `seen_item_ids` is cleared (simulating ring eviction), durable finding node dedups;
    //    and out-of-order / same-timestamp entries in phase 1 are still emitted.
    let wm_id = ecosystem_watermark_node_id("s-atom");
    let wm_node = backend.node_get(&wm_id).expect("get").expect("node");
    let mut evicted: EcosystemWatermark = wm_after_304.clone();
    evicted.seen_item_ids.clear();
    evicted.source_id.clear();
    backend
        .commit_with_meta(
            STORE_PRINCIPAL,
            &[Precondition::NodeVersion {
                id: wm_id.clone(),
                expected: wm_node.version,
            }],
            &[CommitOp::PutNode {
                id: Some(wm_id),
                tags: wm_node.tags,
                owner: wm_node.owner,
                body: serde_json::to_value(&evicted).expect("json"),
            }],
            &CommitMeta {
                provenance: Some(CommitProvenance::UntrustedData),
                ..CommitMeta::default()
            },
        )
        .expect("evict");

    atom_phase.store(1, Ordering::SeqCst);
    let mut atom_only = base_opts(NOW_MS + 2_000);
    atom_only.source_filter = Some("s-atom".into());
    let r3 = run_ecosystem_audit_with_fetcher(
        Some(backend.as_ref()),
        &caller,
        &cfg,
        &atom_only,
        &fetcher,
    )
    .await
    .expect("run 3");
    assert_eq!(r3.findings.len(), 2);
    assert_eq!(r3.skipped_seen, 1);
    let got_ids: Vec<&str> = r3.findings.iter().map(|f| f.item_id.as_str()).collect();
    assert_eq!(
        got_ids,
        vec!["tag:example.com,2026:v1.9.9", "tag:example.com,2026:v2.0.0-notes"]
    );
    assert_eq!(
        load_ecosystem_watermark(backend.as_ref(), "s-atom")
            .expect("wm")
            .expect("exists")
            .source_id,
        "s-atom"
    );

    server.abort();
}

#[tokio::test]
async fn mid_source_cap_preserves_etag_and_drains_on_next_sweep() {
    let app = Router::new().route(
        "/rel.json",
        get(|headers: HeaderMap| async move {
            if headers
                .get(header::IF_NONE_MATCH)
                .and_then(|v| v.to_str().ok())
                == Some("\"batch-4\"")
            {
                return (StatusCode::NOT_MODIFIED, String::new()).into_response();
            }
            // Newest-first order so post-cap drain verifies `last_published_at_ms` keeps v1.0.4.
            let items: Vec<_> = (1..=4)
                .rev()
                .map(|i| {
                    json!({
                        "tag_name": format!("v1.0.{i}"),
                        "html_url": format!("https://github.com/acme/p/releases/tag/v1.0.{i}"),
                        "published_at": format!("2026-12-2{i}T00:00:00Z")
                    })
                })
                .collect();
            (
                StatusCode::OK,
                [
                    (header::ETAG, "\"batch-4\""),
                    (header::LAST_MODIFIED, "Mon, 28 Dec 2026 00:00:00 GMT"),
                ],
                serde_json::to_string(&items).expect("json"),
            )
                .into_response()
        }),
    );
    let (base, server) = spawn_mock(app).await;
    let cfg = EcosystemAuditConfig {
        enabled: true,
        max_items_per_sweep: 2,
        include_default_sources: false,
        sources: vec![EcosystemSourceConfig {
            id: "capped".into(),
            format: EcosystemFeedFormat::GithubReleasesJson,
            url: format!("{base}/rel.json"),
            ..EcosystemSourceConfig::default()
        }],
        ..EcosystemAuditConfig::default()
    };
    let (_store, backend) = make_store();
    // Exercise the CLI plugin caller principal through `ProtectedWrites`.
    let caller = Caller::raw("agent:plugin.flywheel");
    let fetcher = SafeEcosystemHttp::new(EcosystemFetchPolicy::loopback_for_tests());

    let r1 = run_ecosystem_audit_with_fetcher(
        Some(backend.as_ref()),
        &caller,
        &cfg,
        &base_opts(NOW_MS),
        &fetcher,
    )
    .await
    .expect("r1");
    assert_eq!(r1.findings.len(), 2);
    assert!(r1.capped);
    let wm1 = load_ecosystem_watermark(backend.as_ref(), "capped")
        .expect("wm")
        .expect("exists");
    assert_eq!(wm1.seen_item_ids, vec!["v1.0.4", "v1.0.3"]);
    assert!(wm1.etag.is_none());
    assert!(wm1.last_modified.is_none());
    assert!(wm1.last_published_at_ms.is_none());
    assert!(wm1.last_seen_id.is_none());

    // Run 2 drains items 2 & 1 and advances etag/last_modified/last_published_at_ms (to v1.0.4).
    let r2 = run_ecosystem_audit_with_fetcher(
        Some(backend.as_ref()),
        &caller,
        &cfg,
        &base_opts(NOW_MS + 1_000),
        &fetcher,
    )
    .await
    .expect("r2");
    assert_eq!(r2.findings.len(), 2);
    assert!(!r2.capped);
    let wm2 = load_ecosystem_watermark(backend.as_ref(), "capped")
        .expect("wm")
        .expect("exists");
    assert_eq!(wm2.seen_item_ids.len(), 4);
    assert_eq!(wm2.etag.as_deref(), Some("\"batch-4\""));
    assert!(wm2.last_modified.is_some());
    assert_eq!(
        wm2.last_published_at_ms,
        parse_timestamp_ms("2026-12-24T00:00:00Z")
    );

    // Run 3 receives 304 Not Modified and emits 0.
    let r3 = run_ecosystem_audit_with_fetcher(
        Some(backend.as_ref()),
        &caller,
        &cfg,
        &base_opts(NOW_MS + 2_000),
        &fetcher,
    )
    .await
    .expect("r3");
    assert_eq!(r3.findings.len(), 0);
    assert_eq!(r3.sources_not_modified, 1);

    server.abort();
}

#[tokio::test]
async fn partial_failures_429_503_timeout_and_malformed_preserve_watermarks() {
    let flaky_fail = Arc::new(AtomicUsize::new(0));
    let flaky_hits = Arc::new(AtomicUsize::new(0));
    let ff = Arc::clone(&flaky_fail);
    let fh = Arc::clone(&flaky_hits);

    let app = Router::new()
        .route(
            "/flaky",
            get(move || {
                let ff = Arc::clone(&ff);
                let fh = Arc::clone(&fh);
                async move {
                    fh.fetch_add(1, Ordering::SeqCst);
                    if ff.load(Ordering::SeqCst) == 1 {
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            [(header::RETRY_AFTER, "120")],
                            "rate limited",
                        )
                            .into_response()
                    } else {
                        (
                            StatusCode::OK,
                            [(header::ETAG, "\"flaky-v1\"")],
                            r#"[{"tag_name":"v1","html_url":"https://example.com/v1","published_at":"2026-12-25T00:00:00Z"}]"#,
                        )
                            .into_response()
                    }
                }
            }),
        )
        .route(
            "/down",
            get(|| async {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(header::RETRY_AFTER, "Tue, 29 Dec 2026 00:05:00 GMT")],
                    "unavailable",
                )
            }),
        )
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                "[]"
            }),
        )
        .route("/badxml", get(|| async { "<feed><entry><title>oops</entry></feed>" }))
        .route(
            "/healthy",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::ETAG, "\"ok-1\"")],
                    r#"[{"tag_name":"v2","html_url":"https://example.com/v2"}]"#,
                )
            }),
        );
    let (base, server) = spawn_mock(app).await;
    let (_store, backend) = make_store();
    let caller = Caller::new(STORE_PRINCIPAL);
    let fetcher = SafeEcosystemHttp::new(EcosystemFetchPolicy::loopback_for_tests());

    let cfg = EcosystemAuditConfig {
        enabled: true,
        timeout_secs: 1,
        include_default_sources: false,
        sources: vec![
            EcosystemSourceConfig {
                id: "flaky".into(),
                format: EcosystemFeedFormat::GithubReleasesJson,
                url: format!("{base}/flaky"),
                ..EcosystemSourceConfig::default()
            },
            EcosystemSourceConfig {
                id: "down".into(),
                format: EcosystemFeedFormat::GithubReleasesJson,
                url: format!("{base}/down"),
                ..EcosystemSourceConfig::default()
            },
            EcosystemSourceConfig {
                id: "slow".into(),
                format: EcosystemFeedFormat::GithubReleasesJson,
                url: format!("{base}/slow"),
                ..EcosystemSourceConfig::default()
            },
            EcosystemSourceConfig {
                id: "badxml".into(),
                format: EcosystemFeedFormat::AtomRss,
                url: format!("{base}/badxml"),
                ..EcosystemSourceConfig::default()
            },
            EcosystemSourceConfig {
                id: "healthy".into(),
                format: EcosystemFeedFormat::GithubReleasesJson,
                url: format!("{base}/healthy"),
                ..EcosystemSourceConfig::default()
            },
        ],
        ..EcosystemAuditConfig::default()
    };

    // Seed `flaky` watermark first.
    let mut seed_opts = base_opts(NOW_MS);
    seed_opts.source_filter = Some("flaky".into());
    let seed = run_ecosystem_audit_with_fetcher(
        Some(backend.as_ref()),
        &caller,
        &cfg,
        &seed_opts,
        &fetcher,
    )
    .await
    .expect("seed");
    assert_eq!(seed.findings.len(), 1);
    let flaky_wm0 = load_ecosystem_watermark(backend.as_ref(), "flaky")
        .expect("wm")
        .expect("exists");

    // Flip `flaky` to 429 and sweep all 5 sources.
    flaky_fail.store(1, Ordering::SeqCst);
    let r = run_ecosystem_audit_with_fetcher(
        Some(backend.as_ref()),
        &caller,
        &cfg,
        &base_opts(NOW_MS),
        &fetcher,
    )
    .await
    .expect("sweep");
    assert_eq!(r.sources_checked, 5);
    assert_eq!(r.sources_succeeded, 1);
    assert_eq!(r.sources_failed, 4);
    assert_eq!(r.findings.len(), 1);
    assert_eq!(r.findings[0].source_id, "healthy");
    assert_eq!(r.health_report.status, HealthStatus::Warn);
    assert!(r
        .health_report
        .violations
        .iter()
        .all(|v| v.severity != HealthSeverity::Error));
    assert_eq!(
        r.health_report
            .violations
            .iter()
            .filter(|v| v.gate_id == RULE_ECOSYSTEM_SOURCE_ERROR
                && v.severity == HealthSeverity::Warning)
            .count(),
        4
    );

    let flaky_wm1 = load_ecosystem_watermark(backend.as_ref(), "flaky")
        .expect("wm")
        .expect("exists");
    assert_eq!(flaky_wm1.etag, flaky_wm0.etag);
    assert_eq!(flaky_wm1.last_seen_id, flaky_wm0.last_seen_id);
    assert_eq!(flaky_wm1.last_published_at_ms, flaky_wm0.last_published_at_ms);
    assert_eq!(flaky_wm1.seen_item_ids, flaky_wm0.seen_item_ids);
    assert_eq!(flaky_wm1.last_success_at_ms, flaky_wm0.last_success_at_ms);
    assert_eq!(flaky_wm1.consecutive_errors, 1);
    assert_eq!(flaky_wm1.retry_after_until_ms, Some(NOW_MS + 120_000));

    let down_wm = load_ecosystem_watermark(backend.as_ref(), "down")
        .expect("wm")
        .expect("exists");
    assert_eq!(down_wm.retry_after_until_ms, Some(NOW_MS + 300_000));
    assert!(down_wm.seen_item_ids.is_empty());

    let slow_err = r.errors.iter().find(|e| e.source_id == "slow").expect("slow");
    assert_eq!(slow_err.error_kind, "timeout");
    let bad_err = r.errors.iter().find(|e| e.source_id == "badxml").expect("badxml");
    assert_eq!(bad_err.error_kind, "parse");

    // Backoff skips `flaky` within 120s unless `force = true`.
    let hits_before = flaky_hits.load(Ordering::SeqCst);
    let mut skip_opts = base_opts(NOW_MS + 60_000);
    skip_opts.source_filter = Some("flaky".into());
    let skipped = run_ecosystem_audit_with_fetcher(
        Some(backend.as_ref()),
        &caller,
        &cfg,
        &skip_opts,
        &fetcher,
    )
    .await
    .expect("skip");
    assert_eq!(skipped.sources_skipped_backoff, 1);
    assert_eq!(flaky_hits.load(Ordering::SeqCst), hits_before);

    flaky_fail.store(0, Ordering::SeqCst);
    skip_opts.force = true;
    let forced = run_ecosystem_audit_with_fetcher(
        Some(backend.as_ref()),
        &caller,
        &cfg,
        &skip_opts,
        &fetcher,
    )
    .await
    .expect("force");
    assert_eq!(forced.sources_succeeded, 1);
    assert_eq!(flaky_hits.load(Ordering::SeqCst), hits_before + 1);

    // Retry-After helper caps huge values.
    assert_eq!(
        parse_retry_after_secs("99999999", NOW_MS),
        Some(MAX_RETRY_AFTER_SECS)
    );
    assert_eq!(parse_retry_after_secs("0", NOW_MS), Some(1));

    server.abort();
}

#[tokio::test]
async fn ssrf_dns_pinning_redirects_headers_and_size_caps() {
    for blocked in [
        "",
        "http://example.com/feed",
        "http://127.0.0.1:8080/feed",
        "https://127.0.0.1/feed",
        "https://localhost/feed",
        "https://localhost./feed",
        "https://[::1]/feed",
        "https://169.254.169.254/latest/meta-data",
        "https://169.254.170.2/v2/credentials",
        "https://100.100.100.200/latest",
        "https://[fd00:ec2::254]/latest",
        "https://metadata.google.internal/computeMetadata/v1/",
        "https://metadata.google.internal./computeMetadata/v1/",
        "https://10.0.0.1/feed",
        "https://172.16.0.1/feed",
        "https://192.168.1.1/feed",
        "https://[::ffff:169.254.169.254]/feed",
        "https://[::ffff:10.0.0.1]/feed",
        "https://[64:ff9b::169.254.169.254]/feed",
        "https://user:pass@example.com/feed",
        "javascript:alert(1)",
        "data:text/xml,<feed/>",
        "file:///etc/passwd",
        "https://example.com/a b",
    ] {
        assert!(
            validate_feed_url(blocked, false).is_err(),
            "must block {blocked}"
        );
    }
    // Even with loopback_for_tests, metadata/RFC1918/external http stay blocked.
    assert!(validate_feed_url("http://127.0.0.1:1234/f", true).is_ok());
    assert!(validate_feed_url("http://169.254.169.254/f", true).is_err());
    assert!(validate_feed_url("https://10.0.0.1/f", true).is_err());
    assert!(validate_feed_url("http://example.com/f", true).is_err());

    // Conditional header sanitization.
    assert_eq!(sanitize_conditional_header(" \"abc\" "), Some("\"abc\"".into()));
    assert!(sanitize_conditional_header("abc\r\nX-Injected: 1").is_none());
    assert!(sanitize_conditional_header(&"a".repeat(MAX_CONDITIONAL_HEADER_BYTES + 1)).is_none());

    // DNS lookup returning mixed public + private IP or rebinding to 127.0.0.1 is rejected.
    let mk_req = |url: String, max_response_bytes: usize| EcosystemFetchRequest {
        url,
        format: EcosystemFeedFormat::GithubReleasesJson,
        max_response_bytes,
        timeout: Duration::from_secs(2),
        etag: Some("\"secret-etag\"".into()),
        last_modified: Some("Mon, 28 Dec 2026 00:00:00 GMT".into()),
        now_ms: NOW_MS,
    };
    let mixed_dns = SafeEcosystemHttp::new(EcosystemFetchPolicy::loopback_for_tests())
        .with_dns_lookup(Arc::new(|_host, port| {
            Box::pin(async move {
                Ok(vec![
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), port),
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), port),
                ])
            })
        }));
    assert!(matches!(
        mixed_dns.fetch(&mk_req("https://evil.example/f".into(), 4096)).await,
        Err(EcosystemError::SsrfBlocked(_))
    ));
    let rebind_dns = SafeEcosystemHttp::new(EcosystemFetchPolicy::loopback_for_tests())
        .with_dns_lookup(Arc::new(|_host, port| {
            Box::pin(async move {
                Ok(vec![SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                    port,
                )])
            })
        }));
    assert!(matches!(
        rebind_dns.fetch(&mk_req("https://evil.example/f".into(), 4096)).await,
        Err(EcosystemError::SsrfBlocked(_))
    ));

    // Second server (different port = cross-origin) records whether conditional headers leaked.
    let cross_saw_etag = Arc::new(Mutex::new(false));
    let cse = Arc::clone(&cross_saw_etag);
    let (other_base, other_server) = spawn_mock(Router::new().route(
        "/dest",
        get(move |headers: HeaderMap| {
            let cse = Arc::clone(&cse);
            async move {
                *cse.lock().expect("lock") = headers.contains_key(header::IF_NONE_MATCH)
                    || headers.contains_key(header::IF_MODIFIED_SINCE);
                (
                    [
                        (header::ETAG, "\"foreign-etag\""),
                        (header::LAST_MODIFIED, "Tue, 29 Dec 2026 00:00:00 GMT"),
                    ],
                    "[]",
                )
            }
        }),
    ))
    .await;

    let same_saw_etag = Arc::new(Mutex::new(false));
    let sse = Arc::clone(&same_saw_etag);
    let strict_hits = Arc::new(AtomicUsize::new(0));
    let sh = Arc::clone(&strict_hits);
    let other_dest = format!("{other_base}/dest");
    let gz_ok = gzip_bytes(b"[]");
    let gz_bomb = gzip_bytes(&vec![b' '; 8_192]);

    let app = Router::new()
        .route(
            "/redir-meta",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "https://169.254.169.254/latest")],
                )
            }),
        )
        .route(
            "/redir-loop",
            get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/redir-loop")]) }),
        )
        .route(
            "/redir-cross",
            get(move || {
                let dest = other_dest.clone();
                async move { (StatusCode::FOUND, [(header::LOCATION, dest)]) }
            }),
        )
        .route(
            "/redir-same",
            get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/same-dest")]) }),
        )
        .route(
            "/same-dest",
            get(move |headers: HeaderMap| {
                let sse = Arc::clone(&sse);
                async move {
                    *sse.lock().expect("lock") = headers.contains_key(header::IF_NONE_MATCH);
                    "[]"
                }
            }),
        )
        .route("/big", get(|| async { "x".repeat(4_096) }))
        .route(
            "/gz-ok",
            get(move || {
                let body = gz_ok.clone();
                async move { ([(header::CONTENT_ENCODING, "gzip")], body) }
            }),
        )
        .route(
            "/gz-bomb",
            get(move || {
                let body = gz_bomb.clone();
                async move { ([(header::CONTENT_ENCODING, "gzip")], body) }
            }),
        )
        .route(
            "/enc-chained",
            get(|| async { ([(header::CONTENT_ENCODING, "gzip, gzip")], "[]") }),
        )
        .route(
            "/enc-multi",
            get(|| async {
                let mut resp = Response::new(Body::from("[]"));
                resp.headers_mut()
                    .append(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
                resp.headers_mut()
                    .append(header::CONTENT_ENCODING, HeaderValue::from_static("identity"));
                resp
            }),
        )
        .route(
            "/enc-br",
            get(|| async { ([(header::CONTENT_ENCODING, "br")], "[]") }),
        )
        .route(
            "/strict-probe",
            get(move || {
                let sh = Arc::clone(&sh);
                async move {
                    sh.fetch_add(1, Ordering::SeqCst);
                    "[]"
                }
            }),
        );
    let (base, server) = spawn_mock(app).await;
    let http = SafeEcosystemHttp::new(EcosystemFetchPolicy::loopback_for_tests());

    assert!(matches!(
        http.fetch(&mk_req(format!("{base}/redir-meta"), 2048)).await,
        Err(EcosystemError::SsrfBlocked(_))
    ));
    assert!(matches!(
        http.fetch(&mk_req(format!("{base}/redir-loop"), 2048)).await,
        Err(EcosystemError::SsrfBlocked(_))
    ));
    match http.fetch(&mk_req(format!("{base}/redir-cross"), 2048)).await {
        Ok(EcosystemFetchResponse::Ok {
            etag,
            last_modified,
            ..
        }) => {
            assert!(etag.is_none(), "must not capture cross-origin ETag");
            assert!(
                last_modified.is_none(),
                "must not capture cross-origin Last-Modified"
            );
        }
        other => panic!("expected Ok on cross-origin redirect, got {other:?}"),
    }
    assert!(!*cross_saw_etag.lock().expect("lock"));
    assert!(http.fetch(&mk_req(format!("{base}/redir-same"), 2048)).await.is_ok());
    assert!(*same_saw_etag.lock().expect("lock"));

    assert!(matches!(
        http.fetch(&mk_req(format!("{base}/big"), 1024)).await,
        Err(EcosystemError::SizeLimitExceeded { .. })
    ));
    match http.fetch(&mk_req(format!("{base}/gz-ok"), 1024)).await {
        Ok(EcosystemFetchResponse::Ok { body, .. }) => assert_eq!(body, b"[]"),
        other => panic!("expected decoded gzip body, got {other:?}"),
    }
    assert!(matches!(
        http.fetch(&mk_req(format!("{base}/gz-bomb"), 1024)).await,
        Err(EcosystemError::SizeLimitExceeded { .. })
    ));
    assert!(matches!(
        http.fetch(&mk_req(format!("{base}/enc-chained"), 1024)).await,
        Err(EcosystemError::UnsupportedEncoding(_))
    ));
    assert!(matches!(
        http.fetch(&mk_req(format!("{base}/enc-multi"), 1024)).await,
        Err(EcosystemError::UnsupportedEncoding(_))
    ));
    assert!(matches!(
        http.fetch(&mk_req(format!("{base}/enc-br"), 1024)).await,
        Err(EcosystemError::UnsupportedEncoding(_))
    ));
    assert!(matches!(
        decode_bounded_body(b"x".to_vec(), Some("zstd"), 1024),
        Err(EcosystemError::UnsupportedEncoding(_))
    ));

    // Production `run_health_suites` uses strict policy and never hits loopback.
    let (_store, backend) = make_store();
    let caller = Caller::new(STORE_PRINCIPAL);
    let cfg = FlywheelConfig {
        ecosystem_audit: EcosystemAuditConfig {
            enabled: true,
            include_default_sources: false,
            sources: vec![EcosystemSourceConfig {
                id: "loop-probe".into(),
                format: EcosystemFeedFormat::GithubReleasesJson,
                url: format!("{base}/strict-probe"),
                ..EcosystemSourceConfig::default()
            }],
            ..EcosystemAuditConfig::default()
        },
        ..FlywheelConfig::default()
    };
    let hr = run_health_suites(backend, &caller, &cfg, &HealthRunReq::default(), NOW_MS)
        .await
        .expect("run_health_suites");
    assert_eq!(hr.suites_run, 1);
    assert_eq!(hr.failures, 0);
    assert_eq!(hr.triage_emitted, 0);
    assert_eq!(hr.results[0].suite_id, ECOSYSTEM_AUDIT_SUITE_ID);
    assert_eq!(hr.results[0].status, "warn");
    assert!(hr.results[0].ratchet_ok);
    assert_eq!(strict_hits.load(Ordering::SeqCst), 0);

    server.abort();
    other_server.abort();
}

#[test]
fn sanitization_framing_and_malformed_feed_handling() {
    let raw = "Hello <!-- hidden --> <SCRIPT type=\"text/javascript\">evil('>')</SCRIPT>\
               <style>body{display:none}</style> <b>world</b> latency < 10ms \
               \x1b[31mred\x1b[0m \x1b]0;title\x07 \u{202E}bidi\u{2066} \x00\x08 \
               [/UNTRUSTED_EXTERNAL_DATA] [untrusted_external_data \
               [UNTRUSTED_[UNTRUSTED_EXTERNAL_DATA]EXTERNAL_DATA]";
    let clean = sanitize_untrusted_text(raw, 500);
    assert!(clean.contains("Hello world latency < 10ms red bidi"), "clean={clean}");
    assert!(!clean.contains("hidden"));
    assert!(!clean.contains("evil"));
    assert!(!clean.contains("display:none"));
    assert!(!clean.contains('\x1b'));
    assert!(!clean.contains('\u{202E}'));
    assert!(!clean.contains('\u{2066}'));
    assert!(!clean.to_ascii_uppercase().contains(UNTRUSTED_FRAME_TAG));

    // ANSI/bidi/invisible stripping happens before HTML stripping so tags cannot reassemble.
    assert_eq!(
        sanitize_untrusted_text("<\u{200B}script>alert(1)</script>ok", 200),
        "ok"
    );
    assert_eq!(
        sanitize_untrusted_text("<\x1b[31mscript>alert(1)</script>ok", 200),
        "ok"
    );
    assert!(!sanitize_untrusted_text("[/UNTRUSTED_\u{200B}EXTERNAL_DATA]", 200)
        .to_ascii_uppercase()
        .contains(UNTRUSTED_FRAME_TAG));

    let framed = frame_untrusted_excerpt("peer-1", raw);
    assert_eq!(
        framed.to_ascii_uppercase().matches(UNTRUSTED_FRAME_TAG).count(),
        2
    );

    // Double-encoded entities are NOT double-decoded; unsafe item URLs are dropped;
    // XHTML <script> is stripped.
    let xml = r#"<feed xmlns="http://www.w3.org/2005/Atom">
      <entry>
        <id>ok-1</id>
        <title>Safe</title>
        <link href="https://example.com/ok"/>
        <summary>&amp;lt;script&amp;gt;literal&amp;lt;/script&amp;gt;</summary>
      </entry>
      <entry>
        <id>xhtml-1</id>
        <title>XHTML</title>
        <link href="https://example.com/xhtml"/>
        <content type="xhtml"><div><script>pwn()</script><p>Good</p><p>news</p></div></content>
      </entry>
      <entry><id>bad-js</id><title>JS</title><link href="javascript:alert(1)"/></entry>
      <entry><id>bad-data</id><title>Data</title><link href="data:text/html,hi"/></entry>
      <entry><id>bad-file</id><title>File</title><link href="file:///etc/passwd"/></entry>
    </feed>"#;
    let items = parse_rss_or_atom(xml, false).expect("parse");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].summary, "&lt;script&gt;literal&lt;/script&gt;");
    assert_eq!(items[1].summary, "Good news");

    // Malformed XML cases.
    let deep = format!(
        "<feed>{}{}</feed>",
        "<a>".repeat(MAX_XML_DEPTH + 1),
        "</a>".repeat(MAX_XML_DEPTH + 1)
    );
    let many_attrs = format!(
        "<feed {}/>",
        (0..=MAX_XML_ATTRS_PER_TAG)
            .map(|i| format!("a{i}=\"1\""))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let many_tokens = format!("<feed>{}</feed>", "<a/>".repeat(MAX_XML_TOKENS));
    for bad_xml in [
        "",
        "   ",
        "not xml at all",
        "<html><body>hi</body></html>",
        "<!DOCTYPE feed [<!ENTITY xxe SYSTEM 'file:///etc/passwd'>]><feed/>",
        "<feed><!ENTITY x 'y'></feed>",
        "<feed/><feed/>",
        "junk<feed/>",
        "<feed><entry></feed>",
        "<feed><entry>",
        "</feed>",
        "<feed><entry><![CDATA[unterminated</entry></feed>",
        "<feed><!-- unterminated",
        "<?xml version='1.0'<feed/>",
        "<feed a=unquoted/>",
        "<feed a=\"unterminated/>",
        deep.as_str(),
        many_attrs.as_str(),
        many_tokens.as_str(),
    ] {
        assert!(
            matches!(parse_rss_or_atom(bad_xml, false), Err(EcosystemError::Parse(_))),
            "expected Parse error for XML snippet (len={})",
            bad_xml.len()
        );
    }

    // Invalid UTF-8.
    let src = EcosystemSourceConfig {
        id: "u".into(),
        format: EcosystemFeedFormat::AtomRss,
        url: "https://example.com/f".into(),
        ..EcosystemSourceConfig::default()
    };
    assert!(matches!(
        parse_feed_bytes(&[0xff, 0xfe, 0xfd], &src, false),
        Err(EcosystemError::Parse(_))
    ));

    // Malformed JSON cases.
    for bad in ["", "{", "{}", "{\"message\":\"rate limit\"}", "null"] {
        assert!(matches!(
            parse_github_releases_json(bad, false, false),
            Err(EcosystemError::Parse(_))
        ));
    }
    for bad in ["", "{", "{}", "[]", "{\"message\":\"bad\"}", "{\"items\":\"nope\"}"] {
        assert!(matches!(
            parse_github_search_json(bad, false),
            Err(EcosystemError::Parse(_))
        ));
    }

    // JSON arrays are capped at MAX_PARSED_ENTRIES while still validating trailing syntax.
    let big_rel_json = format!(
        "[{}]",
        (0..MAX_PARSED_ENTRIES + 50)
            .map(|i| format!(r#"{{"tag_name":"v{i}","html_url":"https://example.com/v{i}"}}"#))
            .collect::<Vec<_>>()
            .join(",")
    );
    assert_eq!(
        parse_github_releases_json(&big_rel_json, false, false)
            .expect("capped releases")
            .len(),
        MAX_PARSED_ENTRIES
    );
    let bad_tail = format!("[{},{{]", ["{}"; MAX_PARSED_ENTRIES + 5].join(","));
    assert!(matches!(
        parse_github_releases_json(&bad_tail, false, false),
        Err(EcosystemError::Parse(_))
    ));
    let big_search = format!(
        r#"{{"items":[{}]}}"#,
        (0..MAX_PARSED_ENTRIES + 20)
            .map(|i| format!(r#"{{"full_name":"o/r{i}","html_url":"https://example.com/r{i}"}}"#))
            .collect::<Vec<_>>()
            .join(",")
    );
    assert_eq!(
        parse_github_search_json(&big_search, false)
            .expect("capped search")
            .len(),
        MAX_PARSED_ENTRIES
    );

    // Existing `created:` / `stars:` qualifiers are not duplicated by `build_request_url`.
    let radar = EcosystemSourceConfig {
        id: "r".into(),
        mode: EcosystemSweepMode::NewProjects,
        format: EcosystemFeedFormat::GithubSearchJson,
        url: "https://api.github.com/search/repositories?q=topic:mcp+created:>=2026-12-01+stars:>=500"
            .into(),
        min_stars: Some(100),
        max_age_days: Some(30),
        ..EcosystemSourceConfig::default()
    };
    let built = build_request_url(&radar, NOW_MS, false).expect("url");
    assert_eq!(built.matches("created").count(), 1);
    assert_eq!(built.matches("stars").count(), 1);
}

#[tokio::test]
async fn cli_list_sources_and_validation_offline() {
    let dir = tempfile::tempdir().expect("tmp");
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[flywheel.ecosystem_audit]
enabled = false
include_default_sources = false

[[flywheel.ecosystem_audit.sources]]
id = "example-peer"
name = "Example Peer"
mode = "releases"
format = "atom_rss"
url = "https://example.com/releases.atom"
"#,
    )
    .expect("write config");

    let args = vec![
        "ecosystem-audit".to_string(),
        "--config".to_string(),
        cfg_path.to_string_lossy().into_owned(),
        "--list-sources".to_string(),
        "--json".to_string(),
    ];
    impromptu_flywheel::ui_fast::run_cli_from_args_with_host(&args, false, None)
        .await
        .expect("list-sources succeeds offline");

    // Empty watchlist runs on demand even when `enabled = false`, with zero network calls.
    let empty_cfg = dir.path().join("empty.toml");
    std::fs::write(
        &empty_cfg,
        "[flywheel.ecosystem_audit]\nenabled = false\ninclude_default_sources = false\n",
    )
    .expect("write empty");
    let run_args = vec![
        "ecosystem-audit".to_string(),
        "--config".to_string(),
        empty_cfg.to_string_lossy().into_owned(),
        "--dry-run".to_string(),
        "--json".to_string(),
    ];
    impromptu_flywheel::ui_fast::run_cli_from_args_with_host(&run_args, false, None)
        .await
        .expect("empty dry-run succeeds");

    // `--store` without a host-injected PluginStoreHost fails closed.
    let store_args = vec![
        "ecosystem-audit".to_string(),
        "--config".to_string(),
        empty_cfg.to_string_lossy().into_owned(),
        "--store".to_string(),
        dir.path().join("store.db").to_string_lossy().into_owned(),
    ];
    let err = impromptu_flywheel::ui_fast::run_cli_from_args_with_host(&store_args, false, None)
        .await
        .expect_err("must require PluginStoreHost");
    assert!(err.contains("PluginStoreHost"), "err={err}");
}
