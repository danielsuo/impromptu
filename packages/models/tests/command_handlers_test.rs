//! Behavioral integration tests for `models.*` `agent_command` handlers (`models.refresh`,
//! `models.list`, `models.quota.status`) exercised through `impromptu_store::CommandExecutor`
//! against in-memory and SQLite-backed [`Store`]s.

use async_trait::async_trait;
use impromptu_core::state::{
    AgentCommandNode, AgentCommandSpec, AgentCommandStatus, CommandHandlerRegistry, CommitMeta,
    DefaultCommandHandlerRegistry, EventFilter, EventQuery, Handle, Precondition, E_HANDLER_FAILED,
    E_INVALID_COMMAND,
};
use impromptu_core::tool::DoorClass;
use impromptu_store::{
    register_agent_command_graph_schema, CommandExecutor, CommandExecutorConfig,
    CommandProcessOutcome, StoreCommandLeaseBackend,
};
use impromptu_models::{
    register_extra_models_refresh_backend, register_models_command_handlers,
    write_shared_quota_mark, CatalogDelta, CatalogModelEntry, CompositeModelsRefreshBackend,
    ModelsCommandContext, ModelsCommandError, ModelsRefreshBackend, ModelsRefreshBackendOutcome,
    ProviderQuotaBucket, ProviderQuotaBucketKind, ProviderQuotaReport, ProviderQuotaStatus,
    ProviderRefreshFailure, QuotaConstraint, QuotaMark, QuotaPoolKind, QuotaProfile,
    QUOTA_REFRESH_FAILED_EVENT, QUOTA_REFRESH_STARTED_EVENT, QUOTA_UPDATED_EVENT,
};
use impromptu_store::{in_memory_store, ProtectedWrites, Store};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

const ALICE: &str = "human:alice";
const EXEC_AGENT: &str = "agent:worker-m";

const LEAKED_BEARER: &str = "Bearer sk-test-super-secret-token-99999";
const LEAKED_GAPI_KEY: &str = "AIzaSySecretApiKeyExample9876543210";

enum BackendMode {
    Success(CatalogDelta),
    LegacyPayload {
        provider: String,
        payload: Value,
    },
    Partial {
        delta: CatalogDelta,
        err: ProviderRefreshFailure,
    },
    Fatal {
        message: String,
        retryable: bool,
    },
}

struct MockModelsBackend {
    mode: Mutex<BackendMode>,
}

impl MockModelsBackend {
    fn new(mode: BackendMode) -> Arc<Self> {
        Arc::new(Self {
            mode: Mutex::new(mode),
        })
    }

    fn set_mode(&self, mode: BackendMode) {
        *self.mode.lock().unwrap() = mode;
    }
}

#[async_trait]
impl ModelsRefreshBackend for MockModelsBackend {
    async fn refresh_models(
        &self,
        _ctx: &ModelsCommandContext,
        _provider: Option<&str>,
        _force: bool,
    ) -> Result<ModelsRefreshBackendOutcome, ModelsCommandError> {
        let mode = self.mode.lock().unwrap();
        match &*mode {
            BackendMode::Success(delta) => Ok(ModelsRefreshBackendOutcome {
                deltas: vec![delta.clone()],
                ..Default::default()
            }),
            BackendMode::LegacyPayload { provider, payload } => Ok(ModelsRefreshBackendOutcome {
                payloads: vec![(provider.clone(), payload.clone())],
                ..Default::default()
            }),
            BackendMode::Partial { delta, err } => Ok(ModelsRefreshBackendOutcome {
                deltas: vec![delta.clone()],
                provider_errors: vec![err.clone()],
                warnings: vec![format!("partial warning with {LEAKED_BEARER}")],
                ..Default::default()
            }),
            BackendMode::Fatal { message, retryable } => {
                Err(ModelsCommandError::new("E_HANDLER_FAILED", message).with_retryable(*retryable))
            }
        }
    }
}

