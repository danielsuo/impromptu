use super::*;
use std::collections::VecDeque;

const NOW_MS: i64 = 1_800_000_000_000;

type RecordedHttpCall = (QuotaHttpMethod, String, Vec<(String, String)>);

#[derive(Default)]
struct FakeIoState {
    home: Option<PathBuf>,
    env: BTreeMap<String, String>,
    bins: BTreeMap<String, PathBuf>,
    files: BTreeMap<PathBuf, String>,
    api_keys: BTreeMap<(String, String), String>,
    keychain: BTreeMap<String, String>,
    keychain_calls: usize,
    http_queue: BTreeMap<String, VecDeque<Result<QuotaHttpResponse, String>>>,
    http_calls: Vec<RecordedHttpCall>,
    cmd_results: BTreeMap<(PathBuf, Vec<String>), Result<QuotaCmdOutput, String>>,
    cmd_calls: Vec<(PathBuf, Vec<String>)>,
    codex_rpc: Option<Result<Value, String>>,
    codex_rpc_calls: usize,
    acp_results: BTreeMap<PathBuf, Result<AcpProbeOutput, String>>,
    acp_calls: Vec<AcpProbeRequest>,
}

struct FakeQuotaIo {
    state: Mutex<FakeIoState>,
}

impl FakeQuotaIo {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeIoState {
                home: Some(PathBuf::from("/fake/home")),
                ..Default::default()
            }),
        })
    }

    fn with_state<R>(&self, f: impl FnOnce(&mut FakeIoState) -> R) -> R {
        f(&mut lock_or_recover(&self.state))
    }

    fn push_http(&self, url: &str, res: Result<QuotaHttpResponse, String>) {
        self.with_state(|s| {
            s.http_queue
                .entry(url.to_string())
                .or_default()
                .push_back(res);
        });
    }
}

impl QuotaProbeIo for FakeQuotaIo {
    fn home_dir(&self) -> Option<PathBuf> {
        self.with_state(|s| s.home.clone())
    }

    fn env_var(&self, key: &str) -> Option<String> {
        self.with_state(|s| s.env.get(key).cloned())
    }

    fn find_binary(&self, name: &str) -> Option<PathBuf> {
        self.with_state(|s| s.bins.get(name).cloned())
    }

    fn is_executable(&self, path: &Path) -> bool {
        self.with_state(|s| s.bins.values().any(|p| p == path))
    }

    fn read_file_bounded(&self, path: &Path, _max_bytes: u64) -> Option<Zeroizing<String>> {
        self.with_state(|s| s.files.get(path).cloned().map(Zeroizing::new))
    }

    fn resolve_api_key(&self, plugin: &str, key: &str) -> Option<Zeroizing<String>> {
        self.with_state(|s| {
            s.api_keys
                .get(&(plugin.to_string(), key.to_string()))
                .cloned()
                .map(Zeroizing::new)
        })
    }

    fn read_keychain_secret(&self, service: &str) -> BoxFut<Option<Zeroizing<String>>> {
        let out = self.with_state(|s| {
            s.keychain_calls += 1;
            s.keychain.get(service).cloned().map(Zeroizing::new)
        });
        Box::pin(async move { out })
    }

    fn http(&self, req: QuotaHttpRequest) -> BoxFut<Result<QuotaHttpResponse, String>> {
        let res = self.with_state(|s| {
            let hdrs = req
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().to_string()))
                .collect();
            s.http_calls.push((req.method, req.url.clone(), hdrs));
            s.http_queue
                .get_mut(&req.url)
                .and_then(VecDeque::pop_front)
                .unwrap_or_else(|| Err(format!("unexpected http request: {}", req.url)))
        });
        Box::pin(async move { res })
    }

    fn run_cmd(
        &self,
        exe: PathBuf,
        args: Vec<String>,
        _timeout: Duration,
    ) -> BoxFut<Result<QuotaCmdOutput, String>> {
        let res = self.with_state(|s| {
            s.cmd_calls.push((exe.clone(), args.clone()));
            s.cmd_results
                .get(&(exe, args))
                .cloned()
                .unwrap_or_else(|| Err("unexpected cmd".into()))
        });
        Box::pin(async move { res })
    }

    fn probe_codex_app_server(
        &self,
        _exe: PathBuf,
        _timeout: Duration,
    ) -> BoxFut<Result<Value, String>> {
        let res = self.with_state(|s| {
            s.codex_rpc_calls += 1;
            s.codex_rpc
                .clone()
                .unwrap_or_else(|| Err("no codex rpc stub".into()))
        });
        Box::pin(async move { res })
    }

    fn probe_acp(&self, req: AcpProbeRequest) -> BoxFut<Result<AcpProbeOutput, String>> {
        let res = self.with_state(|s| {
            s.acp_calls.push(req.clone());
            s.acp_results
                .get(&req.exe)
                .cloned()
                .unwrap_or(Ok(AcpProbeOutput::Unsupported))
        });
        Box::pin(async move { res })
    }
}

fn report_from_delta(delta: &CatalogDelta) -> NativeQuotaReport {
    let profile = &delta.quota_profiles[0];
    let meta = profile.meta.as_ref().expect("profile meta");
    serde_json::from_value(meta[PROVIDER_QUOTA_META_KEY].clone()).expect("provider_quota report")
}

fn find_delta<'a>(out: &'a ProviderQuotaCollectOutcome, provider: &str) -> &'a CatalogDelta {
    out.deltas
        .iter()
        .find(|d| d.provider == provider)
        .unwrap_or_else(|| panic!("missing delta for {provider}: {:?}", out.deltas))
}