fn sample_delta(provider: &str, model_id: &str, available: bool, remaining: f64) -> CatalogDelta {
    let bkey = format!("{provider}:prod:pool-1");
    CatalogDelta {
        provider: provider.into(),
        discovered_at_ms: 1_700_000_000_000,
        replace_provider_models: true,
        models: vec![CatalogModelEntry {
            id: model_id.into(),
            bare_id: model_id.into(),
            display_name: format!("Display {model_id}"),
            provider: provider.into(),
            tier: "pro".into(),
            surface: format!("{provider}:prod"),
            bucket_id: "pool-1".into(),
            bucket_key: bkey.clone(),
            available,
            status: if available { "live".into() } else { "dead".into() },
            no_limit: false,
            ..Default::default()
        }],
        quota_profiles: vec![QuotaProfile {
            bucket_key: bkey,
            provider: provider.into(),
            surface: format!("{provider}:prod"),
            bucket_id: "pool-1".into(),
            display_name: format!("{provider} Pool 1"),
            pool_kind: QuotaPoolKind::default(),
            updated_ms: 1_700_000_000_000,
            stale_after_ms: 600_000,
            constraints: vec![QuotaConstraint::RollingBudget {
                id: "pool".into(),
                window_ms: 18_000_000,
                unit: "percent".into(),
                remaining_fraction: Some(remaining),
                remaining_units: None,
                limit_units: None,
                reset_at_ms: None,
                burn_pct_per_hr: None,
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: vec![],
            }],
            errors_429_tracked: true,
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn setup_executor(
    store: Store,
    backend: Option<Arc<dyn ModelsRefreshBackend>>,
) -> CommandExecutor {
    store
        .install_hook_plugin(&ProtectedWrites::default())
        .expect("install ProtectedWrites");
    store
        .register_graph_schemas(register_agent_command_graph_schema)
        .expect("register agent schemas");
    store
        .set_enforce_registered_schemas(true)
        .expect("enforce schemas");
    store
        .set_require_non_empty_edge_kinds(true)
        .expect("require edge kinds");

    let mut reg = DefaultCommandHandlerRegistry::new();
    register_models_command_handlers(&mut reg, backend).expect("register models handlers");
    let reg: Arc<dyn CommandHandlerRegistry> = Arc::new(reg);
    let lease_backend = Arc::new(StoreCommandLeaseBackend::new(store, EXEC_AGENT));
    let mut cfg = CommandExecutorConfig::new(
        "primary",
        "worker-m",
        EXEC_AGENT,
        Some("worker".into()),
        "boot_m1",
    );
    cfg.max_result_bytes = 64 * 1024;
    CommandExecutor::new(cfg, lease_backend, reg)
}

fn commit_cmd(store: &Store, caller: &str, cmd_id: &str, op: &str, door: DoorClass, params: Value) {
    let mut spec = AgentCommandSpec::new(
        cmd_id,
        Handle::Agent("worker-m".into()),
        op,
        door,
    );
    spec.params = params;
    let ops = spec.to_commit_ops(caller).expect("build cmd ops");
    store
        .backend()
        .commit_with_meta(
            caller,
            &[Precondition::NodeVersion {
                id: spec.id.clone(),
                expected: 0,
            }],
            &ops,
            &CommitMeta::default(),
        )
        .expect("commit cmd");
}

fn read_cmd(store: &Store, cmd_id: &str) -> AgentCommandNode {
    let node = store.node_get(cmd_id).unwrap().expect("cmd exists");
    let edges = store
        .edge_list_kind(Some(cmd_id), None, Some("assigned_to"))
        .unwrap();
    AgentCommandNode::from_node_and_edges(&node, &edges).expect("parse cmd")
}

async fn run_cmd(
    store: &Store,
    exec: &CommandExecutor,
    cmd_id: &str,
    op: &str,
    door: DoorClass,
    params: Value,
) -> (CommandProcessOutcome, AgentCommandNode) {
    commit_cmd(store, ALICE, cmd_id, op, door, params);
    let stop = CancellationToken::new();
    let out = exec.process_command(cmd_id, &stop).await.expect("process");
    let node = read_cmd(store, cmd_id);
    (out, node)
}

#[tokio::test]
async fn models_refresh_list_and_quota_status_roundtrip() {
    let store = in_memory_store();
    let backend = MockModelsBackend::new(BackendMode::Success(sample_delta(
        "acme",
        "acme:pro",
        true,
        0.75,
    )));
    let exec = setup_executor(store.clone(), Some(backend.clone()));

    // 1. models.refresh applies CatalogDelta, emits quota.updated, and commits summary nodes.
    let (out, node) = run_cmd(
        &store,
        &exec,
        "cmd:m-refresh-1",
        "models.refresh",
        DoorClass::TwoWay,
        json!({ "provider": "acme", "force": true }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let res = node.result.unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["applied"]["models_upserted"], 1);
    assert_eq!(res["applied"]["profiles_upserted"], 1);
    assert_eq!(res["applied"]["snapshots_upserted"], 1);
    assert_eq!(res["model_count"], 1);
    assert_eq!(res["profile_count"], 1);

    let cat_sum_id = res["summary_node_id"].as_str().unwrap();
    let q_sum_id = res["quota_summary_node_id"].as_str().unwrap();
    let cat_node = store.node_get(cat_sum_id).unwrap().expect("catalog summary node");
    let q_node = store.node_get(q_sum_id).unwrap().expect("quota summary node");
    assert_eq!(cat_node.body["kind"], "models_catalog_summary");
    assert_eq!(cat_node.body["model_count"], 1);
    assert_eq!(q_node.body["kind"], "models_quota_summary");
    assert_eq!(q_node.body["total_profiles"], 1);

    let events = store
        .events_query(EventQuery {
            since_seq: 0,
            any_of: vec![EventFilter {
                kinds: vec![QUOTA_UPDATED_EVENT.into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(events.len(), 1);

    // 2. Refresh via trusted backend with an unavailable model + shared quota mark, verify models.list filtering.
    backend.set_mode(BackendMode::Success(sample_delta(
        "beta",
        "beta:down",
        false,
        0.05,
    )));
    let (out, _) = run_cmd(
        &store,
        &exec,
        "cmd:m-refresh-dead",
        "models.refresh",
        DoorClass::TwoWay,
        json!({ "provider": "beta" }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");

    // Reject untrusted caller-injected `delta` / `payload` fields in models.refresh params.
    for (cmd_id, bad_params) in [
        (
            "cmd:m-reject-delta",
            json!({ "provider": "openai", "delta": { "provider": "openai", "replace_provider_models": true, "models": [] } }),
        ),
        (
            "cmd:m-reject-payload",
            json!({ "provider": "openai", "payload": { "provider": "anthropic", "replace_provider_models": true, "models": [] } }),
        ),
    ] {
        let (out, _) = run_cmd(
            &store,
            &exec,
            cmd_id,
            "models.refresh",
            DoorClass::TwoWay,
            bad_params,
        )
        .await;
        assert!(
            matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND),
            "{cmd_id}: expected E_INVALID_COMMAND, got {out:?}"
        );
    }

    // Legacy discovery payload from trusted backend commits under executor's caller (EXEC_AGENT),
    // never a forged `agent:<provider>` caller.
    backend.set_mode(BackendMode::LegacyPayload {
        provider: "gamma".into(),
        payload: json!({
            "models": [{
                "id": "gamma:legacy",
                "bare_id": "legacy",
                "display_name": "Gamma Legacy",
                "input_token_limit": 32768,
                "output_token_limit": 4096,
                "thinking_supported": false,
            }]
        }),
    });
    let (out, node) = run_cmd(
        &store,
        &exec,
        "cmd:m-refresh-legacy",
        "models.refresh",
        DoorClass::TwoWay,
        json!({ "provider": "gamma" }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(node.result.unwrap()["applied"]["models_upserted"], 1);
    let legacy_events = store
        .events_query(EventQuery {
            since_seq: 0,
            any_of: vec![EventFilter {
                kinds: vec![QUOTA_UPDATED_EVENT.into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    let gamma_ev = legacy_events
        .iter()
        .find(|e| e.payload.get("provider").and_then(Value::as_str) == Some("gamma"))
        .expect("gamma quota.updated event emitted");
    assert_eq!(gamma_ev.actor, EXEC_AGENT);
    assert!(
        !legacy_events.iter().any(|e| e.actor == "agent:gamma"),
        "forged agent:gamma actor must never appear: {legacy_events:?}"
    );

    write_shared_quota_mark(
        &None,
        Some(&store.as_hooked_backend()),
        &QuotaMark {
            model: "acme:pro".into(),
            status: Some(429),
            error_kind: Some("rate_limit".into()),
            until_ms: u64::MAX / 2,
            cooldown_ms: 60_000,
            retry_after_ms: Some(60_000),
            strikes: 1,
            marked_at_ms: 1_700_000_000_000,
        },
    )
    .await
    .unwrap();

    // models.list (healthy only vs include_unavailable).
    let (out, node) = run_cmd(
        &store,
        &exec,
        "cmd:m-list-healthy",
        "models.list",
        DoorClass::Read,
        json!({}),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let list_res = node.result.unwrap();
    assert_eq!(list_res["count"], 2);

    let (out, node) = run_cmd(
        &store,
        &exec,
        "cmd:m-list-all",
        "models.list",
        DoorClass::Read,
        json!({ "include_unavailable": true }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(node.result.unwrap()["count"], 3);

    // 3. models.quota.status returns profiles, snapshots, and shared marks.
    let (out, node) = run_cmd(
        &store,
        &exec,
        "cmd:m-quota-1",
        "models.quota.status",
        DoorClass::Read,
        json!({ "provider": "acme", "include_snapshots": true, "snapshot_limit": 10 }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let q_res = node.result.unwrap();
    assert_eq!(q_res["total_profiles"], 1);
    assert_eq!(q_res["profiles"][0]["bucket_key"], "acme:prod:pool-1");
    assert!(!q_res["snapshots"].as_array().unwrap().is_empty());
    assert_eq!(q_res["shared_marks"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn models_refresh_handles_provider_failures_without_panic_or_secret_leaks() {
    let store = in_memory_store();
    let backend = MockModelsBackend::new(BackendMode::Success(sample_delta(
        "acme",
        "acme:pro",
        true,
        0.9,
    )));
    let exec = setup_executor(store.clone(), Some(backend.clone()));

    // Seed initial healthy LKG catalog.
    let (out, _) = run_cmd(
        &store,
        &exec,
        "cmd:m-seed",
        "models.refresh",
        DoorClass::TwoWay,
        json!({}),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");

    // 1. Fatal provider/network failure with secret tokens -> fail closed + redacted + LKG intact!
    backend.set_mode(BackendMode::Fatal {
        message: format!("upstream 502 with {LEAKED_BEARER} and {LEAKED_GAPI_KEY}"),
        retryable: true,
    });
    let (out, node) = run_cmd(
        &store,
        &exec,
        "cmd:m-fatal",
        "models.refresh",
        DoorClass::TwoWay,
        json!({ "provider": "acme" }),
    )
    .await;
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_HANDLER_FAILED),
        "{out:?}"
    );
    assert_eq!(node.status, AgentCommandStatus::Failed);
    let err = node.error.expect("error present");
    assert!(err.retryable);
    assert!(!err.message.contains("sk-test-super-secret-token-99999"), "secret leaked: {}", err.message);
    assert!(!err.message.contains("AIzaSySecretApiKeyExample9876543210"), "secret leaked: {}", err.message);

    let fail_events = store
        .events_query(EventQuery {
            since_seq: 0,
            any_of: vec![EventFilter {
                kinds: vec![QUOTA_REFRESH_FAILED_EVENT.into()],
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(fail_events.len(), 1);
    let fail_payload = serde_json::to_string(&fail_events[0].payload).unwrap();
    assert!(!fail_payload.contains("sk-test-super-secret-token-99999"), "event leaked secret: {fail_payload}");
    assert!(!fail_payload.contains("AIzaSySecretApiKeyExample9876543210"), "event leaked secret: {fail_payload}");

    // LKG model remains readable via models.list.
    let (out, node) = run_cmd(
        &store,
        &exec,
        "cmd:m-lkg-list",
        "models.list",
        DoorClass::Read,
        json!({}),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert_eq!(node.result.unwrap()["count"], 1);

    // 2. Partial provider failure -> succeeds with partial_failure: true and redacted provider_errors.
    backend.set_mode(BackendMode::Partial {
        delta: sample_delta("acme", "acme:pro", true, 0.85),
        err: ProviderRefreshFailure::new(
            "gamma",
            format!("network timeout using {LEAKED_BEARER} key={LEAKED_GAPI_KEY}"),
            true,
        ),
    });
    let (out, node) = run_cmd(
        &store,
        &exec,
        "cmd:m-partial",
        "models.refresh",
        DoorClass::TwoWay,
        json!({}),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let partial_res = node.result.unwrap();
    assert_eq!(partial_res["partial_failure"], true);
    let res_str = serde_json::to_string(&partial_res).unwrap();
    assert!(!res_str.contains("sk-test-super-secret-token-99999"), "partial leaked secret: {res_str}");
    assert!(!res_str.contains("AIzaSySecretApiKeyExample9876543210"), "partial leaked secret: {res_str}");

    // 3. Invalid filter / unknown param fails closed with E_INVALID_COMMAND.
    let (out, _) = run_cmd(
        &store,
        &exec,
        "cmd:m-invalid",
        "models.list",
        DoorClass::Read,
        json!({ "provider": "../bad", "unknown_field": true }),
    )
    .await;
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND),
        "{out:?}"
    );
}

#[tokio::test]
async fn composite_refresh_emits_started_isolates_errors_and_roundtrips_provider_quota_report() {
    let mut delta = sample_delta("custom-endpoint", "custom-1", true, 0.72);
    let report = ProviderQuotaReport {
        provider_id: "custom-endpoint".into(),
        display_name: "Custom Endpoint".into(),
        sort_order: Some(5),
        plan_label: Some("Enterprise".into()),
        auth_label: Some("OAuth".into()),
        source_label: Some("Endpoint API".into()),
        source_url: Some("javascript:alert(1)".into()),
        status: ProviderQuotaStatus::Ok,
        as_of_ms: Some(1_800_000_000_000),
        checked_at_ms: 1_800_000_000_000,
        buckets: vec![
            ProviderQuotaBucket {
                id: "win_5h".into(),
                label: "5-hour window".into(),
                window_label: Some("5h".into()),
                kind: ProviderQuotaBucketKind::PercentRemaining,
                quoted_value: "72% remaining".into(),
                used_fraction: Some(0.28),
                ..Default::default()
            },
            ProviderQuotaBucket {
                id: "info_row".into(),
                label: "Legacy".into(),
                kind: ProviderQuotaBucketKind::Info,
                quoted_value: "Disabled".into(),
                used_fraction: Some(0.9),
                disabled: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    report
        .attach_to_profile(&mut delta.quota_profiles[0])
        .expect("attach report");
    let decoded = ProviderQuotaReport::from_profile(&delta.quota_profiles[0])
        .expect("decode")
        .expect("present");
    assert_eq!(decoded.provider_id, "custom-endpoint");
    assert_eq!(decoded.source_url, None, "non-https URL must be dropped");
    assert!((decoded.buckets[0].effective_meter_fraction().unwrap() - 0.72).abs() < 1e-6);
    assert_eq!(decoded.buckets[1].effective_meter_fraction(), None);
    let mut bad_meta_profile = delta.quota_profiles[0].clone();
    bad_meta_profile.meta = Some(json!("not-an-object"));
    assert!(report.attach_to_profile(&mut bad_meta_profile).is_err());
    assert_eq!(bad_meta_profile.meta, Some(json!("not-an-object")));

    // Composite backend fans out, isolates & redacts failing backend, and emits started -> updated.
    let ok_backend: Arc<dyn ModelsRefreshBackend> =
        MockModelsBackend::new(BackendMode::Success(delta));
    let bad_backend: Arc<dyn ModelsRefreshBackend> =
        MockModelsBackend::new(BackendMode::Fatal {
            message: format!("boom {LEAKED_BEARER}"),
            retryable: true,
        });
    let composite: Arc<dyn ModelsRefreshBackend> = Arc::new(CompositeModelsRefreshBackend::new(
        vec![ok_backend, bad_backend],
    ));

    let store = in_memory_store();
    let exec = setup_executor(store.clone(), Some(composite));
    let (out, node) = run_cmd(
        &store,
        &exec,
        "cmd:m-composite",
        "models.refresh",
        DoorClass::TwoWay,
        json!({ "force": true }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let res = node.result.expect("result");
    assert_eq!(res["partial_failure"], true);
    let res_str = serde_json::to_string(&res).unwrap();
    assert!(!res_str.contains("sk-test-super-secret-token-99999"), "{res_str}");

    let events = store
        .events_query(EventQuery {
            since_seq: 0,
            any_of: vec![EventFilter {
                kinds: vec![
                    QUOTA_REFRESH_STARTED_EVENT.into(),
                    QUOTA_UPDATED_EVENT.into(),
                ],
                ..Default::default()
            }],
            ..Default::default()
        })
        .expect("events");
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    let started_idx = kinds
        .iter()
        .position(|&k| k == QUOTA_REFRESH_STARTED_EVENT)
        .unwrap_or_else(|| panic!("missing started event in {kinds:?}"));
    let updated_idx = kinds
        .iter()
        .position(|&k| k == QUOTA_UPDATED_EVENT)
        .unwrap_or_else(|| panic!("missing updated event in {kinds:?}"));
    assert!(started_idx < updated_idx, "expected started before updated: {kinds:?}");

    // Dedup check on register_extra_models_refresh_backend.
    let extra: Arc<dyn ModelsRefreshBackend> = MockModelsBackend::new(
        BackendMode::Success(sample_delta("extra-p", "m1", true, 0.5)),
    );
    let before = impromptu_models::extra_models_refresh_backends().len();
    register_extra_models_refresh_backend(Arc::clone(&extra));
    register_extra_models_refresh_backend(Arc::clone(&extra));
    assert_eq!(impromptu_models::extra_models_refresh_backends().len(), before + 1);
}

#[tokio::test]
async fn quota_top_publishes_compact_node_respects_dial_edges_and_preserves_dial_across_refresh() {
    use impromptu_core::agent::models_wire::{CapabilityValue, QuotaDialSignal};
    use impromptu_core::state::{format_state_node_id, Caller, StoreBackend};
    use impromptu_models::{
        commit_models_and_quota_summary_nodes_with_dial, resolve_quota_top_headline,
        GuardrailAxis, GuardrailAxisKind, QuotaConstraint, QuotaPoolKind, QuotaProfile,
        SharingScope, MODELS_QUOTA_SUMMARY_STATE_KEY, MODELS_QUOTA_TOP_STATE_KEY,
    };

    let now_ms: i64 = impromptu_core::state::epoch_now_ms();
    let mk_slot = |key: &str, ratio: Option<f64>, cap: Option<f64>, overloaded: bool, circuit_until: Option<i64>| -> QuotaProfile {
        let mut p = QuotaProfile {
            bucket_key: key.into(),
            provider: "pool-prov".into(),
            display_name: key.into(),
            pool_kind: QuotaPoolKind::Slot,
            sharing_scope: SharingScope::SharedPool,
            stale_after_ms: 900_000,
            updated_ms: now_ms,
            errors_429_tracked: false,
            circuit_open_until_ms: circuit_until,
            constraints: vec![QuotaConstraint::SharedPoolGuardrail {
                id: "guardrail".into(),
                window_ms: 300_000,
                require_overload: true,
                endpoint_overloaded: Some(overloaded),
                overload_error_rate: None,
                would_trigger: Some(false),
                sample_ts_ms: Some(now_ms),
                upstream_lag_ms: None,
                clamp_hours: None,
                volume_floor_met: None,
                completeness: impromptu_models::GuardrailCompleteness::Complete,
                axes: vec![GuardrailAxis::from_series(
                    GuardrailAxisKind::Qps,
                    Some("req/s".into()),
                    CapabilityValue::reported(ratio.unwrap_or(0.0) * 100.0, now_ms),
                    CapabilityValue::reported(ratio.unwrap_or(0.0) * 100.0, now_ms),
                    CapabilityValue::reported(1000.0, now_ms),
                    Some(0.1),
                    None,
                )],
            }],
            ..Default::default()
        };
        let dial = QuotaDialSignal {
            source: "slot-max".into(),
            value: ratio.map(|r| r * 100.0),
            cap: cap.or(Some(100.0)),
            ratio,
            unit: Some("req/s".into()),
            label: Some("QPS".into()),
            window: Some("5m".into()),
            ts_ms: Some(now_ms),
            stale_after_ms: Some(900_000),
            target_pool: Some(key.into()),
            target_route: Some("?view=quota".into()),
            warn_pct: Some(75.0),
            danger_pct: Some(90.0),
        };
        p.meta = Some(json!({ "dial": dial }));
        p.normalized().expect("valid slot profile")
    };

    let unrelated = QuotaProfile {
        bucket_key: "other:primary:5m".into(),
        provider: "other".into(),
        display_name: "Other Pool".into(),
        pool_kind: QuotaPoolKind::Account,
        sharing_scope: SharingScope::SharedUser,
        stale_after_ms: 900_000,
        updated_ms: now_ms,
        errors_429_tracked: false,
        constraints: vec![QuotaConstraint::RollingBudget {
            id: "5m".into(),
            window_ms: 300_000,
            unit: "tokens".into(),
            remaining_fraction: Some(0.796), // 20.4% used
            remaining_units: None,
            limit_units: None,
            reset_at_ms: Some(now_ms + 300_000),
            burn_pct_per_hr: None,
            eta_to_exhaust_ms: None,
            scopes_sharing_cap: vec![],
        }],
        ..Default::default()
    }
    .normalized()
    .expect("valid unrelated profile");

    // EC1: 10.5% healthy, 9.4% healthy, 0% healthy, 0% overloaded-but-unblocked, plus 20.4% unrelated.
    let profiles_ec1 = vec![
        mk_slot("slot:s1", Some(0.105), Some(100.0), false, None),
        mk_slot("slot:s2", Some(0.094), Some(100.0), false, None),
        mk_slot("slot:s3", Some(0.0), Some(100.0), false, None),
        mk_slot("slot:s4", Some(0.0), Some(100.0), true, None),
        unrelated.clone(),
    ];
    let top_ec1 = resolve_quota_top_headline(&profiles_ec1, &[], None, Some("slot-max"), now_ms)
        .expect("ec1 headline");
    assert_eq!(top_ec1.health, "ok");
    assert_eq!(top_ec1.window, "5m");
    assert_eq!(top_ec1.source.as_deref(), Some("slot-max"));
    assert!((top_ec1.pct.unwrap() - 10.5).abs() < 1e-4, "expected 10.5%, got {:?}", top_ec1.pct);

    // EC1: genuinely blocked (0-cap or active circuit) wins as blocked.
    let mut with_zero_cap = profiles_ec1.clone();
    with_zero_cap.push(mk_slot("slot:s5", None, Some(0.0), false, None));
    let top_zero_cap =
        resolve_quota_top_headline(&with_zero_cap, &[], None, Some("slot-max"), now_ms)
            .expect("zero-cap headline");
    assert_eq!(top_zero_cap.health, "blocked");

    let mut with_circuit = profiles_ec1.clone();
    with_circuit.push(mk_slot("slot:s6", Some(0.02), Some(100.0), false, Some(now_ms + 60_000)));
    let top_circuit =
        resolve_quota_top_headline(&with_circuit, &[], None, Some("slot-max"), now_ms)
            .expect("circuit headline");
    assert_eq!(top_circuit.health, "blocked");

    // EC1: verified all-0% renders 0% (not missing/stale).
    let all_zero = vec![
        mk_slot("slot:z1", Some(0.0), Some(100.0), false, None),
        mk_slot("slot:z2", Some(0.0), Some(100.0), true, None),
    ];
    let top_zero = resolve_quota_top_headline(&all_zero, &[], None, Some("slot-max"), now_ms)
        .expect("all-zero headline");
    assert_eq!(top_zero.health, "ok");
    assert_eq!(top_zero.pct, Some(0.0));

    // EC1: ratio > 1.0 + warnPct/dangerPct thresholds.
    let over_100 = vec![mk_slot("slot:hot", Some(1.12), Some(100.0), false, None)];
    let top_hot = resolve_quota_top_headline(&over_100, &[], None, Some("slot-max"), now_ms)
        .expect("hot headline");
    assert_eq!(top_hot.health, "danger");
    assert!((top_hot.pct.unwrap() - 112.0).abs() < 1e-4);

    // EC2: quota_dial = "default" forces generic max cap-proximity (20.4% unrelated wins).
    let top_default =
        resolve_quota_top_headline(&profiles_ec1, &[], None, Some("default"), now_ms)
            .expect("default headline");
    assert_eq!(top_default.health, "ok");
    assert!((top_default.pct.unwrap() - 20.4).abs() < 1e-4, "got {:?}", top_default.pct);

    // EC2: unknown quota_dial yields unmetered/empty (never falls back to unrelated provider).
    let top_unknown =
        resolve_quota_top_headline(&profiles_ec1, &[], None, Some("unknown-source"), now_ms)
            .expect("unknown headline");
    assert_eq!(top_unknown.health, "unmetered");
    assert_eq!(top_unknown.pct, None);

    // EC2: commit_models_and_quota_summary_nodes_with_dial publishes compact < 1 KB quota_top node
    // and secondary models.refresh without explicit dial preserves configured quota_dial.
    let store = in_memory_store();
    let backend: Arc<dyn StoreBackend> = Arc::new(store.clone());
    let caller_primary = Caller::new("collector-a");
    let mut delta = sample_delta("other", "other:pro", true, 0.796);
    delta.quota_profiles = profiles_ec1.clone();
    impromptu_models::apply_catalog_delta(backend.as_ref(), &caller_primary, &delta)
        .expect("apply delta");

    let commit = commit_models_and_quota_summary_nodes_with_dial(
        &backend,
        &caller_primary,
        now_ms,
        Some("slot-max"),
    )
    .await
    .expect("commit with dial");
    assert_eq!(commit.quota_dial.as_deref(), Some("slot-max"));
    assert_eq!(
        commit.quota_top_id,
        format_state_node_id(&caller_primary.principal, MODELS_QUOTA_TOP_STATE_KEY).unwrap()
    );
    let top_node = store
        .node_get(&commit.quota_top_id)
        .unwrap()
        .expect("quota_top node");
    assert!(top_node.tags.contains(&"state".to_string()));
    assert!(top_node.tags.contains(&"quota_top".to_string()));
    let top_bytes = serde_json::to_vec(&top_node.body).unwrap().len();
    assert!(top_bytes < 1024, "quota_top body must be < 1 KB, got {top_bytes}B");
    assert_eq!(top_node.body["kind"], "quota_top");
    assert_eq!(top_node.body["quota_dial"], "slot-max");
    assert!((top_node.body["quota_top"]["pct"].as_f64().unwrap() - 10.5).abs() < 1e-4);

    let sum_id =
        format_state_node_id(&caller_primary.principal, MODELS_QUOTA_SUMMARY_STATE_KEY).unwrap();
    let sum_node = store.node_get(&sum_id).unwrap().expect("quota_summary node");
    assert_eq!(sum_node.body["quota_dial"], "slot-max");
    assert!((sum_node.body["quota_top"]["pct"].as_f64().unwrap() - 10.5).abs() < 1e-4);

    // Secondary publisher (models.refresh via EXEC_AGENT) without explicit dial preserves "slot-max".
    let exec = setup_executor(store.clone(), None);
    let (out, cmd_node) = run_cmd(
        &store,
        &exec,
        "cmd:m-refresh-preserve-dial",
        "models.refresh",
        DoorClass::TwoWay,
        json!({ "force": true }),
    )
    .await;
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let res = cmd_node.result.expect("refresh result");
    assert_eq!(res["quota_dial"], "slot-max");
    let refresh_top_id = res["quota_top_node_id"].as_str().expect("quota_top_node_id");
    let refresh_top = store.node_get(refresh_top_id).unwrap().expect("refresh quota_top");
    assert_eq!(refresh_top.body["quota_dial"], "slot-max");
    assert!((refresh_top.body["quota_top"]["pct"].as_f64().unwrap() - 10.5).abs() < 1e-4);
}