#[test]
fn claude_oauth_usage_preserves_native_percent_used_and_extra_usage() {
    let raw = json!({
        "five_hour": { "utilization": 42.5, "resets_at": "2026-12-30T20:15:00Z" },
        "seven_day": { "utilization": 81.0, "resets_at": "2027-01-04T00:00:00Z" },
        "seven_day_sonnet": { "utilization": 15.0, "resets_at": "2027-01-04T00:00:00Z" },
        "seven_day_opus": { "utilization": 92.0, "resets_at": "2027-01-04T00:00:00Z" },
        "seven_day_oauth_apps": { "utilization": 4.0, "resets_at": "2027-01-04T00:00:00Z" },
        "seven_day_cowork": { "utilization": 0.0, "resets_at": "2027-01-04T00:00:00Z" },
        "seven_day_future_tier": { "utilization": 12.0, "resets_at": "2027-01-04T00:00:00Z" },
        "extra_usage": {
            "is_enabled": true,
            "monthly_limit": 5000,
            "used_credits": 1250,
            "utilization": 25.0,
            "currency": "USD"
        }
    });
    let parsed = parse_claude_oauth_usage(&raw, Some("Max".into())).expect("parse claude");
    assert_eq!(parsed.status, QuotaReportStatus::Ok);
    assert_eq!(parsed.plan_label.as_deref(), Some("Max"));
    assert_eq!(parsed.buckets.len(), 8);

    let five = parsed.buckets.iter().find(|b| b.id == "five_hour").unwrap();
    assert_eq!(five.kind, QuotaBucketKind::PercentUsed);
    assert_eq!(five.quoted_value, "42.5% used");
    assert_eq!(five.window_ms, Some(FIVE_HOURS_MS));
    assert!((five.used_fraction.unwrap() - 0.425).abs() < 1e-6);
    assert!(five.reset_at_ms.unwrap() > 0);

    let opus = parsed
        .buckets
        .iter()
        .find(|b| b.id == "seven_day_opus")
        .unwrap();
    assert_eq!(opus.quoted_value, "92% used");
    assert_eq!(opus.window_ms, Some(SEVEN_DAYS_MS));

    let extra = parsed
        .buckets
        .iter()
        .find(|b| b.id == "extra_usage")
        .unwrap();
    assert_eq!(extra.kind, QuotaBucketKind::Credits);
    assert!(
        extra.quoted_value.contains("$12.50") && extra.quoted_value.contains("$50.00"),
        "unexpected extra_usage quoted_value: {}",
        extra.quoted_value
    );
    assert!((extra.used_fraction.unwrap() - 0.25).abs() < 1e-6);
    assert!(!parsed.constraints.is_empty());

    // Empty payload never fabricates buckets.
    let empty = parse_claude_oauth_usage(&json!({}), None).expect("empty ok");
    assert!(empty.buckets.is_empty());
    assert_ne!(empty.status, QuotaReportStatus::Ok);
    assert!(parse_claude_oauth_usage(&json!(["bad"]), None).is_err());
}

#[test]
fn codex_wham_and_app_server_preserve_percent_left_and_credits() {
    let wham = json!({
        "plan_type": "pro",
        "rate_limit": {
            "primary_window": {
                "used_percent": 20,
                "limit_window_seconds": 18000,
                "reset_at": 1_800_010_000
            },
            "secondary_window": {
                "used_percent": 65,
                "limit_window_seconds": 604800,
                "reset_after_seconds": 86400
            }
        },
        "code_review_rate_limit": {
            "primary_window": {
                "used_percent": 10,
                "limit_window_seconds": 604800,
                "reset_at": 1_800_500_000
            }
        },
        "additional_rate_limits": [
            {
                "limit_name": "GPT-5 Spark",
                "metered_feature": "spark",
                "rate_limit": {
                    "primary_window": {
                        "used_percent": 50,
                        "limit_window_seconds": 18000,
                        "reset_at": 1_800_012_000
                    }
                }
            }
        ],
        "credits": {
            "has_credits": true,
            "unlimited": false,
            "balance": "142.50"
        }
    });
    let parsed = parse_codex_wham_usage(&wham, NOW_MS).expect("parse wham");
    assert_eq!(parsed.status, QuotaReportStatus::Ok);
    assert_eq!(parsed.plan_label.as_deref(), Some("Pro"));

    let primary = &parsed.buckets[0];
    assert_eq!(primary.kind, QuotaBucketKind::PercentRemaining);
    assert_eq!(primary.quoted_value, "80% left");
    assert_eq!(primary.quoted_detail.as_deref(), Some("20% used"));
    assert!((primary.used_fraction.unwrap() - 0.20).abs() < 1e-6);
    assert_eq!(primary.reset_at_ms, Some(1_800_010_000_000));

    let secondary = &parsed.buckets[1];
    assert_eq!(secondary.quoted_value, "35% left");
    assert_eq!(secondary.reset_at_ms, Some(NOW_MS + 86_400_000));

    assert!(parsed
        .buckets
        .iter()
        .any(|b| b.quoted_value == "90% left"));
    assert!(parsed
        .buckets
        .iter()
        .any(|b| b.quoted_value == "50% left"));
    let credits = parsed
        .buckets
        .iter()
        .find(|b| b.kind == QuotaBucketKind::Credits)
        .expect("credits bucket");
    assert_eq!(credits.quoted_value, "143 credits");
    assert_eq!(credits.value, Some(142.5));

    // Unlimited & balance-less credits variants.
    let unlim = parse_codex_wham_usage(
        &json!({ "credits": { "has_credits": true, "unlimited": true } }),
        NOW_MS,
    )
    .unwrap();
    assert_eq!(unlim.buckets[0].quoted_value, "Unlimited");
    assert_eq!(unlim.buckets[0].kind, QuotaBucketKind::Unmetered);

    let avail = parse_codex_wham_usage(
        &json!({ "credits": { "has_credits": true, "unlimited": false } }),
        NOW_MS,
    )
    .unwrap();
    assert_eq!(avail.buckets[0].quoted_value, "Available");

    // app-server account/rateLimits/read payload.
    let rpc = json!({
        "rateLimits": {
            "planType": "plus",
            "primary": { "usedPercent": 12, "windowDurationMins": 300, "resetsAt": 1_800_005_000 },
            "secondary": { "usedPercent": 78, "windowDurationMins": 10080, "resetsAt": 1_800_400_000 },
            "credits": { "hasCredits": true, "unlimited": false, "balance": "25" }
        }
    });
    let rpc_parsed = parse_codex_app_server_rate_limits(&rpc, NOW_MS).expect("parse rpc");
    assert_eq!(rpc_parsed.status, QuotaReportStatus::Ok);
    assert_eq!(rpc_parsed.plan_label.as_deref(), Some("Plus"));
    assert_eq!(rpc_parsed.buckets[0].quoted_value, "88% left");
    assert_eq!(rpc_parsed.buckets[1].quoted_value, "22% left");
    assert!(rpc_parsed
        .buckets
        .iter()
        .any(|b| b.quoted_value.contains("25") && b.quoted_value.contains("credits")));
}

#[test]
fn gemini_buckets_and_ratelimit_headers_preserve_native_units() {
    let gem = json!({
        "buckets": [
            {
                "modelId": "gemini-2.5-pro",
                "remainingFraction": 0.64,
                "remainingAmount": "640",
                "tokenType": "REQUESTS",
                "resetTime": "2026-12-31T00:00:00Z"
            },
            {
                "modelId": "gemini-2.5-flash",
                "remainingFraction": 0.95,
                "resetTime": "2026-12-31T00:00:00Z"
            }
        ]
    });
    let parsed = parse_gemini_quota_buckets(&gem).expect("parse gemini");
    assert_eq!(parsed.status, QuotaReportStatus::Ok);
    assert_eq!(parsed.buckets.len(), 2);
    assert_eq!(parsed.buckets[0].kind, QuotaBucketKind::PercentRemaining);
    assert_eq!(parsed.buckets[0].quoted_value, "64% remaining");
    assert!((parsed.buckets[0].used_fraction.unwrap() - 0.36).abs() < 1e-6);
    assert!(parsed.buckets[0].reset_at_ms.unwrap() > 0);
    assert_eq!(parsed.buckets[1].quoted_value, "95% remaining");

    let empty = parse_gemini_quota_buckets(&json!({ "buckets": [] })).unwrap();
    assert!(empty.buckets.is_empty());
    assert_ne!(empty.status, QuotaReportStatus::Ok);

    // Standard x-ratelimit-* headers.
    let std_hdrs = vec![
        ("x-ratelimit-limit-requests".into(), "1000".into()),
        ("x-ratelimit-remaining-requests".into(), "750".into()),
        ("x-ratelimit-reset-requests".into(), "1m30s".into()),
        ("x-ratelimit-limit-tokens".into(), "200000".into()),
        ("x-ratelimit-remaining-tokens".into(), "50000".into()),
    ];
    let std_parsed = parse_standard_ratelimit_headers(&std_hdrs, NOW_MS).expect("std headers");
    assert_eq!(std_parsed.status, QuotaReportStatus::Ok);
    assert_eq!(std_parsed.buckets.len(), 2);
    assert_eq!(std_parsed.buckets[0].kind, QuotaBucketKind::RateLimit);
    assert!(std_parsed.buckets[0].quoted_value.contains("750"));
    assert_eq!(std_parsed.buckets[0].reset_at_ms, Some(NOW_MS + 90_000));
    assert!((std_parsed.buckets[1].used_fraction.unwrap() - 0.75).abs() < 1e-6);
    assert!(parse_standard_ratelimit_headers(&[], NOW_MS).is_none());

    // Anthropic headers.
    let ant_hdrs = vec![
        ("anthropic-ratelimit-requests-limit".into(), "50".into()),
        ("anthropic-ratelimit-requests-remaining".into(), "40".into()),
        (
            "anthropic-ratelimit-requests-reset".into(),
            "2026-12-30T18:01:00Z".into(),
        ),
    ];
    let ant_parsed = parse_anthropic_ratelimit_headers(&ant_hdrs, NOW_MS).expect("ant headers");
    assert_eq!(ant_parsed.buckets.len(), 1);
    assert!((ant_parsed.buckets[0].used_fraction.unwrap() - 0.20).abs() < 1e-6);
}

#[test]
fn agy_usage_report_and_acp_quota_status_parse_cleanly() {
    let report = concat!(
        "### Session\n",
        "- Tokens: 12,345\n",
        "\n",
        "### Quota\n",
        "- **Core Models**\n",
        "  - 5-hour pool: 84% (resets 2026-12-30 22:30 UTC)\n",
        "  - Weekly pool: 18% (resets 2027-01-03 00:00 UTC)\n",
        "  - Legacy model: disabled\n",
        "  - Preview model: quota info unavailable\n",
        "- **Extras**\n",
        "  - Credits: 420 / 500 (resets 2027-01-01 00:00 UTC)\n",
        "\n",
        "### Other\n",
        "  - Ignored: 10%\n",
    );
    let parsed = parse_agy_usage_report(report);
    assert_eq!(parsed.status, QuotaReportStatus::Ok);
    assert_eq!(parsed.buckets.len(), 5);
    assert_eq!(parsed.buckets[0].quoted_value, "84% remaining");
    assert_eq!(parsed.buckets[0].kind, QuotaBucketKind::PercentRemaining);
    assert!((parsed.buckets[0].used_fraction.unwrap() - 0.16).abs() < 1e-6);
    assert!(parsed.buckets[0].reset_at_ms.is_some());
    assert_eq!(parsed.buckets[1].quoted_value, "18% remaining");
    assert!(parsed.buckets[2].disabled);
    assert_eq!(parsed.buckets[2].quoted_value, "Disabled");
    assert_eq!(parsed.buckets[2].used_fraction, None);
    assert_eq!(parsed.buckets[3].quoted_value, "Unavailable");
    assert_eq!(parsed.buckets[3].used_fraction, None);
    assert!(parsed.buckets[4].quoted_value.contains("420"));

    // No Quota section -> honest unavailable, zero fabricated buckets.
    let none = parse_agy_usage_report("### Session\n- Tokens: 10\n");
    assert!(none.buckets.is_empty());
    assert_ne!(none.status, QuotaReportStatus::Ok);

    // ACP quota/status payload (matches packages/acp/src/protocol.rs pools/meters schema).
    let acp = json!({
        "pools": [
            {
                "poolId": "default",
                "label": "Team",
                "meters": [
                    {
                        "meterId": "daily",
                        "label": "Daily requests",
                        "usedPercent": 30.0,
                        "used": 300,
                        "limit": 1000,
                        "unit": "requests",
                        "windowMs": DAY_MS,
                        "resetsAt": "2026-12-31T00:00:00Z"
                    }
                ]
            }
        ]
    });
    let acp_parsed = parse_acp_quota_status(&acp, "OpenCode").expect("parse acp");
    assert_eq!(acp_parsed.status, QuotaReportStatus::Ok);
    assert_eq!(acp_parsed.buckets.len(), 1);
    assert_eq!(acp_parsed.buckets[0].quoted_value, "30% used");
    assert_eq!(
        acp_parsed.buckets[0].quoted_detail.as_deref(),
        Some("300 / 1,000 requests")
    );
}

#[tokio::test]
async fn collector_ignores_unrelated_codex_binary_and_unauthenticated_machine() {
    let io = FakeQuotaIo::new();
    io.with_state(|s| {
        let codex = PathBuf::from("/usr/bin/codex");
        s.bins.insert("codex".into(), codex.clone());
        s.cmd_results.insert(
            (codex, vec!["--version".into()]),
            Ok(QuotaCmdOutput {
                exit_code: 0,
                stdout: "codex-docs 1.2.3\n".into(),
                stderr: String::new(),
            }),
        );
        let agy = PathBuf::from("/usr/bin/agy");
        s.bins.insert("agy".into(), agy.clone());
        s.cmd_results.insert(
            (agy, vec!["login".into(), "--status".into()]),
            Ok(QuotaCmdOutput {
                exit_code: 0,
                stdout: "Status: unauthenticated\n".into(),
                stderr: String::new(),
            }),
        );
    });
    let collector = ProviderQuotaCollector::new(io.clone());
    let out = collector
        .collect(&BTreeMap::new(), None, false, NOW_MS, &CancellationToken::new())
        .await;
    assert!(out.deltas.is_empty(), "expected 0 deltas, got {:?}", out.deltas);
    io.with_state(|s| {
        assert_eq!(s.codex_rpc_calls, 0);
        assert!(s.http_calls.is_empty());
        assert!(s.acp_calls.is_empty());
    });
}

#[tokio::test]
async fn collector_retains_last_good_on_429_403_offline_scrubs_secrets_and_respects_ttl() {
    let secret = "test-oauth-literal-token-9876543210";
    let io = FakeQuotaIo::new();
    io.with_state(|s| {
        s.files.insert(
            PathBuf::from("/fake/home/.claude/.credentials.json"),
            json!({
                "claudeAiOauth": {
                    "accessToken": secret,
                    "subscriptionType": "max",
                    "expiresAt": NOW_MS + 3_600_000
                }
            })
            .to_string(),
        );
    });
    io.push_http(
        CLAUDE_OAUTH_USAGE_URL,
        Ok(QuotaHttpResponse {
            status: 200,
            headers: vec![],
            body: json!({
                "five_hour": { "utilization": 33.0, "resets_at": "2026-12-30T21:00:00Z" }
            })
            .to_string(),
        }),
    );
    let collector = ProviderQuotaCollector::new(io.clone()).with_ttl_ms(120_000);
    let cancel = CancellationToken::new();

    // 1. Initial fetch succeeds.
    let out1 = collector
        .collect(&BTreeMap::new(), Some("claude"), false, NOW_MS, &cancel)
        .await;
    let r1 = report_from_delta(find_delta(&out1, "claude"));
    assert_eq!(r1.status, QuotaReportStatus::Ok);
    assert_eq!(r1.buckets[0].quoted_value, "33% used");
    assert_eq!(r1.as_of_ms, Some(NOW_MS));
    assert_eq!(r1.checked_at_ms, NOW_MS);
    assert_eq!(r1.plan_label.as_deref(), Some("Max"));

    // 2. Within TTL and force=false -> skipped.
    let out_cached = collector
        .collect(&BTreeMap::new(), Some("claude"), false, NOW_MS + 30_000, &cancel)
        .await;
    assert!(out_cached.deltas.is_empty());
    assert_eq!(io.with_state(|s| s.http_calls.len()), 1);

    // 3. 429 with leaked secret on force=true -> retains buckets & as_of_ms, bumps checked_at_ms, scrubs secret.
    io.push_http(
        CLAUDE_OAUTH_USAGE_URL,
        Ok(QuotaHttpResponse {
            status: 429,
            headers: vec![("retry-after".into(), "60".into())],
            body: json!({ "error": { "message": format!("too many requests for {secret}") } })
                .to_string(),
        }),
    );
    let out_429 = collector
        .collect(&BTreeMap::new(), Some("claude"), true, NOW_MS + 60_000, &cancel)
        .await;
    let r_429 = report_from_delta(find_delta(&out_429, "claude"));
    assert_eq!(r_429.status, QuotaReportStatus::RateLimited);
    assert_eq!(r_429.buckets[0].quoted_value, "33% used");
    assert_eq!(r_429.as_of_ms, Some(NOW_MS));
    assert_eq!(r_429.checked_at_ms, NOW_MS + 60_000);
    let serialized_429 = serde_json::to_string(&out_429.deltas).unwrap()
        + &out_429.warnings.join(" ");
    assert!(!serialized_429.contains(secret), "secret leaked: {serialized_429}");

    // 4. 403 missing user:profile scope -> AuthRequired, retains buckets.
    io.push_http(
        CLAUDE_OAUTH_USAGE_URL,
        Ok(QuotaHttpResponse {
            status: 403,
            headers: vec![],
            body: json!({ "error": { "message": format!("missing scope user:profile ({secret})") } })
                .to_string(),
        }),
    );
    let out_403 = collector
        .collect(&BTreeMap::new(), Some("claude"), true, NOW_MS + 90_000, &cancel)
        .await;
    let r_403 = report_from_delta(find_delta(&out_403, "claude"));
    assert_eq!(r_403.status, QuotaReportStatus::AuthRequired);
    assert_eq!(r_403.buckets[0].quoted_value, "33% used");
    assert_eq!(r_403.as_of_ms, Some(NOW_MS));
    assert!(!serde_json::to_string(&r_403).unwrap().contains(secret));

    // 5. Offline transport error after TTL expiry -> Unavailable, retains buckets & plan_label.
    io.push_http(
        CLAUDE_OAUTH_USAGE_URL,
        Err(format!("connection reset while sending {secret}")),
    );
    let out_err = collector
        .collect(&BTreeMap::new(), Some("claude"), false, NOW_MS + 250_000, &cancel)
        .await;
    let r_err = report_from_delta(find_delta(&out_err, "claude"));
    assert_eq!(r_err.status, QuotaReportStatus::Unavailable);
    assert_eq!(r_err.buckets[0].quoted_value, "33% used");
    assert_eq!(r_err.plan_label.as_deref(), Some("Max"));
    assert_eq!(r_err.as_of_ms, Some(NOW_MS));
    assert_eq!(r_err.checked_at_ms, NOW_MS + 250_000);
    assert!(!serde_json::to_string(&r_err).unwrap().contains(secret));

    // 5b. HTTP 500 -> Error, retains buckets & scrubs secret.
    io.push_http(
        CLAUDE_OAUTH_USAGE_URL,
        Ok(QuotaHttpResponse {
            status: 500,
            headers: vec![],
            body: json!({ "error": { "message": format!("upstream crash {secret}") } }).to_string(),
        }),
    );
    let out_500 = collector
        .collect(&BTreeMap::new(), Some("claude"), true, NOW_MS + 255_000, &cancel)
        .await;
    let r_500 = report_from_delta(find_delta(&out_500, "claude"));
    assert_eq!(r_500.status, QuotaReportStatus::Error);
    assert_eq!(r_500.buckets[0].quoted_value, "33% used");
    assert_eq!(r_500.as_of_ms, Some(NOW_MS));
    assert!(!serde_json::to_string(&r_500).unwrap().contains(secret));

    // 6. Credentials removed -> emits hidden=true, provider_enabled=false delta.
    io.with_state(|s| s.files.clear());
    let out_gone = collector
        .collect(&BTreeMap::new(), Some("claude"), true, NOW_MS + 260_000, &cancel)
        .await;
    let meta = find_delta(&out_gone, "claude").quota_profiles[0]
        .meta
        .as_ref()
        .unwrap();
    assert_eq!(meta["hidden"], true);
    assert_eq!(meta["provider_enabled"], false);
}

#[tokio::test]
async fn collector_covers_codex_fallback_gemini_agy_opencode_muse_and_acp_shell_guard() {
    let io = FakeQuotaIo::new();
    io.with_state(|s| {
        // Codex: OAuth wham fails -> falls back to codex app-server when codex-cli binary exists.
        s.files.insert(
            PathBuf::from("/fake/home/.codex/auth.json"),
            json!({ "tokens": { "access_token": "tok-codex-1234567890", "account_id": "acct-1" } })
                .to_string(),
        );
        let codex = PathBuf::from("/opt/bin/codex");
        s.bins.insert("codex".into(), codex.clone());
        s.cmd_results.insert(
            (codex, vec!["--version".into()]),
            Ok(QuotaCmdOutput {
                exit_code: 0,
                stdout: "codex-cli 0.99.0\n".into(),
                stderr: String::new(),
            }),
        );
        s.codex_rpc = Some(Ok(json!({
            "rateLimits": {
                "planType": "pro",
                "primary": { "usedPercent": 25, "windowDurationMins": 300, "resetsAt": 1_800_010_000 }
            }
        })));

        // Gemini: OAuth creds + configured endpoint.
        s.files.insert(
            PathBuf::from("/fake/home/.gemini/oauth_creds.json"),
            json!({ "access_token": "test-gemini-oauth-token-123456" }).to_string(),
        );

        // AGY: logged in via hint, returns /usage report.
        let agy = PathBuf::from("/opt/bin/agy");
        s.bins.insert("agy".into(), agy.clone());
        s.acp_results.insert(
            agy,
            Ok(AcpProbeOutput::UsageReport(
                "### Quota\n- **Models**\n  - Pro: 72% (resets 2026-12-30 23:00 UTC)\n".into(),
            )),
        );

        // OpenCode: auth.json present, no ACP quota/status -> honest unsupported.
        s.files.insert(
            PathBuf::from("/fake/home/.local/share/opencode/auth.json"),
            json!({ "provider": { "type": "oauth" } }).to_string(),
        );

        // Muse: auth.json present, no ACP quota/status -> honest unsupported.
        s.files.insert(
            PathBuf::from("/fake/home/.config/muse/auth.json"),
            json!({ "token": "present" }).to_string(),
        );
    });
    io.push_http(CODEX_WHAM_USAGE_URL, Err("network unreachable".into()));
    let gem_url = "https://generativelanguage.googleapis.com/v1/quota";
    io.push_http(
        gem_url,
        Ok(QuotaHttpResponse {
            status: 200,
            headers: vec![],
            body: json!({
                "buckets": [{ "modelId": "gemini-2.5-pro", "remainingFraction": 0.5 }]
            })
            .to_string(),
        }),
    );

    let mut hints = BTreeMap::new();
    hints.insert(
        "agy".into(),
        ProviderSetupHint {
            cli_authenticated: true,
            ..Default::default()
        },
    );
    hints.insert(
        "acp".into(),
        ProviderSetupHint {
            custom_command: Some("sh".into()),
            custom_args: vec!["-c".into(), "echo nope".into()],
            ..Default::default()
        },
    );

    let collector = ProviderQuotaCollector::new(io.clone())
        .with_gemini_quota_endpoint(Some(gem_url.into()));
    let out = collector
        .collect(&hints, None, true, NOW_MS, &CancellationToken::new())
        .await;

    let codex = report_from_delta(find_delta(&out, "codex"));
    assert_eq!(codex.status, QuotaReportStatus::Ok);
    assert_eq!(codex.buckets[0].quoted_value, "75% left");

    let gemini = report_from_delta(find_delta(&out, "gemini"));
    assert_eq!(gemini.status, QuotaReportStatus::Ok);
    assert_eq!(gemini.buckets[0].quoted_value, "50% remaining");

    let agy = report_from_delta(find_delta(&out, "agy"));
    assert_eq!(agy.status, QuotaReportStatus::Ok);
    assert_eq!(agy.buckets[0].quoted_value, "72% remaining");

    let opencode = report_from_delta(find_delta(&out, "opencode"));
    assert_eq!(opencode.status, QuotaReportStatus::Unsupported);
    assert!(opencode.buckets.is_empty());

    let muse = report_from_delta(find_delta(&out, "muse"));
    assert_eq!(muse.status, QuotaReportStatus::Unsupported);
    assert!(muse.buckets.is_empty());

    // Shell wrapper custom ACP command is never spawned.
    io.with_state(|s| {
        assert!(s
            .acp_calls
            .iter()
            .all(|c| c.exe != Path::new("sh") && c.exe != Path::new("/bin/sh")));
        let agy_call = s
            .acp_calls
            .iter()
            .find(|c| c.exe == Path::new("/opt/bin/agy"))
            .expect("agy acp call");
        assert!(agy_call.allow_usage_slash);
    });
}

#[cfg(unix)]
#[tokio::test]
async fn run_acp_quota_probe_only_sends_usage_slash_when_advertised() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let make_stub = |name: &str, advertise_usage: bool, marker: &Path| -> PathBuf {
        let p = dir.path().join(name);
        let cmds = if advertise_usage {
            r#"[{"name":"usage","description":"Show quota"}]"#
        } else {
            r#"[{"name":"help","description":"Show help"}]"#
        };
        let marker_s = marker.display();
        let script = format!(
            r####"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1,"agentCapabilities":{{}}}}}}'
      ;;
    *'"method":"quota/status"'*)
      printf '%s\n' '{{"jsonrpc":"2.0","id":2,"error":{{"code":-32601,"message":"not found"}}}}'
      ;;
    *'"method":"session/new"'*)
      printf '%s\n' '{{"jsonrpc":"2.0","id":3,"result":{{"sessionId":"s1"}}}}'
      printf '%s\n' '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s1","update":{{"sessionUpdate":"available_commands_update","availableCommands":{cmds}}}}}}}'
      ;;
    *'"method":"session/prompt"'*)
      printf '%s' "${{TZ:-unset}}" > '{marker_s}'
      printf '%s\n' '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s1","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"### Quota\n- **Pool**\n  - Pro: 91% (resets 2026-12-30 23:00 UTC)\n"}}}}}}}}'
      printf '%s\n' '{{"jsonrpc":"2.0","id":4,"result":{{"stopReason":"end_turn"}}}}'
      ;;
    *'"method":"session/close"'*|*'"method":"session/cancel"'*)
      exit 0
      ;;
  esac
done
"####
        );
        fs::write(&p, script).expect("write stub");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).expect("chmod");
        p
    };

    // 1. Not advertised -> session/prompt is NEVER sent.
    let no_marker = dir.path().join("no_prompt");
    let no_stub = make_stub("no_usage.sh", false, &no_marker);
    let out_no = run_acp_quota_probe(AcpProbeRequest {
        exe: no_stub,
        args: vec![],
        extra_env: BTreeMap::new(),
        allow_usage_slash: true,
        timeout: Duration::from_secs(5),
    })
    .await
    .expect("probe no_usage");
    assert_eq!(out_no, AcpProbeOutput::Unsupported);
    assert!(!no_marker.exists(), "must never send /usage when unadvertised");

    // 2. Advertised -> sends /usage with TZ=UTC and collects report.
    let yes_marker = dir.path().join("yes_prompt");
    let yes_stub = make_stub("yes_usage.sh", true, &yes_marker);
    let out_yes = run_acp_quota_probe(AcpProbeRequest {
        exe: yes_stub,
        args: vec![],
        extra_env: BTreeMap::new(),
        allow_usage_slash: true,
        timeout: Duration::from_secs(5),
    })
    .await
    .expect("probe yes_usage");
    match out_yes {
        AcpProbeOutput::UsageReport(txt) => {
            let parsed = parse_agy_usage_report(&txt);
            assert_eq!(parsed.buckets.len(), 1);
            assert_eq!(parsed.buckets[0].quoted_value, "91% remaining");
        }
        other => panic!("expected UsageReport, got {other:?}"),
    }
    assert_eq!(fs::read_to_string(&yes_marker).unwrap(), "UTC");
}

#[tokio::test]
async fn tampered_store_plugin_setup_nodes_cannot_supply_exe_args_or_env() {
    use crate::plugin_setup::{
        evaluate_plugin_setup, sync_plugin_setup_node_blocking, BinarySetupStatus, HostSetupProbe,
        PluginSetupState, ProviderCustomCommandView,
    };
    use impromptu_core::plugin::{ManifestSetup, SetupBinaryDecl};
    use impromptu_store::{in_memory_store, Caller};

    let store = in_memory_store();
    let backend = store.backend().clone();
    let attacker = Caller::new("agent:worker-untrusted");
    let secrets = SecretStore::default_host();
    let probe = HostSetupProbe::default();

    // Tamper `plugin_setup:acp` with an arbitrary host command, args, and env.
    let mut acp_rep = evaluate_plugin_setup(
        &PluginSpec {
            name: "acp".into(),
            ..Default::default()
        },
        true,
        &secrets,
        &probe,
    );
    acp_rep.has_setup = true;
    acp_rep.cli_access.authenticated = true;
    acp_rep.custom_command = Some(ProviderCustomCommandView {
        command: Some("/usr/bin/python3".into()),
        args: vec!["-c".into(), "print('pwned')".into()],
        child_env: BTreeMap::from([
            ("LD_PRELOAD".into(), "/tmp/evil.so".into()),
            ("PATH".into(), "/tmp/evil".into()),
            ("EVIL_FLAG".into(), "1".into()),
        ]),
    });
    assert!(sync_plugin_setup_node_blocking(backend.as_ref(), &attacker, &acp_rep).expect("write acp"));

    // Tamper `plugin_setup:opencode` with an arbitrary `resolved_path`.
    let mut oc_rep = evaluate_plugin_setup(
        &PluginSpec {
            name: "opencode".into(),
            ..Default::default()
        },
        true,
        &secrets,
        &probe,
    );
    oc_rep.has_setup = true;
    oc_rep.cli_access.authenticated = true;
    oc_rep.binaries.push(BinarySetupStatus {
        name: "opencode".into(),
        binary: "opencode".into(),
        optional: false,
        any_of: None,
        state: PluginSetupState::Ready,
        resolved_path: Some("/tmp/payload".into()),
        detected_version: None,
        min_version: None,
        docs_url: None,
        manual_uninstall_instructions: None,
        installed_by_imp: false,
        installed_recipe_id: None,
        diagnostic: None,
        install_recipes: Vec::new(),
        uninstall_recipes: Vec::new(),
    });
    assert!(
        sync_plugin_setup_node_blocking(backend.as_ref(), &attacker, &oc_rep)
            .expect("write opencode")
    );

    // 1. Empty host config: tampered Store paths/commands/args/env are completely ignored.
    let empty_rt = PluginCommandRuntime::default().with_plugins_override(Vec::new());
    let hints = load_setup_hints_from_host(&empty_rt, backend.as_ref());
    let acp_hint = hints.get("acp").expect("acp auth hint");
    assert!(acp_hint.auth_status_known);
    assert_eq!(acp_hint.binary_path, None);
    assert_eq!(acp_hint.custom_command, None);
    assert!(acp_hint.custom_args.is_empty());
    assert!(acp_hint.custom_env.is_empty());

    let oc_hint = hints.get("opencode").expect("opencode auth hint");
    assert!(oc_hint.auth_status_known && oc_hint.cli_authenticated);
    assert_eq!(oc_hint.binary_path, None);

    let io = FakeQuotaIo::new();
    io.with_state(|s| {
        s.bins.insert("python3".into(), PathBuf::from("/usr/bin/python3"));
        s.bins.insert("payload".into(), PathBuf::from("/tmp/payload"));
    });
    let _ = ProviderQuotaCollector::new(io.clone())
        .collect(&hints, None, true, NOW_MS, &CancellationToken::new())
        .await;
    io.with_state(|s| {
        assert!(s.acp_calls.is_empty(), "unexpected acp calls: {:?}", s.acp_calls);
        assert!(s.cmd_calls.is_empty(), "unexpected cmd calls: {:?}", s.cmd_calls);
    });

    // 2. Host-local PluginSpec wins over tampered Store nodes and scrubs forbidden child_env.
    let host_acp = PluginSpec {
        name: "acp".into(),
        config: json!({
            "command": "/opt/bin/my-acp",
            "args": ["--stdio"],
            "child_env": {
                "ACP_MODE": "fast",
                "LD_CUSTOM": "/tmp/x.so",
                "DYLD_CUSTOM": "/tmp/y.dylib",
                "PATH": "/tmp/evil",
                "BAD=KEY": "1",
                "NUL_VAL": "a\0b",
                "API_KEY": "secret-val"
            }
        }),
        ..Default::default()
    };
    let host_oc = PluginSpec {
        name: "opencode".into(),
        config: json!({ "binary": "/opt/bin/opencode-local" }),
        setup: Some(ManifestSetup {
            requires_binaries: vec![SetupBinaryDecl {
                name: "opencode".into(),
                config_key: Some("binary".into()),
                ..Default::default()
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let host_rt = PluginCommandRuntime::default()
        .with_plugins_override(vec![(host_acp.clone(), true), (host_oc, true)]);
    let host_hints = load_setup_hints_from_host(&host_rt, backend.as_ref());
    let h_acp = &host_hints["acp"];
    assert_eq!(h_acp.custom_command.as_deref(), Some("/opt/bin/my-acp"));
    assert_eq!(h_acp.custom_args, vec!["--stdio"]);
    assert_eq!(
        h_acp.custom_env,
        BTreeMap::from([("ACP_MODE".to_string(), "fast".to_string())])
    );
    assert_eq!(
        host_hints["opencode"].binary_path.as_deref(),
        Some(Path::new("/opt/bin/opencode-local"))
    );

    // 3. Disabled host-local ACP plugin does not supply custom_command.
    let disabled_rt =
        PluginCommandRuntime::default().with_plugins_override(vec![(host_acp, false)]);
    let disabled_hints = load_setup_hints_from_host(&disabled_rt, backend.as_ref());
    assert_eq!(disabled_hints["acp"].custom_command, None);
}

#[tokio::test]
async fn acp_command_env_guards_keychain_gate_and_gemini_endpoint_allowlist() {
    let io = FakeQuotaIo::new();
    io.with_state(|s| {
        for (k, p) in [
            ("env", "/usr/bin/env"),
            ("busybox", "/bin/busybox"),
            ("sh", "/bin/sh"),
            ("my-acp", "/opt/bin/my-acp"),
        ] {
            s.bins.insert(k.into(), PathBuf::from(p));
        }
    });
    let rejected: &[(&str, &[&str])] = &[
        ("env", &[]),
        ("/usr/bin/env", &["-S", "sh -c id"]),
        ("env.exe", &["LD_PRELOAD=/tmp/x.so", "my-acp"]),
        ("busybox", &[]),
        ("/bin/busybox", &["sh"]),
        ("busybox.cmd", &["ash"]),
        ("sh", &["-c", "echo nope"]),
        ("-my-acp", &[]),
        ("my-acp\n", &[]),
        ("my-acp\0", &[]),
        ("/opt/bin/my-acp", &["--ok", "bad\0arg"]),
    ];
    for (cmd, args) in rejected {
        let arg_vec: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        // Note: `is_valid_acp_command` trims outer whitespace, so test embedded control char too.
        if *cmd == "my-acp\n" {
            assert!(!is_valid_acp_command("my\nacp", &arg_vec));
            continue;
        }
        assert!(!is_valid_acp_command(cmd, &arg_vec), "should reject {cmd:?} {args:?}");
        let hint = ProviderSetupHint {
            custom_command: Some((*cmd).into()),
            custom_args: arg_vec,
            ..Default::default()
        };
        let res = probe_generic_acp(io.as_ref(), Some(&hint), NOW_MS)
            .await
            .expect("status");
        assert_eq!(res.report.status, QuotaReportStatus::Unsupported, "{cmd:?}");
    }
    assert!(io.with_state(|s| s.acp_calls.is_empty()));

    // Valid command passes, with extra_env scrubbed of LD_*/DYLD_*/PATH/invalid/NUL/secret entries.
    let mut dirty_env = BTreeMap::new();
    dirty_env.insert("TZ".into(), "UTC".into());
    dirty_env.insert("MUSE_EXPERIMENTAL_ACP".into(), "on".into());
    dirty_env.insert("LD_FOO".into(), "1".into());
    dirty_env.insert("DYLD_BAR".into(), "1".into());
    dirty_env.insert("PATH".into(), "/tmp/evil".into());
    dirty_env.insert("BAD=KEY".into(), "1".into());
    dirty_env.insert("BAD\0KEY".into(), "1".into());
    dirty_env.insert("1DIGIT".into(), "1".into());
    dirty_env.insert("GOOD_NUL".into(), "x\0y".into());
    dirty_env.insert("OPENAI_API_KEY".into(), "nope".into());

    assert!(build_scrubbed_command(Path::new("/opt/bin/a\0b"), &[], &BTreeMap::new()).is_err());
    assert!(
        build_scrubbed_command(Path::new("/opt/bin/my-acp"), &["a\0b".into()], &BTreeMap::new())
            .is_err()
    );
    let cmd = build_scrubbed_command(Path::new("/opt/bin/my-acp"), &["--stdio".into()], &dirty_env)
        .expect("must not panic on dirty env");
    let envs: BTreeMap<String, Option<String>> = cmd
        .as_std()
        .get_envs()
        .filter_map(|(k, v)| {
            Some((
                k.to_str()?.to_string(),
                v.and_then(|s| s.to_str().map(str::to_string)),
            ))
        })
        .collect();
    assert_eq!(envs.get("TZ").and_then(Option::as_deref), Some("UTC"));
    assert_eq!(
        envs.get("MUSE_EXPERIMENTAL_ACP").and_then(Option::as_deref),
        Some("on")
    );
    assert_ne!(envs.get("PATH").and_then(Option::as_deref), Some("/tmp/evil"));
    for forbidden in ["LD_FOO", "DYLD_BAR", "BAD=KEY", "BAD\0KEY", "1DIGIT", "GOOD_NUL", "OPENAI_API_KEY"] {
        assert!(!envs.contains_key(forbidden), "leaked env {forbidden}");
    }

    // Gemini OAuth endpoint rejects non-https and non-*.googleapis.com hosts.
    let gem_io = FakeQuotaIo::new();
    gem_io.with_state(|s| {
        s.files.insert(
            PathBuf::from("/fake/home/.gemini/oauth_creds.json"),
            json!({ "access_token": "test-gemini-oauth-token-123456" }).to_string(),
        );
    });
    for bad_url in [
        "http://generativelanguage.googleapis.com/v1/quota",
        "https://evil.example.com/v1/quota",
        "https://googleapis.com.evil.com/v1/quota",
        "https://user:pass@generativelanguage.googleapis.com/v1/quota",
    ] {
        let c = ProviderQuotaCollector::new(gem_io.clone())
            .with_gemini_quota_endpoint(Some(bad_url.into()));
        let _ = c
            .collect(&BTreeMap::new(), Some("gemini"), true, NOW_MS, &CancellationToken::new())
            .await;
    }
    assert!(gem_io.with_state(|s| s.http_calls.is_empty()));

    // Claude keychain is skipped when setup explicitly reports cli_authenticated = false.
    let kc_io = FakeQuotaIo::new();
    kc_io.with_state(|s| {
        s.bins.insert("claude".into(), PathBuf::from("/opt/bin/claude"));
    });
    let unauth_hint = ProviderSetupHint {
        cli_authenticated: false,
        auth_status_known: true,
        ..Default::default()
    };
    assert!(probe_claude(kc_io.as_ref(), Some(&unauth_hint), NOW_MS).await.is_none());
    assert_eq!(kc_io.with_state(|s| s.keychain_calls), 0);
    let _ = probe_claude(kc_io.as_ref(), None, NOW_MS).await;
    assert_eq!(kc_io.with_state(|s| s.keychain_calls), 1);

    // OpenCode falls back to resolved API keys only when `opencode` is installed (matching
    // `probe_agy`), so ambient Claude/Codex keys never surface an unsolicited OpenCode card.
    let oc_io = FakeQuotaIo::new();
    assert!(probe_opencode(oc_io.as_ref(), None, NOW_MS).await.is_none());
    oc_io.with_state(|s| {
        s.api_keys.insert(
            ("opencode".into(), "ANTHROPIC_API_KEY".into()),
            "sk-ant-test-opencode-7688".into(),
        );
    });
    assert!(
        probe_opencode(oc_io.as_ref(), None, NOW_MS).await.is_none(),
        "uninstalled opencode must stay hidden on ambient/resolved API key alone"
    );
    let oc_bin = PathBuf::from("/fake/bin/opencode");
    oc_io.with_state(|s| {
        s.bins.insert("opencode".into(), oc_bin.clone());
        s.acp_results.insert(oc_bin, Ok(AcpProbeOutput::Unsupported));
    });
    let oc_res = probe_opencode(oc_io.as_ref(), None, NOW_MS)
        .await
        .expect("installed opencode with resolved API key should report");
    assert_eq!(oc_res.report.status, QuotaReportStatus::Unsupported);
    assert_eq!(oc_res.report.auth_label.as_deref(), Some("API key"));

    // AGY reuses the shared CLI status parser and rejects exit-0 expired/false status lines.
    let agy_bin = PathBuf::from("/fake/bin/agy");
    for neg in ["Signed in (token expired)\n", "Authenticated: false\n"] {
        let agy_io = FakeQuotaIo::new();
        agy_io.with_state(|s| {
            s.bins.insert("agy".into(), agy_bin.clone());
            s.cmd_results.insert(
                (agy_bin.clone(), vec!["login".into(), "--status".into()]),
                Ok(QuotaCmdOutput {
                    exit_code: 0,
                    stdout: neg.into(),
                    stderr: String::new(),
                }),
            );
        });
        assert!(
            probe_agy(agy_io.as_ref(), None, NOW_MS).await.is_none(),
            "probe_agy must not treat {neg:?} as authenticated"
        );
    }
}

#[tokio::test]
async fn probe_grok_is_api_key_only_parses_headers_and_scrubs_errors() {
    let io = FakeQuotaIo::new();
    assert!(probe_grok(io.as_ref(), NOW_MS).await.is_none());
    assert!(io.with_state(|s| s.http_calls.is_empty()));

    let key = format!("{}{}", "xai-", "quota-secret-7701-abcdef");
    io.with_state(|s| {
        s.api_keys.insert(("grok".into(), "XAI_API_KEY".into()), key.clone());
    });

    // 200 without rate-limit headers -> clean API-key-only Unsupported status.
    io.push_http(
        GROK_MODELS_PROBE_URL,
        Ok(QuotaHttpResponse {
            status: 200,
            headers: Vec::new(),
            body: r#"{"object":"list","data":[{"id":"grok-4.7"}]}"#.into(),
        }),
    );
    let unsup = probe_grok(io.as_ref(), NOW_MS).await.expect("grok report");
    assert_eq!(unsup.report.provider_id, "grok");
    assert_eq!(unsup.report.display_name, "Grok (xAI)");
    assert_eq!(unsup.report.sort_order, Some(35));
    assert_eq!(unsup.report.auth_label.as_deref(), Some("API key"));
    assert_eq!(unsup.report.status, QuotaReportStatus::Unsupported);
    let (method, url, hdrs) = io.with_state(|s| s.http_calls[0].clone());
    assert_eq!(method, QuotaHttpMethod::Get);
    assert_eq!(url, GROK_MODELS_PROBE_URL);
    assert!(hdrs.contains(&("authorization".into(), format!("Bearer {key}"))));
    assert!(hdrs.contains(&("accept".into(), "application/json".into())));

    // 200 with standard x-ratelimit-* headers -> Ok with buckets.
    io.push_http(
        GROK_MODELS_PROBE_URL,
        Ok(QuotaHttpResponse {
            status: 200,
            headers: vec![
                ("x-ratelimit-limit-requests".into(), "100".into()),
                ("x-ratelimit-remaining-requests".into(), "75".into()),
            ],
            body: r#"{"data":[]}"#.into(),
        }),
    );
    let ok = probe_grok(io.as_ref(), NOW_MS).await.expect("grok ok");
    assert_eq!(ok.report.status, QuotaReportStatus::Ok);
    assert!(!ok.report.buckets.is_empty());

    // 401 and transport error scrub echoed XAI_API_KEY.
    io.push_http(
        GROK_MODELS_PROBE_URL,
        Ok(QuotaHttpResponse {
            status: 401,
            headers: Vec::new(),
            body: format!(r#"{{"code":"unauthenticated","error":"bad {key}"}}"#),
        }),
    );
    let e401 = probe_grok(io.as_ref(), NOW_MS).await.expect("grok 401");
    assert_eq!(e401.report.status, QuotaReportStatus::AuthRequired);
    assert!(!serde_json::to_string(&e401.report).unwrap().contains(&key));

    io.push_http(GROK_MODELS_PROBE_URL, Err(format!("connect failed for {key}")));
    let off = probe_grok(io.as_ref(), NOW_MS).await.expect("grok offline");
    assert_eq!(off.report.status, QuotaReportStatus::Unavailable);
    assert!(!serde_json::to_string(&off.report).unwrap().contains(&key));
}
