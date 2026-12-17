//! PR-2 (`task-4395`) tests for split `Usage & Quota` window (`usage.tmux` + `default.tmux`),
//! capability-driven `resolveQuotaRegime()`, `detector.py` 3-way AND predicate parity,
//! URL deep-link persistence, and Chrome CDP Light/Dark (`1440x900`, `443x511`, `390x844`)
//! visual verification across `Explore Usage`, `Quota Pools`, and `Slots & Guardrails`.

#[allow(dead_code)]
mod common;

use common::{run_cdp_python_script, upsert_agent, Ui};
use impromptu_models::{
    append_quota_sample, ensure_model_tables, model_from_json, upsert_models_for_provider,
    upsert_quota_bucket, QuotaBucket, QuotaSample,
};
use impromptu_store::{Caller, Store};
use impromptu_telemetry::{append_usage_batch, ensure_usage_tables, UsageRecord};
use impromptu_ui::ServerConfig;
use serde_json::json;
use std::path::Path;
use std::process::Command;

#[tokio::test]
async fn usage_window_preset_and_esm_assets_served() {
    let (u, _db, _store) = Ui::start_seeded("usage_preset.db", |_, _| {}, |c| c).await;

    // 1. `preset:usage` appears in `/api/windows?include_presets=true` and activates `usage-quota`.
    let wins = u.req("GET", "/api/windows?include_presets=true", None, 200).await;
    let pw = wins["windows"].as_array().unwrap();
    assert!(pw.iter().any(|w| w["id"] == "preset:usage"));

    let act = u.req("POST", "/api/windows/activate", Some(r#"{"id":"preset:usage"}"#), 200).await;
    let w0 = &act["state"]["sessions"][0]["windows"][0];
    assert_eq!(w0["name"], "Usage & Quota");
    let panes_str = serde_json::to_string(w0).unwrap();
    assert!(panes_str.contains("\"usage-quota\""));

    // 2. Compiled ES2022 feature modules & thin bridge are served cleanly.
    for path in [
        "/widgets/usage/index.js",
        "/widgets/usage/regime.js",
        "/widgets/usage/guardrail_view.js",
        "/widgets/usage/slot_pool_view.js",
        "/widgets/usage/slot_telemetry_section.js",
        "/widgets/usage/pool_views.js",
        "/widgets/usage/usage_explorer.js",
        "/widgets/usage/styles.js",
        "/widgets/usage/types.js",
    ] {
        let resp = agent_test_common::http::raw_http(u.addr, "GET", path, &[], None).await;
        assert_eq!(resp.status, 200, "failed serving {path}");
        assert!(!resp.body().contains("window.__IMP_"), "{path} must not touch window.__IMP_*");
    }

    let widgets = agent_test_common::http::raw_http(u.addr, "GET", "/widgets.js", &[], None).await;
    assert_eq!(widgets.status, 200);
    assert!(widgets.body().contains("usage-quota"));
}

#[test]
fn usage_quota_regime_and_detector_parity_node() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let has_node = Command::new("node").arg("--version").output().is_ok();
    if !has_node {
        return;
    }

    let quota_norm_url =
        format!("file://{}", manifest_dir.join("components/dist/quota_norm.js").display());
    let format_url =
        format!("file://{}", manifest_dir.join("components/dist/format.js").display());
    let regime_url =
        format!("file://{}", manifest_dir.join("widgets/usage/dist/regime.js").display());
    let explorer_url =
        format!("file://{}", manifest_dir.join("widgets/usage/dist/usage_explorer.js").display());

    // Register a minimal DOM-free ESM resolver for `@imp/components` so bare Node can import
    // compiled `regime.js` (which imports `formatPtDateTime`, `formatPtTime`, `isSafeHttpUrl`).
    let js = format!(
        r#"
import assert from 'node:assert/strict';
import {{ register }} from 'node:module';
import {{ resolveQuotaRegime }} from '{quota_norm_url}';
const shimUrl = 'data:text/javascript,' + encodeURIComponent(
  `export {{ formatPtDateTime, isSafeHttpUrl }} from '{format_url}'; export function formatPtTime(ts) {{ return String(ts); }}`
);
const loaderUrl = 'data:text/javascript,' + encodeURIComponent(
  `export async function resolve(spec, ctx, next) {{ if (spec === '@imp/components') return {{ url: ${{JSON.stringify(shimUrl)}}, shortCircuit: true }}; return next(spec, ctx); }}`
);
register(loaderUrl);
const {{
  computeGuardrailDimPoint,
  computeFrequency24h,
  computeGuardrailSummary,
  computeLive5mTotals,
  computeWindowRateSummary,
  dangerStateInfo,
  DEFAULT_AGENT_SCOPE_NOTE,
  formatLimitBasis,
  formatOverloadGateClause,
  formatThrottleTriggerNote,
  resolveAgentScopeNote,
  resolveFocusedSlot,
  resolveThresholdPct,
  sanitizeStatusDetail,
  sliceGuardrailPointsForWindow,
  evaluateGuardrailFreshness,
}} = await import('{regime_url}');

// 1. Capability-driven resolveQuotaRegime across all 4 regimes (zero provider hardcoding)
assert.equal(
  resolveQuotaRegime({{ noLimit: true }}, {{ noLimit: true }}, {{ slotId: 'slot-1', bounds: {{ maxQps: 0.05 }} }}),
  'shared_guardrail'
);
assert.equal(
  resolveQuotaRegime({{ quotaPct: 82 }}, {{ window: '20h', remainingFraction: 0.82, capacity: 1000, capacityUnit: 'units', noLimit: false }}, null),
  'windowed_pool'
);
assert.equal(
  resolveQuotaRegime({{ aggregateCapacity429Pct: 1.5 }}, {{ window: '1m', capacity: 60, capacityUnit: 'rpm', noLimit: false }}, null),
  'rate_ceiling'
);
assert.equal(
  resolveQuotaRegime({{ noLimit: true }}, {{ noLimit: true }}, null),
  'unmetered'
);
assert.equal(
  resolveQuotaRegime({{ noLimit: false, quotaPct: null }}, null, null),
  'unknown'
);
assert.equal(
  resolveQuotaRegime({{ noLimit: false, quotaPct: null }}, {{ window: '20h', remainingFraction: null, remainingPct: null, capacity: null, noLimit: false }}, null),
  'unknown'
);

// 2. detector.py 3-way AND parity & native proximity (no false-red 345% ITPS)
const bounds = {{
  maxQps: 0.05,
  maxQpsShare: 0.25,
  maxInputTps: 25000,
  maxInputTpsShare: 0.25,
  maxOutputTps: 500,
  maxOutputTpsShare: 0.25,
  minUserRequestsInWindow: 20,
  windowSeconds: 300,
  clampHours: 2.0,
}};

const peakItpsPt = {{
  tsMs: 1700000000000,
  mineRequests: 14,
  mineQps: 0.0467,
  mineInputTps: 2600,
  mineOutputTps: 120,
  endpointQps: 18.0,
  endpointInputTps: 200000,
  endpointOutputTps: 4000,
  qpsShare: 0.0026,
  inputTpsShare: 0.013,
  outputTpsShare: 0.03,
  endpointOverloaded: true,
  volumeFloorMet: false,
  wouldTrigger: false,
  overloadErrorPct: 3.1,
}};
const itpsDim = computeGuardrailDimPoint(peakItpsPt, bounds, 'input_tps');
// Effective ceiling = max(25000, 0.25 * 200000) = 50000; proximity = 2600 / 50000 = 0.052 (5.2%)
assert(Math.abs(itpsDim.proximity - 0.052) < 1e-6, `expected 5.2% prox, got ${{itpsDim.proximity}}`);
assert.equal(itpsDim.aboveFloor, false);
assert.equal(itpsDim.aboveShare, false);
assert.equal(itpsDim.tripped, false);

// 2-of-3 vs 3-of-3 predicate parity
const twoOfThreePt = {{
  tsMs: 1700000300000,
  mineRequests: 28,
  mineQps: 0.0933,
  mineInputTps: 30000,
  mineOutputTps: 600,
  endpointQps: 0.20,
  endpointInputTps: 80000,
  endpointOutputTps: 1500,
  qpsShare: 0.466,
  inputTpsShare: 0.375,
  outputTpsShare: 0.40,
  endpointOverloaded: false,
  volumeFloorMet: true,
  wouldTrigger: false,
  overloadErrorPct: 0.2,
}};
const qTwo = computeGuardrailDimPoint(twoOfThreePt, bounds, 'qps');
assert.equal(qTwo.aboveFloor, true);
assert.equal(qTwo.aboveShare, true);
assert.equal(qTwo.overBoth, true);
assert.equal(qTwo.tripped, false);

const threeOfThreePt = {{ ...twoOfThreePt, tsMs: 1700000600000, endpointOverloaded: true, wouldTrigger: true, overloadErrorPct: 4.5 }};
const summary = computeGuardrailSummary({{
  status: 'ok',
  statusDetail: 'stderr: exit_code=1 /opt/probe/foo failed',
  userSource: 'collector',
  userSourceLabel: 'Collector',
  endpointSource: 'telemetry',
  endpointSourceLabel: 'Endpoint',
  endpointKey: '/serving/slot-alpha-3',
  slotId: 'slot-alpha-3',
  bounds,
  frequency24h: null,
  series24h: [peakItpsPt, twoOfThreePt, threeOfThreePt],
  sourceLinks: [],
}});
assert.equal(summary.verdict, 'TRIPPED');
assert.equal(dangerStateInfo(summary).label, 'Throttled');
assert.equal(summary.frequency.overloadedBuckets, 2);
assert.equal(summary.frequency.aboveFloorBuckets, 2);
assert.equal(summary.frequency.aboveShareBuckets, 2);
assert.equal(summary.frequency.trippedBuckets, 1);
assert.equal(summary.frequency.totalBuckets, 3);
assert(!summary.sanitizedDetail.includes('stderr') && !summary.sanitizedDetail.includes('/opt/probe/'));

// 3. Server frequency_24h takes precedence when provided
const freqOverride = computeFrequency24h(
  [peakItpsPt],
  bounds,
  {{ overloadedBuckets: 4, aboveFloorBuckets: 2, aboveShareBuckets: 1, overBothDimBuckets: 1, trippedBuckets: 0, totalBuckets: 288 }},
);
assert.equal(freqOverride.totalBuckets, 288);
assert.equal(freqOverride.overloadedBuckets, 4);

// 4. F5 generic OSS sanitizeStatusDetail catches exited/3-segment paths cleanly and preserves actionable ACL guidance
assert(!sanitizeStatusDetail('probe exited 1').includes('exited'));
assert(!sanitizeStatusDetail('/var/log/probe/run.log failed').includes('/var/log/'));
assert.equal(sanitizeStatusDetail('Slot probe synced'), 'Slot probe synced');
const aclHint = 'Central user-wide telemetry requires telemetry-reader ACL access (request group membership); showing Local Host (Store + swarm.log) across local agent sessions';
assert.equal(sanitizeStatusDetail(aclHint), aclHint);

// 5. Completed-bucket `gb.latest` prevents 0.000 QPS flash when trailing series24h bucket is an empty rollover
const rolloverPt = {{ ...twoOfThreePt, tsMs: 1700000900000, mineRequests: 0, mineQps: 0, mineInputTps: 0, mineOutputTps: 0, qpsShare: 0, inputTpsShare: 0, outputTpsShare: 0, volumeFloorMet: false, wouldTrigger: false, endpointOverloaded: false }};
const summaryWithLatest = computeGuardrailSummary({{
  status: 'partial',
  statusDetail: aclHint,
  userSource: 'local',
  userSourceLabel: 'Local Host',
  endpointSource: 'remote',
  endpointSourceLabel: 'Remote Telemetry',
  endpointKey: '/api/endpoint-3',
  slotId: 'pool-slot3-shared',
  bounds,
  frequency24h: null,
  latest: twoOfThreePt,
  series24h: [peakItpsPt, twoOfThreePt, rolloverPt],
  sourceLinks: [],
}});
assert.equal(summaryWithLatest.dims.qps.nowVal, twoOfThreePt.mineQps);
assert.equal(summaryWithLatest.sanitizedDetail, aclHint);

// 5b. SLOT OVERLOADED with liveProximity === 0 returns explicit 'Pool errors (0% yours)'
const overloaded0Summary = computeGuardrailSummary({{
  status: 'ok',
  statusDetail: '',
  userSource: 'central',
  userSourceLabel: 'Central',
  endpointSource: 'remote',
  endpointSourceLabel: 'Pool Monitor',
  endpointKey: '/pool/slot2',
  slotId: 'pool-slot2',
  bounds,
  frequency24h: null,
  series24h: [{{ ...peakItpsPt, mineRequests: 0, mineQps: 0, mineInputTps: 0, mineOutputTps: 0, qpsShare: 0, inputTpsShare: 0, outputTpsShare: 0, endpointOverloaded: true, volumeFloorMet: false, wouldTrigger: false }}],
  sourceLinks: [],
}});
assert.equal(overloaded0Summary.verdict, 'SLOT OVERLOADED');
assert.equal(overloaded0Summary.liveProximity, 0);
assert.equal(dangerStateInfo(overloaded0Summary).label, 'Pool errors (0% yours)');

// 6. All-slots staggered timestamps must not inflate 24h counters > 288 or shrink band step below 300s
const baseTs = 1700000040000; // deliberately offset across 5m wall-clock boundaries
const s1Pts = Array.from({{ length: 288 }}, (_, i) => ({{ ...threeOfThreePt, tsMs: baseTs + i * 300_000 }}));
const s2Pts = Array.from({{ length: 288 }}, (_, i) => ({{ ...threeOfThreePt, tsMs: baseTs + 90_000 + i * 300_000 }}));
// 6. resolveFocusedSlot defaults directly to first active/configured slot (never empty 'All slots' mode).
assert.equal(resolveFocusedSlot([
  {{ slotId: 'pool-slot1-shared', endpoint: '/s/1', label: 'Slot 1', activeAgents: [], guardrailBounds: {{ status: 'ok' }} }},
  {{ slotId: 'pool-slot2-shared', endpoint: '/s/2', label: 'Slot 2', activeAgents: ['worker1'], guardrailBounds: {{ status: 'ok' }} }},
], '')?.slotId, 'pool-slot2-shared');
assert.equal(resolveFocusedSlot([
  {{ slotId: 'pool-slot1-shared', endpoint: '/s/1', label: 'Slot 1', activeAgents: [], guardrailBounds: {{ status: 'ok' }} }},
  {{ slotId: 'pool-slot2-shared', endpoint: '/s/2', label: 'Slot 2', activeAgents: ['worker1'], guardrailBounds: {{ status: 'ok' }} }},
], 'pool-slot1-shared')?.slotId, 'pool-slot1-shared');

// 7. Mixed-staleness across slots must surface stale whenever ANY slot exceeds threshold
const refNow = baseTs + 288 * 300_000 + 30_000;
const freshGb = {{ updatedMs: refNow - 30_000, latest: s1Pts[287], series24h: s1Pts }};
const staleGb = {{ updatedMs: refNow - 25 * 60_000, latest: s2Pts[287], series24h: s2Pts }};
const mixedFresh = evaluateGuardrailFreshness([freshGb, staleGb], refNow);
assert.equal(mixedFresh?.isStale, true);
assert.equal(mixedFresh?.shownTsMs, staleGb.updatedMs);

// 8. formatLimitBasis uses dynamic theta and consistent pool-share vs minimum-floor copy
const shareDim = {{ ...summary.dims.input_tps, theta: 0.25, nowTotal: 200000, nowShareCap: 50000, minFloor: 25000 }};
assert.equal(
  formatLimitBasis(shareDim, true, {{ totalLabel: '200k in tok/s', shareCapLabel: '50k in tok/s' }}),
  '25% of shared pool (200k in tok/s total)'
);
const floorDim = {{ ...summary.dims.input_tps, theta: 0.35, nowTotal: 40000, nowShareCap: 14000, minFloor: 25000 }};
assert.equal(
  formatLimitBasis(floorDim, true, {{ totalLabel: '40k in tok/s', shareCapLabel: '14k in tok/s' }}),
  'Minimum floor (higher than 35% of shared pool: 14k in tok/s)'
);
assert.equal(
  formatLimitBasis(floorDim, false),
  'Minimum floor (higher than 35% of shared pool)'
);
assert.equal(
  formatLimitBasis(shareDim, true, {{ totalLabel: '200k in tok/s', shareCapLabel: '50k in tok/s', floorLabel: '25k in tok/s' }}),
  '25% of shared pool (200k in tok/s total) · above 25k in tok/s min floor'
);

// 9. formatThrottleTriggerNote & resolveAgentScopeNote clarity + OSS fallback
assert.equal(
  formatThrottleTriggerNote({{ windowSeconds: 300, minUserRequestsInWindow: 20, overloadErrorRateThreshold: 0.05 }}),
  'Throttles only if you exceed this (with ≥20 reqs/5m) AND pool errors ≥5%.'
);
assert.equal(
  formatThrottleTriggerNote({{ windowSeconds: 300, minUserRequestsInWindow: 0, overloadErrorRateThreshold: 0.08 }}),
  'Throttles only if you exceed this AND pool errors ≥8%.'
);
assert.equal(
  formatThrottleTriggerNote({{ windowSeconds: 300, minUserRequestsInWindow: 10, requireEndpointOverload: false }}),
  'Throttles if you exceed this (with ≥10 reqs/5m) over 5m.'
);
assert.equal(
  formatThrottleTriggerNote({{ windowSeconds: 300, minUserRequestsInWindow: 10, overloadErrorRateThreshold: 0.05, requireEndpointOverload: false }}),
  'Throttles if you exceed this (with ≥10 reqs/5m) over 5m.'
);
assert.equal(
  formatThrottleTriggerNote({{ windowSeconds: 300, minUserRequestsInWindow: 0, overloadErrorRateThreshold: null, requireEndpointOverload: true }}),
  'Throttles only if you exceed this AND the pool is overloaded.'
);
assert.equal(
  formatThrottleTriggerNote({{ windowSeconds: 300, minUserRequestsInWindow: 0, overloadErrorRateThreshold: null }}),
  'Throttles if you exceed this over 5m.'
);
assert.equal(formatThrottleTriggerNote(null), 'Guardrail trigger threshold unavailable.');
assert.equal(resolveThresholdPct(0.25), 25);
assert.equal(resolveThresholdPct(0), null);
assert.equal(resolveThresholdPct(null), null);
assert.equal(resolveThresholdPct(undefined), null);
assert.equal(resolveThresholdPct(Number.NaN), null);
assert.equal(resolveThresholdPct(-0.1), null);
assert.equal(formatOverloadGateClause({{ overloadErrorRateThreshold: 0.05, requireEndpointOverload: false }}), null);
assert.equal(formatOverloadGateClause({{ overloadErrorRateThreshold: 0.05 }}), 'pool errors ≥5%');
assert.equal(formatOverloadGateClause({{ overloadErrorRateThreshold: null, requireEndpointOverload: true }}), 'the pool is overloaded');
assert.equal(formatOverloadGateClause({{ overloadErrorRateThreshold: null }}), null);
assert.equal(formatOverloadGateClause(null), null);
// Absent share/floor thresholds never fabricate 25% or "above 0 min floor"
const floorOnlyDim = {{ ...summary.dims.input_tps, theta: 0, nowTotal: 200000, nowShareCap: 0, minFloor: 25000 }};
assert.equal(formatLimitBasis(floorOnlyDim, true), 'Minimum floor');
const shareOnlyDim = {{ ...summary.dims.input_tps, theta: 0.3, nowTotal: 200000, nowShareCap: 60000, minFloor: 0 }};
assert.equal(
  formatLimitBasis(shareOnlyDim, true, {{ totalLabel: '200k in tok/s', floorLabel: '0.00 in tok/s' }}),
  '30% of shared pool (200k in tok/s total)'
);
assert.equal(formatLimitBasis(shareOnlyDim, false), '30% of shared pool (awaiting pool total)');
const noThreshDim = {{ ...summary.dims.input_tps, theta: 0, nowTotal: 200000, nowShareCap: 0, minFloor: 0 }};
assert.equal(formatLimitBasis(noThreshDim, true), 'No threshold configured');
// computeWindowRateSummary keeps absent theta=0 instead of defaulting to 0.25
const floorOnlyGb = {{
  endpointSource: 'remote',
  userSource: 'local',
  bounds: {{ maxQps: 1, maxQpsShare: 0, maxInputTps: 0, maxInputTpsShare: 0, maxOutputTps: 0, maxOutputTpsShare: 0, minUserRequestsInWindow: 0, windowSeconds: 300, clampHours: null, overloadErrorRateThreshold: null }},
  series24h: [{{ tsMs: 1_797_000_000_000, mineQps: 0.5, endpointQps: 100, mineInputTps: 0, endpointInputTps: 0, mineOutputTps: 0, endpointOutputTps: 0, mineRequests: 150, qpsShare: 0.005, inputTpsShare: 0, outputTpsShare: 0, overloadErrorPct: 0, endpointOverloaded: false, volumeFloorMet: true, wouldTrigger: false }}],
}};
const floorOnlySum = computeGuardrailSummary(floorOnlyGb);
const floorOnlyWin = computeWindowRateSummary({{ guardrailBounds: floorOnlyGb }}, floorOnlySum, '24h');
assert.equal(floorOnlyWin.dims.qps.theta, 0);
assert.equal(floorOnlyWin.dims.qps.effCap, 1);
assert.equal(floorOnlyWin.dims.qps.floorDriven, true);
assert.equal(resolveAgentScopeNote([{{ guardrailBounds: null }}]), DEFAULT_AGENT_SCOPE_NOTE);
assert.equal(
  resolveAgentScopeNote([{{ guardrailBounds: {{ agentScopeNote: 'Your local agents only (user: alex) — not other org users' }} }}]),
  'Your local agents only (user: alex) — not other org users'
);

// 10. sliceGuardrailPointsForWindow strictly excludes out-of-window points (2m vs 30m vs 3h)
const tNow = 1_797_000_000_000;
const sparsePts = [
  {{ ...summary.dims.qps.points[0], tsMs: tNow - 3 * 3_600_000, mine: 9 }},
  {{ ...summary.dims.qps.points[0], tsMs: tNow - 30 * 60_000, mine: 5 }},
  {{ ...summary.dims.qps.points[0], tsMs: tNow - 2 * 60_000, mine: 1 }},
];
const sparseSlot = {{ guardrailBounds: {{ bounds: {{ windowSeconds: 300 }} }} }};
const sl5m = sliceGuardrailPointsForWindow(sparsePts, '5m', sparseSlot, summary);
assert.equal(sl5m.pts.length, 1, '5m slice must exclude 30m-ago point');
assert.equal(sl5m.pts[0].mine, 1);
const sl1h = sliceGuardrailPointsForWindow(sparsePts, '1h', sparseSlot, summary);
assert.equal(sl1h.pts.length, 2, '1h slice must include 2m & 30m points and exclude 3h point');
assert.deepEqual(sl1h.pts.map((p) => p.mine), [5, 1]);
const sl24h = sliceGuardrailPointsForWindow(sparsePts, '24h', sparseSlot, summary);
assert.equal(sl24h.pts.length, 3);
const dense5m = sliceGuardrailPointsForWindow(summary.dims.qps.points, '5m', sparseSlot, summary);
assert.equal(dense5m.pts.length, 2, '5m slice of 5m-spaced series spans exactly 5m (2 endpoints)');
assert.equal(dense5m.pts[1].tsMs - dense5m.pts[0].tsMs, 300_000);

// 11. computeLive5mTotals uses true 5m data and NEVER falls back to 1h totals
const liveFromGb = computeLive5mTotals({{
  mine5m: {{ reqs: 14, tokensIn: 10, tokensCached: 5, tokensOut: 2, tokensThought: 1, totalTokens: 13, errors429: 0 }},
  mine1h: {{ reqs: 999, tokensIn: 99_000_000, tokensCached: 0, tokensOut: 0, tokensThought: 0, totalTokens: 99_000_000, errors429: 7 }},
  guardrailBounds: {{
    userSource: 'local',
    endpointSource: 'remote',
    bounds: {{ windowSeconds: 300, maxQpsShare: 0.25, maxInputTpsShare: 0.25 }},
    latest: {{
      tsMs: tNow,
      mineRequests: 14,
      mineQps: 14 / 300,
      mineInputTps: 10_000,
      mineUncachedInputTps: 1_000,
      mineOutputTps: 20,
      endpointQps: 10,
      endpointInputTps: 1_000_000,
      endpointUncachedInputTps: 100_000,
      endpointOutputTps: 4_000,
    }},
    series24h: [],
  }},
}});
assert.equal(liveFromGb.userRequests, 14);
assert.equal(liveFromGb.userTokensIn, 3_000_000);
assert.equal(liveFromGb.userTokensCached, 2_700_000);
assert.equal(Math.round(liveFromGb.userCacheHitPct), 90);
assert.equal(liveFromGb.userTokensOut, 6_000);
assert.equal(liveFromGb.userTotalTokens, 3_006_000);
assert.equal(liveFromGb.userErrors429, 0);
assert.equal(liveFromGb.poolTotalTokens, 301_200_000);
assert.equal(liveFromGb.shareTotalTokens, 75_300_000);
assert.equal(Math.round(liveFromGb.poolCacheHitPct), 90);

const liveOvlZeroTok = computeLive5mTotals({{
  mine1h: {{ reqs: 5, totalTokens: 5000, errors429: 2 }},
  guardrailBounds: {{
    userSource: 'local',
    endpointSource: 'remote',
    bounds: {{ windowSeconds: 300, maxQpsShare: 0.25 }},
    latest: {{ tsMs: tNow, mineRequests: 0, mineQps: 0, mineInputTps: 0, mineOutputTps: 0, endpointQps: 2, endpointInputTps: 0, endpointOutputTps: 0 }},
    series24h: [],
  }},
}});
assert.equal(liveOvlZeroTok.hasPoolTokens, false);
assert.equal(liveOvlZeroTok.userErrors429, null, 'missing mine5m must not leak mine1h errors429');

const liveFromStoreOnly = computeLive5mTotals({{
  mine5m: {{ reqs: 2, tokensIn: 100, tokensCached: 40, tokensOut: 30, tokensThought: 20, totalTokens: 150, errors429: 1, cacheHitPct: 40 }},
  mine1h: {{ reqs: 50, totalTokens: 90_000, errors429: 9 }},
  guardrailBounds: null,
}});
assert.equal(liveFromStoreOnly.userTotalTokens, 150);
assert.equal(liveFromStoreOnly.userTokensOut, 50);
assert.equal(liveFromStoreOnly.userErrors429, 1);
assert.equal(liveFromStoreOnly.hasPoolTokens, false);

assert.equal(
  computeLive5mTotals({{ mine1h: {{ reqs: 50, totalTokens: 90_000, errors429: 9 }}, guardrailBounds: null }}),
  null,
  'must return null rather than falling back to mine1h when no 5m data exists'
);

assert.ok('{explorer_url}'.length > 0);
"#
    );

    let out = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(&js)
        .output()
        .expect("run node regime parity test");
    assert!(
        out.status.success(),
        "node regime parity failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

fn seed_usage_quota_store(store: &Store, now_ms: i64) {
    ensure_model_tables(store).unwrap();
    ensure_usage_tables(store).unwrap();
    let caller = Caller::new("pr2-cdp-seed");

    upsert_agent(
        store,
        "agent_alpha",
        "worker",
        Some("task-pr2-a"),
        Some(json!({"model": "slot-alpha-3-high"})),
        Some(json!({"runtime_model": "slot-alpha-3-high"})),
    );
    upsert_agent(
        store,
        "agent_beta",
        "worker",
        Some("task-pr2-b"),
        Some(json!({"model": "windowed-pro"})),
        Some(json!({"runtime_model": "windowed-pro"})),
    );

    let gb = json!({
        "status": "ok",
        "status_detail": "exit_code=1 /opt/probe/bad/path stderr fallback active",
        "user_source": "local_collector",
        "user_source_label": "Collector",
        "endpoint_source": "endpoint_probe",
        "endpoint_source_label": "Endpoint Telemetry",
        "endpoint": "/serving/slot-alpha-3",
        "slot_id": "slot-alpha-3",
        "window_seconds": 300,
        "updated_ms": now_ms - 30_000,
        "bounds": {
            "window_seconds": 300,
            "min_user_requests_in_window": 20,
            "max_qps": 0.05,
            "max_qps_share": 0.25,
            "max_input_tps": 25000.0,
            "max_input_tps_share": 0.25,
            "max_output_tps": 500.0,
            "max_output_tps_share": 0.25,
            "clamp_hours": 2.0,
            "overload_error_rate_threshold": 0.05
        },
        "series_24h": [
            {
                "ts_ms": now_ms - 1_500_000,
                "endpoint_qps": 12.0,
                "overload_error_rate": 0.072,
                "endpoint_overloaded": true,
                "endpoint_input_tps": 6560000.0,
                "endpoint_output_tps": 4000.0,
                "mine_requests": 14,
                "mine_qps": 0.0467,
                "mine_input_tps": 2600.0,
                "mine_output_tps": 110.0,
                "qps_share": 0.0038,
                "input_tps_share": 0.00039,
                "output_tps_share": 0.0275,
                "volume_floor_met": false,
                "would_trigger": false
            },
            {
                "ts_ms": now_ms - 1_200_000,
                "endpoint_qps": 12.0,
                "overload_error_rate": 0.068,
                "endpoint_overloaded": true,
                "endpoint_input_tps": 200000.0,
                "endpoint_output_tps": 4000.0,
                "mine_requests": 14,
                "mine_qps": 0.0467,
                "mine_input_tps": 2600.0,
                "mine_output_tps": 110.0,
                "qps_share": 0.0038,
                "input_tps_share": 0.013,
                "output_tps_share": 0.0275,
                "volume_floor_met": false,
                "would_trigger": false
            },
            {
                "ts_ms": now_ms - 600_000,
                "endpoint_qps": 0.18,
                "overload_error_rate": 0.004,
                "endpoint_overloaded": false,
                "endpoint_input_tps": 80000.0,
                "endpoint_output_tps": 1600.0,
                "mine_requests": 24,
                "mine_qps": 0.08,
                "mine_input_tps": 1000.0,
                "mine_output_tps": 120.0,
                "qps_share": 0.44,
                "input_tps_share": 0.0125,
                "output_tps_share": 0.075,
                "volume_floor_met": true,
                "would_trigger": false
            },
            {
                "ts_ms": now_ms - 300_000,
                "endpoint_qps": 8.0,
                "overload_error_rate": 0.002,
                "endpoint_overloaded": false,
                "endpoint_input_tps": 100000.0,
                "endpoint_output_tps": 2500.0,
                "mine_requests": 4,
                "mine_qps": 0.013,
                "mine_input_tps": 800.0,
                "mine_output_tps": 40.0,
                "qps_share": 0.0016,
                "input_tps_share": 0.008,
                "output_tps_share": 0.016,
                "volume_floor_met": false,
                "would_trigger": false
            }
        ],
        "source_links": [
            { "label": "Detector Thresholds", "kind": "config", "target": "models.py" }
        ]
    });

    let m_guard = model_from_json(&json!({
        "id": "slot-alpha-3-high",
        "display_name": "Slot Alpha 3 High",
        "provider": "alpha",
        "surface": "alpha:prod",
        "bucket_id": "slot-alpha-3",
        "status": "live",
        "available": true,
        "no_limit": true,
        "meta": {
            "surface": "alpha:prod",
            "bucket_key": "alpha:prod:slot-alpha-3",
            "slot_family": "slot-alpha-3",
            "slot_label": "Slot Alpha 3",
            "guardrail_bounds": gb,
        }
    }))
    .unwrap();
    let m_win = model_from_json(&json!({
        "id": "windowed-pro",
        "display_name": "Windowed Pro",
        "provider": "beta",
        "surface": "beta:prod",
        "bucket_id": "pool-20h",
        "status": "live",
        "available": true,
        "no_limit": false,
        "quota_pct": 74.0,
        "meta": {
            "surface": "beta:prod",
            "bucket_key": "beta:prod:pool-20h",
            "slot_family": "windowed-slot",
        }
    }))
    .unwrap();
    let m_unmetered = model_from_json(&json!({
        "id": "unmetered-oss",
        "display_name": "Unmetered OSS",
        "provider": "gamma",
        "surface": "gamma:local",
        "bucket_id": "unmetered",
        "status": "live",
        "available": true,
        "no_limit": true,
        "meta": {
            "surface": "gamma:local",
            "bucket_key": "gamma:local:unmetered",
            "slot_family": "unmetered-slot",
        }
    }))
    .unwrap();
    upsert_models_for_provider(store, &caller, "alpha", &[m_guard], now_ms).unwrap();
    upsert_models_for_provider(store, &caller, "beta", &[m_win], now_ms).unwrap();
    upsert_models_for_provider(store, &caller, "gamma", &[m_unmetered], now_ms).unwrap();

    for b in [
        QuotaBucket {
            bucket_key: "alpha:prod:slot-alpha-3".into(),
            provider: "alpha".into(),
            surface: "alpha:prod".into(),
            bucket_id: "slot-alpha-3".into(),
            display_name: "Slot Alpha 3".into(),
            no_limit: true,
            updated_ms: now_ms,
            ..Default::default()
        },
        QuotaBucket {
            bucket_key: "beta:prod:pool-20h".into(),
            provider: "beta".into(),
            surface: "beta:prod".into(),
            bucket_id: "pool-20h".into(),
            display_name: "Beta 20h Pool".into(),
            capacity: Some(1000.0),
            capacity_unit: Some("units".into()),
            window: Some("20h".into()),
            no_limit: false,
            remaining_fraction: Some(0.74),
            remaining_units_est: Some(740.0),
            reset_time_ms: Some(now_ms + 3_600_000),
            burn_pct_per_hr: Some(6.5),
            meta: json!({
                "top_models": ["windowed-pro"],
                "weights_text": "1x base / 2x high"
            }),
            updated_ms: now_ms,
            ..Default::default()
        },
        QuotaBucket {
            bucket_key: "beta:prod:rate-1m".into(),
            provider: "beta".into(),
            surface: "beta:prod".into(),
            bucket_id: "rate-1m".into(),
            display_name: "Beta 1m Rate Ceiling".into(),
            capacity: Some(60.0),
            capacity_unit: Some("rpm".into()),
            window: Some("1m".into()),
            no_limit: false,
            updated_ms: now_ms,
            ..Default::default()
        },
        QuotaBucket {
            bucket_key: "gamma:local:unmetered".into(),
            provider: "gamma".into(),
            surface: "gamma:local".into(),
            bucket_id: "unmetered".into(),
            display_name: "Gamma Unmetered".into(),
            no_limit: true,
            updated_ms: now_ms,
            ..Default::default()
        },
    ] {
        upsert_quota_bucket(store, &caller, b).unwrap();
    }

    for (dt, rem) in [(3_600_000i64, 0.88), (1_800_000, 0.81), (300_000, 0.74)] {
        let ts = now_ms - dt;
        append_quota_sample(
            store,
            &caller,
            QuotaSample {
                id: format!("beta:prod:pool-20h:{ts}"),
                ts_ms: ts,
                bucket_key: "beta:prod:pool-20h".into(),
                remaining_fraction: Some(rem),
                ..Default::default()
            },
            now_ms,
        )
        .unwrap();
    }

    let recs = vec![
        UsageRecord {
            ts_ms: now_ms - 600_000,
            agent_id: "agent_alpha".into(),
            model: "slot-alpha-3-high".into(),
            provider: "alpha".into(),
            endpoint: "/serving/slot-alpha-3".into(),
            bucket_key: "alpha:prod:slot-alpha-3".into(),
            requests: 12,
            tokens_in: 120_000,
            tokens_cached: 80_000,
            tokens_out: 6_000,
            tokens_thought: 2_500,
            errors_429: 0,
            latency_ms: Some(420),
            ..Default::default()
        },
        UsageRecord {
            ts_ms: now_ms - 300_000,
            agent_id: "agent_beta".into(),
            model: "windowed-pro".into(),
            provider: "beta".into(),
            endpoint: "beta:prod".into(),
            bucket_key: "beta:prod:pool-20h".into(),
            requests: 8,
            tokens_in: 60_000,
            tokens_cached: 20_000,
            tokens_out: 3_200,
            tokens_thought: 900,
            errors_429: 1,
            latency_ms: Some(610),
            ..Default::default()
        },
    ];
    append_usage_batch(store, &caller, &recs).unwrap();
}

#[tokio::test]
async fn usage_quota_desktop_and_mobile_light_dark_cdp() {
    if !common::require_chrome_or_skip("usage_quota_test") {
        return;
    }

    let (u, _db, _store) = Ui::start_seeded(
        "usage_quota_cdp.db",
        |store, _db| {
            let now_ms = store.now_ms();
            seed_usage_quota_store(store, now_ms);
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let url = format!("http://{}/?window=Usage", u.addr);
    let script = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, urllib.request
import websockets

url = sys.argv[1]
tmp_base = os.environ.get('TEST_TMPDIR') or os.environ.get('SWARM_TMP_ROOT') or f'/tmp/swarm-{os.getuid()}'
os.makedirs(tmp_base, exist_ok=True)
chrome_profile = tempfile.mkdtemp(prefix='pr2_chrome_', dir=tmp_base)
with open('/dev/null', 'wb') as dn:
    p = subprocess.Popen(
        [
            'google-chrome',
            '--headless=new',
            '--no-sandbox',
            '--disable-gpu',
            f'--user-data-dir={chrome_profile}',
            '--remote-debugging-port=0',
            url,
        ],
        stdout=dn, stderr=subprocess.PIPE, text=True,
    )
    ws_url = None
    deadline = asyncio.get_event_loop().time() + 15
    while True:
        line = p.stderr.readline()
        if 'DevTools listening on ' in line:
            ws_url = line.strip().split('DevTools listening on ', 1)[1]
            break
        if p.poll() is not None or asyncio.get_event_loop().time() > deadline:
            raise RuntimeError('chrome did not start')

    try:
        async def run():
            base = ws_url.replace('ws://', 'http://').split('/devtools/')[0]
            pages = json.loads(urllib.request.urlopen(f'{base}/json').read())
            page_ws = next(x['webSocketDebuggerUrl'] for x in pages if x.get('type') == 'page')
            async with websockets.connect(page_ws, max_size=2**24) as ws:
                cid = 0
                errs = []
                async def call(m, params=None):
                    nonlocal cid
                    cid += 1
                    my = cid
                    await ws.send(json.dumps({'id': my, 'method': m, 'params': params or {}}))
                    while True:
                        raw = await ws.recv()
                        msg = json.loads(raw)
                        if msg.get('method') == 'Runtime.exceptionThrown':
                            errs.append(msg.get('params'))
                        if msg.get('id') == my:
                            if 'error' in msg:
                                raise RuntimeError(msg['error'])
                            return msg.get('result', {})

                async def ev(expr):
                    res = await call('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
                    return res.get('result', {}).get('value')

                await call('Runtime.enable')
                await call('Page.enable')
                await call('Emulation.setDeviceMetricsOverride', {'width': 1440, 'height': 900, 'deviceScaleFactor': 1, 'mobile': False})

                # 1. Wait for ?window=Usage to activate Usage & Quota explorer and load telemetry
                settled = None
                for _ in range(50):
                    settled = await ev("""(() => {
                        const root = document.querySelector('[data-widget="usage-quota"]');
                        const chart = root?.querySelector('imp-timeseries-chart svg.imp-ts-svg');
                        const tbl = root?.querySelector('imp-table tbody tr');
                        return root && chart && tbl ? {
                            activeTab: document.querySelector('.w-win-tab.active')?.textContent || '',
                            y2: root.querySelectorAll('[data-layer="axis-y2"]').length,
                            rows: root.querySelectorAll('imp-table tbody tr').length,
                            hasFilterBar: Boolean(root.querySelector('imp-filter-bar')),
                            groupSelInFilterBar: Boolean(root.querySelector('imp-filter-bar .imp-filter-group')),
                            dupGroupSelects: root.querySelectorAll('.uq-controls [aria-label="Group by"]').length,
                        } : null;
                    })()""")
                    if settled:
                        break
                    await asyncio.sleep(0.15)
                assert settled and settled['activeTab'] == 'Usage', f'Did not activate Usage window: {settled}'
                assert settled['y2'] == 0 and settled['hasFilterBar'] and settled['groupSelInFilterBar'] and settled['dupGroupSelects'] == 0 and settled['rows'] >= 2, settled

                # Verify <imp-filter-bar> Group by switches to agent grouping cleanly and syncs URL
                await ev("(() => { const g = document.querySelector('[data-widget=\"usage-quota\"] imp-filter-bar .imp-filter-group'); if (g) { g.value = 'agent'; g.dispatchEvent(new Event('change', { bubbles: true })); } })()")
                await asyncio.sleep(0.1)
                assert 'group=agent' in (await ev("window.location.search") or ''), 'imp-filter-bar Group by did not update URL'
                await ev("(() => { const g = document.querySelector('[data-widget=\"usage-quota\"] imp-filter-bar .imp-filter-group'); if (g) { g.value = 'model'; g.dispatchEvent(new Event('change', { bubbles: true })); } })()")
                await asyncio.sleep(0.1)
                import os, base64
                cap_dir = os.environ.get('PR2_CAPTURE_DIR')
                if cap_dir:
                    shot = await call('Page.captureScreenshot', {'format': 'png'})
                    with open(os.path.join(cap_dir, 'explore_light_1440x900.png'), 'wb') as f:
                        f.write(base64.b64decode(shot['data']))

                # 2. Switch to combined Slot Pools & Guardrails tab + verify 3-layer plain-English UI, all 3 24h linear charts, and progressive disclosure
                await ev("Array.from(document.querySelectorAll('[data-widget=\"usage-quota\"] imp-tabs [role=\"tab\"]')).find(t => (t.textContent || '').includes('Slot Pools & Guardrails'))?.click()")
                g_snap = None
                for _ in range(30):
                    g_snap = await ev("""(() => {
                        const g = document.querySelector('[data-usage-mode="slots"]');
                        const gr = g?.querySelector('[data-slot-pool-guardrail-section="1"]');
                        if (!g || !gr) return null;
                        const txt = g.textContent || '';
                        const grTxt = gr.textContent || '';
                        return {
                            txt,
                            grTxt,
                            tabTitle: document.querySelector('[data-widget="usage-quota"] imp-tabs [data-tab-id="slots"]')?.getAttribute('title') || '',
                            verdict: gr.querySelector('[data-guardrail-verdict]')?.dataset.guardrailVerdict || '',
                            freshness: g.querySelector('[data-slot-pool-freshness="1"]')?.textContent || '',
                            stale: g.querySelector('[data-slot-pool-freshness="1"]')?.dataset.slotPoolStale || '',
                            scopeText: g.querySelector('[data-slot-pool-scope-pill="1"]')?.textContent || '',
                            charts: Array.from(gr.querySelectorAll('[data-guardrail-chart]')).map(el => el.dataset.guardrailChart),
                            dimTabs: gr.querySelectorAll('[data-guardrail-dim-tab]').length,
                            scaleBtns: gr.querySelectorAll('[data-guardrail-scale]').length,
                            ctrlBars: gr.querySelectorAll('.uq-controls').length,
                            xLabels: Array.from(gr.querySelectorAll('[data-guardrail-chart="qps"] [data-layer="xlabels"] text')).map(t => t.textContent || ''),
                            tiles: gr.querySelectorAll('[data-slot-pool-tile]').length,
                            y2: gr.querySelectorAll('[data-layer="axis-y2"]').length,
                            bands: gr.querySelectorAll('[data-layer="bands"] rect').length,
                            thresholds: gr.querySelectorAll('[data-layer="thresholds"] line').length,
                            url: window.location.search,
                            tabCount: document.querySelectorAll('[data-widget="usage-quota"] imp-tabs [role="tab"]').length,
                            hasTopbarWin: g.querySelectorAll('[data-slot-pool-topbar="1"] [data-slot-pool-telemetry-win]').length,
                            compOpen: g.querySelector('[data-slot-pool-drawer-toggle="comparison"]')?.getAttribute('aria-expanded'),
                            telOpen: g.querySelector('[data-slot-pool-drawer-toggle="telemetry"]')?.getAttribute('aria-expanded'),
                            agOpen: g.querySelector('[data-slot-pool-drawer-toggle="agents"]')?.getAttribute('aria-expanded'),
                        };
                    })()""")
                    if g_snap and g_snap['verdict']:
                        break
                    await asyncio.sleep(0.1)
                if not g_snap:
                    dbg = await ev("({ url: window.location.search, mode: document.querySelector('[data-usage-mode]')?.dataset.usageMode, tabs: Array.from(document.querySelectorAll('[data-widget=\"usage-quota\"] imp-tabs [role=\"tab\"]')).map(t => t.textContent), hasGrSec: Boolean(document.querySelector('[data-slot-pool-guardrail-section=\"1\"]')), bodyTxt: (document.querySelector('[data-widget=\"usage-quota\"]')?.textContent || '').slice(0, 300) })")
                    raise AssertionError(f"g_snap is None! dbg={dbg} errs={errs}")
                assert (
                    g_snap
                    and g_snap['tabCount'] == 3
                    and 'Slot Pools' in g_snap['tabTitle']
                    and g_snap['charts'] == ['qps', 'input_tps', 'output_tps']
                    and g_snap['dimTabs'] == 0
                    and g_snap['scaleBtns'] == 0
                    and g_snap['ctrlBars'] == 0
                    and g_snap['tiles'] == 3
                    and g_snap['y2'] == 0
                    and g_snap['bands'] >= 1
                    and g_snap['thresholds'] == 3
                    and g_snap['hasTopbarWin'] == 6
                    and g_snap['compOpen'] == 'false'
                    and g_snap['telOpen'] == 'false'
                    and g_snap['agOpen'] == 'false'
                ), g_snap
                assert g_snap['freshness'].startswith('Data synced ') and 'PT' in g_snap['freshness'] and g_snap['stale'] == '0', g_snap
                assert g_snap['scopeText'].startswith('Scope: '), g_snap
                assert len(g_snap['xLabels']) == 3 and all('PT' in lbl for lbl in g_snap['xLabels']), g_snap
                assert 'NO_LIMIT' not in g_snap['txt'] and '% remaining' not in g_snap['txt'], g_snap['txt']
                assert 'This Model' not in g_snap['txt'] and 'Active Agents Only' not in g_snap['txt'] and 'All Account Pools' not in g_snap['txt'], g_snap['txt']
                assert 'stderr' not in g_snap['txt'] and '/opt/probe/' not in g_snap['txt'], g_snap['txt']
                assert 'Pool errors' in g_snap['grTxt'] and 'Minimum Activity Floor' in g_snap['grTxt'], g_snap['grTxt']
                assert 'Your recent rate' in g_snap['grTxt'] and 'Your limit' in g_snap['grTxt'] and 'Your agents & tools on this slot' in g_snap['grTxt'], g_snap['grTxt']
                assert 'fair-share limit' not in g_snap['txt'] and 'trigger limit' not in g_snap['txt'] and 'Who is using this slot' not in g_snap['txt'], g_snap['txt']
                assert 'your agents active now' in g_snap['txt'] and ('% of shared pool' in g_snap['grTxt'] or 'Minimum floor (higher than' in g_snap['grTxt']), g_snap['grTxt']
                assert '12.6%' in g_snap['grTxt'] and '2.0M' in g_snap['grTxt'], f"Expected 12.6% 24h proximity and 2.0M linear axis, got: {g_snap['grTxt']}"
                assert 'mode=slots' in g_snap['url'] and 'scale=' not in g_snap['url'], g_snap['url']
                assert await ev("Boolean(document.querySelector('[data-widget=\"usage-quota\"] imp-filter-bar')?.hidden)") is True

                # Open Layer 3 #1 (Technical Metrics & Interval Comparison) -> verify 4 interval counters + unified table
                await ev("document.querySelector('[data-slot-pool-drawer-toggle=\"comparison\"]')?.click()")
                await asyncio.sleep(0.1)
                comp_l3 = await ev("""(() => {
                    const body = document.querySelector('[data-slot-pool-drawer-body="comparison"]');
                    return {
                        expanded: document.querySelector('[data-slot-pool-drawer-toggle="comparison"]')?.getAttribute('aria-expanded'),
                        secCharts: body?.querySelectorAll('[data-slot-pool-secondary-charts="1"] [data-guardrail-chart]').length || 0,
                        counters: body?.querySelectorAll('[data-guardrail-counter]').length || 0,
                        hasUnified: Boolean(body?.querySelector('[data-slot-pool-unified-table="1"]')),
                    };
                })()""")
                assert comp_l3 == {'expanded': 'true', 'secCharts': 0, 'counters': 4, 'hasUnified': True}, comp_l3
                await ev("document.querySelector('[data-slot-pool-drawer-toggle=\"comparison\"]')?.click()")
                await asyncio.sleep(0.06)

                # F1/F2/F3/F4 ESM contract assertions inside real browser runtime
                esm_ok = await ev("""(async () => {
                    const mod = await import('/widgets/usage/usage_explorer.js');
                    const rSlot = mod.readStateFromSearch('?slot=slot-alpha-3');
                    const rLegacyGr = mod.readStateFromSearch('?mode=guardrails&slot=slot-alpha-3');
                    const rPool = mod.readStateFromSearch('?pool=beta:prod:pool-20h');
                    const rAgent = mod.readStateFromSearch('?agent=agent_alpha');
                    const rModel = mod.readStateFromSearch('?model=live-var-a');
                    const norm = mod.normalizeQuotaHistoryPayload({
                        slot_rollups: [{
                            slot_id: 'slot-live',
                            variants: ['live-var-a'],
                            variant_breakdown: [{ model: 'live-var-a', mine_24h: { requests: 17, non_cached_tokens: 900, tokens_cached: 300, tokens_in: 1200, tokens_out: 100, total_tokens: 1300 } }],
                        }],
                    }, {
                        models: [{ id: 'live-var-a', provider: 'alpha' }],
                        quota_buckets: [{
                            bucket_key: 'beta:prod:rate-1m',
                            display_name: 'Beta Rate Live',
                            sharing_scope: 'shared',
                            active_agents_count: 5,
                            eta_exhaust_ms: 501176471,
                            capacity: 60,
                            capacity_unit: 'rpm',
                            window: '1m',
                            meta: { top_models: ['live-var-a'], cost_summary: '1x', aggregate_rpm: 12.5, aggregate_capacity_429_pct: 2.5 },
                            guardrail_bounds: {
                                frequency_24h: {
                                    overloaded_windows: 2,
                                    above_floor_windows: 5,
                                    above_share_windows: 1,
                                    above_both_windows: 0,
                                    tripped_windows: 3,
                                    window_count: 288,
                                },
                            },
                        }],
                    }, '24h');
                    return {
                        rSlot: rSlot.mode === 'slots' && rSlot.focus === 'slot-alpha-3',
                        rLegacyGr: rLegacyGr.mode === 'slots' && rLegacyGr.focus === 'slot-alpha-3',
                        rPool: rPool.mode === 'pools' && rPool.focus === 'beta:prod:pool-20h',
                        rAgent: rAgent.mode === 'explore' && rAgent.groupBy === 'agent' && rAgent.query === 'agent:agent_alpha',
                        rModel: rModel.pendingModelRoute === 'live-var-a',
                        varReqs: norm.slotRollups[0]?.variantBreakdown[0]?.reqs,
                        varUncached: norm.slotRollups[0]?.variantBreakdown[0]?.uncachedInputTokens,
                        modelSlot: norm.models[0]?.slotId,
                        bLabel: norm.quotaBuckets[0]?.label,
                        bScope: norm.quotaBuckets[0]?.scope,
                        bAgents: norm.quotaBuckets[0]?.activeAgentsCount,
                        bRpm: norm.quotaBuckets[0]?.aggregateRpm,
                        freqOverloaded: norm.quotaBuckets[0]?.guardrailBounds?.frequency24h?.overloadedBuckets,
                        freqTripped: norm.quotaBuckets[0]?.guardrailBounds?.frequency24h?.trippedBuckets,
                        freqTotal: norm.quotaBuckets[0]?.guardrailBounds?.frequency24h?.totalBuckets,
                    };
                })()""")
                assert esm_ok == {
                    'rSlot': True, 'rLegacyGr': True, 'rPool': True, 'rAgent': True, 'rModel': True,
                    'varReqs': 17, 'varUncached': 900, 'modelSlot': 'slot-live',
                    'bLabel': 'Beta Rate Live', 'bScope': 'shared', 'bAgents': 5, 'bRpm': 12.5,
                    'freqOverloaded': 2, 'freqTripped': 3, 'freqTotal': 288,
                }, esm_ok

                # Verify all 3 Layer 2 linear charts (qps, input_tps, output_tps) render simultaneously, delayed-snapshot indicator (>45m), and live SSE auto-refresh.
                gr_charts = await ev("Array.from(document.querySelectorAll('[data-slot-pool-guardrail-section=\"1\"] [data-guardrail-chart]')).map(el => el.dataset.guardrailChart)")
                assert gr_charts == ['qps', 'input_tps', 'output_tps'], gr_charts

                stale_and_legacy = await ev("""(async () => {
                    const slotPoolMod = await import('/widgets/usage/slot_pool_view.js');
                    const ueMod = await import('/widgets/usage/usage_explorer.js');
                    const stLegacy = ueMod.readStateFromSearch('?mode=slots&focus=slot-alpha-3&gdim=output_tps&scale=log');
                    const refNow = 1796914800000;
                    const staleTs = refNow - 8 * 3600 * 1000;
                    const dayAgoTs = refNow - 24 * 3600 * 1000;
                    const pStale = ueMod.normalizeQuotaHistoryPayload({
                        now_ms: refNow,
                        slot_rollups: [{
                            slot_id: 'slot-alpha-3',
                            label: 'Slot 3 · Ultra',
                            endpoint: '/serving/slot-alpha-3',
                            guardrail_bounds: {
                                updated_ms: staleTs,
                                bounds: { max_qps: 1.0, max_qps_share: 0.25, max_input_tps: 25000, max_input_tps_share: 0.25, max_output_tps: 500, max_output_tps_share: 0.25, window_seconds: 300 },
                                series_24h: [
                                    { ts_ms: dayAgoTs, endpoint_qps: 20.0, mine_qps: 0.1, endpoint_input_tps: 4000000, mine_input_tps: 20000, endpoint_output_tps: 10000, mine_output_tps: 100 },
                                    { ts_ms: staleTs, endpoint_qps: 16.0, mine_qps: 0.05, endpoint_input_tps: 3200000, mine_input_tps: 10000, endpoint_output_tps: 8000, mine_output_tps: 80 },
                                ],
                            },
                        }],
                    }, {}, '24h');
                    const host = { fmtCompact: (n) => String(n), fmtTokens: (n) => String(n), fmtPct: (n) => String(n) };
                    const el = slotPoolMod.renderSlotPoolView(pStale, stLegacy, host, {
                        onSelectSlot: () => {},
                        onOpenGuardrail: () => {},
                        guardrail: {
                            onSelectSlot: () => {},
                            onToggleHighlight: () => {},
                            onExploreSlotUsage: () => {},
                            onSwitchAgents: () => {},
                        },
                    });
                    const fresh = el.querySelector('[data-slot-pool-freshness="1"]');
                    const yTicks = Array.from(el.querySelectorAll('[data-guardrail-chart] [data-layer="grid"] text')).map(t => t.textContent || '');
                    return {
                        noGdimProp: !('guardrailDim' in stLegacy),
                        linearForced: stLegacy.scale === 'linear',
                        updatedMs: pStale.slotRollups[0]?.guardrailBounds?.updatedMs,
                        staleFlag: fresh?.dataset.slotPoolStale || '',
                        staleText: fresh?.textContent || '',
                        charts: el.querySelectorAll('[data-slot-pool-guardrail-section="1"] [data-guardrail-chart]').length,
                        hasZeroTick: yTicks.some(t => t === '0.000' || t === '0'),
                    };
                })()""")
                assert stale_and_legacy['noGdimProp'] is True and stale_and_legacy['linearForced'] is True, stale_and_legacy
                assert stale_and_legacy['updatedMs'] == 1796914800000 - 8 * 3600 * 1000, stale_and_legacy
                assert stale_and_legacy['staleFlag'] == '1' and stale_and_legacy['staleText'].startswith('Delayed · ') and '8h ago' in stale_and_legacy['staleText'], stale_and_legacy
                assert stale_and_legacy['charts'] == 3 and stale_and_legacy['hasZeroTick'] is True, stale_and_legacy

                # Live SSE auto-refresh test: switch to 5m live and mutate guardrail_bounds + emit quota.updated while mounted (no reload)
                await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"5m\"]')?.click()")
                await asyncio.sleep(0.1)
                before_limit = await ev("document.querySelector('[data-slot-pool-tile=\"limit\"]')?.textContent || ''")
                assert '625 out tok/s' in before_limit and '2.5k' in before_limit, before_limit
                live_mut_ok = await ev("""(async () => {
                    const rowResp = await (await fetch('/api/read', {
                        method: 'POST',
                        headers: { 'content-type': 'application/json' },
                        body: JSON.stringify({ TableGet: { table: 'models', pk: { Text: 'slot-alpha-3-high' } } }),
                    })).json();
                    const prevMeta = rowResp?.TableRow?.columns?.meta?.Json || {};
                    const gb = JSON.parse(JSON.stringify(prevMeta.guardrail_bounds || {}));
                    if (!Array.isArray(gb.series_24h) || gb.series_24h.length === 0) {
                        return { ok: false, err: 'missing guardrail_bounds', rowResp };
                    }
                    const nowMs = Date.now();
                    gb.updated_ms = nowMs;
                    gb.series_24h = gb.series_24h.concat([{
                        ts_ms: nowMs - 60000,
                        endpoint_qps: 24.0,
                        overload_error_rate: 0.001,
                        endpoint_overloaded: false,
                        endpoint_input_tps: 200000.0,
                        endpoint_output_tps: 4000.0,
                        mine_requests: 15,
                        mine_qps: 0.05,
                        mine_input_tps: 2500.0,
                        mine_output_tps: 100.0,
                        qps_share: 0.0021,
                        input_tps_share: 0.0125,
                        output_tps_share: 0.025,
                        volume_floor_met: false,
                        would_trigger: false,
                    }]);
                    const nextMeta = Object.assign({}, prevMeta, { guardrail_bounds: gb });
                    const commitRes = await fetch('/api/commit', {
                        method: 'POST',
                        headers: { 'content-type': 'application/json' },
                        body: JSON.stringify({
                            ops: [{
                                TablePatch: {
                                    table: 'models',
                                    pk: { Text: 'slot-alpha-3-high' },
                                    fields: { meta: { Json: nextMeta } },
                                    actor: 'human:owner',
                                    silent: true,
                                },
                            }],
                        }),
                    });
                    const evRes = await fetch('/api/event', {
                        method: 'POST',
                        headers: { 'content-type': 'application/json' },
                        body: JSON.stringify({ kind: 'quota.updated', target: 'quota', payload: { ts_ms: nowMs } }),
                    });
                    return { ok: commitRes.ok && evRes.ok, cs: commitRes.status, es: evRes.status };
                })()""")
                assert live_mut_ok.get('ok') is True, live_mut_ok
                after_limit = ''
                for _ in range(40):
                    after_limit = await ev("document.querySelector('[data-slot-pool-tile=\"limit\"]')?.textContent || ''")
                    if '4.0k' in after_limit:
                        break
                    await asyncio.sleep(0.1)
                assert '4.0k' in after_limit and '1.0k out tok/s' in after_limit, f"Expected live SSE update to 4.0k pool / 1.0k cap without page reload, got: {after_limit}"
                live_fresh = await ev("document.querySelector('[data-slot-pool-freshness=\"1\"]')?.textContent || ''")
                assert 'just now' in live_fresh and 'PT' in live_fresh, live_fresh

                # 3. Check Quota Pools tab across regimes (windowed_pool + unmetered) + filter bar filtering & resultCount
                await ev("Array.from(document.querySelectorAll('[data-widget=\"usage-quota\"] imp-tabs [role=\"tab\"]')).find(t => (t.textContent || '').includes('Quota Pools'))?.click()")
                await asyncio.sleep(0.15)
                pools_txt = await ev("document.querySelector('[data-usage-mode=\"pools\"]')?.textContent || ''")
                assert 'Windowed Pool' in pools_txt and 'Shared Guardrail' in pools_txt and 'Unmetered' in pools_txt, pools_txt
                assert 'Open in Slot Pools & Guardrails →' in pools_txt and 'Open in Shared Model Slots' not in pools_txt, pools_txt
                assert 'of your limit' in pools_txt and 'fair-share limit' not in pools_txt and 'trigger limit' not in pools_txt, pools_txt

                # Mixed-slot regression check: focusing a slot lacking guardrailBounds shows pending state for THAT slot instead of leaking slot 1's bounds
                mixed_ok = await ev("""(async () => {
                    const slotPoolMod = await import('/widgets/usage/slot_pool_view.js');
                    const ueMod = await import('/widgets/usage/usage_explorer.js');
                    const p = ueMod.normalizeQuotaHistoryPayload({
                        slot_rollups: [
                            { slot_id: 'pool-slot1-shared', label: 'Slot 1 · Pro', tier: 'Pro', guardrail_bounds: { max_qps: 1.0, max_qps_share: 0.25, max_input_tps: 25000, max_input_tps_share: 0.25, max_output_tps: 500, max_output_tps_share: 0.25, series_24h: [] } },
                            { slot_id: 'pool-slot2-shared', label: 'Slot 2 · Backup', tier: 'Backup', guardrail_bounds: null },
                        ],
                    }, {}, '24h');
                    const st = ueMod.readStateFromSearch('?mode=slots&focus=pool-slot2-shared');
                    const host = { fmtCompact: (n) => String(n), fmtTokens: (n) => String(n), fmtPct: (n) => String(n) };
                    const el = slotPoolMod.renderSlotPoolView(p, st, host, {
                        onSelectSlot: () => {},
                        onOpenGuardrail: () => {},
                        guardrail: {
                            onSelectSlot: () => {},
                            onToggleHighlight: () => {}, onExploreSlotUsage: () => {}, onSwitchAgents: () => {},
                        },
                    });
                    const sec = el.querySelector('[data-slot-pool-guardrail-section="1"]');
                    return {
                        txt: sec?.textContent || '',
                        verdictCount: sec?.querySelectorAll('[data-guardrail-verdict]').length || 0,
                    };
                })()""")
                assert mixed_ok['verdictCount'] == 0 and 'Shared slot limits pending for Slot 2 · Backup' in mixed_ok['txt'], mixed_ok
                ph_txt = await ev("document.querySelector('[data-widget=\"usage-quota\"] imp-filter-bar .imp-filter-input')?.getAttribute('placeholder') || ''")
                assert '-regime:unmetered' in ph_txt and '-status:unavailable' not in ph_txt, ph_txt
                await ev("(() => { const inp = document.querySelector('[data-widget=\"usage-quota\"] imp-filter-bar .imp-filter-input'); if (inp) { inp.value = 'regime:unmetered'; inp.dispatchEvent(new Event('input', { bubbles: true })); } })()")
                await asyncio.sleep(0.12)
                pool_flt = await ev("({ cnt: document.querySelector('[data-widget=\"usage-quota\"] imp-filter-bar .imp-filter-count')?.textContent?.trim() || '', txt: document.querySelector('[data-usage-mode=\"pools\"]')?.textContent || '' })")
                assert pool_flt['cnt'] in ('1', '1 match') and 'Unmetered' in pool_flt['txt'] and 'Windowed Pool' not in pool_flt['txt'], pool_flt
                await ev("document.querySelector('[data-widget=\"usage-quota\"] imp-filter-bar [data-filter-reset=\"1\"]')?.click()")
                await asyncio.sleep(0.12)

                # 4. Light & Dark across 1440x900, 443x511, and 390x844 (0 horizontal overflow)
                await ev("Array.from(document.querySelectorAll('[data-widget=\"usage-quota\"] imp-tabs [role=\"tab\"]')).find(t => (t.textContent || '').includes('Slot Pools & Guardrails'))?.click()")
                await asyncio.sleep(0.1)
                for theme in ('light', 'dark'):
                    await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                    await asyncio.sleep(0.1)
                    for (vw, vh) in ((1440, 900), (443, 511), (390, 844)):
                        await call('Emulation.setDeviceMetricsOverride', {'width': vw, 'height': vh, 'deviceScaleFactor': 1, 'mobile': vw < 600})
                        await asyncio.sleep(0.2)
                        vp = await ev("""(() => {
                            const xTexts = Array.from(document.querySelectorAll('[data-guardrail-chart="qps"] [data-layer="xlabels"] text'));
                            const xRects = xTexts.map(t => t.getBoundingClientRect()).filter(r => r.width > 0);
                            let xOverlap = false;
                            for (let i = 1; i < xRects.length; i += 1) {
                                if (xRects[i].left < xRects[i - 1].right - 0.5) xOverlap = true;
                            }
                            return {
                                docOverflow: document.documentElement.scrollWidth > document.documentElement.clientWidth,
                                tiles: document.querySelectorAll('[data-slot-pool-tile]').length,
                                charts: document.querySelectorAll('[data-slot-pool-guardrail-section="1"] [data-guardrail-chart]').length,
                                scaleBtns: document.querySelectorAll('[data-guardrail-scale]').length,
                                xOverlap,
                            };
                        })()""")
                        assert vp['docOverflow'] is False and vp['xOverlap'] is False, f'Overflow/x-label overlap at {theme} {vw}x{vh}: {vp}'
                        assert vp['tiles'] == 3 and vp['charts'] == 3 and vp['scaleBtns'] == 0, vp
                        import os, base64
                        cap_dir = os.environ.get('PR2_CAPTURE_DIR')
                        if cap_dir and vw in (1440, 443):
                            shot = await call('Page.captureScreenshot', {'format': 'png'})
                            with open(os.path.join(cap_dir, f'guardrails_{theme}_{vw}x{vh}.png'), 'wb') as f:
                                f.write(base64.b64decode(shot['data']))
                            if vw == 443 and theme == 'light':
                                await ev("document.querySelector('[data-guardrail-chart]')?.scrollIntoView({block:'center'})")
                                await asyncio.sleep(0.15)
                                shot2 = await call('Page.captureScreenshot', {'format': 'png'})
                                with open(os.path.join(cap_dir, 'guardrails_chart_light_443x511.png'), 'wb') as f:
                                    f.write(base64.b64decode(shot2['data']))

                assert len(errs) == 0, f'Unexpected JS errors: {errs}'

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
        shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&url]).await {
        assert!(
            out.status.success(),
            "usage_quota CDP failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
}

fn seed_slot_pool_detail_store(store: &Store, now_ms: i64) {
    ensure_model_tables(store).unwrap();
    ensure_usage_tables(store).unwrap();
    let caller = Caller::new("slot-pool-cdp-seed");

    let slot_specs = [
        (
            "pool-slot1-shared",
            "Slot 1 · Pro",
            "/api/endpoint-1",
            "pool-slot1-shared-high",
            12.5_f64,
            0.18_f64,
            0.004_f64,
            false,
            false,
            false,
            0usize,
            320_i64,
        ),
        (
            "pool-slot2-shared",
            "Slot 2 · Backup",
            "/api/endpoint-2",
            "pool-slot2-shared-high",
            4.2_f64,
            1.45_f64,
            0.012_f64,
            false,
            true,
            false,
            0usize,
            540_i64,
        ),
        (
            "pool-slot3-shared",
            "Slot 3 · Ultra",
            "/api/endpoint-3",
            "pool-slot3-shared-high",
            8.0_f64,
            2.60_f64,
            0.072_f64,
            true,
            true,
            true,
            2usize,
            890_i64,
        ),
        (
            "pool-slot4-shared",
            "Slot 4 · Flash",
            "/api/endpoint-4",
            "pool-slot4-shared-high",
            22.0_f64,
            0.40_f64,
            0.058_f64,
            true,
            false,
            false,
            0usize,
            190_i64,
        ),
    ];

    let mut usage_recs = Vec::new();
    let mut primary_models = Vec::new();
    for (
        idx,
        (
            slot_id,
            slot_label,
            endpoint,
            model_id,
            ep_qps,
            mine_qps,
            ovl_err,
            overloaded,
            floor_met,
            tripped,
            errs429,
            base_lat,
        ),
    ) in slot_specs.iter().enumerate()
    {
        let agent_id = format!("agent_slot_{}", idx + 1);
        upsert_agent(
            store,
            &agent_id,
            "worker",
            Some(&format!("task-slot-pool-{}", idx + 1)),
            Some(json!({"model": model_id})),
            Some(json!({"runtime_model": model_id})),
        );

        let mut series_24h = Vec::new();
        for step in (0..24).rev() {
            let ts_ms = now_ms - (step as i64) * 3_600_000;
            let wave = 0.78 + 0.08 * ((step % 5) as f64);
            let cur_ep_qps = ep_qps * wave;
            let cur_mine_qps = mine_qps * (0.72 + 0.09 * ((step % 4) as f64));
            let cur_overloaded = *overloaded && step <= 3;
            let cur_tripped = *tripped && step <= 1;
            let cur_err = if cur_overloaded { *ovl_err } else { (*ovl_err * 0.25).min(0.018) };
            series_24h.push(json!({
                "ts_ms": ts_ms,
                "endpoint_qps": cur_ep_qps,
                "overload_error_rate": cur_err,
                "endpoint_overloaded": cur_overloaded,
                "endpoint_input_tps": cur_ep_qps * 12_000.0,
                "endpoint_output_tps": cur_ep_qps * 420.0,
                "mine_requests": (cur_mine_qps * 300.0).round() as u64,
                "mine_qps": cur_mine_qps,
                "mine_input_tps": cur_mine_qps * 10_000.0,
                "mine_output_tps": cur_mine_qps * 360.0,
                "qps_share": (cur_mine_qps / cur_ep_qps.max(0.01)),
                "input_tps_share": (cur_mine_qps * 10_000.0) / (cur_ep_qps * 12_000.0).max(1.0),
                "output_tps_share": (cur_mine_qps * 360.0) / (cur_ep_qps * 420.0).max(1.0),
                "volume_floor_met": *floor_met,
                "would_trigger": cur_tripped,
            }));
        }

        let gb = json!({
            "status": "ok",
            "status_detail": "Guardrail synced",
            "user_source": "local_collector",
            "user_source_label": "Collector",
            "endpoint_source": "endpoint_probe",
            "endpoint_source_label": "Remote Endpoint",
            "endpoint": endpoint,
            "slot_id": slot_id,
            "window_seconds": 300,
            "updated_ms": now_ms - 30_000,
            "bounds": {
                "window_seconds": 300,
                "min_user_requests_in_window": 20,
                "max_qps": 0.50,
                "max_qps_share": 0.25,
                "max_input_tps": 15000.0,
                "max_input_tps_share": 0.25,
                "max_output_tps": 500.0,
                "max_output_tps_share": 0.25,
                "clamp_hours": 2.0,
                "overload_error_rate_threshold": 0.05
            },
            "series_24h": series_24h,
            "source_links": []
        });

        let mut series_7d = Vec::new();
        for h_idx in 0..24i64 {
            let ts_ms = now_ms - (23 - h_idx) * 3_600_000;
            let is_gap = h_idx == 2;
            let req_p = (ep_qps * 3600.0)
                * (if h_idx == 10 { 2.2 } else { 0.8 + 0.05 * ((h_idx % 5) as f64) });
            let req_u = (mine_qps * 3600.0).round() as u64 + if h_idx == 10 { 50 } else { 0 };
            series_7d.push(json!({
                "ts_ms": ts_ms,
                "user_requests": if is_gap { json!(null) } else { json!(req_u) },
                "user_errors_429": if is_gap { json!(null) } else { json!(if h_idx == 10 { *errs429 } else { 0 }) },
                "user_tokens_in": if is_gap { json!(null) } else { json!(req_u * 8000) },
                "user_tokens_cached": if is_gap { json!(null) } else { json!(req_u * 6400) },
                "user_tokens_out": if is_gap { json!(null) } else { json!(req_u * 300) },
                "user_tokens_thought": if is_gap { json!(null) } else { json!(req_u * 120) },
                "user_total_tokens": if is_gap { json!(null) } else { json!(req_u * 8420) },
                "user_cache_hit_pct": if is_gap { json!(null) } else { json!(80.0) },
                "pool_requests": req_p.round(),
                "pool_denied_429": if h_idx == 10 { 4.0 } else { 0.0 },
                "pool_tokens_in": (req_p * 10_000.0).round(),
                "pool_tokens_out": (req_p * 320.0).round(),
                "pool_tokens_thought": (req_p * 180.0).round(),
                "pool_total_tokens": (req_p * 10_500.0).round(),
                "pool_orig_prefill_tokens": (req_p * 10_000.0).round(),
                "pool_cache_hit_tokens": (req_p * 9_100.0).round(),
                "pool_cache_hit_pct": 91.0,
                "pool_smeared_compute_units": (req_p * 0.25).round(),
                "pool_admitted_compute_units": (req_p * 0.22).round(),
                "pool_backend_generated_tokens": (req_p * 520.0).round(),
                "pool_ttft_p50_ms": (*base_lat as f64) * 0.65,
                "pool_ttft_mean_ms": *base_lat as f64,
                "pool_decode_slot_util_pct": 14.5 + (h_idx % 4) as f64,
            }));
        }
        let mk_win = |mult: f64, ts_opt: Option<i64>, obs_hrs: usize, pool_obs_hrs: usize, tot_hrs: usize| {
            let pr = if pool_obs_hrs == 0 {
                0.0
            } else {
                (ep_qps * 3600.0 * mult).round()
            };
            let ur = if obs_hrs == 0 {
                0
            } else {
                ((mine_qps * 3600.0 * mult).round() as u64).max(1)
            };
            json!({
                "ts_ms": ts_opt,
                "user_observed_hours": obs_hrs,
                "pool_observed_hours": pool_obs_hrs,
                "pool_in_observed_hours": pool_obs_hrs,
                "pool_out_observed_hours": pool_obs_hrs,
                "pool_think_observed_hours": pool_obs_hrs,
                "pool_denied_observed_hours": pool_obs_hrs,
                "pool_smeared_observed_hours": pool_obs_hrs,
                "pool_admitted_observed_hours": pool_obs_hrs,
                "pool_backend_gen_observed_hours": pool_obs_hrs,
                "pool_gateway_gen_observed_hours": pool_obs_hrs,
                "total_hours": tot_hrs,
                "user": {
                    "requests": ur,
                    "errors_429": if obs_hrs == 0 { 0 } else { *errs429 },
                    "tokens_in": ur * 8000,
                    "tokens_cached": ur * 6400,
                    "tokens_out": ur * 300,
                    "tokens_thought": ur * 120,
                    "total_tokens": ur * 8420,
                    "cache_hit_pct": if obs_hrs == 0 { serde_json::Value::Null } else { json!(80.0) },
                    "denied_pct": if obs_hrs == 0 { serde_json::Value::Null } else { json!(0.5) },
                },
                "fair_share": {
                    "requests": (pr * 0.25).round(),
                    "denied_429": if pool_obs_hrs == 0 { 0.0 } else { 1.0 },
                    "tokens_in": (pr * 2500.0).round(),
                    "tokens_out": (pr * 80.0).round(),
                    "tokens_thought": (pr * 45.0).round(),
                    "total_tokens": (pr * 2625.0).round(),
                },
                "pool": {
                    "requests": pr,
                    "denied_429": if pool_obs_hrs == 0 { 0.0 } else { 4.0 },
                    "tokens_in": (pr * 10_000.0).round(),
                    "tokens_out": (pr * 320.0).round(),
                    "tokens_thought": (pr * 180.0).round(),
                    "total_tokens": (pr * 10_500.0).round(),
                    "cache_hit_pct": if pool_obs_hrs == 0 { serde_json::Value::Null } else { json!(91.0) },
                    "denied_pct": if pool_obs_hrs == 0 { serde_json::Value::Null } else { json!(0.2) },
                    "smeared_compute_units": (pr * 0.25).round(),
                    "admitted_compute_units": (pr * 0.22).round(),
                    "backend_generated_tokens": (pr * 520.0).round(),
                    "gateway_generated_tokens": (pr * 500.0).round(),
                    "ttft_p50_ms": if pool_obs_hrs == 0 { serde_json::Value::Null } else { json!((*base_lat as f64) * 0.65) },
                    "ttft_mean_ms": if pool_obs_hrs == 0 { serde_json::Value::Null } else { json!(*base_lat as f64) },
                    "decode_slot_util_pct": if pool_obs_hrs == 0 { serde_json::Value::Null } else { json!(16.0) },
                }
            })
        };
        let is_slot4 = *slot_id == "pool-slot4-shared";
        let peak_ts_ms = if *slot_id == "pool-slot2-shared" {
            now_ms - 11 * 3_600_000
        } else {
            now_ms - 13 * 3_600_000
        };
        let st = json!({
            "slot_id": slot_id,
            "label": slot_label,
            "serving_path": endpoint,
            "backing_recipe": format!("models/{slot_id}-raw-thoughts"),
            "quota_policy": "internal (NO_LIMIT) · pool-api",
            "fair_share_fraction": 0.25,
            "status": "ok",
            "deny_reasons": if *errs429 > 0 { vec!["RATE_LIMITED"] } else { vec![] },
            "labels": {
                "compute_title": "Pool Compute Units (CU/h)",
                "compute_kpi_title": "Pool CU (Avg / Adm)",
                "compute_sub": "Pool CUs",
                "gen_parity_title": "Backend Gen vs Gateway Out+Think (tok/h)",
                "gen_parity_kpi_title": "Backend vs Gateway",
                "gen_parity_primary": "Backend Gen",
                "gen_parity_secondary": "Gateway Out+Think"
            },
            "updated_ms": now_ms - 30_000,
            "windows": {
                "w1h": if is_slot4 { mk_win(1.0, None, 0, 0, 1) } else { mk_win(1.0, None, 1, 1, 1) },
                "w6h": mk_win(5.5, None, 6, 6, 6),
                "w24h": mk_win(20.0, None, 23, 24, 24),
                "w7d": mk_win(120.0, None, 100, 168, 168),
                "peak_hour": mk_win(2.2, Some(peak_ts_ms), 1, 1, 1),
            },
            "series_7d": series_7d,
        });

        let m = model_from_json(&json!({
            "id": model_id,
            "display_name": slot_label,
            "provider": "primary",
            "surface": endpoint,
            "bucket_id": slot_id,
            "status": "live",
            "available": true,
            "no_limit": true,
            "meta": {
                "surface": endpoint,
                "bucket_key": format!("primary:{endpoint}:{slot_id}"),
                "slot_family": slot_id,
                "slot_label": slot_label,
                "guardrail_bounds": gb,
                "slot_telemetry": st,
                "source_links": [
                    {
                        "kind": "monitoring",
                        "label": format!("Slot Monitor ({slot_id})"),
                        "url": format!("https://monitoring.example.test/slots/{slot_id}")
                    },
                    {
                        "kind": "monitoring",
                        "label": "Pool Throughput Dashboard",
                        "url": format!("https://monitoring.example.test/pool/{slot_id}")
                    }
                ],
            }
        }))
        .unwrap();
        primary_models.push(m);

        upsert_quota_bucket(
            store,
            &caller,
            QuotaBucket {
                bucket_key: format!("primary:{endpoint}:{slot_id}"),
                provider: "primary".into(),
                surface: (*endpoint).into(),
                bucket_id: (*slot_id).into(),
                display_name: (*slot_label).into(),
                no_limit: true,
                updated_ms: now_ms,
                ..Default::default()
            },
        )
        .unwrap();

        for b_idx in 0..8i64 {
            usage_recs.push(UsageRecord {
                ts_ms: now_ms - (b_idx + 1) * 3_600_000 + 60_000,
                agent_id: agent_id.clone(),
                model: (*model_id).into(),
                provider: "primary".into(),
                endpoint: (*endpoint).into(),
                bucket_key: format!("primary:{endpoint}:{slot_id}"),
                requests: 12,
                tokens_in: 85_000,
                tokens_cached: 50_000,
                tokens_out: 3_400,
                tokens_thought: 1_200,
                errors_429: if b_idx <= 1 { *errs429 as i64 } else { 0 },
                latency_ms: Some(base_lat + ((b_idx % 4) * 45)),
                ..Default::default()
            });
        }
    }

    // Also include a non-slot-pool model to prove Slot Pools view excludes non-slot-pool models
    let m_non_slot = model_from_json(&json!({
        "id": "windowed-pro",
        "display_name": "Windowed Pro",
        "provider": "beta",
        "surface": "beta:prod",
        "bucket_id": "pool-20h",
        "status": "live",
        "available": true,
        "no_limit": false,
        "meta": {
            "surface": "beta:prod",
            "bucket_key": "beta:prod:pool-20h",
            "slot_family": "windowed-slot",
        }
    }))
    .unwrap();
    upsert_models_for_provider(store, &caller, "primary", &primary_models, now_ms).unwrap();
    upsert_models_for_provider(store, &caller, "beta", &[m_non_slot], now_ms).unwrap();
    append_usage_batch(store, &caller, &usage_recs).unwrap();
}

#[tokio::test]
async fn slot_pool_detail_view_cdp_test() {
    if !common::require_chrome_or_skip("usage_quota_test") {
        return;
    }

    let (u, _db, _store) = Ui::start_seeded(
        "slot_pool_detail_cdp.db",
        |store, _db| {
            let now_ms = store.now_ms();
            seed_slot_pool_detail_store(store, now_ms);
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;
    u.req(
        "POST",
        "/tmux/api/cmd",
        Some(r#"{"cmd":"select-window -t Usage"}"#),
        200,
    )
    .await;

    let url = format!("http://{}/?window=Usage&mode=slots", u.addr);
    let script = r#"
import asyncio, base64, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

url = sys.argv[1]
tmp_base = os.environ.get('TEST_TMPDIR') or os.environ.get('SWARM_TMP_ROOT') or f'/tmp/swarm-{os.getuid()}'
os.makedirs(tmp_base, exist_ok=True)
chrome_profile = tempfile.mkdtemp(prefix='imp_slot_pool_cdp_', dir=tmp_base)
p = subprocess.Popen([
    '/usr/bin/google-chrome',
    '--headless=new',
    '--no-sandbox',
    '--disable-gpu',
    '--remote-debugging-port=0',
    f'--user-data-dir={chrome_profile}',
    url,
], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

try:
    port = None
    for _ in range(80):
        pf = os.path.join(chrome_profile, 'DevToolsActivePort')
        if os.path.exists(pf):
            lines = open(pf).read().splitlines()
            if lines and lines[0].isdigit():
                port = int(lines[0])
                break
        time.sleep(0.1)
    assert port, 'DevToolsActivePort did not appear'

    ws_url = None
    for _ in range(50):
        try:
            targets = json.loads(urllib.request.urlopen(f'http://127.0.0.1:{port}/json').read())
            pages = [t for t in targets if t.get('type') == 'page']
            if pages:
                ws_url = pages[0]['webSocketDebuggerUrl']
                break
        except Exception:
            pass
        time.sleep(0.1)
    assert ws_url, 'No page target'

    async def run():
        async with websockets.connect(ws_url, max_size=32*1024*1024) as ws:
            msg_id = 0
            errs = []
            async def call(method, params=None):
                nonlocal msg_id
                msg_id += 1
                mid = msg_id
                await ws.send(json.dumps({'id': mid, 'method': method, 'params': params or {}}))
                while True:
                    msg = json.loads(await ws.recv())
                    if msg.get('id') == mid:
                        if 'error' in msg:
                            raise RuntimeError(msg['error'])
                        return msg.get('result', {})
                    if msg.get('method') == 'Runtime.exceptionThrown':
                        errs.append(str(msg['params']))
            async def ev(expr):
                r = await call('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
                if 'exceptionDetails' in r:
                    raise RuntimeError(f"JS error: {r['exceptionDetails']}")
                return r.get('result', {}).get('value')

            await call('Runtime.enable')
            await call('Emulation.setDeviceMetricsOverride', {'width': 1440, 'height': 900, 'deviceScaleFactor': 1, 'mobile': False})

            ready = False
            for _ in range(80):
                ready = await ev("document.querySelectorAll('[data-slot-pool-card]').length === 4 && document.querySelectorAll('[data-slot-pool-quick-pill]').length === 4")
                if ready:
                    break
                await asyncio.sleep(0.15)
            if not ready:
                dbg = await ev("""(() => ({
                    href: window.location.href,
                    activeWin: document.querySelector('.w-win-tab.active')?.textContent || '',
                    hasWidget: Boolean(document.querySelector('[data-widget="usage-quota"]')),
                    widgetTxt: document.querySelector('[data-widget="usage-quota"]')?.textContent?.slice(0, 400) || '',
                    cards: document.querySelectorAll('[data-slot-pool-card]').length,
                    pills: document.querySelectorAll('[data-slot-pool-quick-pill]').length,
                }))()""")
                raise AssertionError(f'Slot Pools view did not render: dbg={dbg}, errs={errs}')

            state = await ev("""(() => ({
                cards: Array.from(document.querySelectorAll('[data-slot-pool-card]')).map(el => el.dataset.slotPoolCard),
                quickPills: Array.from(document.querySelectorAll('[data-slot-pool-quick-pill]')).map(el => el.dataset.slotPoolQuickPill),
                hasShowAllTop: Boolean(document.querySelector('[data-slot-pool-quick-strip="1"] [data-slot-pool-show-all="1"]')),
                pathsChips: Array.from(document.querySelectorAll('.slot-pool-path-chip')).map(el => el.textContent || ''),
                dangerBadges: Array.from(document.querySelectorAll('[data-slot-pool-danger-badge]')).map(el => el.textContent || ''),
                nowBadges: Array.from(document.querySelectorAll('[data-slot-pool-now-badge]')).map(el => ({
                    text: el.textContent || '',
                    state: el.getAttribute('state') || '',
                })),
                peakBadges: Array.from(document.querySelectorAll('[data-slot-pool-peak-badge]')).map(el => ({
                    text: el.textContent || '',
                    state: el.getAttribute('state') || '',
                })),
                capBars: Array.from(document.querySelectorAll('[data-slot-pool-cap-bar]')).map(el => {
                    const txt = el.textContent || '';
                    const mineEl = el.querySelector('.slot-pool-gauge-mine');
                    const tickEl = el.querySelector('.slot-pool-gauge-tick');
                    return {
                        txt,
                        mineW: mineEl ? parseFloat(mineEl.style.width) : 0,
                        tickL: tickEl ? parseFloat(tickEl.style.left) : 0,
                    };
                }),
                numTruncated: Array.from(document.querySelectorAll('.slot-pool-quick-status, .slot-pool-compact-cap-meta'))
                    .filter(el => el.scrollWidth > el.clientWidth)
                    .map(el => el.textContent),
                nestedInteractive: document.querySelectorAll('[role="button"] button, [role="button"] imp-button').length,
                focusBtns: document.querySelectorAll('[data-slot-pool-focus-btn]').length,
                twHidden: document.querySelector('[data-widget="usage-quota"] .uq-tw-strip')?.hidden === true,
                twVisible: (() => {
                    const tw = document.querySelector('[data-widget="usage-quota"] .uq-tw-strip');
                    return tw ? getComputedStyle(tw).display !== 'none' : false;
                })(),
                text: document.querySelector('[data-usage-mode="slots"]')?.textContent || '',
                filterHidden: document.querySelector('[data-widget="usage-quota"] imp-filter-bar')?.hidden === true,
            }))()""")
            assert state['cards'] == ['pool-slot1-shared', 'pool-slot2-shared', 'pool-slot3-shared', 'pool-slot4-shared'], state['cards']
            assert state['quickPills'] == ['pool-slot1-shared', 'pool-slot2-shared', 'pool-slot3-shared', 'pool-slot4-shared'], state['quickPills']
            assert state['hasShowAllTop'] is False, f'All 4 slots pill must be removed: {state}'
            assert state['pathsChips'] == [], state['pathsChips']
            assert state['dangerBadges'] == ['Normal', 'Approaching limit', 'Throttled', 'Pool errors'], state['dangerBadges']
            s3_peak = await ev("document.querySelector('[data-slot-pool-peak-line=\"pool-slot3-shared\"]')?.textContent || ''")
            assert 'Shared pool returning errors' in s3_peak and 'Pool healthy' not in s3_peak, f'TRIPPED slot must not claim Pool healthy: {s3_peak}'
            assert len(state['capBars']) == 4 and all(cb['tickL'] > 0 for cb in state['capBars']), state['capBars']
            assert state['numTruncated'] == [], f"Unexpected number truncation at 1440x900: {state['numTruncated']}"
            assert state['nestedInteractive'] == 0, f"Found nested interactive controls: {state['nestedInteractive']}"
            assert state['focusBtns'] == 4, state['focusBtns']
            assert state['twHidden'] is True and state['twVisible'] is False, f'Time window strip should be hidden in Slot Pools & Guardrails mode: {state}'
            assert 'Technical Metrics & Interval Comparison' in state['text'], state['text']
            assert 'All slots' not in state['text'], 'All slots button must be removed'
            assert 'Windowed Pro' not in state['text'], 'Non-slot-pool model leaked into Slot Pools & Guardrails view'
            assert state['filterHidden'] is True, 'Generic filter bar should be hidden in Slot Pools & Guardrails mode'
            assert 'Throttled' in state['text'] and 'Pool errors' in state['text'] and 'Approaching limit' in state['text'] and 'Normal' in state['text'], state['text']

            # Regression (task-5522 Layer 2): Default-focused single-slot plain-English card renders all 3 24h linear charts,
            # 3 plain-English tiles, Minimum Activity Floor explainer, WITHOUT duplicating slot pills or Zone 4.
            for _ in range(30):
                if await ev("document.querySelectorAll('[data-slot-pool-guardrail-section=\"1\"] [data-guardrail-chart] svg').length === 3"):
                    break
                await asyncio.sleep(0.05)
            gr_all = await ev("""(() => {
                const sec = document.querySelector('[data-slot-pool-guardrail-section="1"]');
                if (!sec) return null;
                const charts = Array.from(sec.querySelectorAll('[data-guardrail-chart]')).map(el => ({
                    dim: el.dataset.guardrailChart,
                    seriesKeys: (el.querySelector('imp-timeseries-chart')?.config?.series || []).map(s => s.key),
                    svgLines: el.querySelectorAll('[data-layer="series"] path, [data-layer="series"] polyline').length,
                }));
                return {
                    dupSlotPills: sec.querySelectorAll('[data-slot-pill]').length,
                    dupAllSlotsGrid: sec.querySelectorAll('[data-guardrail-all-slots="1"]').length,
                    dupZone3: sec.querySelectorAll('[data-guardrail-zone="3"]').length,
                    dupZone4: sec.querySelectorAll('[data-guardrail-zone="4"]').length,
                    selectedSlot: sec.querySelector('[data-slot-pool-selected-card]')?.dataset.slotPoolSelectedCard || '',
                    tiles: sec.querySelectorAll('[data-slot-pool-tile]').length,
                    topbarWins: document.querySelectorAll('[data-slot-pool-topbar="1"] [data-slot-pool-telemetry-win]').length,
                    charts,
                    secText: sec.textContent || '',
                };
            })()""")
            assert gr_all and gr_all['dupSlotPills'] == 0, f'Duplicate slot pills inside Layer 2 guardrails: {gr_all}'
            assert gr_all['dupAllSlotsGrid'] == 0 and gr_all['dupZone3'] == 0 and gr_all['dupZone4'] == 0, f'Duplicate Layer 2 zones: {gr_all}'
            assert gr_all['selectedSlot'] == 'pool-slot1-shared', f'Expected default focus on first active/configured slot: {gr_all}'
            assert gr_all['tiles'] == 3 and gr_all['topbarWins'] == 6 and 'Minimum Activity Floor' in gr_all['secText'], gr_all
            assert [c['dim'] for c in gr_all['charts']] == ['qps', 'input_tps', 'output_tps'], gr_all
            for ch in gr_all['charts']:
                assert ch['seriesKeys'] == ['mine', 'share_cap'], f'Chart {ch["dim"]} expected single-slot series: {ch["seriesKeys"]}'
                assert ch['svgLines'] >= 2, f'Expected >=2 rendered SVG series paths in {ch["dim"]}: {ch}'

            # All 3 Layer 3 drawers (Technical Metrics, 7d Serving Health, Active Agents) are closed by default
            drawer_init = await ev("""(() => ({
                compExpanded: document.querySelector('[data-slot-pool-drawer-toggle="comparison"]')?.getAttribute('aria-expanded'),
                compBodyHidden: document.querySelector('[data-slot-pool-drawer-body="comparison"]')?.hidden,
                telExpanded: document.querySelector('[data-slot-pool-drawer-toggle="telemetry"]')?.getAttribute('aria-expanded'),
                telBodyHidden: document.querySelector('[data-slot-pool-drawer-body="telemetry"]')?.hidden,
                telPlotsBefore: document.querySelectorAll('[data-slot-pool-telemetry-plot]').length,
                agExpanded: document.querySelector('[data-slot-pool-drawer-toggle="agents"]')?.getAttribute('aria-expanded'),
                agBodyHidden: document.querySelector('[data-slot-pool-drawer-body="agents"]')?.hidden,
                agZoneBefore: document.querySelectorAll('[data-guardrail-zone="4"]').length,
                unifiedBefore: document.querySelectorAll('[data-slot-pool-unified-table="1"]').length,
            }))()""")
            assert drawer_init['compExpanded'] == 'false' and drawer_init['compBodyHidden'] is True and drawer_init['unifiedBefore'] == 0, drawer_init
            assert drawer_init['telExpanded'] == 'false' and drawer_init['telBodyHidden'] is True and drawer_init['telPlotsBefore'] == 0, drawer_init
            assert drawer_init['agExpanded'] == 'false' and drawer_init['agBodyHidden'] is True and drawer_init['agZoneBefore'] == 0, drawer_init

            # Expand Active Agents drawer in default single-slot mode -> includes Switch Agents button + raw details
            await ev("document.querySelector('[data-slot-pool-drawer-toggle=\"agents\"]')?.click()")
            await asyncio.sleep(0.08)
            ag_init = await ev("""(() => ({
                expanded: document.querySelector('[data-slot-pool-drawer-toggle="agents"]')?.getAttribute('aria-expanded'),
                zone4Count: document.querySelectorAll('[data-slot-pool-drawer-body="agents"] [data-guardrail-zone="4"]').length,
                rawTechCount: document.querySelectorAll('[data-slot-pool-drawer-body="agents"] [data-slot-pool-raw-technical="1"]').length,
                hasSwitchBtn: Array.from(document.querySelectorAll('[data-slot-pool-drawer-body="agents"] [data-guardrail-zone="4"] button, [data-slot-pool-drawer-body="agents"] [data-guardrail-zone="4"] imp-button'))
                    .some(el => (el.textContent || '').includes('Switch Agents')),
            }))()""")
            assert ag_init['expanded'] == 'true' and ag_init['zone4Count'] == 1 and ag_init['rawTechCount'] == 1 and ag_init['hasSwitchBtn'] is True, ag_init

            # Clicking top slot pill switches focus to Slot 2 in both Guardrails and Active Agents drawer
            await ev("document.querySelector('[data-slot-pool-quick-pill=\"pool-slot2-shared\"]')?.click()")
            await asyncio.sleep(0.12)
            assert 'focus=pool-slot2-shared' in (await ev("window.location.search") or '')
            focused_gr = await ev("""(() => ({
                pillPressed: document.querySelector('[data-slot-pool-quick-pill="pool-slot2-shared"]')?.getAttribute('aria-pressed'),
                cardTxt: document.querySelector('[data-slot-pool-guardrail-section="1"] [data-slot-pool-selected-card]')?.textContent || '',
                hasSwitchBtn: Array.from(document.querySelectorAll('[data-slot-pool-drawer-body="agents"] [data-guardrail-zone="4"] button, [data-slot-pool-drawer-body="agents"] [data-guardrail-zone="4"] imp-button'))
                    .some(el => (el.textContent || '').includes('Switch Agents')),
            }))()""")
            assert focused_gr['pillPressed'] == 'true' and 'Slot 2 · Backup' in focused_gr['cardTxt'], focused_gr
            assert focused_gr['hasSwitchBtn'] is True, f'Focused Active Agents drawer should include Switch Agents button: {focused_gr}'

            # Expand Layer 3 #1 (Technical Metrics & Interval Comparison, including tucked Slot Comparison <details>) + Layer 3 #2 (7d Serving Health 11 charts)
            await ev("document.querySelector('[data-slot-pool-drawer-toggle=\"comparison\"]')?.click()")
            await ev("document.querySelector('[data-slot-pool-drawer-toggle=\"telemetry\"]')?.click()")
            for _ in range(30):
                if await ev("document.querySelectorAll('[data-slot-pool-telemetry-plot] svg').length >= 11"):
                    break
                await asyncio.sleep(0.05)
            await ev("document.querySelector('[data-slot-pool-comparison=\"1\"]')?.setAttribute('open', 'open')")
            tel = await ev("""(() => {
                const sec = document.querySelector('[data-slot-pool-telemetry-section="1"]');
                if (!sec) return null;
                const plots = Array.from(sec.querySelectorAll('[data-slot-pool-telemetry-plot]')).map(el => ({
                    id: el.dataset.slotPoolTelemetryPlot,
                    seriesKeys: (el.querySelector('imp-timeseries-chart')?.config?.series || []).map(s => s.key),
                    svgLines: el.querySelectorAll('[data-layer="series"] path, [data-layer="series"] polyline').length,
                }));
                const winTabs = Array.from(document.querySelectorAll('[data-slot-pool-topbar="1"] [data-slot-pool-telemetry-win]')).map(el => ({
                    id: el.dataset.slotPoolTelemetryWin,
                    pressed: el.getAttribute('aria-pressed'),
                }));
                const floorBtn = document.querySelector('[data-slot-pool-drawer-body="comparison"] [data-guardrail-counter="above_floor"]');
                const cmpTbl = document.querySelector('[data-slot-pool-comparison="1"] [data-slot-pool-unified-table="1"]');
                const rowText24h = cmpTbl?.textContent || '';
                return {
                    plots,
                    winTabs,
                    rowText24h,
                    unifiedRows: cmpTbl ? cmpTbl.querySelectorAll('tbody tr').length : 0,
                    floorTone: floorBtn?.dataset.guardrailCounterTone || '',
                    floorText: floorBtn?.textContent || '',
                    summaryCards: sec.querySelectorAll('[data-slot-pool-telemetry-card]').length,
                };
            })()""")
            assert tel and tel['summaryCards'] == 0 and tel['unifiedRows'] == 4, tel
            assert tel['floorTone'] == 'neutral' and 'Above minimum floor (24h)' in tel['floorText'], tel
            assert [w['id'] for w in tel['winTabs']] == ['5m', '1h', '6h', '24h', '7d', 'peak_hour'], tel['winTabs']
            assert [p['id'] for p in tel['plots']] == [
                'requests_admitted', 'tokens_input', 'tokens_output', 'tokens_thought', 'tokens_total',
                'cache_hit_pct', 'denials_429', 'pool_compute_units', 'gen_parity', 'ttft_ms', 'decode_slot_util'
            ], tel['plots']
            for pl in tel['plots']:
                assert len(pl['seriesKeys']) >= 1, f'Expected rendered series in {pl["id"]}: {pl["seriesKeys"]}'
                assert pl['svgLines'] >= 1, f'Expected rendered SVG paths in {pl["id"]}: {pl}'

            # Switch to User layer and confirm explicit NULL gap at index 2 is preserved (never zero-filled)
            await ev("document.querySelector('[data-slot-pool-telemetry-layer=\"user\"]')?.click()")
            await asyncio.sleep(0.08)
            gap_vals = await ev("(document.querySelector('[data-slot-pool-telemetry-plot=\"requests_admitted\"] imp-timeseries-chart')?.config?.series || []).map(s => s.points[2]?.value)")
            assert len(gap_vals) >= 1 and gap_vals[0] is None, f'Expected explicit null user gap (never zero-filled), got: {gap_vals}'
            await ev("document.querySelector('[data-slot-pool-telemetry-layer=\"pool\"]')?.click()")
            await asyncio.sleep(0.08)

            # Switch windows (1h -> peak_hour -> 7d) via topbar and verify Slot Comparison table updates
            await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"peak_hour\"]')?.click()")
            await asyncio.sleep(0.1)
            pk_state = await ev("""(() => ({
                pressed: document.querySelector('[data-slot-pool-topbar="1"] [data-slot-pool-telemetry-win="peak_hour"]')?.getAttribute('aria-pressed'),
                txt: document.querySelector('[data-slot-pool-comparison="1"] [data-slot-pool-unified-table="1"]')?.textContent || '',
            }))()""")
            assert pk_state['pressed'] == 'true' and 'Peak Hr' in pk_state['txt'], pk_state
            assert pk_state['txt'] != tel['rowText24h'], 'Window switch did not update Slot Comparison table values'

            await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"7d\"]')?.click()")
            await asyncio.sleep(0.08)
            await ev("document.querySelector('[data-slot-pool-telemetry-layer=\"fair_share\"]')?.click()")
            for _ in range(30):
                if await ev("document.querySelectorAll('[data-slot-pool-telemetry-plot] svg').length >= 11"):
                    break
                await asyncio.sleep(0.05)
            fs_check = await ev("""(() => ({
                reqKeys: (document.querySelector('[data-slot-pool-telemetry-plot="requests_admitted"] imp-timeseries-chart')?.config?.series || []).map(s => s.key),
                cacheStyles: (document.querySelector('[data-slot-pool-telemetry-plot="cache_hit_pct"] imp-timeseries-chart')?.config?.series || []).map(s => s.strokeStyle),
            }))()""")
            assert fs_check['reqKeys'] == ['user', 'fair_share', 'pool'], fs_check
            assert fs_check['cacheStyles'] == ['solid', 'dotted'], fs_check

            # Verify 0-observed-hour window renders explicit '—' in Slot Comparison table for slot 4 (never '0')
            await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"1h\"]')?.click()")
            await asyncio.sleep(0.08)
            s4_1h = await ev("""(() => {
                const rows = Array.from(document.querySelectorAll('[data-slot-pool-comparison="1"] [data-slot-pool-unified-table="1"] tbody tr'));
                const r4 = rows[3];
                return r4 ? Array.from(r4.querySelectorAll('td')).slice(4).map(td => td.textContent || '') : [];
            })()""")
            assert s4_1h == ['— / —', '— / —', '— / —', '— / —', '—', '—'], f'0-observed-hour slot 4 cells must render —: {s4_1h}'

            await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"24h\"]')?.click()")
            await ev("document.querySelector('[data-slot-pool-telemetry-layer=\"pool\"]')?.click()")
            await asyncio.sleep(0.08)

            # Test quick-pill click-to-focus on pool-slot3-shared (single-slot focus persists; no All 4 slots reset)
            await ev("document.querySelector('[data-slot-pool-quick-pill=\"pool-slot3-shared\"]')?.click()")
            await asyncio.sleep(0.12)
            assert 'focus=pool-slot3-shared' in (await ev("window.location.search") or '')
            focused_cards = await ev("Array.from(document.querySelectorAll('[data-slot-pool-card].is-focused')).map(el => el.dataset.slotPoolCard)")
            assert focused_cards == ['pool-slot3-shared'], focused_cards
            assert len(await ev("document.querySelectorAll('[data-slot-pool-card]')")) == 4
            assert await ev("Boolean(document.querySelector('[data-slot-pool-selected-card=\"pool-slot3-shared\"]'))") is True
            for _ in range(30):
                if await ev("document.querySelectorAll('[data-slot-pool-telemetry-plot] svg').length >= 11"):
                    break
                await asyncio.sleep(0.05)
            focused_tel = await ev("""(() => ({
                reqKeys: (document.querySelector('[data-slot-pool-telemetry-plot="requests_admitted"] imp-timeseries-chart')?.config?.series || []).map(s => s.key),
                cuKeys: (document.querySelector('[data-slot-pool-telemetry-plot="pool_compute_units"] imp-timeseries-chart')?.config?.series || []).map(s => s.key),
                ttftKeys: (document.querySelector('[data-slot-pool-telemetry-plot="ttft_ms"] imp-timeseries-chart')?.config?.series || []).map(s => s.key),
            }))()""")
            assert focused_tel['reqKeys'] == ['user', 'fair_share', 'pool'], focused_tel
            assert focused_tel['cuKeys'] == ['primary', 'secondary'], focused_tel
            assert focused_tel['ttftKeys'] == ['primary', 'secondary'], focused_tel

            # Verify exact window timestamps, freshness age, promoted monitoring links (Layer 2) + full links (Layer 3 #3)
            fresh_meta = await ev("""(() => {
                const winTxt = document.querySelector('[data-slot-pool-window-range="1"]')?.textContent || '';
                const freshTxt = document.querySelector('[data-slot-pool-freshness="1"]')?.textContent || '';
                const telWinTxt = document.querySelector('[data-slot-pool-telemetry-window="1"]')?.textContent || '';
                const promotedLinks = Array.from(document.querySelectorAll('[data-slot-pool-promoted-links="1"] a')).map(a => ({
                    href: a.getAttribute('href') || '',
                    target: a.getAttribute('target') || '',
                    rel: a.getAttribute('rel') || '',
                }));
                const grLinks = Array.from(document.querySelectorAll('[data-slot-pool-raw-technical="1"] a')).map(a => ({
                    href: a.getAttribute('href') || '',
                    target: a.getAttribute('target') || '',
                    rel: a.getAttribute('rel') || '',
                    cls: a.className || '',
                }));
                return { winTxt, freshTxt, telWinTxt, promotedLinks, grLinks };
            })()""")
            assert 'PT' in fresh_meta['winTxt'] and 'Last 24 hours' in fresh_meta['winTxt'], fresh_meta
            assert 'Data synced ' in fresh_meta['freshTxt'], fresh_meta
            assert 'PT' in fresh_meta['telWinTxt'] and '24h' in fresh_meta['telWinTxt'], fresh_meta
            assert len(fresh_meta['promotedLinks']) >= 1 and len(fresh_meta['grLinks']) >= 1, fresh_meta
            assert all(l['target'] == '_blank' and 'noopener' in l['rel'] for l in fresh_meta['promotedLinks']), fresh_meta
            assert all(l['target'] == '_blank' and 'noopener' in l['rel'] for l in fresh_meta['grLinks']), fresh_meta

            # Switching Pool Telemetry window updates exact PT bounds (end == bucket end, never +1h)
            await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"1h\"]')?.click()")
            await asyncio.sleep(0.08)
            tel_1h = await ev("""(async () => {
                const m = await fetch('/api/quota/history?window=24h').then(r => r.json());
                const s7d = m.slot_rollups.find(r => r.slot_id === 'pool-slot1-shared')?.slot_telemetry?.series_7d || [];
                const endMs = s7d[s7d.length - 1]?.ts_ms || 0;
                const startMs = endMs - 3600_000;
                const fmtPt = (ms) => new Intl.DateTimeFormat('en-US', {
                    timeZone: 'America/Los_Angeles', hour: '2-digit', minute: '2-digit', hour12: false
                }).format(new Date(ms));
                return {
                    hdrTxt: document.querySelector('[data-slot-pool-telemetry-window="1"]')?.textContent || '',
                    expStartHm: fmtPt(startMs),
                    expEndHm: fmtPt(endMs),
                    wrongPlus1hHm: fmtPt(endMs + 3600_000),
                };
            })()""")
            assert '(1h)' in tel_1h['hdrTxt'] and 'PT' in tel_1h['hdrTxt'], tel_1h
            assert tel_1h['expStartHm'] in tel_1h['hdrTxt'] and tel_1h['expEndHm'] in tel_1h['hdrTxt'], tel_1h
            assert tel_1h['wrongPlus1hHm'] not in tel_1h['hdrTxt'], f"Must not shift +1h into future: {tel_1h}"

            # Focused slot peak_hour shows exact 1h peak window in header
            await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"peak_hour\"]')?.click()")
            await asyncio.sleep(0.08)
            tel_pk = await ev("document.querySelector('[data-slot-pool-telemetry-window=\"1\"]')?.textContent || ''")
            assert '(Peak 1h)' in tel_pk and 'PT' in tel_pk, tel_pk

            await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"24h\"]')?.click()")
            await asyncio.sleep(0.06)

            # Force Refresh button:
            # 1) Immediate <=100ms feedback & double-click coalescing (only 1 POST /api/models/refresh)
            # 2) Sends force=true, never flashes empty
            # 3) Simulated 500 failure surfaces inline [data-usage-refresh-error] while keeping all 4 cards mounted,
            #    and clears on subsequent successful refresh.
            fr_res = await ev("""(async () => {
                const origFetch = window.fetch.bind(window);
                const calls = [];
                let mode = 'slow_ok';
                let releaseHist;
                window.fetch = (input, init) => {
                    const u = typeof input === 'string' ? input : (input?.url || '');
                    const m = (init?.method || 'GET').toUpperCase();
                    calls.push(m + ' ' + u);
                    if (u.includes('/api/quota/history') && u.includes('force=true')) {
                        if (mode === 'err_500') {
                            return Promise.resolve(new Response(JSON.stringify({
                                ok: false, error: 'Simulated collector 500'
                            }), { status: 500, headers: { 'Content-Type': 'application/json' } }));
                        }
                        if (mode === 'slow_ok') {
                            return new Promise((resolve) => {
                                releaseHist = () => resolve(new Response(JSON.stringify({
                                    ok: true, window: '24h', slot_rollups: [], samples: [], quota_buckets: [],
                                    trace_buckets: [], by_agent_series: [], endpoint_rollups: [],
                                }), { status: 200, headers: { 'Content-Type': 'application/json' } }));
                            });
                        }
                    }
                    return origFetch(input, init);
                };
                try {
                    const waitIdle = async () => {
                        for (let i = 0; i < 80; i++) {
                            const b = document.querySelector('[data-usage-force-refresh="1"]');
                            if (b && !b.disabled) return;
                            await new Promise(r => setTimeout(r, 25));
                        }
                    };
                    const btn = document.querySelector('[data-usage-force-refresh="1"]');
                    btn.click();
                    btn.click(); // double-click must coalesce
                    const immDisabled = btn.disabled;
                    const immTxt = btn.textContent || '';
                    const immCards = document.querySelectorAll('[data-slot-pool-card]').length;
                    const immEmpty = (document.body.textContent || '').includes('No slot pools or guardrail-backed slots discovered');
                    for (let i = 0; i < 40 && !releaseHist; i++) {
                        await new Promise(r => setTimeout(r, 10));
                    }
                    if (releaseHist) releaseHist();
                    await waitIdle();
                    const sawEmptyFlash = (document.body.textContent || '').includes('No slot pools or guardrail-backed slots discovered');
                    const refreshPostCount = calls.filter(c => c.startsWith('POST /api/models/refresh')).length;

                    // Trigger simulated 500 failure
                    mode = 'err_500';
                    document.querySelector('[data-usage-force-refresh="1"]').click();
                    await waitIdle();
                    const errEl = document.querySelector('[data-usage-refresh-error="1"]');
                    const errHidden = errEl ? errEl.hidden : true;
                    const errTxt = errEl ? (errEl.textContent || '') : '';
                    const cardsOnErr = document.querySelectorAll('[data-slot-pool-card]').length;

                    // Trigger clean recovery refresh
                    mode = 'passthrough';
                    document.querySelector('[data-usage-force-refresh="1"]').click();
                    await waitIdle();
                    const errElAfter = document.querySelector('[data-usage-refresh-error="1"]');
                    const errHiddenAfter = errElAfter ? errElAfter.hidden : false;

                    return {
                        immDisabled,
                        immTxt,
                        immCards,
                        immEmpty,
                        sawEmptyFlash,
                        refreshPostCount,
                        errHidden,
                        errTxt,
                        cardsOnErr,
                        errHiddenAfter,
                        afterCards: document.querySelectorAll('[data-slot-pool-card]').length,
                        calls,
                    };
                } finally {
                    window.fetch = origFetch;
                }
            })()""")
            assert fr_res['immDisabled'] is True and 'Refreshing' in fr_res['immTxt'], fr_res
            assert fr_res['immCards'] == 4 and fr_res['immEmpty'] is False, fr_res
            assert fr_res['sawEmptyFlash'] is False and fr_res['afterCards'] == 4, fr_res
            assert fr_res['refreshPostCount'] == 1, f"Double-click must coalesce: {fr_res}"
            assert fr_res['errHidden'] is False and 'showing last data' in fr_res['errTxt'] and fr_res['cardsOnErr'] == 4, fr_res
            assert fr_res['errHiddenAfter'] is True, fr_res
            assert any('/api/quota/history' in c and 'force=true' in c for c in fr_res['calls']), fr_res
            assert any('/api/models?force=true' in c for c in fr_res['calls']), fr_res

            # Verify 1440x900, 851x488, and 443x511 Light & Dark (0 overflow, 0 truncation, >=2 cards above fold on 443x511) + screenshot capture
            cap_dir = os.environ.get('IMP_SLOT_POOL_CAPTURE_DIR')
            for theme in ('light', 'dark'):
                await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                for (vw, vh) in ((1440, 900), (851, 488), (443, 511)):
                    await call('Emulation.setDeviceMetricsOverride', {'width': vw, 'height': vh, 'deviceScaleFactor': 1, 'mobile': vw < 600})
                    await ev("(() => { window.scrollTo(0, 0); document.querySelectorAll('*').forEach(el => { if (el.scrollTop) el.scrollTop = 0; }); })()")
                    await asyncio.sleep(0.2)
                    vp = await ev(f"""(() => {{
                        const tabs = Array.from(document.querySelectorAll('.uq-header .imp-tab'));
                        const tops = tabs.map(t => t.offsetTop);
                        const activeTab = document.querySelector('.uq-header .imp-tab.is-active');
                        const ind = document.querySelector('.uq-header .imp-sliding-indicator');
                        const rTab = activeTab ? activeTab.getBoundingClientRect() : null;
                        const rInd = ind ? ind.getBoundingClientRect() : null;
                        const cardRects = Array.from(document.querySelectorAll('[data-slot-pool-card]')).map(el => el.getBoundingClientRect());
                        const visibleCards = cardRects.filter(r => r.top < {vh} && r.bottom > 0).length;
                        const numTruncated = Array.from(document.querySelectorAll('.slot-pool-m-num, .slot-pool-m-cap, .slot-pool-m-used, .slot-pool-quick-status'))
                            .filter(el => el.scrollWidth > el.clientWidth)
                            .map(el => el.textContent);
                        return {{
                            overflow: document.documentElement.scrollWidth > document.documentElement.clientWidth,
                            cards: cardRects.length,
                            visibleCards,
                            cardTops: cardRects.map(r => Math.round(r.top)),
                            numTruncated,
                            singleRowTabs: tops.length > 0 && Math.max(...tops) === Math.min(...tops),
                            indicatorAligned: !rTab || !rInd ? false : (Math.abs(rInd.left - rTab.left) <= 3 && Math.abs(rInd.bottom - rTab.bottom) <= 4),
                        }};
                    }})()""")
                    assert vp['overflow'] is False, f'Horizontal overflow at {theme} {vw}x{vh}: {vp}'
                    assert vp['cards'] == 4, vp
                    assert vp['numTruncated'] == [], f'Number truncation at {theme} {vw}x{vh}: {vp}'
                    if vw == 443:
                        assert vp['visibleCards'] >= 2, f'Expected >=2 slot cards visible above fold on 443x511: {vp}'
                    assert vp['singleRowTabs'] is True, f'Tabs wrapped onto multiple rows at {theme} {vw}x{vh}: {vp}'
                    assert vp['indicatorAligned'] is True, f'Tab underline detached at {theme} {vw}x{vh}: {vp}'
                    if cap_dir:
                        shot = await call('Page.captureScreenshot', {'format': 'png'})
                        with open(os.path.join(cap_dir, f'slot_pool_{theme}_{vw}x{vh}.png'), 'wb') as f:
                            f.write(base64.b64decode(shot['data']))
                        await ev("document.querySelector('[data-slot-pool-telemetry-section=\"1\"]')?.scrollIntoView({block:'start'})")
                        await asyncio.sleep(0.12)
                        shot_tel = await call('Page.captureScreenshot', {'format': 'png'})
                        with open(os.path.join(cap_dir, f'telemetry_{theme}_{vw}x{vh}.png'), 'wb') as f:
                            f.write(base64.b64decode(shot_tel['data']))
                        await ev("document.querySelector('[data-slot-pool-telemetry-plots=\"1\"]')?.scrollIntoView({block:'start'})")
                        await asyncio.sleep(0.12)
                        shot_plots = await call('Page.captureScreenshot', {'format': 'png'})
                        with open(os.path.join(cap_dir, f'telemetry_plots_{theme}_{vw}x{vh}.png'), 'wb') as f:
                            f.write(base64.b64decode(shot_plots['data']))
                        await ev("document.querySelector('[data-slot-pool-guardrail-section=\"1\"]')?.scrollIntoView({block:'start'})")
                        await asyncio.sleep(0.12)
                        shot_gr = await call('Page.captureScreenshot', {'format': 'png'})
                        with open(os.path.join(cap_dir, f'guardrail_all_{theme}_{vw}x{vh}.png'), 'wb') as f:
                            f.write(base64.b64decode(shot_gr['data']))
                        await ev("window.scrollTo(0, 0)")
                        await asyncio.sleep(0.08)

            # Test keyboard Enter/Space on Plots -> button (verifies outer card does not hijack or preventDefault)
            kb_ok = await ev("""(() => {
                const btn = document.querySelector('[data-slot-pool-open-guardrail="pool-slot3-shared"]');
                btn.focus();
                const enterAllowed = btn.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
                const spaceAllowed = btn.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true }));
                btn.click();
                return enterAllowed && spaceAllowed;
            })()""")
            assert kb_ok is True, f'Outer card hijacked Enter/Space on Guardrails button: {kb_ok}'
            await asyncio.sleep(0.2)
            gr_search = await ev("window.location.search") or ''
            assert 'mode=slots' in gr_search and 'focus=pool-slot3-shared' in gr_search, gr_search
            assert await ev("document.querySelector('[data-usage-mode]')?.dataset.usageMode") == 'slots'
            assert await ev("Boolean(document.querySelector('[data-slot-pool-guardrail-section=\"1\"] [data-slot-pool-selected-card=\"pool-slot3-shared\"]'))") is True

            # Regression (post-104724): subtab:usage:slots desktop/dark initial switch must stay <= 25ms sync JS and <= 50ms rAF1
            await call('Emulation.setDeviceMetricsOverride', {'width': 1440, 'height': 900, 'deviceScaleFactor': 1, 'mobile': False})
            await ev("document.documentElement.setAttribute('data-theme', 'dark')")
            await asyncio.sleep(0.08)
            await ev("Array.from(document.querySelectorAll('[data-widget=\"usage-quota\"] imp-tabs [role=\"tab\"]')).find(t => (t.textContent || '').includes('Quota Pools'))?.click()")
            await asyncio.sleep(0.25)
            slots_perf = await ev("""new Promise(resolve => {
                const tab = Array.from(document.querySelectorAll('[data-widget="usage-quota"] imp-tabs [role="tab"]'))
                    .find(t => (t.textContent || '').includes('Slot Pools & Guardrails'));
                const dts = [];
                const t0 = performance.now();
                let last = t0;
                tab.click();
                const syncJs = performance.now() - t0;
                function step() {
                    const now = performance.now();
                    dts.push(Number((now - last).toFixed(1)));
                    last = now;
                    if (dts.length >= 12) {
                        resolve({
                            syncJs: Number(syncJs.toFixed(1)),
                            raf1: dts[0],
                            maxDt: Math.max(...dts),
                        });
                    } else {
                        requestAnimationFrame(step);
                    }
                }
                requestAnimationFrame(step);
            })""")
            print('subtab:usage:slots perf:', json.dumps(slots_perf), flush=True)
            assert slots_perf['syncJs'] <= 25.0, f"subtab:usage:slots syncJs={slots_perf['syncJs']}ms > 25ms: {slots_perf}"
            assert slots_perf['raf1'] <= 50.0, f"subtab:usage:slots rAF1={slots_perf['raf1']}ms > 50ms: {slots_perf}"

            assert len(errs) == 0, f'Unexpected JS errors: {errs}'

    asyncio.run(run())
finally:
    p.terminate()
    p.wait(timeout=5)
    shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&url]).await {
        assert!(
            out.status.success(),
            "slot_pool_detail CDP failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
}

#[tokio::test]
async fn quota_history_and_models_force_refresh_bypasses_cache_test() {
    let (u, _db, store) = Ui::start_seeded(
        "force_refresh_cache_bypass.db",
        |store, _db| {
            let now_ms = store.now_ms();
            seed_slot_pool_detail_store(store, now_ms);
        },
        |cfg: ServerConfig| cfg,
    )
    .await;

    // Warm /api/models and /api/quota/history caches
    let m1 = u.req("GET", "/api/models", None, 200).await;
    let m1_slots: Vec<&serde_json::Value> = m1["slot_rollups"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| {
            r["slot_id"]
                .as_str()
                .map(|s| s.starts_with("pool-slot"))
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(m1_slots.len(), 4);
    assert!(
        !m1_slots[0]["source_links"]
            .as_array()
            .unwrap()
            .is_empty(),
        "slot_rollups must include monitoring source_links"
    );

    let h1 = u.req("GET", "/api/quota/history?window=24h", None, 200).await;
    let h1_slots: Vec<&serde_json::Value> = h1["slot_rollups"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| {
            r["slot_id"]
                .as_str()
                .map(|s| s.starts_with("pool-slot"))
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(h1_slots.len(), 4);
    assert!(
        !h1_slots[0]["source_links"]
            .as_array()
            .unwrap()
            .is_empty(),
        "quota/history slot_rollups must retain source_links even when observatory cache is warm"
    );

    // POST /api/models/refresh must emit `models.refresh` event with `force: true`
    let prev_seq = store.head_seq().unwrap_or(0);
    let r_json = u
        .req("POST", "/api/models/refresh", Some(r#"{"force":true}"#), 202)
        .await;
    assert_eq!(r_json["ok"], true);
    assert_eq!(r_json["force"], true);
    let evs = store.events_since(prev_seq, Some(20)).unwrap();
    assert!(
        evs.iter().any(|e| {
            e.kind == "models.refresh"
                && e.payload.get("force").and_then(serde_json::Value::as_bool) == Some(true)
        }),
        "expected models.refresh event with force=true, got {evs:?}"
    );

    // GET /api/quota/history?force=true and /api/models?force=true succeed cleanly
    let h2 = u
        .req("GET", "/api/quota/history?window=24h&force=true", None, 200)
        .await;
    assert_eq!(h2["ok"], true);
    assert_eq!(
        h2["slot_rollups"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["slot_id"].as_str().map(|s| s.starts_with("pool-slot")).unwrap_or(false))
            .count(),
        4
    );

    let m2 = u.req("GET", "/api/models?force=true", None, 200).await;
    assert_eq!(
        m2["slot_rollups"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["slot_id"].as_str().map(|s| s.starts_with("pool-slot")).unwrap_or(false))
            .count(),
        4
    );
}

#[tokio::test]
async fn explore_usage_coordination_cdp_test() {
    if !common::require_chrome_or_skip("usage_quota_test") {
        return;
    }

    let (u, _db, _store) = Ui::start_seeded(
        "explore_usage_coordination_cdp.db",
        |store, _db| {
            let caller = Caller::new("test");
            let now_ms = store.now_ms();
            let _ = upsert_quota_bucket(
                store,
                &caller,
                QuotaBucket {
                    bucket_id: "pool-alpha".into(),
                    bucket_key: "primary:east:pool-alpha".into(),
                    provider: "primary".into(),
                    surface: "primary:east".into(),
                    display_name: "Pool Alpha".into(),
                    window: Some("24h".into()),
                    remaining_fraction: Some(0.8),
                    capacity: Some(1000.0),
                    capacity_unit: Some("req".into()),
                    updated_ms: now_ms,
                    ..Default::default()
                },
            );
            let _ = upsert_quota_bucket(
                store,
                &caller,
                QuotaBucket {
                    bucket_id: "pool-beta".into(),
                    bucket_key: "primary:west:pool-beta".into(),
                    provider: "primary".into(),
                    surface: "primary:west".into(),
                    display_name: "Pool Beta".into(),
                    window: Some("24h".into()),
                    no_limit: true,
                    updated_ms: now_ms,
                    ..Default::default()
                },
            );
            let models = vec![
                model_from_json(&json!({
                    "id": "alpha-heavy",
                    "provider": "primary",
                    "surface": "primary:east",
                    "bucket_id": "pool-alpha",
                    "status": "available",
                    "available": true,
                    "meta": { "bucket_key": "primary:east:pool-alpha" }
                }))
                .unwrap(),
                model_from_json(&json!({
                    "id": "gamma-mid",
                    "provider": "primary",
                    "surface": "primary:east",
                    "bucket_id": "pool-alpha",
                    "status": "available",
                    "available": true,
                    "meta": { "bucket_key": "primary:east:pool-alpha" }
                }))
                .unwrap(),
                model_from_json(&json!({
                    "id": "beta-light",
                    "provider": "primary",
                    "surface": "primary:west",
                    "bucket_id": "pool-beta",
                    "status": "available",
                    "available": true,
                    "meta": { "bucket_key": "primary:west:pool-beta" }
                }))
                .unwrap(),
            ];
            upsert_models_for_provider(store, &caller, "primary", &models, now_ms).unwrap();
            // `ag-top` switched from `alpha-heavy` (900k tok earlier) to `beta-light` (10k tok later).
            // Previously `usage_explorer.ts` attributed all of `ag-top`'s history to `beta-light` (`last_model`).
            upsert_agent(
                store,
                "ag-top",
                "worker",
                None,
                Some(json!({"model": "beta-light"})),
                Some(json!({"runtime_model": "beta-light"})),
            );
            upsert_agent(
                store,
                "ag-mid",
                "worker",
                None,
                Some(json!({"model": "gamma-mid"})),
                Some(json!({"runtime_model": "gamma-mid"})),
            );
            let t_early = ((now_ms - 6 * 3_600_000) / 60_000) * 60_000;
            let t_mid = ((now_ms - 3 * 3_600_000) / 60_000) * 60_000;
            let t_late = ((now_ms - 10 * 60_000) / 60_000) * 60_000;
            append_usage_batch(
                store,
                &caller,
                &[
                    UsageRecord {
                        id: "u:ag-top:alpha".into(),
                        ts_ms: t_early,
                        agent_id: "ag-top".into(),
                        provider: "primary".into(),
                        endpoint: "primary:east".into(),
                        bucket_key: "primary:east:pool-alpha".into(),
                        model: "alpha-heavy".into(),
                        requests: 100,
                        tokens_in: 800_000,
                        tokens_cached: 400_000,
                        tokens_out: 80_000,
                        tokens_thought: 20_000,
                        latency_ms: Some(320),
                        source: "live".into(),
                        ..Default::default()
                    },
                    UsageRecord {
                        id: "u:ag-mid:gamma".into(),
                        ts_ms: t_mid,
                        agent_id: "ag-mid".into(),
                        provider: "primary".into(),
                        endpoint: "primary:east".into(),
                        bucket_key: "primary:east:pool-alpha".into(),
                        model: "gamma-mid".into(),
                        requests: 40,
                        tokens_in: 170_000,
                        tokens_cached: 50_000,
                        tokens_out: 25_000,
                        tokens_thought: 5_000,
                        latency_ms: Some(140),
                        source: "live".into(),
                        ..Default::default()
                    },
                    UsageRecord {
                        id: "u:ag-top:beta".into(),
                        ts_ms: t_late,
                        agent_id: "ag-top".into(),
                        provider: "primary".into(),
                        endpoint: "primary:west".into(),
                        bucket_key: "primary:west:pool-beta".into(),
                        model: "beta-light".into(),
                        requests: 10,
                        tokens_in: 8_000,
                        tokens_cached: 0,
                        tokens_out: 2_000,
                        tokens_thought: 0,
                        latency_ms: Some(65),
                        source: "live".into(),
                        ..Default::default()
                    },
                ],
            )
            .unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let url = format!(
        "http://{}/?window=Usage&mode=explore&tw=24h&metric=tokens_all&group=model",
        u.addr
    );
    let script = r#"
import asyncio, base64, json, os, shutil, sys, tempfile, urllib.request, subprocess, websockets

url = sys.argv[1]
chrome = os.environ.get('CHROME_BIN') or shutil.which('google-chrome') or shutil.which('chromium')
if not chrome:
    print('NO_CHROME')
    sys.exit(77)

chrome_profile = tempfile.mkdtemp(prefix='imp_explore_cdp_')
p = subprocess.Popen(
    [chrome, '--headless=new', '--no-sandbox', '--disable-gpu', '--remote-debugging-port=0', f'--user-data-dir={chrome_profile}', url],
    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
)
try:
    ws_url = None
    deadline = asyncio.get_event_loop().time() + 15
    while True:
        line = p.stderr.readline()
        if 'DevTools listening on ' in line:
            ws_url = line.strip().split('DevTools listening on ', 1)[1]
            break
        if p.poll() is not None or asyncio.get_event_loop().time() > deadline:
            raise RuntimeError('chrome did not start')

    async def run():
        base = ws_url.replace('ws://', 'http://').split('/devtools/')[0]
        pages = json.loads(urllib.request.urlopen(f'{base}/json').read())
        page_ws = next(x['webSocketDebuggerUrl'] for x in pages if x.get('type') == 'page')
        async with websockets.connect(page_ws, max_size=2**24) as ws:
            cid = 0
            errs = []
            async def call(m, params=None):
                nonlocal cid
                cid += 1
                my = cid
                await ws.send(json.dumps({'id': my, 'method': m, 'params': params or {}}))
                while True:
                    msg = json.loads(await ws.recv())
                    if msg.get('id') == my:
                        if 'error' in msg:
                            raise RuntimeError(msg['error'])
                        return msg.get('result', {})
                    if msg.get('method') == 'Runtime.exceptionThrown':
                        errs.append(str(msg.get('params')))
            async def ev(expr):
                r = await call('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
                if 'exceptionDetails' in r:
                    raise RuntimeError(f"JS error: {r['exceptionDetails']}")
                return r.get('result', {}).get('value')

            await call('Runtime.enable')
            await call('Emulation.setDeviceMetricsOverride', {'width': 1440, 'height': 900, 'deviceScaleFactor': 1, 'mobile': False})

            for _ in range(60):
                ready = await ev("Boolean(document.querySelector('[data-usage-mode=\"explore\"] imp-timeseries-chart')?.config?.series?.length === 3)")
                if ready:
                    break
                await asyncio.sleep(0.15)

            snap = await ev("""(() => {
                const root = document.querySelector('[data-usage-mode="explore"]');
                const sel = root?.querySelector('.uq-select');
                const opt = sel?.options?.[sel.selectedIndex];
                const clone = sel?.cloneNode(true);
                const xhtml = clone ? new XMLSerializer().serializeToString(clone) : '';
                const chart = root?.querySelector('imp-timeseries-chart');
                const series = (chart?.config?.series || []).map(s => ({
                    key: s.key,
                    label: s.label,
                    color: s.color,
                    sum: (s.points || []).reduce((a, p) => a + (typeof p.value === 'number' ? p.value : 0), 0),
                }));
                const legend = Array.from(root?.querySelectorAll('.uq-legend-pill') || []).map(b => ({
                    label: b.textContent?.trim(),
                    color: b.querySelector('.uq-dot')?.style?.background || '',
                }));
                const rows = Array.from(root?.querySelectorAll('imp-table tbody tr') || []).map(tr => ({
                    key: tr.dataset.rowKey,
                    entity: tr.children[0]?.textContent?.trim(),
                    swatch: tr.children[0]?.querySelector('.uq-dot')?.style?.background || '',
                    tokens: tr.children[3]?.textContent?.trim(),
                }));
                return {
                    selValue: sel?.value,
                    selText: opt?.textContent,
                    selHasAttr: opt?.hasAttribute('selected'),
                    clonePreservesTokensAll: xhtml.includes('value="tokens_all"') && /value="tokens_all"[^>]*selected/.test(xhtml) || /selected[^>]*value="tokens_all"/.test(xhtml),
                    series,
                    legend,
                    rows,
                };
            })()""")
            assert snap['selValue'] == 'tokens_all' and snap['selText'] == 'Tokens (All)' and snap['selHasAttr'] is True, snap
            assert snap['clonePreservesTokensAll'] is True, snap
            hdr_title = await ev("document.querySelector('[data-usage-mode=\"explore\"] .uq-card-hdr strong')?.textContent || ''")
            assert 'tok/min' in hdr_title and 'tok / ' not in hdr_title, f'Expected normalized tok/min rate in chart header: {hdr_title}'
            assert [r['key'] for r in snap['rows']] == ['alpha-heavy', 'gamma-mid', 'beta-light'], snap['rows']
            assert [s['key'] for s in snap['series']] == ['alpha-heavy', 'gamma-mid', 'beta-light'], snap['series']
            assert [l['label'] for l in snap['legend']] == ['alpha-heavy', 'gamma-mid', 'beta-light'], snap['legend']
            assert [r['swatch'] for r in snap['rows']] == [s['color'] for s in snap['series']], snap
            assert [l['color'] for l in snap['legend']] == [s['color'] for s in snap['series']], snap
            assert abs(snap['series'][0]['sum'] - 900000 / 12.0) < 0.01 and abs(snap['series'][1]['sum'] - 200000 / 12.0) < 0.01 and abs(snap['series'][2]['sum'] - 10000 / 12.0) < 0.01, snap['series']

            cap_dir = os.environ.get('IMP_EXPLORE_CAPTURE_DIR')
            if cap_dir:
                for theme in ('light', 'dark'):
                    await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                    await asyncio.sleep(0.1)
                    shot = await call('Page.captureScreenshot', {'format': 'png'})
                    with open(os.path.join(cap_dir, f'explore_{theme}_all.png'), 'wb') as f:
                        f.write(base64.b64decode(shot['data']))
                await ev("document.documentElement.setAttribute('data-theme', 'light')")

            # F3: Hide `gamma-mid` via legend pill -> Breakdown dims `gamma-mid`; clicking `gamma-mid` row forces it visible when focused!
            await ev("Array.from(document.querySelectorAll('[data-usage-mode=\"explore\"] .uq-legend-pill')).find(b => b.textContent?.includes('gamma-mid'))?.click()")
            await asyncio.sleep(0.1)
            dim_check = await ev("document.querySelector('[data-usage-mode=\"explore\"] imp-table tbody tr[data-row-key=\"gamma-mid\"]')?.classList.contains('is-dimmed')")
            assert dim_check is True, 'Legend hide should dim Breakdown row'

            # Click row 2 (`gamma-mid`) while hidden -> single-model highlight MUST force it visible & plot ONLY gamma-mid (sum=200000, NOT grand total 1.11M!)
            await ev("document.querySelector('[data-usage-mode=\"explore\"] imp-table tbody tr[data-row-key=\"gamma-mid\"]')?.click()")
            await asyncio.sleep(0.15)
            focused = await ev("""(() => {
                const root = document.querySelector('[data-usage-mode="explore"]');
                const chart = root?.querySelector('imp-timeseries-chart');
                const series = (chart?.config?.series || []).map(s => ({
                    key: s.key,
                    color: s.color,
                    hidden: Boolean(s.hidden),
                    sum: (s.points || []).reduce((a, p) => a + (typeof p.value === 'number' ? p.value : 0), 0),
                }));
                const trs = Array.from(root?.querySelectorAll('imp-table tbody tr') || []).map(tr => ({
                    key: tr.dataset.rowKey,
                    focused: tr.classList.contains('is-focused'),
                    dimmed: tr.classList.contains('is-dimmed'),
                }));
                return {
                    url: window.location.search,
                    focusSummary: root?.querySelector('[data-focus-summary]')?.textContent || '',
                    series,
                    legendCount: root?.querySelectorAll('.uq-legend-pill').length,
                    trs,
                };
            })()""")
            assert 'focus=gamma-mid' in focused['url'], focused
            assert len(focused['series']) == 1 and focused['series'][0]['key'] == 'gamma-mid', focused
            assert focused['series'][0]['hidden'] is False, focused
            assert abs(focused['series'][0]['sum'] - 200000 / 12.0) < 0.01, f"Focused gamma-mid plotted wrong sum: {focused['series']}"
            assert focused['series'][0]['color'] == snap['series'][1]['color'], focused
            assert 'gamma-mid' in focused['focusSummary'] and '200K' in focused['focusSummary'], focused
            assert focused['legendCount'] == 1, focused
            assert focused['trs'] == [
                {'key': 'alpha-heavy', 'focused': False, 'dimmed': True},
                {'key': 'gamma-mid', 'focused': True, 'dimmed': False},
                {'key': 'beta-light', 'focused': False, 'dimmed': True},
            ], focused['trs']

            # F4: Click `Reqs` column sort button in Breakdown -> numeric sort (asc: 10, 40, 100) AND preserves `.is-focused`/`.is-dimmed`!
            await ev("Array.from(document.querySelectorAll('[data-usage-mode=\"explore\"] imp-table thead th')).find(th => th.textContent?.includes('Reqs'))?.querySelector('.imp-table-sort-btn')?.click()")
            await asyncio.sleep(0.08)
            sorted_trs = await ev("""Array.from(document.querySelectorAll('[data-usage-mode="explore"] imp-table tbody tr') || []).map(tr => ({
                key: tr.dataset.rowKey,
                reqs: tr.children[1]?.textContent?.trim(),
                focused: tr.classList.contains('is-focused'),
                dimmed: tr.classList.contains('is-dimmed'),
            }))""")
            assert sorted_trs == [
                {'key': 'beta-light', 'reqs': '10', 'focused': False, 'dimmed': True},
                {'key': 'gamma-mid', 'reqs': '40', 'focused': True, 'dimmed': False},
                {'key': 'alpha-heavy', 'reqs': '100', 'focused': False, 'dimmed': True},
            ], sorted_trs

            if cap_dir:
                shot = await call('Page.captureScreenshot', {'format': 'png'})
                with open(os.path.join(cap_dir, 'explore_light_focus.png'), 'wb') as f:
                    f.write(base64.b64decode(shot['data']))

            # F2: Clear focus + switch Group to `total`, then click `gamma-mid` -> MUST plot ONLY gamma-mid (200k), NOT 1.11M grand total!
            await ev("document.querySelector('[data-usage-mode=\"explore\"] imp-table tbody tr[data-row-key=\"gamma-mid\"]')?.click()")
            await asyncio.sleep(0.1)
            await ev("(() => { const g = document.querySelector('[data-widget=\"usage-quota\"] imp-filter-bar .imp-filter-group'); if (g) { g.value = 'total'; g.dispatchEvent(new Event('change', { bubbles: true })); } })()")
            await asyncio.sleep(0.15)
            await ev("document.querySelector('[data-usage-mode=\"explore\"] imp-table tbody tr[data-row-key=\"gamma-mid\"]')?.click()")
            await asyncio.sleep(0.15)
            tot_focus = await ev("""(() => {
                const chart = document.querySelector('[data-usage-mode="explore"] imp-timeseries-chart');
                return (chart?.config?.series || []).map(s => ({
                    key: s.key,
                    sum: (s.points || []).reduce((a, p) => a + (typeof p.value === 'number' ? p.value : 0), 0),
                }));
            })()""")
            assert len(tot_focus) == 1 and tot_focus[0]['key'] == 'gamma-mid' and abs(tot_focus[0]['sum'] - 200000 / 12.0) < 0.01, tot_focus

            # Clear focus + switch Group to `pool` (`By Pool / Slot`) -> coordinates with per_bucket & group_by=bucket
            await ev("document.querySelector('[data-usage-mode=\"explore\"] imp-table tbody tr[data-row-key=\"gamma-mid\"]')?.click()")
            await asyncio.sleep(0.1)
            await ev("(() => { const g = document.querySelector('[data-widget=\"usage-quota\"] imp-filter-bar .imp-filter-group'); if (g) { g.value = 'pool'; g.dispatchEvent(new Event('change', { bubbles: true })); } })()")
            for _ in range(40):
                ok_pool = await ev("Boolean(document.querySelector('[data-usage-mode=\"explore\"] imp-timeseries-chart')?.config?.series?.some(s => s.key === 'primary:east:pool-alpha'))")
                if ok_pool:
                    break
                await asyncio.sleep(0.1)
            pool_snap = await ev("""(() => {
                const root = document.querySelector('[data-usage-mode="explore"]');
                const chart = root?.querySelector('imp-timeseries-chart');
                return {
                    series: (chart?.config?.series || []).map(s => ({ key: s.key, sum: (s.points || []).reduce((a, p) => a + (p.value || 0), 0) })),
                    rows: Array.from(root?.querySelectorAll('imp-table tbody tr') || []).map(tr => tr.dataset.rowKey),
                };
            })()""")
            assert pool_snap['rows'] == ['primary:east:pool-alpha', 'primary:west:pool-beta'], pool_snap
            assert [s['key'] for s in pool_snap['series']] == ['primary:east:pool-alpha', 'primary:west:pool-beta'], pool_snap
            assert abs(pool_snap['series'][0]['sum'] - 1100000 / 12.0) < 0.01 and abs(pool_snap['series'][1]['sum'] - 10000 / 12.0) < 0.01, pool_snap

            # Switch Metric to `latency_p95_ms` -> non-null series + null (not 0) on empty buckets + p95 column populated
            await ev("(() => { const m = document.querySelector('[data-usage-mode=\"explore\"] .uq-select'); if (m) { m.value = 'latency_p95_ms'; m.dispatchEvent(new Event('change', { bubbles: true })); } })()")
            await asyncio.sleep(0.15)
            lat_snap = await ev("""(() => {
                const root = document.querySelector('[data-usage-mode="explore"]');
                const chart = root?.querySelector('imp-timeseries-chart');
                const pts = chart?.config?.series?.[0]?.points || [];
                const nonNull = pts.filter(p => typeof p.value === 'number' && p.value > 0);
                const zeros = pts.filter(p => p.value === 0);
                const nulls = pts.filter(p => p.value === null);
                const p95Cell = root?.querySelector('imp-table tbody tr:first-child td:nth-child(11)')?.textContent?.trim();
                return { ptsLen: nonNull.length, zerosLen: zeros.length, nullsLen: nulls.length, p95Cell };
            })()""")
            assert lat_snap['ptsLen'] >= 1 and lat_snap['zerosLen'] == 0 and lat_snap['nullsLen'] >= 1 and lat_snap['p95Cell'] and lat_snap['p95Cell'].endswith('ms'), lat_snap

            # Filter by `agent:ag-top` in FilterBar (switch back to group=model & metric=tokens_all first)
            await ev("(() => { const m = document.querySelector('[data-usage-mode=\"explore\"] .uq-select'); if (m) { m.value = 'tokens_all'; m.dispatchEvent(new Event('change', { bubbles: true })); } const g = document.querySelector('[data-widget=\"usage-quota\"] imp-filter-bar .imp-filter-group'); if (g) { g.value = 'model'; g.dispatchEvent(new Event('change', { bubbles: true })); } })()")
            await asyncio.sleep(0.2)
            await ev("(() => { const inp = document.querySelector('[data-widget=\"usage-quota\"] imp-filter-bar .imp-filter-input'); if (inp) { inp.value = 'agent:ag-top'; inp.dispatchEvent(new Event('input', { bubbles: true })); } })()")
            for _ in range(40):
                flt_ok = await ev("(() => { const root = document.querySelector('[data-usage-mode=\"explore\"]'); const keys = Array.from(root?.querySelectorAll('imp-table tbody tr') || []).map(tr => tr.dataset.rowKey); const skeys = (root?.querySelector('imp-timeseries-chart')?.config?.series || []).map(s => s.key); return keys.length === 2 && !keys.includes('gamma-mid') && skeys.length === 2 && !skeys.includes('gamma-mid'); })()")
                if flt_ok:
                    break
                await asyncio.sleep(0.1)
            assert flt_ok is True, 'FilterBar agent:ag-top did not coordinate Breakdown + Chart'

            assert len(errs) == 0, f'Unexpected JS errors: {errs}'

    asyncio.run(run())
finally:
    p.terminate()
    p.wait(timeout=5)
    shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&url]).await {
        assert!(
            out.status.success(),
            "explore_usage_coordination CDP failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
}

#[tokio::test]
async fn explore_usage_high_cardinality_f1_cdp_test() {
    if !common::require_chrome_or_skip("usage_quota_test") {
        return;
    }

    let (u, _db, _store) = Ui::start_seeded(
        "explore_usage_high_card_f1.db",
        |store, _db| {
            let caller = Caller::new("test");
            let now_ms = store.now_ms();
            let models = vec![model_from_json(&json!({
                "id": "m-shared",
                "provider": "primary",
                "surface": "primary:east",
                "status": "available",
                "available": true
            }))
            .unwrap()];
            upsert_models_for_provider(store, &caller, "primary", &models, now_ms).unwrap();

            let t0 = ((now_ms - 600_000) / 60_000) * 60_000;
            let mut recs = Vec::new();
            for i in 1..=36i64 {
                recs.push(UsageRecord {
                    id: format!("hc:ag:{i}"),
                    ts_ms: t0,
                    agent_id: format!("ag-{i:02}"),
                    provider: "primary".into(),
                    endpoint: "primary:east".into(),
                    model: "m-shared".into(),
                    requests: 2,
                    tokens_in: (40 - i) * 1000,
                    tokens_out: 100,
                    latency_ms: Some(40),
                    source: "live".into(),
                    ..Default::default()
                });
            }
            append_usage_batch(store, &caller, &recs).unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;
    u.req(
        "POST",
        "/tmux/api/cmd",
        Some(r#"{"cmd":"select-window -t Usage"}"#),
        200,
    )
    .await;

    let url = format!(
        "http://{}/?window=Usage&mode=explore&tw=24h&metric=tokens_all&group=agent",
        u.addr
    );
    let script = r#"
import asyncio, json, os, shutil, sys, tempfile, urllib.request, subprocess, websockets

url = sys.argv[1]
chrome = os.environ.get('CHROME_BIN') or shutil.which('google-chrome') or shutil.which('chromium')
if not chrome:
    sys.exit(77)

chrome_profile = tempfile.mkdtemp(prefix='imp_hc_cdp_')
p = subprocess.Popen(
    [chrome, '--headless=new', '--no-sandbox', '--disable-gpu', '--remote-debugging-port=0', f'--user-data-dir={chrome_profile}', url],
    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
)
try:
    ws_url = None
    deadline = asyncio.get_event_loop().time() + 15
    while True:
        line = p.stderr.readline()
        if 'DevTools listening on ' in line:
            ws_url = line.strip().split('DevTools listening on ', 1)[1]
            break
        if p.poll() is not None or asyncio.get_event_loop().time() > deadline:
            raise RuntimeError('chrome did not start')

    async def run():
        base = ws_url.replace('ws://', 'http://').split('/devtools/')[0]
        pages = json.loads(urllib.request.urlopen(f'{base}/json').read())
        page_ws = next(x['webSocketDebuggerUrl'] for x in pages if x.get('type') == 'page')
        async with websockets.connect(page_ws, max_size=2**24) as ws:
            cid = 0
            async def call(m, params=None):
                nonlocal cid
                cid += 1
                my = cid
                await ws.send(json.dumps({'id': my, 'method': m, 'params': params or {}}))
                while True:
                    msg = json.loads(await ws.recv())
                    if msg.get('id') == my:
                        return msg.get('result', {})
            async def ev(expr):
                r = await call('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
                if 'exceptionDetails' in r:
                    raise RuntimeError(f"JS error: {r['exceptionDetails']}")
                return r.get('result', {}).get('value')

            await call('Runtime.enable')
            await call('Emulation.setDeviceMetricsOverride', {'width': 1440, 'height': 900, 'deviceScaleFactor': 1, 'mobile': False})
            for _ in range(60):
                ready = await ev("Boolean(document.querySelector('[data-usage-mode=\"explore\"] imp-timeseries-chart')?.config?.series?.some(s => s.key === 'Others'))")
                if ready:
                    break
                await asyncio.sleep(0.15)

            # Assert 36 Breakdown rows and sum(top8 + Others) === sum(all 36 agents)
            hc = await ev("""(() => {
                const root = document.querySelector('[data-usage-mode="explore"]');
                const chart = root?.querySelector('imp-timeseries-chart');
                const series = (chart?.config?.series || []).map(s => ({
                    key: s.key,
                    label: s.label,
                    sum: (s.points || []).reduce((a, p) => a + (typeof p.value === 'number' ? p.value : 0), 0),
                }));
                const rowCount = root?.querySelectorAll('imp-table tbody tr')?.length || 0;
                const grp = document.querySelector('[data-widget="usage-quota"] imp-filter-bar .imp-filter-group')?.value || '';
                return { series, rowCount, grp, url: window.location.search };
            })()""")
            assert hc['rowCount'] == 36, hc
            expected_total = sum((40 - i) * 1000 + 100 for i in range(1, 37)) / 12.0
            plotted_total = sum(s['sum'] for s in hc['series'])
            assert abs(plotted_total - expected_total) < 0.05, (plotted_total, expected_total, hc)
            others = next(s for s in hc['series'] if s['key'] == 'Others')
            assert others['label'] == 'Others (28)', others

            # Click rank #35 row (`ag-35`, tokens = 5100 -> 425 tok/min over 12m bin) -> MUST NOT flatline to 0!
            await ev("document.querySelector('[data-usage-mode=\"explore\"] imp-table tbody tr[data-row-key=\"ag-35\"]')?.click()")
            for _ in range(40):
                ok35 = await ev("(() => { const s = document.querySelector('[data-usage-mode=\"explore\"] imp-timeseries-chart')?.config?.series || []; return s.length === 1 && s[0].key === 'ag-35' && Math.abs(s[0].points.reduce((a, p) => a + (p.value || 0), 0) - 425) < 0.01; })()")
                if ok35:
                    break
                await asyncio.sleep(0.1)
            assert ok35 is True, 'Focusing rank #35 agent flatlined instead of plotting 425 tok/min'

    asyncio.run(run())
finally:
    p.terminate()
    p.wait(timeout=5)
    shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&url]).await {
        assert!(
            out.status.success(),
            "explore_usage_high_cardinality_f1 CDP failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
}

#[tokio::test]
async fn explore_usage_breakdown_mobile_horizontal_columns_cdp_test() {
    if !common::require_chrome_or_skip("usage_quota_test") {
        return;
    }

    let (u, _db, _store) = Ui::start_seeded(
        "explore_usage_mobile_cols.db",
        |store, _db| {
            let caller = Caller::new("test");
            let now_ms = store.now_ms();
            let model_ids = [
                "pool-alpha",
                "model-alpha-high",
                "model-beta-high",
                "claude-sonnet-4-6",
                "gpt-5-4-codex",
                "model-gamma-pro",
                "claude-opus-4-6",
                "model-gamma-flash",
            ];
            let models: Vec<_> = model_ids
                .iter()
                .map(|id| {
                    model_from_json(&json!({
                        "id": id,
                        "provider": "primary",
                        "surface": "primary:east",
                        "status": "available",
                        "available": true
                    }))
                    .unwrap()
                })
                .collect();
            upsert_models_for_provider(store, &caller, "primary", &models, now_ms).unwrap();

            let t0 = ((now_ms - 600_000) / 60_000) * 60_000;
            let recs: Vec<_> = model_ids
                .iter()
                .enumerate()
                .map(|(idx, id)| UsageRecord {
                    id: format!("mob:col:{idx}"),
                    ts_ms: t0,
                    agent_id: "ag-01".into(),
                    provider: "primary".into(),
                    endpoint: "primary:east".into(),
                    model: (*id).into(),
                    requests: 100 - (idx as i64 * 7),
                    tokens_in: (8 - idx as i64) * 250_000,
                    tokens_cached: (8 - idx as i64) * 180_000,
                    tokens_out: 45_000,
                    tokens_thought: 12_000,
                    latency_ms: Some(120 + (idx as i64 * 15)),
                    source: "live".into(),
                    ..Default::default()
                })
                .collect();
            append_usage_batch(store, &caller, &recs).unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let url = format!(
        "http://{}/?window=Usage&mode=explore&tw=24h&metric=tokens_all&group=model&focus=model-beta-high",
        u.addr
    );
    let script = r#"
import asyncio, base64, json, os, shutil, sys, tempfile, urllib.request, subprocess, websockets

url = sys.argv[1]
chrome = os.environ.get('CHROME_BIN') or shutil.which('google-chrome') or shutil.which('chromium')
if not chrome:
    sys.exit(77)

shot_dir = os.environ.get('IMP_BREAKDOWN_SHOT_DIR', '')
chrome_profile = tempfile.mkdtemp(prefix='imp_mob_cols_cdp_')
p = subprocess.Popen(
    [chrome, '--headless=new', '--no-sandbox', '--disable-gpu', '--remote-debugging-port=0', f'--user-data-dir={chrome_profile}', url],
    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
)
try:
    ws_url = None
    deadline = asyncio.get_event_loop().time() + 15
    while True:
        line = p.stderr.readline()
        if 'DevTools listening on ' in line:
            http_base = line.split('DevTools listening on ')[1].strip().replace('ws://', 'http://').split('/devtools')[0]
            for page in json.loads(urllib.request.urlopen(http_base + '/json').read()):
                if page.get('type') == 'page':
                    ws_url = page['webSocketDebuggerUrl']
                    break
            if ws_url:
                break
        if asyncio.get_event_loop().time() > deadline:
            raise TimeoutError('Timed out waiting for Chrome CDP')

    async def run():
        async with websockets.connect(ws_url, max_size=20 * 1024 * 1024) as ws:
            cid = 0
            async def call(m, params=None):
                nonlocal cid
                cid += 1
                my = cid
                await ws.send(json.dumps({'id': my, 'method': m, 'params': params or {}}))
                while True:
                    msg = json.loads(await ws.recv())
                    if msg.get('id') == my:
                        return msg.get('result', {})
            async def ev(expr):
                r = await call('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
                if 'exceptionDetails' in r:
                    raise RuntimeError(f"JS error: {r['exceptionDetails']}")
                return r.get('result', {}).get('value')

            await call('Runtime.enable')
            await call('Emulation.setDeviceMetricsOverride', {'width': 443, 'height': 511, 'deviceScaleFactor': 2, 'mobile': True})
            for _ in range(80):
                ready = await ev("Boolean(document.querySelector('[data-usage-mode=\"explore\"] imp-table tbody tr td'))")
                if ready:
                    break
                await asyncio.sleep(0.1)

            for theme in ('light', 'dark'):
                await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                await asyncio.sleep(0.12)
                state = await ev("""(() => {
                    const root = document.querySelector('[data-usage-mode="explore"]');
                    const card = root?.querySelector('.uq-table-wrap');
                    const hdr = card?.querySelector('.uq-card-hdr');
                    const impTbl = root?.querySelector('imp-table');
                    const tbl = impTbl?.querySelector('table.imp-table');
                    const thead = tbl?.querySelector('thead');
                    const ths = Array.from(tbl?.querySelectorAll('thead th') || []);
                    const firstRow = tbl?.querySelector('tbody tr');
                    const tds = Array.from(firstRow?.querySelectorAll('td') || []);
                    const thBoxes = ths.map(el => el.getBoundingClientRect());
                    const tdBoxes = tds.map(el => el.getBoundingClientRect());
                    const beforeContents = tds.map(el => getComputedStyle(el, '::before').content);
                    const hdrLeftBefore = hdr ? hdr.getBoundingClientRect().left : -1;
                    if (impTbl) impTbl.scrollLeft = 180;
                    const hdrLeftAfter = hdr ? hdr.getBoundingClientRect().left : -1;
                    const scrollLeftAfter = impTbl ? impTbl.scrollLeft : 0;
                    if (impTbl) impTbl.scrollLeft = 0;
                    return {
                        docScrollW: document.documentElement.scrollWidth,
                        innerW: window.innerWidth,
                        impOverflowX: impTbl ? getComputedStyle(impTbl).overflowX : null,
                        impClientW: impTbl ? impTbl.clientWidth : 0,
                        impScrollW: impTbl ? impTbl.scrollWidth : 0,
                        tblDisplay: tbl ? getComputedStyle(tbl).display : null,
                        theadDisplay: thead ? getComputedStyle(thead).display : null,
                        theadH: thead ? thead.getBoundingClientRect().height : 0,
                        trDisplay: firstRow ? getComputedStyle(firstRow).display : null,
                        tdDisplays: tds.map(el => getComputedStyle(el).display),
                        beforeContents,
                        thCount: ths.length,
                        tdCount: tds.length,
                        thSameRow: thBoxes.every(b => Math.abs(b.top - thBoxes[0].top) <= 2),
                        tdSameRow: tdBoxes.every(b => Math.abs(b.top - tdBoxes[0].top) <= 2),
                        thLeftToRight: thBoxes.every((b, i) => i === 0 || b.left >= thBoxes[i - 1].right - 1),
                        tdLeftToRight: tdBoxes.every((b, i) => i === 0 || b.left >= tdBoxes[i - 1].right - 1),
                        hdrLeftBefore,
                        hdrLeftAfter,
                        scrollLeftAfter,
                    };
                })()""")
                assert state['docScrollW'] <= state['innerW'], f"Viewport overflow ({theme}): {state}"
                assert state['theadDisplay'] == 'table-header-group' and state['theadH'] > 12, f"thead hidden/rotated ({theme}): {state}"
                assert state['tblDisplay'] == 'table' and state['trDisplay'] == 'table-row', f"table rotated ({theme}): {state}"
                assert all(d == 'table-cell' for d in state['tdDisplays']), f"td not table-cell ({theme}): {state}"
                assert all(c in ('none', '') for c in state['beforeContents']), f"td::before key-value label injected ({theme}): {state}"
                assert state['thCount'] == 12 and state['tdCount'] == 12, f"Expected 12 Breakdown columns ({theme}): {state}"
                assert state['thSameRow'] and state['tdSameRow'], f"Columns stacked vertically instead of horizontal row ({theme}): {state}"
                assert state['thLeftToRight'] and state['tdLeftToRight'], f"Columns not ordered left-to-right ({theme}): {state}"
                assert state['impOverflowX'] == 'auto' and state['impScrollW'] > state['impClientW'], f"Expected contained horizontal scroll inside imp-table ({theme}): {state}"
                assert state['scrollLeftAfter'] > 0 and abs(state['hdrLeftAfter'] - state['hdrLeftBefore']) < 1, f"Breakdown header should stay pinned while imp-table scrolls ({theme}): {state}"
                if shot_dir:
                    await ev("document.querySelector('[data-usage-mode=\"explore\"] .uq-table-wrap')?.scrollIntoView({block: 'nearest'})")
                    await asyncio.sleep(0.08)
                    shot = await call('Page.captureScreenshot', {'format': 'png'})
                    open(os.path.join(shot_dir, f'usage_breakdown_443_{theme}.png'), 'wb').write(base64.b64decode(shot['data']))

    asyncio.run(run())
finally:
    p.terminate()
    try:
        p.wait(timeout=5)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait(timeout=5)
    shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&url]).await {
        assert!(
            out.status.success(),
            "explore_usage_breakdown_mobile_horizontal_columns CDP failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
}

#[tokio::test]
async fn usage_quota_tab_switching_mobile_and_desktop_cdp_test() {
    if !common::require_chrome_or_skip("usage_quota_test") {
        return;
    }

    let (u, _db, _store) = Ui::start_seeded(
        "usage_quota_tab_switching_cdp.db",
        |store, _db| {
            let now_ms = store.now_ms();
            seed_slot_pool_detail_store(store, now_ms);
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;
    u.req(
        "POST",
        "/tmux/api/cmd",
        Some(r#"{"cmd":"select-window -t Usage"}"#),
        200,
    )
    .await;

    let url = format!(
        "http://{}/?window=Usage&mode=slots&tw=24h&metric=tokens_all&group=model&focus=model-beta-high",
        u.addr
    );
    let script = r#"
import asyncio, json, os, shutil, sys, tempfile, urllib.request, subprocess, websockets

url = sys.argv[1]
chrome = os.environ.get('CHROME_BIN') or shutil.which('google-chrome') or shutil.which('chromium')
if not chrome:
    sys.exit(77)

chrome_profile = tempfile.mkdtemp(prefix='imp_uq_tabs_cdp_')
p = subprocess.Popen(
    [chrome, '--headless=new', '--no-sandbox', '--disable-gpu', '--remote-debugging-port=0', f'--user-data-dir={chrome_profile}', url],
    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
)
try:
    ws_url = None
    deadline = asyncio.get_event_loop().time() + 15
    while True:
        line = p.stderr.readline()
        if 'DevTools listening on ' in line:
            ws_url = line.strip().split('DevTools listening on ', 1)[1]
            break
        if p.poll() is not None or asyncio.get_event_loop().time() > deadline:
            raise RuntimeError('chrome did not start')

    async def run():
        base = ws_url.replace('ws://', 'http://').split('/devtools/')[0]
        pages = json.loads(urllib.request.urlopen(f'{base}/json').read())
        page_ws = next(x['webSocketDebuggerUrl'] for x in pages if x.get('type') == 'page')
        async with websockets.connect(page_ws, max_size=2**24) as ws:
            cid = 0
            errs = []
            async def call(m, params=None):
                nonlocal cid
                cid += 1
                my = cid
                await ws.send(json.dumps({'id': my, 'method': m, 'params': params or {}}))
                while True:
                    msg = json.loads(await ws.recv())
                    if msg.get('method') == 'Runtime.exceptionThrown':
                        errs.append(msg.get('params'))
                    if msg.get('id') == my:
                        return msg.get('result', {})
            async def ev(expr):
                r = await call('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
                if 'exceptionDetails' in r:
                    raise RuntimeError(f"JS error: {r['exceptionDetails']}")
                return r.get('result', {}).get('value')

            await call('Runtime.enable')
            await call('Emulation.setDeviceMetricsOverride', {'width': 443, 'height': 511, 'deviceScaleFactor': 2, 'mobile': True})
            await call('Emulation.setTouchEmulationEnabled', {'enabled': True, 'maxTouchPoints': 5})

            for _ in range(60):
                ready = await ev("""(() => {
                    const cards = document.querySelectorAll('[data-slot-pool-card]').length;
                    const txt = document.querySelector('[data-widget="usage-quota"] imp-tabs [data-tab-id="slots"]')?.textContent || '';
                    return cards === 4 && txt.includes('Slot Pools & Guardrails (4)');
                })()""")
                if ready:
                    break
                await asyncio.sleep(0.15)
            if not ready:
                dbg = await ev("""(() => ({
                    href: window.location.href,
                    activeWin: document.querySelector('.w-win-tab.active')?.textContent || '',
                    cards: document.querySelectorAll('[data-slot-pool-card]').length,
                    slotPoolTab: document.querySelector('[data-widget="usage-quota"] imp-tabs [data-tab-id="slots"]')?.textContent || '',
                    mode: document.querySelector('[data-usage-mode]')?.dataset.usageMode || '',
                    bodyTxt: (document.querySelector('[data-widget="usage-quota"]')?.textContent || '').slice(0, 300),
                }))()""")
                raise AssertionError(f'Initial Slot Pools & Guardrails (4) view failed to load: dbg={dbg} errs={errs}')

            # Record initial <imp-tabs> DOM node and wrap window.fetch so /api/quota/history takes 450ms
            # (simulating live server latency) and count any extra /api/models fetches on tab switches.
            await ev("""(() => {
                window.__uqTabsNode = document.querySelector('[data-widget="usage-quota"] imp-tabs');
                window.__modelsFetches = 0;
                window.__histDelays = 0;
                const origFetch = window.fetch.bind(window);
                window.fetch = async function(input, init) {
                    const u = typeof input === 'string' ? input : (input && input.url) || '';
                    if (u.includes('/api/models')) window.__modelsFetches += 1;
                    if (u.includes('/api/quota/history')) {
                        window.__histDelays += 1;
                        await new Promise(r => setTimeout(r, 450));
                    }
                    return origFetch(input, init);
                };
            })()""")

            async def snap():
                return await ev("""(() => {
                    const tabsEl = document.querySelector('[data-widget="usage-quota"] imp-tabs');
                    const act = tabsEl?.querySelector('[role="tab"].is-active');
                    return {
                        sameTabsNode: tabsEl === window.__uqTabsNode,
                        activeId: act?.dataset.tabId || null,
                        modeEl: document.querySelector('[data-usage-mode]')?.dataset.usageMode || null,
                        urlMode: new URLSearchParams(window.location.search).get('mode'),
                        filterHidden: Boolean(document.querySelector('[data-widget="usage-quota"] imp-filter-bar')?.hidden),
                        modelsFetches: window.__modelsFetches,
                    };
                })()""")

            async def tab_center(tab_id):
                rc = await ev(f"""(() => {{
                    const el = document.querySelector('[data-widget="usage-quota"] imp-tabs [data-tab-id="{tab_id}"]');
                    if (!el) return null;
                    el.scrollIntoView({{ block: 'nearest', inline: 'nearest' }});
                    const r = el.getBoundingClientRect();
                    return {{ x: r.left + r.width / 2, y: r.top + r.height / 2 }};
                }})()""")
                assert rc is not None, f'Missing tab {tab_id}'
                return rc

            async def click_and_verify(tab_id, expect_filter_hidden, label):
                rc = await tab_center(tab_id)
                await call('Input.dispatchMouseEvent', {'type': 'mousePressed', 'x': rc['x'], 'y': rc['y'], 'button': 'left', 'clickCount': 1})
                await call('Input.dispatchMouseEvent', {'type': 'mouseReleased', 'x': rc['x'], 'y': rc['y'], 'button': 'left', 'clickCount': 1})
                await asyncio.sleep(0.06)
                imm = await snap()
                assert imm['sameTabsNode'] is True, f'{label} ({tab_id}): <imp-tabs> was torn down: {imm}'
                assert imm['activeId'] == tab_id, f'{label} ({tab_id}): active tab did not switch immediately: {imm}'
                assert imm['modeEl'] == tab_id, f'{label} ({tab_id}): body mode did not switch immediately (stalled on fetch?): {imm}'
                assert imm['urlMode'] == tab_id, f'{label} ({tab_id}): URL mode did not update immediately: {imm}'
                assert imm['filterHidden'] is expect_filter_hidden, f'{label} ({tab_id}): filterBar hidden mismatch immediately: {imm}'
                # Wait past the 450ms delayed fetch and confirm it never snapped back
                await asyncio.sleep(0.55)
                post = await snap()
                assert post['sameTabsNode'] is True, f'{label} ({tab_id}): <imp-tabs> replaced after load: {post}'
                assert post['activeId'] == tab_id and post['modeEl'] == tab_id and post['urlMode'] == tab_id, f'{label} ({tab_id}): snapped back after load: {post}'
                assert post['filterHidden'] is expect_filter_hidden, f'{label} ({tab_id}): filterBar mismatch after load: {post}'

            # 0) Mobile 390x844: verify all 3 Usage header tabs ('Explore Usage', 'Slot Pools & Guardrails (4)', 'Quota Pools')
            #    fit completely unclipped inside the viewport / tablist (no "Quota Poo" right-edge cutoff).
            await call('Emulation.setDeviceMetricsOverride', {'width': 390, 'height': 844, 'deviceScaleFactor': 2, 'mobile': True})
            await asyncio.sleep(0.15)
            tab_bounds = await ev("""(() => {
                const tl = document.querySelector('[data-widget="usage-quota"] .uq-header .imp-tablist');
                if (!tl) return null;
                const tlr = tl.getBoundingClientRect();
                const tabs = Array.from(tl.querySelectorAll('[role="tab"]')).map(el => {
                    const r = el.getBoundingClientRect();
                    return {
                        id: el.dataset.tabId || '',
                        text: (el.textContent || '').trim(),
                        left: Math.round(r.left * 10) / 10,
                        right: Math.round(r.right * 10) / 10,
                        scrollW: el.scrollWidth,
                        clientW: el.clientWidth,
                    };
                });
                return {
                    tlLeft: Math.round(tlr.left * 10) / 10,
                    tlRight: Math.round(tlr.right * 10) / 10,
                    tlScrollW: tl.scrollWidth,
                    tlClientW: tl.clientWidth,
                    tabs,
                };
            })()""")
            assert tab_bounds and len(tab_bounds['tabs']) == 3, tab_bounds
            assert tab_bounds['tlScrollW'] <= tab_bounds['tlClientW'] + 1, f'Mobile 390px tablist clipped horizontally: {tab_bounds}'
            for tb in tab_bounds['tabs']:
                assert tb['left'] >= 0 and tb['right'] <= 390.5, f'Tab clipped by 390px viewport: {tb} in {tab_bounds}'
                assert tb['right'] <= tab_bounds['tlRight'] + 1.0, f'Tab overflows tablist: {tb} in {tab_bounds}'
                assert tb['scrollW'] <= tb['clientW'] + 1, f'Tab text truncated: {tb}'
            await call('Emulation.setDeviceMetricsOverride', {'width': 443, 'height': 511, 'deviceScaleFactor': 2, 'mobile': True})
            await asyncio.sleep(0.1)

            # 1) Mobile 443x511: click every tab (with explore <-> slots hitting uncached slow fetches)
            await click_and_verify('explore', False, 'mobile-443x511')
            await click_and_verify('slots', True, 'mobile-443x511')
            await click_and_verify('pools', False, 'mobile-443x511')

            # 2) Mobile 443x511 touch tap WITH 10px horizontal drift on Explore Usage & Slot Pools
            #    (must NOT be swallowed by attachSwipePager!)
            for (tid, exp_hidden) in (('explore', False), ('slots', True)):
                rc = await tab_center(tid)
                await call('Input.dispatchTouchEvent', {'type': 'touchStart', 'touchPoints': [{'x': rc['x'], 'y': rc['y']}]})
                await call('Input.dispatchTouchEvent', {'type': 'touchMove', 'touchPoints': [{'x': rc['x'] + 10, 'y': rc['y']}]})
                await call('Input.dispatchTouchEvent', {'type': 'touchEnd', 'touchPoints': []})
                await asyncio.sleep(0.08)
                t_snap = await snap()
                assert t_snap['activeId'] == tid and t_snap['modeEl'] == tid and t_snap['urlMode'] == tid, f'Touch-drift tap on {tid} failed: {t_snap}'
                assert t_snap['filterHidden'] is exp_hidden, t_snap
                await asyncio.sleep(0.5)

            # 3) Rapid double-click on Explore Usage while uncached slow fetch is in-flight
            tab_models_fetches_mobile = await ev("window.__modelsFetches")
            assert tab_models_fetches_mobile == 0, f'Expected /api/models to stay cached across mobile tab switches, got {tab_models_fetches_mobile}'
            await ev("document.querySelector('[data-widget=\"usage-quota\"] [data-usage-tw=\"1h\"]')?.click()")
            await asyncio.sleep(0.6)
            rc_exp = await tab_center('explore')
            for _ in range(2):
                await call('Input.dispatchMouseEvent', {'type': 'mousePressed', 'x': rc_exp['x'], 'y': rc_exp['y'], 'button': 'left', 'clickCount': 1})
                await call('Input.dispatchMouseEvent', {'type': 'mouseReleased', 'x': rc_exp['x'], 'y': rc_exp['y'], 'button': 'left', 'clickCount': 1})
                await asyncio.sleep(0.03)
            await asyncio.sleep(0.6)
            dbl = await snap()
            assert dbl['activeId'] == 'explore' and dbl['modeEl'] == 'explore' and dbl['urlMode'] == 'explore', dbl

            # 4) Desktop 1440x900: click every tab cleanly
            await ev("window.__modelsFetches = 0")
            await call('Emulation.setDeviceMetricsOverride', {'width': 1440, 'height': 900, 'deviceScaleFactor': 1, 'mobile': False})
            await asyncio.sleep(0.15)
            await click_and_verify('slots', True, 'desktop-1440x900')
            await click_and_verify('explore', False, 'desktop-1440x900')
            await click_and_verify('pools', False, 'desktop-1440x900')
            # Verify Quota Pools RESET column timestamps stay completely unclipped even when pane narrows (e.g. Inbox drawer open ~920px).
            await call('Emulation.setDeviceMetricsOverride', {'width': 920, 'height': 900, 'deviceScaleFactor': 1, 'mobile': False})
            await asyncio.sleep(0.15)
            pools_reset_snap = await ev("""(() => {
                const wrap = document.querySelector('[data-usage-mode="pools"] .uq-card.uq-table-wrap .imp-table-wrap');
                if (!wrap) return null;
                const wr = wrap.getBoundingClientRect();
                const cells = Array.from(wrap.querySelectorAll('tbody tr td:nth-child(4)')).map(td => {
                    const r = td.getBoundingClientRect();
                    return {
                        text: (td.textContent || '').trim(),
                        right: Math.round(r.right * 10) / 10,
                        scrollW: td.scrollWidth,
                        clientW: td.clientWidth,
                    };
                });
                return {
                    wrapScrollW: wrap.scrollWidth,
                    wrapClientW: wrap.clientWidth,
                    wrapRight: Math.round(wr.right * 10) / 10,
                    cells,
                };
            })()""")
            assert pools_reset_snap and len(pools_reset_snap['cells']) > 0, pools_reset_snap
            assert pools_reset_snap['wrapScrollW'] <= pools_reset_snap['wrapClientW'] + 1, f'Quota Pools overflowed at 920px pane width: {pools_reset_snap}'
            for c in pools_reset_snap['cells']:
                assert c['right'] <= pools_reset_snap['wrapRight'] + 1.0, f'RESET cell clipped at right edge: {c} in {pools_reset_snap}'
                assert c['scrollW'] <= c['clientW'] + 1, f'RESET cell truncated: {c}'
                if c['text'].startswith('Reset '):
                    assert c['text'].endswith('PT'), f'RESET timestamp clipped PT suffix: {c}'
            await call('Emulation.setDeviceMetricsOverride', {'width': 1440, 'height': 900, 'deviceScaleFactor': 1, 'mobile': False})
            await asyncio.sleep(0.1)
            # Measure desktop switch to Slot Pools & Guardrails to prevent subtab:usage:slots frame-pacing regressions.
            slots_perf = await ev("""(async () => {
                const btn = document.querySelector('[data-widget="usage-quota"] imp-tabs [data-tab-id="slots"]');
                const times = [];
                let done = false;
                const p = new Promise(resolve => {
                    function step(t) {
                        times.push(t);
                        if (done && t - times[0] >= 250) {
                            let maxDt = 0;
                            for (let i = 1; i < times.length; i++) {
                                const dt = times[i] - times[i - 1];
                                if (dt > maxDt) maxDt = dt;
                            }
                            resolve({ maxDt: Number(maxDt.toFixed(1)), frames: times.length });
                        } else {
                            requestAnimationFrame(step);
                        }
                    }
                    requestAnimationFrame(step);
                });
                const t0 = performance.now();
                btn?.click();
                const syncMs = Number((performance.now() - t0).toFixed(1));
                done = true;
                const raf = await p;
                return { syncMs, ...raf };
            })()""")
            assert slots_perf['syncMs'] <= 45.0, f'desktop subtab:usage:slots syncMs={slots_perf["syncMs"]} > 45ms: {slots_perf}'
            assert slots_perf['maxDt'] <= 50.0, f'desktop subtab:usage:slots maxDt={slots_perf["maxDt"]} > 50ms: {slots_perf}'
            await click_and_verify('slots', True, 'desktop-1440x900')

            final_snap = await snap()
            assert final_snap['modelsFetches'] == 0, f'Expected /api/models to stay cached across tab switches, got {final_snap}'
            assert len(errs) == 0, f'Unexpected JS errors: {errs}'

    asyncio.run(run())
finally:
    p.terminate()
    p.wait(timeout=5)
    shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&url]).await {
        assert!(
            out.status.success(),
            "usage_quota_tab_switching_mobile_and_desktop_cdp_test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
}

#[tokio::test]
async fn usage_and_models_ux_trust_overhaul_cdp_test() {
    let now_ms =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()
            as i64;
    let reset_ms = now_ms + 3 * 3_600_000;

    let (u, _db_path, _store) = Ui::start_seeded(
        "usage_models_overhaul_4574.db",
        move |store, _db_path| {
            ensure_model_tables(store).unwrap();
            ensure_usage_tables(store).unwrap();
            let caller = Caller::new("task-4574-seed");
            upsert_agent(
                store,
                "lead",
                "lead",
                Some("prod/alpha-high"),
                Some(json!({"status": "working"})),
                None,
            );

            // Two duplicate-named pools across prod+nightly vs canary + one hidden idle pool.
            let buckets = vec![
                QuotaBucket {
                    bucket_key: "cloud_a:prod+nightly:team-pool-a".into(),
                    provider: "cloud_a".into(),
                    bucket_id: "team-pool-a".into(),
                    display_name: "Team Pool Alpha".into(),
                    remaining_fraction: Some(0.24),
                    reset_time_ms: Some(reset_ms),
                    burn_pct_per_hr: Some(7.4),
                    updated_ms: now_ms,
                    meta: json!({ "surface": "cloud_a:prod+nightly", "reset_time_ms": reset_ms }),
                    ..Default::default()
                },
                QuotaBucket {
                    bucket_key: "cloud_a:canary:team-pool-a".into(),
                    provider: "cloud_a".into(),
                    bucket_id: "team-pool-a".into(),
                    display_name: "Team Pool Alpha".into(),
                    remaining_fraction: Some(0.73),
                    reset_time_ms: Some(reset_ms),
                    burn_pct_per_hr: Some(2.1),
                    updated_ms: now_ms,
                    meta: json!({ "surface": "cloud_a:canary", "reset_time_ms": reset_ms }),
                    ..Default::default()
                },
                QuotaBucket {
                    bucket_key: "cloud_a:prod+nightly:hidden-pool".into(),
                    provider: "cloud_a".into(),
                    bucket_id: "hidden-pool".into(),
                    display_name: "Archive Pool (Hidden)".into(),
                    remaining_fraction: Some(1.0),
                    burn_pct_per_hr: Some(0.0),
                    updated_ms: now_ms,
                    meta: json!({ "surface": "cloud_a:prod+nightly" }),
                    ..Default::default()
                },
            ];
            for b in buckets {
                upsert_quota_bucket(store, &caller, b).unwrap();
            }

            // Guardrail-backed slot pool + env-prefixed cloud_a models.
            let slot_bounds = json!({
                "status": "ok",
                "endpoint": "/pool/slot-1",
                "window_seconds": 300,
                "user_source": "local",
                "user_source_label": "Local Store",
                "endpoint_source": "metrics",
                "endpoint_source_label": "Metrics",
                "bounds": {
                    "overload_error_rate_threshold": 0.05,
                    "require_endpoint_overload": true,
                    "min_user_requests_in_window": 300,
                    "max_qps": 1.0,
                    "max_qps_share": 0.25,
                    "max_input_tps": 100000.0,
                    "max_input_tps_share": 0.25,
                    "max_output_tps": 10000.0,
                    "max_output_tps_share": 0.25,
                    "clamp_hours": 24
                },
                "latest": {
                    "ts_ms": now_ms - 300_000,
                    "endpoint_qps": 11.6,
                    "overload_error_rate": 0.0,
                    "endpoint_overloaded": false,
                    "endpoint_input_tps": 3_132_000.0,
                    "endpoint_output_tps": 24_400.0,
                    "mine_requests": 12,
                    "mine_qps": 0.04,
                    "mine_input_tps": 2400.0,
                    "mine_output_tps": 180.0,
                    "qps_share": 0.003,
                    "input_tps_share": 0.0008,
                    "output_tps_share": 0.007,
                    "volume_floor_met": false,
                    "would_trigger": false
                },
                "series_24h": [
                    {
                        "ts_ms": now_ms - 600_000,
                        "endpoint_qps": 10.4,
                        "overload_error_rate": 0.0,
                        "endpoint_overloaded": false,
                        "endpoint_input_tps": 2_800_000.0,
                        "endpoint_output_tps": 20_000.0,
                        "mine_requests": 10,
                        "mine_qps": 0.03,
                        "mine_input_tps": 1800.0,
                        "mine_output_tps": 120.0,
                        "qps_share": 0.003,
                        "input_tps_share": 0.0006,
                        "output_tps_share": 0.006,
                        "volume_floor_met": false,
                        "would_trigger": false
                    },
                    {
                        "ts_ms": now_ms - 300_000,
                        "endpoint_qps": 11.6,
                        "overload_error_rate": 0.0,
                        "endpoint_overloaded": false,
                        "endpoint_input_tps": 3_132_000.0,
                        "endpoint_output_tps": 24_400.0,
                        "mine_requests": 12,
                        "mine_qps": 0.04,
                        "mine_input_tps": 2400.0,
                        "mine_output_tps": 180.0,
                        "qps_share": 0.003,
                        "input_tps_share": 0.0008,
                        "output_tps_share": 0.007,
                        "volume_floor_met": false,
                        "would_trigger": false
                    }
                ]
            });

            let models = [
                model_from_json(&json!({
                    "id": "prod/alpha-high",
                    "provider": "cloud_a",
                    "display_name": "prod/alpha-high",
                    "status": "live",
                    "available": true,
                    "aliases": ["cloud_a:alpha-high"],
                    "meta": {
                        "bucket_key": "cloud_a:prod+nightly:team-pool-a",
                        "surface": "cloud_a:prod+nightly"
                    }
                }))
                .unwrap(),
                model_from_json(&json!({
                    "id": "canary/alpha-high",
                    "provider": "cloud_a",
                    "display_name": "canary/alpha-high",
                    "status": "live",
                    "available": true,
                    "aliases": ["cloud_a:alpha-high"],
                    "meta": {
                        "bucket_key": "cloud_a:canary:team-pool-a",
                        "surface": "cloud_a:canary"
                    }
                }))
                .unwrap(),
                model_from_json(&json!({
                    "id": "slot1-alpha-high",
                    "provider": "slot_provider",
                    "display_name": "Slot 1 · Pro",
                    "status": "live",
                    "available": true,
                    "meta": {
                        "slot_family": "pool-slot1-alpha",
                        "slot_label": "Slot 1 · Pro",
                        "surface": "slot_provider:slots",
                        "guardrail_bounds": slot_bounds
                    }
                }))
                .unwrap(),
            ];
            upsert_models_for_provider(store, &caller, "cloud_a", &models[0..2], now_ms).unwrap();
            upsert_models_for_provider(store, &caller, "slot_provider", &models[2..3], now_ms)
                .unwrap();

            // Seed real Store usage under bare model name `alpha-high` with bucket attribution.
            let mut recs = Vec::new();
            for i in 0..12 {
                recs.push(UsageRecord {
                    id: format!("u-prod-{i}"),
                    ts_ms: now_ms - (i + 1) * 600_000,
                    agent_id: "lead".into(),
                    model: "alpha-high".into(),
                    provider: "cloud_a".into(),
                    bucket_key: "cloud_a:prod+nightly:team-pool-a".into(),
                    requests: 1,
                    tokens_in: 120_000,
                    tokens_cached: 100_000,
                    tokens_out: 4_000,
                    errors_429: 0,
                    ..Default::default()
                });
            }
            for i in 0..5 {
                recs.push(UsageRecord {
                    id: format!("u-canary-{i}"),
                    ts_ms: now_ms - (i + 1) * 900_000,
                    agent_id: "lead".into(),
                    model: "alpha-high".into(),
                    provider: "cloud_a".into(),
                    bucket_key: "cloud_a:canary:team-pool-a".into(),
                    requests: 1,
                    tokens_in: 80_000,
                    tokens_cached: 60_000,
                    tokens_out: 2_000,
                    errors_429: i64::from(i == 0),
                    ..Default::default()
                });
            }
            append_usage_batch(store, &caller, &recs).unwrap();
        },
        |mut cfg| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let base_url = format!("http://{}", u.addr);
    let script = r#"
import asyncio, base64, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

base_url = sys.argv[1]
shots_dir = os.environ.get('IMP_4574_AFTER_SHOTS_DIR', '').strip()
if shots_dir:
    os.makedirs(shots_dir, exist_ok=True)
chrome_profile = tempfile.mkdtemp(prefix='imp_4574_cdp_')
p = subprocess.Popen(
    ['/usr/bin/google-chrome', '--headless=new', '--no-sandbox', '--disable-gpu',
     '--remote-debugging-port=0', f'--user-data-dir={chrome_profile}', 'about:blank'],
    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
)

def read_ws_url():
    pf = os.path.join(chrome_profile, 'DevToolsActivePort')
    for _ in range(100):
        if os.path.exists(pf):
            port = int(open(pf).read().splitlines()[0])
            tabs = json.loads(urllib.request.urlopen(f'http://127.0.0.1:{port}/json/list', timeout=2).read())
            for t in tabs:
                if t.get('type') == 'page' and t.get('webSocketDebuggerUrl'):
                    return t['webSocketDebuggerUrl']
        time.sleep(0.05)
    raise RuntimeError('CDP timeout')

try:
    async def run():
        async with websockets.connect(read_ws_url(), max_size=32 * 1024 * 1024) as ws:
            mid = 0
            errs = []
            async def call(m, params=None):
                nonlocal mid; mid += 1; rid = mid
                await ws.send(json.dumps({'id': rid, 'method': m, 'params': params or {}}))
                while True:
                    msg = json.loads(await ws.recv())
                    if msg.get('id') == rid:
                        assert 'error' not in msg, msg['error']
                        return msg.get('result', {})
                    if msg.get('method') == 'Runtime.exceptionThrown':
                        errs.append(msg.get('params'))
            async def ev(expr):
                r = await call('Runtime.evaluate', {'expression': expr, 'awaitPromise': True, 'returnByValue': True})
                assert 'exceptionDetails' not in r, r
                return r.get('result', {}).get('value')
            async def wait_for(expr, timeout=15.0):
                t0 = time.time()
                while time.time() - t0 < timeout:
                    if await ev(expr): return True
                    await asyncio.sleep(0.15)
                raise AssertionError(f'Timed out waiting for: {expr}')
            async def shot(name):
                if not shots_dir: return
                r = await call('Page.captureScreenshot', {'format': 'png'})
                open(os.path.join(shots_dir, f'{name}.png'), 'wb').write(base64.b64decode(r['data']))

            await call('Page.enable'); await call('Runtime.enable')
            await call('Emulation.setDeviceMetricsOverride', {'width': 1440, 'height': 900, 'deviceScaleFactor': 1, 'mobile': False})

            # 1) Usage & Quota Overview: At-a-Glance 3-card strip answering all 3 questions.
            await call('Page.navigate', {'url': f'{base_url}/?window=Usage&mode=explore&tw=24h'})
            await wait_for("!!document.querySelector('[data-usage-glance=\"1\"]')")
            await asyncio.sleep(0.35)
            await ev("document.documentElement.setAttribute('data-theme', 'light')")
            await asyncio.sleep(0.15)
            glance = await ev("""(() => {
                const g = document.querySelector('[data-usage-glance="1"]');
                const cards = Array.from(g.querySelectorAll('[data-glance-card]')).map(c => ({
                    id: c.getAttribute('data-glance-card'),
                    text: c.innerText.replace(/\\s+/g, ' ').trim(),
                }));
                return { cards, overflow: document.documentElement.scrollWidth - window.innerWidth };
            })()""")
            assert glance['overflow'] <= 0, glance
            by_id = {c['id']: c['text'] for c in glance['cards']}
            assert '17 reqs' in by_id['usage'] and 'cached' in by_id['usage'], by_id
            assert '24% left' in by_id['limit'] and 'prod+nightly' in by_id['limit'], by_id
            assert '1 throttled (429)' in by_id['health'], by_id
            await shot('after_usage_explore_desktop_light')

            # Click Closest Limit card -> jumps straight to Quota Pools with disambiguated surface tags & folded hidden pools!
            await ev("document.querySelector('[data-glance-card=\"limit\"]').click()")
            await wait_for("document.querySelector('[data-usage-mode]')?.getAttribute('data-usage-mode') === 'pools'")
            await asyncio.sleep(0.25)
            pools = await ev("""(() => {
                const root = document.querySelector('[data-usage-mode="pools"]');
                const mainRows = Array.from(root.querySelectorAll('.uq-card tbody tr')).map(tr => tr.innerText.replace(/\\s+/g, ' ').trim());
                const idleDet = root.querySelector('[data-idle-pools-toggle="1"]');
                return {
                    mainRows,
                    hasIdleFold: !!idleDet && !idleDet.open,
                    idleSummary: idleDet ? idleDet.querySelector('summary')?.textContent : '',
                };
            })()""")
            assert any('Team Pool Alpha · prod+nightly' in r and '12 req' in r for r in pools['mainRows']), pools
            assert any('Team Pool Alpha · canary' in r and '5 req' in r for r in pools['mainRows']), pools
            assert pools['hasIdleFold'] and '1 idle / hidden' in pools['idleSummary'], pools
            await shot('after_usage_pools_desktop_light')

            # 2) Slot Pools & Guardrails view: 3-layer overview (Layer 1 compact cards + topbar window selector, Layer 2 selected-slot card + 3 charts, Layer 3 collapsed drawers)
            await call('Page.navigate', {'url': f'{base_url}/?window=Usage&mode=slots'})
            await wait_for("!!document.querySelector('[data-slot-pool-cards=\"1\"]')")
            await asyncio.sleep(0.25)
            await ev("document.querySelector('[data-slot-pool-drawer-toggle=\"comparison\"]')?.click()")
            await asyncio.sleep(0.08)
            await ev("document.querySelector('[data-slot-pool-comparison=\"1\"]')?.setAttribute('open', 'open')")
            await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"5m\"]')?.click()")
            await asyncio.sleep(0.08)
            slots_5m = await ev("document.querySelector('[data-usage-mode=\"slots\"]')?.innerText.replace(/\\s+/g, ' ') || ''")
            assert 'Output TPS' in slots_5m and '11.6' in slots_5m, slots_5m[:500]
            await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"24h\"]')?.click()")
            await asyncio.sleep(0.08)
            slots = await ev("""(() => {
                const root = document.querySelector('[data-usage-mode="slots"]');
                const txt = root.innerText.replace(/\\s+/g, ' ');
                const floorBtn = root.querySelector('[data-guardrail-counter="above_floor"]');
                return {
                    hasTopbar: !!root.querySelector('[data-slot-pool-topbar="1"]'),
                    hasQuickStrip: !!root.querySelector('[data-slot-pool-quick-strip="1"]'),
                    hasCapBar: !!root.querySelector('[data-slot-pool-cap-bar]'),
                    hasUnifiedTable: !!root.querySelector('[data-slot-pool-unified-table="1"]'),
                    hasCompDrawer: !!root.querySelector('[data-slot-pool-comparison-drawer="1"]'),
                    hasTelDrawer: !!root.querySelector('[data-slot-pool-telemetry-drawer="1"]'),
                    hasAgDrawer: !!root.querySelector('[data-slot-pool-agents-drawer="1"]'),
                    charts: root.querySelectorAll('[data-slot-pool-guardrail-section="1"] [data-guardrail-chart]').length,
                    floorTone: floorBtn?.dataset.guardrailCounterTone || '',
                    txt,
                };
            })()""")
            assert slots['hasTopbar'] and slots['hasQuickStrip'] and slots['hasCapBar'] and slots['hasUnifiedTable'], slots
            assert slots['hasCompDrawer'] and slots['hasTelDrawer'] and slots['hasAgDrawer'] and slots['charts'] == 3 and slots['floorTone'] == 'neutral', slots
            assert 'Above minimum floor (24h)' in slots['txt'], slots['txt'][:500]
            assert '/ 288' not in slots['txt'], slots['txt'][:400]
            await shot('after_usage_slots_desktop_light')

            # 3) Legacy mode=guardrails deep-link routes smoothly into combined Shared Model Slots view with plain-English Layer 2 card
            await call('Page.navigate', {'url': f'{base_url}/?window=Usage&mode=guardrails&focus=pool-slot1-alpha'})
            await wait_for("!!document.querySelector('[data-slot-pool-selected-card]')")
            await asyncio.sleep(0.2)
            await ev("document.querySelector('[data-slot-pool-drawer-toggle=\"comparison\"]')?.click()")
            await asyncio.sleep(0.1)
            gr = await ev("""(() => {
                const root = document.querySelector('[data-usage-mode="slots"]');
                const grSec = root?.querySelector('[data-slot-pool-guardrail-section="1"]');
                const card = grSec?.querySelector('[data-slot-pool-selected-card]');
                const comp = root?.querySelector('[data-slot-pool-drawer-body="comparison"]');
                const txt = root?.innerText.replace(/\\s+/g, ' ') || '';
                const strip = card.getBoundingClientRect();
                const counters = comp.querySelector('.uq-counters-grid').getBoundingClientRect();
                return { txt, cardTxt: card.innerText.replace(/\\s+/g, ' '), stripTop: strip.top, countersTop: counters.top };
            })()""")
            assert 'Output tokens per second' in gr['cardTxt'] and '25%' in gr['cardTxt'], gr
            assert '0m / 24h' in gr['txt'] and '0 / 288' not in gr['txt'], gr['txt'][:500]
            assert gr['countersTop'] > gr['stripTop'] + 120, gr
            await shot('after_usage_guardrails_desktop_light')

            # 4) Models Catalog & Surfaces: real 24h usage on env-prefixed model, Limits & Headroom, CSS grid on Surfaces
            await call('Page.navigate', {'url': f'{base_url}/?window=Models'})
            await wait_for("document.querySelectorAll('#stage tbody tr').length >= 2")
            await asyncio.sleep(0.35)
            models_cat = await ev("""(() => {
                const txt = document.querySelector('#stage').innerText.replace(/\\s+/g, ' ');
                return { txt };
            })()""")
            assert 'Limits & Headroom' in models_cat['txt'] and '24% left' in models_cat['txt'], models_cat['txt'][:400]
            assert '12 reqs' in models_cat['txt'], models_cat['txt'][:500]
            await shot('after_models_catalog_desktop_light')

            await ev("Array.from(document.querySelectorAll('#stage button')).find(b => /^Surfaces\\b/i.test((b.textContent||'').trim()))?.click()")
            await wait_for("!!document.querySelector('[data-surface-pool-grid=\"1\"]')")
            await asyncio.sleep(0.25)
            surf = await ev("""(() => {
                const g = document.querySelector('[data-surface-pool-grid="1"]');
                const cs = getComputedStyle(g);
                const card = g.querySelector('.mobs-backend-card');
                const cardCs = card ? getComputedStyle(card) : null;
                return { display: cs.display, hasBorder: cardCs ? cardCs.borderTopStyle !== 'none' : false };
            })()""")
            assert surf['display'] == 'grid' and surf['hasBorder'], surf
            await shot('after_models_surfaces_desktop_light')

            # 5) Mobile 443x860: zero topbar title/pet-pill overlap + 0px horizontal overflow on Usage & Models
            await call('Emulation.setDeviceMetricsOverride', {'width': 443, 'height': 860, 'deviceScaleFactor': 1, 'mobile': True})
            await call('Page.navigate', {'url': f'{base_url}/?window=Usage&mode=explore&tw=24h'})
            await wait_for("!!document.querySelector('[data-usage-glance=\"1\"]')")
            await asyncio.sleep(0.35)
            mob_u = await ev("""(() => {
                const winbar = document.querySelector('header .w-header-winbar');
                const lbl = document.querySelector('header .w-win-mobile-label');
                const pet = document.querySelector('header .imp-pet-pill');
                const inb = document.getElementById('inboxToggleBtn');
                const bdg = document.getElementById('inboxPendingBadge');
                const inbHiddenWhenEmpty = inb ? (getComputedStyle(inb.closest('.w-rollup-slot')).display === 'none') : false;
                if (bdg) { bdg.textContent = '3'; bdg.hidden = false; }
                const wAfter = inb ? Math.round(inb.getBoundingClientRect().width) : 0;
                const br = bdg ? bdg.getBoundingClientRect() : null;
                const ir = inb ? inb.getBoundingClientRect() : null;
                if (bdg) { bdg.textContent = '0'; bdg.hidden = true; }
                const btns = Array.from(document.querySelectorAll('header button')).filter((b) => {
                    const r = b.getBoundingClientRect();
                    return getComputedStyle(b).display !== 'none' && r.width > 0;
                });
                const minBtnW = btns.reduce((m, b) => Math.min(m, Math.round(b.getBoundingClientRect().width)), 999);
                const wr = winbar ? winbar.getBoundingClientRect() : null;
                const lr = lbl ? lbl.getBoundingClientRect() : null;
                const pr = pet ? pet.getBoundingClientRect() : null;
                return {
                    overflow: document.documentElement.scrollWidth - window.innerWidth,
                    winbarW: wr ? Math.round(wr.width) : 0,
                    lblW: lr ? Math.round(lr.width) : 0,
                    lblNotClipped: lbl ? (lbl.scrollWidth <= lbl.clientWidth + 1) : false,
                    lblRight: lr ? Math.round(lr.right) : 0,
                    petLeft: pr ? Math.round(pr.left) : 999,
                    minBtnW,
                    inbHiddenWhenEmpty,
                    inbWWithBadge: wAfter,
                    bdgVisible: Boolean(br && ir && br.width >= 10 && br.right <= window.innerWidth && br.top >= 0),
                };
            })()""")
            assert mob_u['overflow'] <= 0, mob_u
            assert mob_u['winbarW'] >= 75 and mob_u['lblW'] >= 40 and mob_u['lblNotClipped'], f"Mobile window title clipped or squeezed: {mob_u}"
            assert mob_u['lblRight'] <= mob_u['petLeft'] + 1, f"Mobile topbar label overlaps cat pill: {mob_u}"
            assert mob_u['minBtnW'] >= 36, f"Mobile button narrower than touch floor: {mob_u}"
            assert mob_u['inbHiddenWhenEmpty'] and mob_u['inbWWithBadge'] >= 40 and mob_u['bdgVisible'], f"Inbox badge layout invalid: {mob_u}"
            await shot('after_usage_explore_mobile_light')

            await call('Page.navigate', {'url': f'{base_url}/?window=Usage&mode=guardrails&focus=pool-slot1-alpha'})
            await wait_for("!!document.querySelector('[data-slot-pool-selected-card]')")
            await asyncio.sleep(0.3)
            await shot('after_usage_guardrails_mobile_light')

            await call('Page.navigate', {'url': f'{base_url}/?window=Models'})
            await wait_for("document.querySelectorAll('#stage tbody tr').length >= 2")
            await asyncio.sleep(0.3)
            mob_m = await ev("""(() => {
                const lbl = document.querySelector('header .w-win-mobile-label');
                const pet = document.querySelector('header .imp-pet-pill');
                const lr = lbl ? lbl.getBoundingClientRect() : null;
                const pr = pet ? pet.getBoundingClientRect() : null;
                return {
                    overflow: document.documentElement.scrollWidth - window.innerWidth,
                    lblRight: lr ? Math.round(lr.right) : 0,
                    petLeft: pr ? Math.round(pr.left) : 999,
                };
            })()""")
            assert mob_m['overflow'] <= 0, mob_m
            assert mob_m['lblRight'] <= mob_m['petLeft'] + 1, f"Mobile Models topbar label overlaps cat pill: {mob_m}"
            await shot('after_models_catalog_mobile_light')

            assert len(errs) == 0, f'Unexpected JS errors: {errs}'

    asyncio.run(run())
finally:
    p.terminate()
    try:
        p.wait(timeout=5)
    except Exception:
        p.kill()
        p.wait()
    shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&base_url]).await {
        assert!(
            out.status.success(),
            "usage_and_models_ux_trust_overhaul_cdp_test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
    u.end().await;
}

/// Regression test for Phase 3/4 live `:7700` polish items (task-4585):
/// 1. Floating `.w-update-pill` does not overlap top content on Desktop or Mobile.
/// 2. Mobile `443x511` Models collapses Switch Advisor & Filters into `>= 44px` toggles
///    so rows are immediately visible above the fold.
/// 3. Guardrail-backed model displays `25% share cap` (not `Unmetered`), and Explore Usage
///    shows normalized `(tok/min)` + `12m bins` instead of raw `(tok / 12m)`.
/// 4. Agent Detail renders `app.start` with nested stringified JSON as a concise human summary.
/// 5. Settings hides `Reload | Save config` on non-config tabs (`Inspector`/`Graph`) and keeps
///    the `Inspector` tab unclipped on `443x511` mobile.
#[tokio::test]
async fn phase34_live_polish_cdp_test() {
    let now_ms =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()
            as i64;

    let (u, db_path, _store) = Ui::start_seeded(
        "phase34_polish_4585.db",
        move |store, _db_path| {
            ensure_model_tables(store).unwrap();
            ensure_usage_tables(store).unwrap();
            let caller = Caller::new("task-4585-seed");
            upsert_agent(
                store,
                "worker-polish",
                "worker",
                Some("degraded-model"),
                Some(json!({"status": "working", "model": "degraded-model", "recent_429_count": 5})),
                None,
            );

            let models = [
                model_from_json(&json!({
                    "id": "slot1-alpha-high",
                    "provider": "cloud_a",
                    "display_name": "slot1-alpha-high",
                    "status": "live",
                    "no_limit": true,
                    "available": true,
                    "meta": {
                        "surface": "cloud_a:prod+nightly",
                        "guardrail_bounds": {
                            "status": "ok",
                            "endpoint": "/pool/slot-1",
                            "bounds": { "window_seconds": 3600, "max_qps": 1.0, "max_qps_share": 0.25 },
                            "latest": { "ts_ms": now_ms, "endpoint_qps": 12.9, "mine_qps": 0.1 }
                        }
                    }
                }))
                .unwrap(),
                model_from_json(&json!({
                    "id": "healthy-pro",
                    "provider": "cloud_a",
                    "display_name": "healthy-pro",
                    "status": "live",
                    "available": true,
                    "quota_remaining_pct": 92.0
                }))
                .unwrap(),
                model_from_json(&json!({
                    "id": "degraded-model",
                    "provider": "cloud_a",
                    "display_name": "degraded-model",
                    "status": "exhausted",
                    "available": false,
                    "quota_remaining_pct": 0.0
                }))
                .unwrap(),
            ];
            upsert_models_for_provider(store, &caller, "cloud_a", &models, now_ms).unwrap();

            append_usage_batch(
                store,
                &caller,
                &[UsageRecord {
                    id: "u-polish-1".into(),
                    ts_ms: now_ms - 120_000,
                    agent_id: "worker-polish".into(),
                    model: "slot1-alpha-high".into(),
                    provider: "cloud_a".into(),
                    requests: 1,
                    tokens_in: 120_000,
                    tokens_out: 24_000,
                    tokens_cached: 60_000,
                    tokens_thought: 0,
                    latency_ms: Some(320),
                    ..Default::default()
                }],
            )
            .unwrap();
        },
        |mut cfg| {
            cfg.poll_ms = 25;
            common::with_builtin_tape_plugin(cfg)
        },
    )
    .await;
    let tdb =
        impromptu_tape::TraceDb::open(impromptu_tape::traces_db_path_for_store(&db_path)).unwrap();
    tdb.append(
        "worker-polish",
        1,
        0,
        "app.start",
        json!({"value": "{\"runtime_id\":1,\"model\":\"slot1-alpha-high\",\"role\":\"worker\"}"}),
    )
    .unwrap();
    drop(tdb);
    let base_url = format!("http://{}", u.addr);

    let script = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

base_url = sys.argv[1]
chrome_profile = tempfile.mkdtemp(prefix='imp_polish_4585_')
p = subprocess.Popen(
    ['/usr/bin/google-chrome', '--headless=new', '--no-sandbox', '--disable-gpu',
     '--remote-debugging-port=0', f'--user-data-dir={chrome_profile}', 'about:blank'],
    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
)

def ws_url():
    pf = os.path.join(chrome_profile, 'DevToolsActivePort')
    for _ in range(100):
        if os.path.exists(pf):
            port = int(open(pf).read().splitlines()[0])
            for t in json.loads(urllib.request.urlopen(f'http://127.0.0.1:{port}/json/list', timeout=2).read()):
                if t.get('type') == 'page' and t.get('webSocketDebuggerUrl'):
                    return t['webSocketDebuggerUrl']
        time.sleep(0.05)
    raise RuntimeError('CDP timeout')

try:
    async def run():
        async with websockets.connect(ws_url(), max_size=32*1024*1024) as ws:
            mid = 0
            async def call(m, params=None):
                nonlocal mid; mid += 1; rid = mid
                await ws.send(json.dumps({'id': rid, 'method': m, 'params': params or {}}))
                while True:
                    msg = json.loads(await ws.recv())
                    if msg.get('id') == rid: return msg.get('result', {})
            async def ev(expr):
                r = await call('Runtime.evaluate', {'expression': expr, 'awaitPromise': True, 'returnByValue': True})
                if 'exceptionDetails' in r:
                    raise RuntimeError(f"JS error: {r['exceptionDetails']}")
                return r.get('result', {}).get('value')
            async def wait_for(expr, timeout=15.0):
                t0 = time.time()
                while time.time() - t0 < timeout:
                    if await ev(expr): return True
                    await asyncio.sleep(0.12)
                return False

            await call('Page.enable'); await call('Runtime.enable')

            # 1) Mobile 443x511 Models: progressive disclosure + 25% share cap + floating update pill clearance
            await call('Emulation.setDeviceMetricsOverride', {'width': 443, 'height': 511, 'deviceScaleFactor': 1, 'mobile': True})
            await call('Page.navigate', {'url': f'{base_url}/?window=Models'})
            assert await wait_for("document.querySelectorAll('#stage tbody tr').length >= 2")
            await asyncio.sleep(0.25)

            mob_models = await ev("""(() => {
                const advBar = document.querySelector('.mobs-adv-mobile-bar');
                const advToggle = document.querySelector('[data-mobs-advisor-toggle="1"]');
                const advBody = document.querySelector('.mobs-adv-body');
                const fBtn = document.querySelector('[data-mobs-filters-toggle="1"]');
                const chips = document.querySelector('.mobs-toolbar-card .imp-filter-chips');
                const firstRow = document.querySelector('#stage tbody tr');
                const slotRow = Array.from(document.querySelectorAll('#stage tbody tr'))
                    .find(tr => tr.textContent?.includes('slot1-alpha-high'));
                const quotaCell = slotRow?.querySelector('td.mobs-td-quota')?.textContent || '';
                const advToggleRect = advToggle?.getBoundingClientRect();
                const fBtnRect = fBtn?.getBoundingClientRect();
                const firstRowRect = firstRow?.getBoundingClientRect();
                return {
                    overflow: document.documentElement.scrollWidth - window.innerWidth,
                    advBarVisible: Boolean(advBar && getComputedStyle(advBar).display !== 'none'),
                    advBodyHidden: Boolean(advBody && getComputedStyle(advBody).display === 'none'),
                    advToggleH: advToggleRect ? Math.round(advToggleRect.height) : 0,
                    advToggleW: advToggleRect ? Math.round(advToggleRect.width) : 0,
                    fBtnVisible: Boolean(fBtn && getComputedStyle(fBtn).display !== 'none'),
                    fBtnH: fBtnRect ? Math.round(fBtnRect.height) : 0,
                    chipsHidden: Boolean(!chips || getComputedStyle(chips).display === 'none'),
                    firstRowTop: firstRowRect ? Math.round(firstRowRect.top) : 999,
                    quotaCell,
                };
            })()""")
            assert mob_models['overflow'] <= 0, mob_models
            assert mob_models['advBarVisible'] and mob_models['advBodyHidden'], mob_models
            assert mob_models['advToggleH'] >= 44 and mob_models['advToggleW'] >= 44, mob_models
            assert mob_models['fBtnVisible'] and mob_models['fBtnH'] >= 44 and mob_models['chipsHidden'], mob_models
            assert mob_models['firstRowTop'] < 360, f"First model row pushed too low on 443x511: {mob_models}"
            assert '25% share cap' in mob_models['quotaCell'] and 'Unmetered' not in mob_models['quotaCell'], mob_models

            # Expanding Filters & Advisor toggles reveals their panels
            await ev("document.querySelector('[data-mobs-filters-toggle=\"1\"]')?.click()")
            await ev("document.querySelector('[data-mobs-advisor-toggle=\"1\"]')?.click()")
            await asyncio.sleep(0.15)
            expanded = await ev("""(() => ({
                advOpen: getComputedStyle(document.querySelector('.mobs-adv-body')).display !== 'none',
                chipsOpen: getComputedStyle(document.querySelector('.mobs-toolbar-card .imp-filter-chips')).display !== 'none',
            }))()""")
            assert expanded['advOpen'] and expanded['chipsOpen'], expanded

            # Floating update pill non-overlap + zero vertical space check on Mobile Models
            before_hdr_top = await ev("Math.round((document.querySelector('#stage .mobs-hdr')?.getBoundingClientRect().top || 0) * 10) / 10")
            await ev("""(() => {
                const st = window.IMP?.state?.();
                if (st) {
                    st.update_status = { available: true, latest: 'v9.9.9', channel: 'stable', status: 'available' };
                    window.dispatchEvent(new CustomEvent('imp-update-status'));
                }
            })()""")
            await asyncio.sleep(0.25)
            pill_gap = await ev("""(() => {
                const pill = document.querySelector('#impFloatingUpdateHost .w-update-pill-float');
                const hdr = document.querySelector('header');
                const stageFirst = document.querySelector('#stage .mobs-hdr');
                const pr = pill?.getBoundingClientRect();
                const hr = hdr?.getBoundingClientRect();
                const sr = stageFirst?.getBoundingClientRect();
                const overlaps = (a, b) => Boolean(a && b && a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top);
                return {
                    pillVisible: Boolean(pill && pr && pr.height > 0),
                    overlapHdr: overlaps(pr, hr),
                    overlapMobsHdr: overlaps(pr, sr),
                    afterHdrTop: sr ? Math.round(sr.top * 10) / 10 : 0,
                };
            })()""")
            assert pill_gap['pillVisible'] and not pill_gap['overlapHdr'] and not pill_gap['overlapMobsHdr'], f"Floating update pill overlaps content: {pill_gap}"
            assert abs(pill_gap['afterHdrTop'] - before_hdr_top) <= 0.5, f"Floating update pill shifted .mobs-hdr: before={before_hdr_top} after={pill_gap}"

            # 2) Explore Usage 24h: normalized tok/min + 12m bins (no raw `tok / 12m`)
            await call('Emulation.setDeviceMetricsOverride', {'width': 1440, 'height': 900, 'deviceScaleFactor': 1, 'mobile': False})
            await call('Page.navigate', {'url': f'{base_url}/?window=Usage&mode=explore&tw=24h'})
            assert await wait_for("!!document.querySelector('[data-usage-mode=\"explore\"] .uq-card-hdr strong')")
            await asyncio.sleep(0.2)
            uq_hdr = await ev("""(() => ({
                title: document.querySelector('[data-usage-mode="explore"] .uq-card-hdr strong')?.textContent || '',
                hint: document.querySelector('[data-usage-mode="explore"] .uq-bin-hint')?.textContent || '',
            }))()""")
            assert '(tok/min)' in uq_hdr['title'] and 'tok / ' not in uq_hdr['title'], uq_hdr
            assert '12m bins' in uq_hdr['hint'], uq_hdr

            # 3) Agent Detail: `app.start` renders human summary instead of raw escaped JSON
            await call('Page.navigate', {'url': f'{base_url}/?window=Agents'})
            assert await wait_for("Boolean(document.querySelector('[data-pane-kind=\"agent-detail\"] imp-feed.ad-traj-feed'))")
            await ev("document.querySelector('[data-pane-kind=\"agent-manager\"] [data-agent-id=\"worker-polish\"] .imp-row-trigger, [data-pane-kind=\"agent-manager\"] [data-agent-id=\"worker-polish\"]')?.click()")
            assert await wait_for("(document.querySelector('[data-pane-kind=\"agent-detail\"] imp-feed.ad-traj-feed')?.innerText || '').includes('app.start')")
            await asyncio.sleep(0.2)
            traj_txt = await ev("document.querySelector('[data-pane-kind=\"agent-detail\"] imp-feed.ad-traj-feed')?.innerText || ''")
            assert 'Runtime #1 started' in traj_txt and 'slot1-alpha-high' in traj_txt, f"Expected human app.start summary, got: {traj_txt}"
            assert '{"value":' not in traj_txt and '\\"runtime_id\\"' not in traj_txt, f"Raw escaped JSON leaked in trajectory: {traj_txt}"

            # 4) Settings 443x511: Reload/Save hidden on Inspector/Graph, Inspector tab unclipped
            await call('Emulation.setDeviceMetricsOverride', {'width': 443, 'height': 511, 'deviceScaleFactor': 1, 'mobile': True})
            await ev("document.getElementById('settingsBtn')?.click()")
            assert await wait_for("!!document.querySelector('.w-settings-hdr-actions')")
            await asyncio.sleep(0.2)
            s_gen = await ev("Boolean(document.querySelector('.w-settings-hdr-actions') && !document.querySelector('.w-settings-hdr-actions').hidden)")
            assert s_gen is True, 'Reload/Save actions should be visible on General tab'

            await ev("document.querySelector('.w-settings-hdr-bar [role=\"tab\"][data-tab-id=\"inspector\"]')?.click()")
            await asyncio.sleep(0.25)
            s_insp = await ev("""(() => {
                const actions = document.querySelector('.w-settings-hdr-actions');
                const tablist = document.querySelector('.w-settings-hdr-bar .imp-tablist');
                const tab = document.querySelector('.w-settings-hdr-bar [role="tab"][data-tab-id="inspector"]');
                const lr = tablist?.getBoundingClientRect();
                const tr = tab?.getBoundingClientRect();
                return {
                    actionsHidden: Boolean(actions && (actions.hidden || getComputedStyle(actions).display === 'none')),
                    tabRight: tr ? Math.round(tr.right) : 999,
                    listRight: lr ? Math.round(lr.right) : 0,
                    overflow: document.documentElement.scrollWidth - window.innerWidth,
                };
            })()""")
            assert s_insp['actionsHidden'] is True, f"Reload/Save actions should be hidden on Inspector tab: {s_insp}"
            assert s_insp['tabRight'] <= s_insp['listRight'] + 2, f"Inspector tab clipped on mobile: {s_insp}"
            assert s_insp['overflow'] <= 0, s_insp

    asyncio.run(run())
finally:
    p.terminate()
    try:
        p.wait(timeout=5)
    except Exception:
        p.kill()
        p.wait()
    shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&base_url]).await {
        assert!(
            out.status.success(),
            "phase34_live_polish_cdp_test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
    u.end().await;
}

#[tokio::test]
async fn usage_cold_load_cls_1280x800_and_tablet_thought_col_cdp_test() {
    if !common::require_chrome_or_skip("usage_quota_test") {
        return;
    }

    let (u, _db, _store) = Ui::start_seeded(
        "usage_u5_cold_cls_768.db",
        |store, _db| {
            let now_ms = store.now_ms();
            seed_usage_quota_store(store, now_ms);
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 50;
            cfg
        },
    )
    .await;

    let base_url = format!("http://{}", u.addr);
    let script = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

base_url = sys.argv[1]
tmp_base = os.environ.get('TEST_TMPDIR') or os.environ.get('SWARM_TMP_ROOT') or f'/tmp/swarm-{os.getuid()}'
os.makedirs(tmp_base, exist_ok=True)
chrome_profile = tempfile.mkdtemp(prefix='u5_chrome_', dir=tmp_base)
with open('/dev/null', 'wb') as dn:
    p = subprocess.Popen(
        [
            'google-chrome',
            '--headless=new',
            '--no-sandbox',
            '--disable-gpu',
            f'--user-data-dir={chrome_profile}',
            '--remote-debugging-port=0',
            'about:blank',
        ],
        stdout=dn, stderr=subprocess.PIPE, text=True,
    )
    ws_url = None
    deadline = asyncio.get_event_loop().time() + 15
    while True:
        line = p.stderr.readline()
        if 'DevTools listening on ' in line:
            ws_url = line.strip().split('DevTools listening on ', 1)[1]
            break
        if p.poll() is not None or asyncio.get_event_loop().time() > deadline:
            raise RuntimeError('chrome did not start')

    try:
        async def run():
            base = ws_url.replace('ws://', 'http://').split('/devtools/')[0]
            pages = json.loads(urllib.request.urlopen(f'{base}/json').read())
            page_ws = next(x['webSocketDebuggerUrl'] for x in pages if x.get('type') == 'page')
            async with websockets.connect(page_ws, max_size=2**24) as ws:
                cid = 0
                errs = []
                async def call(m, params=None):
                    nonlocal cid
                    cid += 1
                    my = cid
                    await ws.send(json.dumps({'id': my, 'method': m, 'params': params or {}}))
                    while True:
                        raw = await ws.recv()
                        msg = json.loads(raw)
                        if msg.get('method') == 'Runtime.exceptionThrown':
                            errs.append(msg.get('params'))
                        if msg.get('id') == my:
                            if 'error' in msg:
                                raise RuntimeError(msg['error'])
                            return msg.get('result', {})

                async def ev(expr):
                    res = await call('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
                    return res.get('result', {}).get('value')

                await call('Runtime.enable')
                await call('Page.enable')
                await call('Emulation.setDeviceMetricsOverride', {'width': 1280, 'height': 800, 'deviceScaleFactor': 1, 'mobile': False})
                await call('Page.addScriptToEvaluateOnNewDocument', {
                    'source': """
                        window.__clsEntries = [];
                        try {
                            new PerformanceObserver((list) => {
                                for (const e of list.getEntries()) {
                                    if (!e.hadRecentInput) {
                                        window.__clsEntries.push({
                                            value: e.value,
                                            t: Math.round(e.startTime),
                                            sources: (e.sources || []).map(s => ({
                                                node: s.node ? (s.node.tagName + (s.node.className ? '.' + String(s.node.className).replace(/\\s+/g, '.') : '')) : null,
                                                prev: s.previousRect,
                                                curr: s.currentRect,
                                            }))
                                        });
                                    }
                                }
                            }).observe({ type: 'layout-shift', buffered: true });
                        } catch {}
                    """
                })

                # 1. Cold shell load <= 1500ms at 1280x800
                t0 = time.monotonic()
                await call('Page.navigate', {'url': f'{base_url}/'})
                settled_cold = None
                for _ in range(100):
                    settled_cold = await ev("""(() => {
                        const ready = document.readyState === 'complete';
                        const imp = Boolean(window.IMP);
                        const tabs = document.querySelectorAll('.w-win-tab, #windowTabs button').length;
                        return ready && imp && tabs > 0 ? { tabs } : null;
                    })()""")
                    if settled_cold:
                        break
                    await asyncio.sleep(0.02)
                wall_cold_ms = (time.monotonic() - t0) * 1000.0
                perf = await ev("""(() => {
                    const nav = performance.getEntriesByType('navigation')[0];
                    const res = performance.getEntriesByType('resource').map(r => ({
                        name: r.name.replace(location.origin, ''),
                        dur: Math.round(r.duration),
                        end: Math.round(r.responseEnd),
                        size: r.transferSize
                    })).sort((a, b) => b.end - a.end).slice(0, 10);
                    return {
                        resp: nav ? Math.round(nav.responseEnd) : -1,
                        dcl: nav ? Math.round(nav.domContentLoadedEventEnd) : -1,
                        load: nav ? Math.round(nav.loadEventEnd) : -1,
                        slowest: res,
                    };
                })()""")
                print('COLD_LOAD_METRICS:', json.dumps({'wall_ms': round(wall_cold_ms, 1), **perf}))
                assert settled_cold is not None, 'Cold load did not settle'
                assert perf['load'] <= 1500 and wall_cold_ms <= 1500, f'Cold load exceeded 1500ms budget: wall={wall_cold_ms:.1f}ms perf={perf}'

                # 2. Usage 1280x800 CLS <= 0.020 across tab switch + telemetry hydration + SSE window
                for _ in range(40):
                    if await ev("Boolean(document.querySelector('.imp-feed-composer-dock, .imp-bar-shell'))"):
                        break
                    await asyncio.sleep(0.05)
                await asyncio.sleep(0.6)
                await ev("window.__clsEntries = []")
                await ev("""(() => {
                    const b = Array.from(document.querySelectorAll('.w-win-tab, #windowTabs button, button')).find(x => x.textContent?.trim() === 'Usage');
                    if (b) { b.click(); return true; }
                    return false;
                })()""")
                settled_usage = False
                for _ in range(80):
                    ok = await ev("""Boolean(
                        document.querySelector('[data-widget="usage-quota"] imp-timeseries-chart svg.imp-ts-svg') &&
                        document.querySelector('[data-widget="usage-quota"] imp-table tbody tr')
                    )""")
                    if ok:
                        settled_usage = True
                        break
                    await asyncio.sleep(0.05)
                assert settled_usage, 'Usage window did not render chart and Breakdown rows'
                await asyncio.sleep(1.0)
                usage_cls = await ev("""(() => ({
                    cls: window.__clsEntries.reduce((s, e) => s + e.value, 0),
                    entries: window.__clsEntries.map(e => ({
                        value: e.value,
                        t: e.t,
                        sources: e.sources.map(s => s.node),
                    })),
                }))()""")
                print('USAGE_1280_CLS:', json.dumps(usage_cls))
                assert usage_cls['cls'] <= 0.020, f"Usage 1280x800 CLS > 0.020: {usage_cls}"

                # Light/Dark toggle must also stay <= 0.020 CLS
                await ev("window.__clsEntries = []")
                await ev("document.documentElement.setAttribute('data-theme', 'light')")
                await asyncio.sleep(0.5)
                light_cls = await ev("""(() => ({
                    cls: window.__clsEntries.reduce((s, e) => s + e.value, 0),
                    entries: window.__clsEntries,
                }))()""")
                assert light_cls['cls'] <= 0.020, f"Usage 1280x800 light CLS > 0.020: {light_cls}"

                # 3. 768x1024 Tablet Usage Breakdown table THOUGHT column visibility (no clipping)
                await call('Emulation.setDeviceMetricsOverride', {'width': 768, 'height': 1024, 'deviceScaleFactor': 1, 'mobile': False})
                await asyncio.sleep(0.3)
                tbl768 = await ev("""(() => {
                    const wrap = document.querySelector('[data-widget="usage-quota"] .uq-table-wrap .imp-table-wrap');
                    const tbl = wrap?.querySelector('table');
                    const wr = wrap?.getBoundingClientRect();
                    const ths = Array.from(tbl?.querySelectorAll('th') || []).map(th => {
                        const r = th.getBoundingClientRect();
                        const btn = th.querySelector('.imp-th-btn');
                        return {
                            text: th.innerText.trim().toUpperCase(),
                            left: Math.round(r.left),
                            right: Math.round(r.right),
                            w: Math.round(r.width),
                            clipped: wr ? r.right > wr.right + 1 : true,
                            fontSize: parseFloat(getComputedStyle(th).fontSize || '0'),
                            btnFontSize: btn ? parseFloat(getComputedStyle(btn).fontSize || '0') : 10,
                        };
                    });
                    return {
                        wrapClientW: wrap?.clientWidth || 0,
                        wrapScrollW: wrap?.scrollWidth || 0,
                        wrapRight: wr ? Math.round(wr.right) : 0,
                        ths,
                    };
                })()""")
                print('USAGE_768_TABLE:', json.dumps(tbl768))
                assert tbl768['wrapClientW'] > 0, tbl768
                assert tbl768['wrapScrollW'] <= tbl768['wrapClientW'] + 1, f"768px Usage Breakdown table overflows horizontally: {tbl768}"
                assert all(h['fontSize'] >= 10 and h['btnFontSize'] >= 10 for h in tbl768['ths']), f"768px tablet header font < 10px: {tbl768['ths']}"
                thought_th = next((h for h in tbl768['ths'] if 'THOUGHT' in h['text']), None)
                assert thought_th is not None and thought_th['w'] > 0 and not thought_th['clipped'], f"768px THOUGHT column missing or clipped: {tbl768}"
                share_th = next((h for h in tbl768['ths'] if 'SHARE' in h['text']), None)
                assert share_th is not None and share_th['w'] > 0 and not share_th['clipped'], f"768px SHARE column missing or clipped: {tbl768}"
                assert len(errs) == 0, f'Unexpected JS errors: {errs}'

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
            p.wait()
        shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&base_url]).await {
        assert!(
            out.status.success(),
            "usage_cold_load_cls_1280x800_and_tablet_thought_col_cdp_test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
    u.end().await;
}

#[tokio::test]
async fn explore_usage_group_by_source_and_modularity_fallback_cdp() {
    if !common::require_chrome_or_skip("usage_quota_test") {
        return;
    }

    let (u, _db, _store) = Ui::start_seeded(
        "usage_by_source_cdp.db",
        |store, _db| {
            let now_ms = store.now_ms();
            seed_usage_quota_store(store, now_ms);
            impromptu_telemetry::append_usage_batch(
                store,
                &impromptu_store::human_caller(),
                &[
                    impromptu_telemetry::UsageRecord {
                        id: "src-claude-1".into(),
                        ts_ms: now_ms - 60_000,
                        agent_id: "claude-code".into(),
                        provider: "primary".into(),
                        endpoint: "primary:west".into(),
                        bucket_key: "primary:west:pool-alpha".into(),
                        model: "model-beta-high".into(),
                        requests: 4,
                        tokens_in: 4_000,
                        tokens_out: 1_000,
                        latency_ms: Some(90),
                        source: "claude_code".into(),
                        ..Default::default()
                    },
                    impromptu_telemetry::UsageRecord {
                        id: "src-swarm-1".into(),
                        ts_ms: now_ms - 45_000,
                        agent_id: "worker-1".into(),
                        provider: "primary".into(),
                        endpoint: "primary:west".into(),
                        bucket_key: "primary:west:pool-alpha".into(),
                        model: "model-beta-high".into(),
                        requests: 2,
                        tokens_in: 2_000,
                        tokens_out: 500,
                        latency_ms: Some(110),
                        source: "swarm_log".into(),
                        ..Default::default()
                    },
                    impromptu_telemetry::UsageRecord {
                        id: "src-live-1".into(),
                        ts_ms: now_ms - 30_000,
                        agent_id: "impromptu-main".into(),
                        provider: "primary".into(),
                        endpoint: "primary:west".into(),
                        bucket_key: "primary:west:pool-alpha".into(),
                        model: "model-beta-high".into(),
                        requests: 1,
                        tokens_in: 1_000,
                        tokens_out: 250,
                        latency_ms: Some(75),
                        source: "live".into(),
                        ..Default::default()
                    },
                ],
            )
            .unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 50;
            cfg
        },
    )
    .await;
    u.req(
        "POST",
        "/tmux/api/cmd",
        Some(r#"{"cmd":"select-window -t Usage"}"#),
        200,
    )
    .await;

    // Also start an empty-store instance to verify graceful Modularity Gate degradation.
    let (u_empty, _db_empty, _store_empty) = Ui::start_seeded(
        "usage_by_source_empty.db",
        |_, _| {},
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 50;
            cfg
        },
    )
    .await;
    u_empty
        .req(
            "POST",
            "/tmux/api/cmd",
            Some(r#"{"cmd":"select-window -t Usage"}"#),
            200,
        )
        .await;

    let base_url = format!("http://{}", u.addr);
    let empty_url = format!("http://{}", u_empty.addr);
    let script = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

base_url = sys.argv[1]
empty_url = sys.argv[2]
chrome_bin = os.environ.get('CHROME_BIN', 'google-chrome')
tmp_base = os.environ.get('TEST_TMPDIR') or os.environ.get('SWARM_TMP_ROOT') or f'/tmp/swarm-{os.getuid()}'
os.makedirs(tmp_base, exist_ok=True)
chrome_profile = tempfile.mkdtemp(prefix='u_source_cdp_', dir=tmp_base)
p = None
try:
    with open('/dev/null', 'wb') as dn:
        p = subprocess.Popen(
            [
                chrome_bin,
                '--headless=new',
                '--no-sandbox',
                '--disable-gpu',
                f'--user-data-dir={chrome_profile}',
                '--remote-debugging-port=0',
                'about:blank',
            ],
            stdout=dn, stderr=subprocess.PIPE, text=True,
        )
        ws_url = None
        deadline = time.monotonic() + 15
        while True:
            line = p.stderr.readline()
            if 'DevTools listening on ' in line:
                ws_url = line.strip().split('DevTools listening on ', 1)[1]
                break
            if p.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError('chrome did not start')

        async def run():
            base = ws_url.replace('ws://', 'http://').split('/devtools/')[0]
            pages = json.loads(urllib.request.urlopen(f'{base}/json').read())
            page_ws = next(x['webSocketDebuggerUrl'] for x in pages if x.get('type') == 'page')
            async with websockets.connect(page_ws, max_size=2**24) as ws:
                cid = 0
                errs = []
                async def call(m, params=None):
                    nonlocal cid
                    cid += 1
                    my = cid
                    await ws.send(json.dumps({'id': my, 'method': m, 'params': params or {}}))
                    while True:
                        raw = await ws.recv()
                        msg = json.loads(raw)
                        if msg.get('method') == 'Runtime.exceptionThrown':
                            errs.append(msg.get('params'))
                        if msg.get('id') == my:
                            if 'error' in msg:
                                raise RuntimeError(msg['error'])
                            return msg.get('result', {})

                async def ev(expr):
                    res = await call('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
                    return res.get('result', {}).get('value')

                await call('Runtime.enable')
                await call('Page.enable')
                await call('Emulation.setDeviceMetricsOverride', {'width': 1440, 'height': 900, 'deviceScaleFactor': 1, 'mobile': False})
                await call('Page.navigate', {'url': f'{base_url}/?window=Usage&mode=explore&tw=24h&metric=tokens_all&group=source'})

                snap = None
                for _ in range(100):
                    snap = await ev("""(() => {
                        const shell = document.querySelector('.uq-shell');
                        const root = document.querySelector('[data-usage-mode="explore"]');
                        const sel = shell?.querySelector('select.imp-filter-group');
                        const rows = Array.from(root?.querySelectorAll('imp-table tbody tr') || []).map(tr => tr.innerText);
                        if (!sel || rows.length < 3) return null;
                        return {
                            url: location.href,
                            groupVal: sel.value,
                            options: Array.from(sel.options).map(o => ({ value: o.value, text: o.text })),
                            rows,
                        };
                    })()""")
                    if snap:
                        break
                    await asyncio.sleep(0.1)

                if snap is None:
                    dbg = await ev("""(() => ({
                        url: location.href,
                        selects: Array.from(document.querySelectorAll('select')).map(s => ({ cls: s.className, val: s.value, opts: Array.from(s.options).map(o => o.value) })),
                        rows: Array.from(document.querySelectorAll('[data-usage-mode="explore"] imp-table tbody tr')).map(tr => tr.innerText),
                    }))()""")
                    raise AssertionError(f'Explore By Source did not render: dbg={dbg} errs={errs}')
                assert snap['groupVal'] == 'source', snap
                assert any(o['value'] == 'source' and 'By Source' in o['text'] for o in snap['options']), snap
                joined = '\n'.join(snap['rows'])
                assert 'Claude Code' in joined and 'Swarm Log' in joined and 'Impromptu' in joined, snap

                # Click Claude Code row -> updates focus=claude_code in URL
                await ev("""(() => {
                    const trs = Array.from(document.querySelectorAll('[data-usage-mode="explore"] imp-table tbody tr'));
                    const j = trs.find(tr => tr.innerText.includes('Claude Code'));
                    j?.click();
                })()""")
                await asyncio.sleep(0.25)
                focused_url = await ev('window.location.search')
                assert 'focus=claude_code' in focused_url, focused_url

                # Navigate to source:swarm_log filter
                await call('Page.navigate', {'url': f'{base_url}/?window=Usage&mode=explore&tw=24h&metric=tokens_all&group=source&q=source:swarm_log'})
                fsnap = None
                for _ in range(100):
                    fsnap = await ev("""(() => {
                        const rows = Array.from(document.querySelectorAll('[data-usage-mode="explore"] imp-table tbody tr')).map(tr => tr.innerText);
                        if (rows.length !== 1 || !rows[0].includes('Swarm Log')) return null;
                        return rows;
                    })()""")
                    if fsnap:
                        break
                    await asyncio.sleep(0.1)
                assert fsnap is not None, 'source:swarm_log filter did not isolate Swarm Log row'

                # Modularity Gate: empty store with group=source renders cleanly with 0 JS errors
                await call('Page.navigate', {'url': f'{empty_url}/?window=Usage&mode=explore&tw=24h&group=source'})
                empty_ok = False
                for _ in range(80):
                    empty_ok = await ev("""Boolean(document.querySelector('[data-usage-mode="explore"] select.uq-select'))""")
                    if empty_ok:
                        break
                    await asyncio.sleep(0.1)
                assert empty_ok, 'Empty store group=source did not mount'
                assert len(errs) == 0, f'Unexpected JS errors: {errs}'

        asyncio.run(run())
finally:
    if p is not None:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
            p.wait()
    shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&base_url, &empty_url]).await {
        assert!(
            out.status.success(),
            "explore_usage_group_by_source_and_modularity_fallback_cdp failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
    u.end().await;
    u_empty.end().await;
}

/// Regression test for the 2-tier Slot Pools & Guardrails redesign (`task-5497` / `aux://kn-031003` + `post-104979`):
/// 1. Single top slot selector (`hideSlotPills: true` below) + Tier 1 4-slot overview with TTFT P50 (no `p95 —`).
/// 2. `Now 5.0%` stays green (`ok`) even when `24h peak >= 100%` (never colors live badge by 24h peak).
/// 3. `Slot 2 Pool Overloaded` is amber (`warn`) when `Mine == 0` / un-tripped.
/// 4. `endpoint == 0 && endpoint_source == "remote"` suppresses fake `mine / minFloor` fallback peak.
/// 5. `5m live | 24h | 7d` interval switching + focused `Metric | Mine | Pool Total | Your Limit | % of Limit | % of Pool`.
/// 6. `Mine > min floor (24h)` neutral counter (`>` not `≥`) & collapsible dynamic provenance/links drawer.
/// 7. `443x511` mobile zero-overflow and zero-clipping.
#[tokio::test]
async fn slot_pool_2tier_redesign_cdp_test() {
    let now_ms =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()
            as i64;

    let (u, db_path, _store) = Ui::start_seeded(
        "slot_pool_2tier_redesign_5497.db",
        move |store, _db_path| {
            ensure_model_tables(store).unwrap();
            ensure_usage_tables(store).unwrap();
            let caller = Caller::new("task-5497-seed");
            upsert_agent(
                store,
                "worker-alpha",
                "worker",
                Some("pool-slot3-ultra"),
                Some(json!({"status": "working", "model": "pool-slot3-ultra"})),
                None,
            );

            let step_ms = 300_000_i64;
            let start_24h = now_ms - 287 * step_ms;
            let bounds_json = json!({
                "max_qps": 1.0,
                "max_qps_share": 0.25,
                "max_input_tps": 25_000.0,
                "max_input_tps_share": 0.25,
                "max_output_tps": 500.0,
                "max_output_tps_share": 0.25,
                "min_user_requests_in_window": 20,
                "window_seconds": 300,
                "clamp_hours": 2.0,
                "overload_error_rate_threshold": 0.05
            });

            // Slot 1: Clear with active monitoring link
            let s1_pts: Vec<serde_json::Value> = (0..288).map(|i| json!({
                "ts_ms": start_24h + i * step_ms,
                "mine_requests": 0,
                "mine_qps": 0.0,
                "mine_input_tps": 0.0,
                "mine_output_tps": 0.0,
                "endpoint_qps": 20.0,
                "endpoint_input_tps": 4_000_000.0,
                "endpoint_output_tps": 40_000.0,
                "endpoint_overloaded": false,
                "volume_floor_met": false,
                "would_trigger": false,
                "overload_error_rate": 0.0
            })).collect();

            // Slot 2: Pool Overloaded (100% overload error, Mine == 0) + zero endpoint_input_tps with remote source
            let s2_pts: Vec<serde_json::Value> = (0..288).map(|i| json!({
                "ts_ms": start_24h + i * step_ms,
                "mine_requests": 0,
                "mine_qps": 0.0,
                "mine_input_tps": 50_000.0,
                "mine_output_tps": 0.0,
                "endpoint_qps": 2.3,
                "endpoint_input_tps": 0.0,
                "endpoint_output_tps": 0.0,
                "endpoint_overloaded": true,
                "volume_floor_met": false,
                "would_trigger": false,
                "overload_error_rate": 1.0
            })).collect();

            // Slot 3: Now = 5.0% Input TPS (green ok) while an earlier 24h point had >= 100% proximity (115% Output TPS)
            let s3_pts: Vec<serde_json::Value> = (0..288).map(|i| {
                let is_past_spike = i == 100;
                json!({
                    "ts_ms": start_24h + i * step_ms,
                    "mine_requests": if is_past_spike { 180 } else { 49 },
                    "mine_qps": if is_past_spike { 0.60 } else { 0.163 },
                    "mine_input_tps": if is_past_spike { 600_000.0 } else { 65_000.0 },
                    "mine_output_tps": if is_past_spike { 10_300.0 } else { 191.0 },
                    "endpoint_qps": 16.0,
                    "endpoint_input_tps": 5_200_000.0,
                    "endpoint_output_tps": 35_700.0,
                    "endpoint_overloaded": false,
                    "volume_floor_met": true,
                    "would_trigger": false,
                    "overload_error_rate": 0.0
                })
            }).collect();

            // Slot 4: Clear low usage, empty source_links (tests dynamic hiding when pruned)
            let s4_pts: Vec<serde_json::Value> = (0..288).map(|i| json!({
                "ts_ms": start_24h + i * step_ms,
                "mine_requests": 1,
                "mine_qps": 0.003,
                "mine_input_tps": 100.0,
                "mine_output_tps": 5.0,
                "endpoint_qps": 15.0,
                "endpoint_input_tps": 4_400_000.0,
                "endpoint_output_tps": 20_000.0,
                "endpoint_overloaded": false,
                "volume_floor_met": false,
                "would_trigger": false,
                "overload_error_rate": 0.0
            })).collect();

            let make_tel = |slot_id: &str, u_reqs: i64, u_tok: i64, p_reqs: i64, p_tok: i64, ttft_ms: f64| {
                let h_step = 3_600_000_i64;
                let h_start = now_ms - 23 * h_step;
                let series: Vec<serde_json::Value> = (0..24).map(|h| json!({
                    "ts_ms": h_start + h * h_step,
                    "user_requests": u_reqs / 24,
                    "user_tokens_in": (u_tok * 9 / 10) / 24,
                    "user_tokens_out": (u_tok / 10) / 24,
                    "user_total_tokens": u_tok / 24,
                    "user_errors_429": 0,
                    "pool_requests": p_reqs / 24,
                    "pool_tokens_in": (p_tok * 9 / 10) / 24,
                    "pool_tokens_out": (p_tok / 10) / 24,
                    "pool_total_tokens": p_tok / 24,
                    "pool_denied_429": 0,
                    "pool_ttft_p50_ms": ttft_ms,
                    "pool_decode_slot_util_pct": 42.0
                })).collect();
                let win_obj = |scale: i64| json!({
                    "ts_ms": now_ms,
                    "user_observed_hours": 24,
                    "pool_observed_hours": 24,
                    "pool_in_observed_hours": 24,
                    "pool_out_observed_hours": 24,
                    "pool_think_observed_hours": 24,
                    "pool_denied_observed_hours": 24,
                    "total_hours": 24,
                    "user": {
                        "requests": u_reqs * scale,
                        "errors_429": 0,
                        "tokens_in": (u_tok * 9 / 10) * scale,
                        "tokens_cached": (u_tok * 7 / 10) * scale,
                        "tokens_out": (u_tok / 10) * scale,
                        "tokens_thought": 0,
                        "total_tokens": u_tok * scale,
                        "cache_hit_pct": 77.8,
                        "denied_pct": 0.0
                    },
                    "fair_share": {
                        "requests": (p_reqs * scale) / 4,
                        "denied_429": 0,
                        "tokens_in": ((p_tok * 9 / 10) * scale) / 4,
                        "tokens_out": ((p_tok / 10) * scale) / 4,
                        "tokens_thought": 0,
                        "total_tokens": (p_tok * scale) / 4
                    },
                    "pool": {
                        "requests": p_reqs * scale,
                        "denied_429": 0,
                        "tokens_in": (p_tok * 9 / 10) * scale,
                        "tokens_out": (p_tok / 10) * scale,
                        "tokens_thought": 0,
                        "total_tokens": p_tok * scale,
                        "cache_hit_pct": 81.2,
                        "denied_pct": 0.0,
                        "ttft_p50_ms": ttft_ms,
                        "decode_slot_util_pct": 42.0
                    }
                });
                json!({
                    "slot_id": slot_id,
                    "label": slot_id,
                    "status": "ok",
                    "fair_share_fraction": 0.25,
                    "updated_ms": now_ms,
                    "windows": {
                        "w1h": win_obj(1),
                        "w6h": win_obj(2),
                        "w24h": win_obj(4),
                        "w7d": win_obj(12),
                        "peak_hour": win_obj(1)
                    },
                    "series_7d": series
                })
            };

            let specs = [
                ("pool-slot1-flash", "Slot 1 · Flash", "/pool/slot1-flash", s1_pts, make_tel("pool-slot1-flash", 0, 0, 200_000, 100_000_000_000_i64, 95.0), json!([{ "kind": "monitoring", "label": "Active Pool Chart", "url": "https://example.invalid/slot1" }])),
                ("pool-slot2-backup", "Slot 2 · Backup", "/pool/slot2-backup", s2_pts, make_tel("pool-slot2-backup", 0, 0, 50_000, 10_000_000_000_i64, 210.0), json!([])),
                ("pool-slot3-ultra", "Slot 3 · Ultra", "/pool/slot3-ultra", s3_pts, make_tel("pool-slot3-ultra", 4500, 1_675_000_000_i64, 375_000, 112_000_000_000_i64, 142.0), json!([{ "kind": "monitoring", "label": "Active Ultra Chart", "url": "https://example.invalid/slot3" }])),
                ("pool-slot4-pro", "Slot 4 · Pro", "/pool/slot4-pro", s4_pts, make_tel("pool-slot4-pro", 4, 913_000, 150_000, 80_000_000_000_i64, 118.0), json!([])),
            ];
            let mut models = Vec::new();
            let mut usage_recs = Vec::new();
            for (slot_id, label, ep, pts, tel, links) in specs {
                let empty_links = links.as_array().map(|a| a.is_empty()).unwrap_or(true);
                let effective_links = if empty_links {
                    json!([{
                        "kind": "monitoring",
                        "label": "Inactive Chart",
                        "url": "https://example.invalid/inactive",
                        "active": false
                    }])
                } else {
                    links
                };
                let gb = json!({
                    "status": "ok",
                    "user_source": "central",
                    "user_source_label": if empty_links { "" } else { "Central Telemetry" },
                    "endpoint_source": "remote",
                    "endpoint_source_label": if empty_links { "" } else { "Pool Monitor" },
                    "endpoint": ep,
                    "slot_id": slot_id,
                    "window_seconds": 300,
                    "updated_ms": now_ms,
                    "bounds": bounds_json,
                    "series_24h": pts,
                    "source_links": effective_links.clone(),
                });
                let m = model_from_json(&json!({
                    "id": slot_id,
                    "display_name": label,
                    "provider": "primary",
                    "surface": ep,
                    "bucket_id": slot_id,
                    "status": "live",
                    "available": true,
                    "no_limit": true,
                    "meta": {
                        "surface": ep,
                        "bucket_key": format!("primary:{ep}:{slot_id}"),
                        "slot_family": slot_id,
                        "slot_label": label,
                        "guardrail_bounds": gb,
                        "slot_telemetry": tel,
                        "source_links": effective_links,
                    }
                })).unwrap();
                models.push(m);
                upsert_quota_bucket(
                    store,
                    &caller,
                    QuotaBucket {
                        bucket_key: format!("primary:{ep}:{slot_id}"),
                        provider: "primary".into(),
                        surface: ep.into(),
                        bucket_id: slot_id.into(),
                        display_name: label.into(),
                        no_limit: true,
                        updated_ms: now_ms,
                        ..Default::default()
                    },
                ).unwrap();
                if slot_id == "pool-slot3-ultra" {
                    usage_recs.push(UsageRecord {
                        ts_ms: now_ms - 60_000,
                        agent_id: "worker-alpha".into(),
                        model: slot_id.into(),
                        provider: "primary".into(),
                        endpoint: ep.into(),
                        bucket_key: format!("primary:{ep}:{slot_id}"),
                        requests: 120,
                        tokens_in: 500_000,
                        tokens_out: 40_000,
                        ..Default::default()
                    });
                    usage_recs.push(UsageRecord {
                        ts_ms: now_ms - 2 * 3_600_000,
                        agent_id: "worker-hist-24h".into(),
                        model: slot_id.into(),
                        provider: "primary".into(),
                        endpoint: ep.into(),
                        bucket_key: format!("primary:{ep}:{slot_id}"),
                        requests: 40,
                        tokens_in: 120_000,
                        tokens_out: 10_000,
                        ..Default::default()
                    });
                }
                if slot_id == "pool-slot1-flash" {
                    usage_recs.push(UsageRecord {
                        ts_ms: now_ms - 2 * 3_600_000,
                        agent_id: "idle-flash-24h".into(),
                        model: slot_id.into(),
                        provider: "primary".into(),
                        endpoint: ep.into(),
                        bucket_key: format!("primary:{ep}:{slot_id}"),
                        requests: 25,
                        tokens_in: 80_000,
                        tokens_out: 8_000,
                        ..Default::default()
                    });
                }
            }
            upsert_models_for_provider(store, &caller, "primary", &models, now_ms).unwrap();
            append_usage_batch(store, &caller, &usage_recs).unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 50;
            cfg
        },
    ).await;
    u.req(
        "POST",
        "/tmux/api/cmd",
        Some(r#"{"cmd":"select-window -t Usage"}"#),
        200,
    )
    .await;
    let base_url = format!("http://{}", u.addr);
    let _keep_db = db_path;

    let script = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

base_url = sys.argv[1]
chrome_bin = os.environ.get('CHROME_BIN', 'google-chrome')
tmp_base = os.environ.get('TEST_TMPDIR') or os.environ.get('SWARM_TMP_ROOT') or f'/tmp/swarm-{os.getuid()}'
os.makedirs(tmp_base, exist_ok=True)
chrome_profile = tempfile.mkdtemp(prefix='imp_slot_pool_2tier_cdp_', dir=tmp_base)
p = None
try:
    with open('/dev/null', 'wb') as dn:
        p = subprocess.Popen(
            [
                chrome_bin,
                '--headless=new',
                '--no-sandbox',
                '--disable-gpu',
                f'--user-data-dir={chrome_profile}',
                '--remote-debugging-port=0',
                'about:blank',
            ],
            stdout=dn, stderr=subprocess.PIPE, text=True,
        )
        ws_url = None
        deadline = time.monotonic() + 15
        while True:
            line = p.stderr.readline()
            if 'DevTools listening on ' in line:
                ws_url = line.strip().split('DevTools listening on ', 1)[1]
                break
            if p.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError('chrome did not start')

        async def run():
            base = ws_url.replace('ws://', 'http://').split('/devtools/')[0]
            pages = json.loads(urllib.request.urlopen(f'{base}/json').read())
            page_ws = next(x['webSocketDebuggerUrl'] for x in pages if x.get('type') == 'page')
            async with websockets.connect(page_ws, max_size=2**24) as ws:
                seq = 0
                errs = []
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    cid = seq
                    await ws.send(json.dumps({'id': cid, 'method': method, 'params': params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get('method') == 'Runtime.exceptionThrown':
                            errs.append(msg.get('params'))
                        if msg.get('id') == cid:
                            if 'error' in msg:
                                raise RuntimeError(msg['error'])
                            return msg.get('result', {})
                async def ev(expr):
                    res = await call('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
                    if 'exceptionDetails' in res:
                        raise RuntimeError(res['exceptionDetails'])
                    return res.get('result', {}).get('value')
                async def wait_for(expr, timeout=8.0):
                    deadline = time.time() + timeout
                    while time.time() < deadline:
                        if await ev(expr):
                            return True
                        await asyncio.sleep(0.08)
                    raise AssertionError(f'Timed out waiting for: {expr}')

                await call('Runtime.enable')
                await call('Page.enable')
                await call('Emulation.setDeviceMetricsOverride', {'width': 1440, 'height': 900, 'deviceScaleFactor': 1, 'mobile': False})
                await call('Page.navigate', {'url': f'{base_url}/?window=Usage&mode=slots'})
                await wait_for("!!document.querySelector('[data-slot-pool-cards=\"1\"]')")
                await asyncio.sleep(0.25)

                desk_closed = await ev("""(() => {
                    const root = document.querySelector('[data-usage-mode="slots"]');
                    return {
                        compOpen: root.querySelector('[data-slot-pool-drawer-toggle="comparison"]')?.getAttribute('aria-expanded'),
                        telOpen: root.querySelector('[data-slot-pool-drawer-toggle="telemetry"]')?.getAttribute('aria-expanded'),
                        agOpen: root.querySelector('[data-slot-pool-drawer-toggle="agents"]')?.getAttribute('aria-expanded'),
                        outsideProvCount: root.querySelectorAll('.uq-provenance:not([data-slot-pool-raw-technical] .uq-provenance)').length,
                    };
                })()""")
                assert desk_closed == {'compOpen': 'false', 'telOpen': 'false', 'agOpen': 'false', 'outsideProvCount': 0}, desk_closed

                # Switching above-the-fold time-window pills (1h / 7d / 24h) updates status bar, Layer 1 counts, and Layer 2 charts while keeping Layer 3 closed
                await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"1h\"]')?.click()")
                await asyncio.sleep(0.12)
                win1h_l12 = await ev("""(() => {
                    const root = document.querySelector('[data-usage-mode="slots"]');
                    const qpsChart = root.querySelector('[data-guardrail-chart="qps"]');
                    const qpsCfg = qpsChart?.querySelector('imp-timeseries-chart')?.config;
                    return {
                        compOpen: root.querySelector('[data-slot-pool-drawer-toggle="comparison"]')?.getAttribute('aria-expanded'),
                        winRange: root.querySelector('[data-slot-pool-window-range="1"]')?.textContent || '',
                        s3Line: root.querySelector('[data-slot-pool-agents-line="pool-slot3-ultra"]')?.textContent || '',
                        chartTitle: qpsChart?.querySelector('.uq-card-hdr strong')?.textContent || '',
                        chartPts: qpsCfg?.series?.[0]?.points?.length || 0,
                    };
                })()""")
                assert win1h_l12['compOpen'] == 'false', win1h_l12
                assert win1h_l12['winRange'].startswith('Last 1 hour ('), win1h_l12
                assert 'reqs (1h)' in win1h_l12['s3Line'], win1h_l12
                assert win1h_l12['chartTitle'].startswith('1h Requests per second'), win1h_l12
                assert 2 <= win1h_l12['chartPts'] <= 14, win1h_l12

                await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"7d\"]')?.click()")
                await asyncio.sleep(0.12)
                win7d_l12 = await ev("""(() => {
                    const root = document.querySelector('[data-usage-mode="slots"]');
                    return {
                        winRange: root.querySelector('[data-slot-pool-window-range="1"]')?.textContent || '',
                        chartTitle: root.querySelector('[data-guardrail-chart="qps"] .uq-card-hdr strong')?.textContent || '',
                    };
                })()""")
                assert win7d_l12['winRange'].startswith('Last 7 days ('), win7d_l12
                assert win7d_l12['chartTitle'].startswith('24h (5m guardrail series)'), win7d_l12
                await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"24h\"]')?.click()")
                await asyncio.sleep(0.12)

                # Expand Layer 3 #1 (Technical Metrics & Interval Comparison) + Layer 3 #3 (Active Agents)
                await ev("document.querySelector('[data-slot-pool-drawer-toggle=\"comparison\"]')?.click()")
                await ev("document.querySelector('[data-slot-pool-drawer-toggle=\"agents\"]')?.click()")
                await asyncio.sleep(0.15)

                # Slot 3 has 1 active_agents_now ('worker-alpha') and 1 historical 24h agent ('worker-hist-24h') -> green only for active, neutral pill for 24h-only
                z4_s3_check = await ev("""(() => {
                    const z4 = document.querySelector('[data-slot-pool-drawer-body="agents"] [data-guardrail-zone="4"]');
                    return {
                        txt: z4?.innerText || '',
                        working: Array.from(z4?.querySelectorAll('imp-badge[state="working"]') || []).map(el => el.textContent?.trim()),
                        recentPills: Array.from(z4?.querySelectorAll('[data-guardrail-recent-agents="1"] imp-badge[variant="pill"]') || []).map(el => el.textContent?.trim()),
                    };
                })()""")
                assert z4_s3_check['working'] == ['worker-alpha'], z4_s3_check
                assert z4_s3_check['recentPills'] == ['worker-hist-24h'], z4_s3_check
                assert 'seen in last 24h (2)' in z4_s3_check['txt'].lower(), z4_s3_check

                # Slot 1 has 0 active_agents_now and 1 recent_agents_24h ('idle-flash-24h') -> 0 green working badges, neutral pill in Seen in last 24h
                await ev("document.querySelector('[data-slot-pool-quick-pill=\"pool-slot1-flash\"]')?.click()")
                await asyncio.sleep(0.12)
                z4_idle_check = await ev("""(() => {
                    const z4 = document.querySelector('[data-slot-pool-drawer-body="agents"] [data-guardrail-zone="4"]');
                    return {
                        txt: z4?.innerText || '',
                        workingCount: z4?.querySelectorAll('imp-badge[state="working"]').length || 0,
                        recentPills: Array.from(z4?.querySelectorAll('[data-guardrail-recent-agents="1"] imp-badge[variant="pill"]') || []).map(el => el.textContent?.trim()),
                    };
                })()""")
                assert z4_idle_check['workingCount'] == 0, f'Idle 24h agents must not get green working badges: {z4_idle_check}'
                assert z4_idle_check['recentPills'] == ['idle-flash-24h'], z4_idle_check
                await ev("document.querySelector('[data-slot-pool-quick-pill=\"pool-slot3-ultra\"]')?.click()")
                await asyncio.sleep(0.12)

                desk = await ev("""(() => {
                    const root = document.querySelector('[data-usage-mode="slots"]');
                    const s1 = root.querySelector('[data-slot-pool-card="pool-slot1-flash"]');
                    const s2 = root.querySelector('[data-slot-pool-card="pool-slot2-backup"]');
                    const s3 = root.querySelector('[data-slot-pool-card="pool-slot3-ultra"]');
                    const danger2 = s2?.querySelector('[data-slot-pool-danger-badge="pool-slot2-backup"]');
                    const danger3 = s3?.querySelector('[data-slot-pool-danger-badge="pool-slot3-ultra"]');
                    const floorBtn = root.querySelector('[data-slot-pool-drawer-body="comparison"] [data-guardrail-counter="above_floor"]');
                    const rawTech = root.querySelector('[data-slot-pool-drawer-body="agents"] [data-slot-pool-raw-technical="1"]');
                    const promotedLinks = Array.from(root.querySelectorAll('[data-slot-pool-promoted-links="1"] a')).map(a => ({
                        text: a.textContent || '',
                        href: a.getAttribute('href') || '',
                        target: a.getAttribute('target') || '',
                    }));
                    const links = Array.from(root.querySelectorAll('[data-slot-pool-raw-technical="1"] a')).map(a => ({
                        text: a.textContent || '',
                        href: a.getAttribute('href') || '',
                        target: a.getAttribute('target') || '',
                    }));
                    return {
                        cardCount: root.querySelectorAll('[data-slot-pool-card]').length,
                        slotStrips: root.querySelectorAll('[data-slot-pool-quick-strip], [data-guardrail-slot-strip]').length,
                        s3Txt: s3?.innerText || '',
                        s2Txt: s2?.innerText || '',
                        danger2Txt: danger2?.textContent || '',
                        danger2Tone: danger2?.getAttribute('state') || '',
                        danger3Txt: danger3?.textContent || '',
                        floorLbl: floorBtn?.textContent || '',
                        floorTone: floorBtn?.dataset.guardrailCounterTone || '',
                        hasRawTech: Boolean(rawTech),
                        promotedLinks,
                        links,
                        outsideProvCount: root.querySelectorAll('.uq-provenance:not([data-slot-pool-raw-technical] .uq-provenance)').length,
                        rawProvCount: rawTech ? rawTech.querySelectorAll('.slot-pool-raw-kv-row').length : 0,
                        hasDeadP95: (root.innerText || '').includes('p95 —'),
                        hasTtftP50: (root.innerText || '').includes('TTFT P50 142ms'),
                    };
                })()""")
                assert desk['cardCount'] == 4, desk
                assert desk['slotStrips'] == 1, f"Expected single top slot selector: {desk}"
                assert '5.1% of your limit' in desk['s3Txt'] and '24h peak: 115% of your limit' in desk['s3Txt'], desk
                assert 'fair-share limit' not in desk['s3Txt'] and 'trigger limit' not in desk['s3Txt'], desk['s3Txt']
                assert desk['danger3Txt'] == 'Normal', desk
                assert desk['danger2Txt'] == 'Pool errors (0% yours)' and desk['danger2Tone'] == 'warn', f"Slot 2 Pool errors must be amber: {desk}"
                assert '0% of your limit' in desk['s2Txt'] and 'Shared pool returning errors' in desk['s2Txt'] and 'Shared pool returning errors (0% yours)' not in desk['s2Txt'], desk['s2Txt']
                assert '497%' not in desk['s2Txt'], f"endpoint==0 && remote must suppress fake minFloor fallback peak: {desk}"
                assert 'Above minimum floor (24h)' in desk['floorLbl'] and '≥' not in desk['floorLbl'] and desk['floorTone'] == 'neutral', desk
                assert desk['hasRawTech'], desk
                assert desk['outsideProvCount'] == 0 and desk['rawProvCount'] >= 1, f"Provenance chips must live inside raw technical section only: {desk}"
                assert len(desk['promotedLinks']) == 1 and all(l['target'] == '_blank' and '↗' in l['text'] for l in desk['promotedLinks']), desk
                assert len(desk['links']) == 1 and all(l['target'] == '_blank' and '↗' in l['text'] for l in desk['links']), desk
                assert not desk['hasDeadP95'], desk

                # Interval switching: 5m live (tucked Slot Comparison) -> focused Slot 3 6-column table (5m -> 24h -> 7d)
                await ev("document.querySelector('[data-slot-pool-comparison=\"1\"]')?.setAttribute('open', 'open')")
                assert '142ms' in (await ev("document.querySelector('[data-slot-pool-comparison=\"1\"]')?.innerText || ''")), 'Expected Slot 3 TTFT 142ms inside Layer 3 Slot Comparison'
                await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"5m\"]')?.click()")
                await asyncio.sleep(0.1)
                win5m = await ev("document.querySelector('[data-slot-pool-comparison=\"1\"] [data-slot-pool-unified-table=\"1\"]')?.innerText || ''")
                assert '5m live' in win5m.lower() and 'qps (mine / pool)' in win5m.lower(), win5m
                win5m_btn_cls = await ev("""(() => {
                    const b5 = document.querySelector('[data-slot-pool-topbar="1"] [data-slot-pool-telemetry-win="5m"]');
                    const b24 = document.querySelector('[data-slot-pool-topbar="1"] [data-slot-pool-telemetry-win="24h"]');
                    return {
                        b5Tonal: b5?.classList.contains('imp-btn-tonal'),
                        b5Ghost: b5?.classList.contains('imp-btn-ghost'),
                        b5Pressed: b5?.getAttribute('aria-pressed'),
                        b24Tonal: b24?.classList.contains('imp-btn-tonal'),
                        b24Ghost: b24?.classList.contains('imp-btn-ghost'),
                        b24Pressed: b24?.getAttribute('aria-pressed'),
                    };
                })()""")
                assert win5m_btn_cls == {
                    'b5Tonal': True, 'b5Ghost': False, 'b5Pressed': 'true',
                    'b24Tonal': False, 'b24Ghost': True, 'b24Pressed': 'false',
                }, win5m_btn_cls

                await ev("document.querySelector('[data-slot-pool-quick-pill=\"pool-slot3-ultra\"]')?.click()")
                await asyncio.sleep(0.12)
                foc5m = await ev("""(() => {
                    const tbl = document.querySelector('[data-slot-pool-unified-table="1"]');
                    const ths = Array.from(tbl?.querySelectorAll('thead th') || []).map(th => th.textContent.trim());
                    const ovlRow = Array.from(tbl?.querySelectorAll('tbody tr') || []).find(tr => tr.innerText.includes('Overload Err %'));
                    const ovlCells = Array.from(ovlRow?.querySelectorAll('td') || []).map(td => td.textContent.trim());
                    return { ths, txt: tbl?.innerText || '', ovlCells };
                })()""")
                assert foc5m['ths'] == ['Metric', 'Mine', 'Pool Total', 'Your Limit', '% of Limit', '% of Pool'], foc5m
                assert '5.0%' in foc5m['txt'] and '1.3%' in foc5m['txt'], foc5m
                assert foc5m['ovlCells'][0] == 'Overload Err %' and foc5m['ovlCells'][1] == '—', foc5m

                await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"24h\"]')?.click()")
                await asyncio.sleep(0.1)
                foc24h = await ev("""(() => {
                    const tbl = document.querySelector('[data-slot-pool-unified-table="1"]');
                    const d429 = Array.from(tbl?.querySelectorAll('tbody tr') || []).find(tr => tr.innerText.includes('429 Denials'));
                    const dCells = Array.from(d429?.querySelectorAll('td') || []).map(td => td.textContent.trim());
                    return { txt: tbl?.innerText || '', dCells };
                })()""")
                assert 'Side-by-Side (24h)' in foc24h['txt'] and 'Output + Thinking' in foc24h['txt'], foc24h
                assert foc24h['dCells'][0] == '429 Denials' and foc24h['dCells'][3] == '—' and foc24h['dCells'][4] == '—', foc24h

                await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"7d\"]')?.click()")
                await asyncio.sleep(0.1)
                foc7d_res = await ev("""(() => {
                    const b7 = document.querySelector('[data-slot-pool-topbar="1"] [data-slot-pool-telemetry-win="7d"]');
                    const b24 = document.querySelector('[data-slot-pool-topbar="1"] [data-slot-pool-telemetry-win="24h"]');
                    return {
                        txt: document.querySelector('[data-slot-pool-unified-table="1"]')?.innerText || '',
                        b7Tonal: b7?.classList.contains('imp-btn-tonal'),
                        b7Ghost: b7?.classList.contains('imp-btn-ghost'),
                        b24Tonal: b24?.classList.contains('imp-btn-tonal'),
                        b24Ghost: b24?.classList.contains('imp-btn-ghost'),
                    };
                })()""")
                assert 'Side-by-Side (7d)' in foc7d_res['txt'], foc7d_res
                assert foc7d_res['b7Tonal'] is True and foc7d_res['b7Ghost'] is False and foc7d_res['b24Tonal'] is False and foc7d_res['b24Ghost'] is True, foc7d_res

                # Explore mode Guardrails & Throttles glance card reflects live Danger Model (Slot 2 Pool errors)
                await ev("Array.from(document.querySelectorAll('[data-widget=\"usage-quota\"] .uq-header [role=\"tab\"]')).find(b => b.textContent?.includes('Explore'))?.click()")
                exp_glance = None
                for _ in range(40):
                    g = await ev("""(() => {
                        const card = document.querySelector('[data-glance-card="health"]');
                        const v = card?.querySelector('.uq-glance-v');
                        return {
                            val: v?.textContent?.trim() || '',
                            isWarn: Boolean(v?.classList.contains('is-warn')),
                            sub: card?.querySelector('.uq-glance-sub')?.textContent?.trim() || '',
                        };
                    })()""")
                    if g and g['val']:
                        exp_glance = g
                        break
                    await asyncio.sleep(0.1)
                assert exp_glance is not None and exp_glance['val'] == 'Pool errors (0% yours)' and exp_glance['isWarn'] is True, exp_glance
                await ev("Array.from(document.querySelectorAll('[data-widget=\"usage-quota\"] .uq-header [role=\"tab\"]')).find(b => b.textContent?.includes('Slot Pools & Guardrails'))?.click()")
                for _ in range(40):
                    if await ev("Boolean(document.querySelector('[data-slot-pool-quick-pill=\"pool-slot4-pro\"]'))"):
                        break
                    await asyncio.sleep(0.1)

                # Focusing Slot 4 (empty source_links) dynamically hides promoted links and raw technical provenance/links
                await ev("document.querySelector('[data-slot-pool-quick-pill=\"pool-slot4-pro\"]')?.click()")
                await asyncio.sleep(0.12)
                s4_links = await ev("""(() => ({
                    promoted: document.querySelectorAll('[data-slot-pool-promoted-links="1"]').length,
                    rawLinks: document.querySelectorAll('[data-slot-pool-raw-technical="1"] a').length,
                }))()""")
                assert s4_links == {'promoted': 0, 'rawLinks': 0}, f'Links must be hidden when payload source_links are empty: {s4_links}'

                # Mobile 443x511: zero horizontal overflow and zero clipped badges/buttons
                await ev("document.querySelector('[data-slot-pool-quick-pill=\"pool-slot1-flash\"]')?.click()")
                await asyncio.sleep(0.1)
                await call('Emulation.setDeviceMetricsOverride', {'width': 443, 'height': 511, 'deviceScaleFactor': 1, 'mobile': True})
                await asyncio.sleep(0.2)
                mob = await ev("""(() => {
                    const overflow = document.documentElement.scrollWidth - window.innerWidth;
                    const clipped = [];
                    for (const sel of ['[data-slot-pool-quick-pill]', '[data-slot-pool-telemetry-win]', '[data-slot-pool-danger-badge]', '[data-slot-pool-drawer-toggle]']) {
                        for (const el of document.querySelectorAll(sel)) {
                            const r = el.getBoundingClientRect();
                            if (r.width > 0 && (r.right > window.innerWidth + 1 || r.left < -1)) {
                                clipped.push({ sel, txt: el.textContent?.trim(), left: r.left, right: r.right, vw: window.innerWidth });
                            }
                        }
                    }
                    return { overflow, clipped };
                })()""")
                assert mob['overflow'] <= 0, mob
                assert len(mob['clipped']) == 0, mob

                # Idle SSE zero-DOM-churn guard: emitting imp-store-event when data is unchanged must yield <= 5 DOM mutations
                await ev("""(() => {
                    window.__usageIdleMutations = 0;
                    const root = document.querySelector('[data-widget="usage-quota"]') || document.body;
                    window.__usageIdleObs = new MutationObserver((recs) => {
                        window.__usageIdleMutations += recs.length;
                    });
                    window.__usageIdleObs.observe(root, { childList: true, subtree: true, attributes: true, characterData: true });
                    window.dispatchEvent(new CustomEvent('imp-store-event', { detail: { kind: 'usage.synced' } }));
                    window.dispatchEvent(new CustomEvent('imp-store-event', { detail: { kind: 'quota.updated' } }));
                    window.dispatchEvent(new CustomEvent('imp-store-event', { detail: { kind: 'table.agents', table: 'agents' } }));
                    window.dispatchEvent(new CustomEvent('imp-store-event', { detail: { kind: 'refresh' } }));
                })()""")
                await asyncio.sleep(0.95)
                idle_muts = await ev("(() => { window.__usageIdleObs?.disconnect(); return window.__usageIdleMutations; })()")
                assert idle_muts <= 5, f"Idle SSE tick triggered {idle_muts} DOM mutations on unchanged snapshot (expected <= 5)"
                assert len(errs) == 0, f'Unexpected JS errors: {errs}'

        asyncio.run(run())
finally:
    if p is not None:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
            p.wait()
    shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&base_url]).await {
        assert!(
            out.status.success(),
            "slot_pool_2tier_redesign_cdp_test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
    u.end().await;
}

/// Regression test (`post-105078` / `zero-stuck-loading`): when `/api/quota/history` is slow or
/// warming up right after server restart (> 1.5s), `usage_explorer` must exit the loading skeleton
/// within `USAGE_COLD_WARMUP_MS` across `explore`, `slots`, and `pools` without leaving
/// `Loading usage & quota telemetry…` or `aria-busy="true"` stuck, and then seamlessly hydrate once
/// `/api/quota/history` responds.
#[tokio::test]
async fn usage_cold_restart_slow_api_no_stuck_loading_cdp_test() {
    let now_ms =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()
            as i64;
    let (u, _db_path, _store) = Ui::start_seeded(
        "usage_cold_restart_slow_5497.db",
        move |store, _db_path| {
            ensure_model_tables(store).unwrap();
            ensure_usage_tables(store).unwrap();
            let caller = Caller::new("task-5497-slow-seed");
            let slot1_gb = json!({
                "endpoint_overloaded": false,
                "endpoint_source": "remote",
                "effective_window_secs": 300,
                "endpoint_qps": 12.0,
                "endpoint_input_tps": 1_800_000.0,
                "endpoint_output_tps": 10_000.0,
                "mine_qps": 0.05,
                "mine_input_tps": 2_000.0,
                "mine_output_tps": 100.0,
                "theta": 0.25,
                "min_qps": 1.0,
                "min_input_tps": 50_000.0,
                "min_output_tps": 2_000.0,
                "series_24h": [{
                    "ts_ms": now_ms - 300_000,
                    "mine_requests": 15,
                    "mine_qps": 0.05,
                    "mine_input_tps": 2_000.0,
                    "mine_output_tps": 100.0,
                    "endpoint_qps": 12.0,
                    "endpoint_input_tps": 1_800_000.0,
                    "endpoint_output_tps": 10_000.0,
                    "endpoint_overloaded": false,
                    "volume_floor_met": false,
                    "would_trigger": false,
                    "overload_error_rate": 0.0
                }]
            });
            let m = model_from_json(&json!({
                "id": "pool-slot1-pro",
                "display_name": "Slot 1 · Pro",
                "provider": "primary",
                "surface": "/pool/slot-1",
                "bucket_id": "pool-slot1-pro",
                "status": "live",
                "available": true,
                "no_limit": true,
                "meta": {
                    "surface": "/pool/slot-1",
                    "bucket_key": "primary:/pool/slot-1:pool-slot1-pro",
                    "slot_family": "pool-slot1-pro",
                    "slot_label": "Slot 1 · Pro",
                    "guardrail_bounds": slot1_gb,
                }
            }))
            .unwrap();
            upsert_models_for_provider(store, &caller, "primary", &[m], now_ms).unwrap();
            upsert_quota_bucket(
                store,
                &caller,
                QuotaBucket {
                    bucket_key: "primary:/pool/slot-1:pool-slot1-pro".into(),
                    provider: "primary".into(),
                    surface: "/pool/slot-1".into(),
                    bucket_id: "pool-slot1-pro".into(),
                    display_name: "Slot 1 · Pro".into(),
                    no_limit: true,
                    updated_ms: now_ms,
                    ..Default::default()
                },
            )
            .unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 50;
            cfg
        },
    )
    .await;
    let base_url = format!("http://{}", u.addr);

    let script = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request, websockets

base_url = sys.argv[1]
chrome_profile = tempfile.mkdtemp(prefix='imp_usage_slow_cdp_', dir=os.environ.get('TEST_TMPDIR') or os.environ.get('SWARM_TMP_ROOT') or None)
p = None
try:
    p = subprocess.Popen(
        ['/usr/bin/google-chrome', '--headless=new', '--no-sandbox', '--disable-gpu',
         '--remote-debugging-port=0', f'--user-data-dir={chrome_profile}', 'about:blank'],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    def read_ws_url():
        pf = os.path.join(chrome_profile, 'DevToolsActivePort')
        for _ in range(100):
            if os.path.exists(pf):
                port = int(open(pf).read().splitlines()[0])
                tabs = json.loads(urllib.request.urlopen(f'http://127.0.0.1:{port}/json/list', timeout=2).read())
                for t in tabs:
                    if t.get('type') == 'page' and t.get('webSocketDebuggerUrl'):
                        return t['webSocketDebuggerUrl']
            time.sleep(0.05)
        raise RuntimeError('CDP timeout')

    async def run():
        async with websockets.connect(read_ws_url(), max_size=32 * 1024 * 1024) as ws:
            mid = 0
            pending = {}
            delayed_tasks = []
            errs = []

            async def send(method, params=None):
                nonlocal mid
                mid += 1
                cid = mid
                fut = asyncio.get_event_loop().create_future()
                pending[cid] = fut
                await ws.send(json.dumps({'id': cid, 'method': method, 'params': params or {}}))
                return await fut

            async def reader():
                async for raw in ws:
                    msg = json.loads(raw)
                    if 'id' in msg and msg['id'] in pending:
                        pending.pop(msg['id']).set_result(msg.get('result', {}))
                    elif msg.get('method') == 'Runtime.exceptionThrown':
                        errs.append(json.dumps(msg.get('params', {})))
                    elif msg.get('method') == 'Fetch.requestPaused':
                        req_id = msg['params']['requestId']
                        async def release():
                            await asyncio.sleep(2.6)
                            try:
                                await send('Fetch.continueRequest', {'requestId': req_id})
                            except Exception:
                                pass
                        delayed_tasks.append(asyncio.create_task(release()))

            rd = asyncio.create_task(reader())
            await send('Page.enable')
            await send('Runtime.enable')
            await send('Fetch.enable', {'patterns': [{'urlPattern': '*/api/quota/history*', 'requestStage': 'Request'}]})

            async def ev(expr):
                res = await send('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
                return res.get('result', {}).get('value')

            await send('Page.navigate', {'url': f'{base_url}/?window=Usage&mode=slots'})
            # Wait for widget mount, then wait past USAGE_COLD_WARMUP_MS (0.8s) while /api/quota/history is held (2.6s)
            for _ in range(40):
                if await ev("Boolean(document.querySelector('[data-widget=\"usage-quota\"]'))"):
                    break
                await asyncio.sleep(0.05)
            await asyncio.sleep(1.15)
            settled = await ev("""(() => ({
                hasWidget: Boolean(document.querySelector('[data-widget="usage-quota"]')),
                hasLoadingAttr: Boolean(document.querySelector('[data-usage-loading="1"]')),
                hasBusy: Boolean(document.querySelector('[data-widget="usage-quota"] [aria-busy="true"]')),
                hasLoadingTitle: document.body.innerText.includes('Loading usage & quota telemetry'),
                freshness: document.querySelector('[data-usage-freshness="1"]')?.textContent || '',
            }))()""")
            assert settled['hasWidget'] is True, settled
            assert settled['hasLoadingAttr'] is False, f'Stuck loading attr after 1.15s: {settled}'
            assert settled['hasBusy'] is False, f'Stuck aria-busy after 1.15s: {settled}'
            assert settled['hasLoadingTitle'] is False, f'Stuck loading title after 1.15s: {settled}'
            assert 'Warming telemetry' in settled['freshness'], settled

            # Verify Slot Pools hydrates seamlessly once the delayed /api/quota/history response lands
            hydrated = None
            for _ in range(40):
                st = await ev("""(() => ({
                    txt: document.body.innerText,
                    freshness: document.querySelector('[data-usage-freshness="1"]')?.textContent || '',
                    hasCard: Boolean(document.querySelector('[data-slot-pool-card="pool-slot1-pro"]')),
                }))()""")
                if st and st['hasCard'] and st['freshness'].startswith('Updated '):
                    hydrated = st
                    break
                await asyncio.sleep(0.15)
            assert hydrated is not None, 'slot pool telemetry did not hydrate after delayed response completed'

            # Also verify explore mode exits loading skeleton cleanly on cold slow /api/quota/history
            await send('Page.navigate', {'url': f'{base_url}/?window=Usage&mode=explore'})
            for _ in range(40):
                if await ev("Boolean(document.querySelector('[data-widget=\"usage-quota\"]'))"):
                    break
                await asyncio.sleep(0.05)
            await asyncio.sleep(1.15)
            exp_settled = await ev("""(() => ({
                hasWidget: Boolean(document.querySelector('[data-widget="usage-quota"]')),
                hasLoadingAttr: Boolean(document.querySelector('[data-usage-loading="1"]')),
                hasBusy: Boolean(document.querySelector('[data-widget="usage-quota"] [aria-busy="true"]')),
                hasLoadingTitle: document.body.innerText.includes('Loading usage & quota telemetry'),
            }))()""")
            assert exp_settled['hasWidget'] is True, exp_settled
            assert exp_settled['hasLoadingAttr'] is False, exp_settled
            assert exp_settled['hasBusy'] is False, exp_settled
            assert exp_settled['hasLoadingTitle'] is False, exp_settled
            assert len(errs) == 0, f'Unexpected JS errors: {errs}'

            for t in delayed_tasks:
                t.cancel()
            rd.cancel()

    asyncio.run(run())
finally:
    if p is not None:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
            p.wait()
    shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&base_url]).await {
        assert!(
            out.status.success(),
            "usage_cold_restart_slow_api_no_stuck_loading_cdp_test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
    u.end().await;
}

/// Regression test for `task-5535`:
/// 1. Cold deep-link URL routing (`?window=Usage&mode=slots&tw=24h&metric=tokens_all&group=model&focus=pool-slot3-shared`)
///    overrides pre-existing persisted `localStorage` workspace state (`Impromptu`) AND non-Usage server active
///    window (`Channels`), opening `Usage` -> `Slot Pools & Guardrails` -> `Slot 3` on first load on BOTH
///    desktop (`1440x900`) and mobile (`443x511`).
/// 2. Also verifies `?mode=slots&focus=pool-slot3-shared` (without explicit `window=Usage`) routes to `Usage`.
/// 3. Verifies mobile `443x511` header title (`Usage`, `Agents`, `Models`, `Channels`) renders with zero
///    single-letter `U...` clipping (`scrollWidth <= clientWidth + 1`) even when the unread inbox badge is visible.
#[tokio::test]
async fn usage_deep_link_overrides_persisted_state_and_mobile_topbar_no_clip_cdp_test() {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let (u, _db_path, _store) = Ui::start_seeded(
        "usage_deep_link_persisted.db",
        move |s, _| {
            ensure_model_tables(s).unwrap();
            ensure_usage_tables(s).unwrap();
            upsert_agent(s, "worker1", "worker", Some("working"), None, None);
            upsert_agent(s, "worker2", "worker", Some("working"), None, None);
            upsert_agent(s, "lead", "lead", None, None, None);
            let caller = Caller::new("task-5535-seed");
            let mk_slot = |id: &str, label: &str, pool: &str, pct: f64| {
                let gb = json!({
                    "endpoint_overloaded": false,
                    "endpoint_source": "remote",
                    "effective_window_secs": 300,
                    "endpoint_qps": 12.0,
                    "endpoint_input_tps": 1_800_000.0,
                    "endpoint_output_tps": 10_000.0,
                    "mine_qps": 0.05 + pct * 0.01,
                    "mine_input_tps": 2_000.0 * pct,
                    "mine_output_tps": 100.0 * pct,
                    "theta": 0.25,
                    "min_qps": 1.0,
                    "min_input_tps": 50_000.0,
                    "min_output_tps": 2_000.0,
                    "series_24h": [{
                        "ts_ms": now_ms - 300_000,
                        "mine_requests": 15,
                        "mine_qps": 0.05,
                        "mine_input_tps": 2_000.0 * pct,
                        "mine_output_tps": 100.0 * pct,
                        "endpoint_qps": 12.0,
                        "endpoint_input_tps": 1_800_000.0,
                        "endpoint_output_tps": 10_000.0,
                        "endpoint_overloaded": false,
                        "volume_floor_met": false,
                        "would_trigger": false,
                        "overload_error_rate": 0.0
                    }]
                });
                let m = model_from_json(&json!({
                    "id": id,
                    "display_name": label,
                    "provider": "primary",
                    "surface": pool,
                    "bucket_id": id,
                    "status": "live",
                    "available": true,
                    "no_limit": true,
                    "meta": {
                        "surface": pool,
                        "bucket_key": format!("primary:{pool}:{id}"),
                        "slot_family": id,
                        "slot_label": label,
                        "guardrail_bounds": gb,
                    }
                }))
                .unwrap();
                let b = QuotaBucket {
                    bucket_key: format!("primary:{pool}:{id}"),
                    provider: "primary".into(),
                    surface: pool.into(),
                    bucket_id: id.into(),
                    display_name: label.into(),
                    no_limit: true,
                    updated_ms: now_ms,
                    ..Default::default()
                };
                (m, b)
            };
            let (m1, b1) = mk_slot("pool-slot1-alpha", "Slot 1 · Flash", "/pool/slot-1", 12.0);
            let (m2, b2) = mk_slot("pool-slot2-beta", "Slot 2 · Beta", "/pool/slot-2", 2.0);
            let (m3, b3) = mk_slot("pool-slot3-shared", "Slot 3 · Ultra", "/pool/slot-3", 19.3);
            upsert_models_for_provider(s, &caller, "primary", &[m1, m2, m3], now_ms).unwrap();
            upsert_quota_bucket(s, &caller, b1).unwrap();
            upsert_quota_bucket(s, &caller, b2).unwrap();
            upsert_quota_bucket(s, &caller, b3).unwrap();
        },
        |mut c| {
            c.poll_ms = 20;
            c
        },
    )
    .await;

    u.req(
        "POST",
        "/api/windows/activate",
        Some(r#"{"id":"preset:default"}"#),
        200,
    )
    .await;

    let base_url = format!("http://{}", u.addr);
    let script = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

base_url = sys.argv[1]
tmp_root = os.environ.get('SWARM_TMP_ROOT') or os.environ.get('TEST_TMPDIR') or None
chrome_profile = tempfile.mkdtemp(prefix='imp_deep_link_cdp_', dir=tmp_root)
p = None
try:
    p = subprocess.Popen(
        [
            '/usr/bin/google-chrome', '--headless=new', '--no-sandbox', '--disable-gpu',
            '--remote-debugging-port=0', f'--user-data-dir={chrome_profile}',
            '--window-size=1440,900', f'{base_url}/?window=Impromptu',
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    )
    ws_url = None
    for _ in range(50):
        time.sleep(0.15)
        try:
            with open(f'{chrome_profile}/DevToolsActivePort') as f:
                port = f.read().splitlines()[0].strip()
            targets = json.loads(urllib.request.urlopen(f'http://127.0.0.1:{port}/json').read())
            page = next(t for t in targets if t.get('type') == 'page')
            ws_url = page['webSocketDebuggerUrl']
            break
        except Exception:
            pass
    assert ws_url, 'Chrome DevToolsActivePort not ready'

    sample_quota = {
        'ok': True,
        'window': '24h',
        'from': '2026-12-12T22:00:00Z',
        'to': '2026-12-13T22:00:00Z',
        'local': {
            'total_requests': 120,
            'total_tokens': 48000,
            'input_tokens': 30000,
            'output_tokens': 18000,
            'models': [
                {'model': 'slot-3', 'requests': 60, 'input_tokens': 15000, 'output_tokens': 9000, 'tokens_total': 24000},
                {'model': 'slot-1', 'requests': 60, 'input_tokens': 15000, 'output_tokens': 9000, 'tokens_total': 24000},
            ],
            'series': [],
        },
        'slots': {
            'freshness': 'fresh',
            'fetched_at': '2026-12-13T22:00:00Z',
            'guardrail_profiles': [
                {
                    'id': 'pool-slot1-alpha',
                    'label': 'Slot 1 · Flash',
                    'pool': 'pool-a',
                    'usage_pct_of_cap': 12.0,
                    'peak_usage_pct_of_cap': 18.0,
                    'status': 'ok',
                    'active_agents': [],
                },
                {
                    'id': 'pool-slot2-beta',
                    'label': 'Slot 2 · Beta',
                    'pool': 'pool-b',
                    'usage_pct_of_cap': 2.0,
                    'peak_usage_pct_of_cap': 5.0,
                    'status': 'ok',
                    'active_agents': [],
                },
                {
                    'id': 'pool-slot3-shared',
                    'label': 'Slot 3 · Ultra',
                    'pool': 'pool-c',
                    'usage_pct_of_cap': 19.3,
                    'peak_usage_pct_of_cap': 31.1,
                    'status': 'ok',
                    'active_agents': ['worker1'],
                },
            ],
        },
        'quota_pools': [],
        'buckets': [],
        'bucket_groups': [],
        'usage_timeseries': [],
        'guardrail_timeseries': [],
    }
    sample_body = json.dumps(sample_quota)

    async def run():
        async with websockets.connect(ws_url, max_size=32 * 1024 * 1024) as ws:
            mid = 0
            pending = {}
            errs = []

            async def send(method, params=None):
                nonlocal mid
                mid += 1
                rid = mid
                fut = asyncio.get_event_loop().create_future()
                pending[rid] = fut
                await ws.send(json.dumps({'id': rid, 'method': method, 'params': params or {}}))
                return await fut

            async def reader():
                async for raw in ws:
                    msg = json.loads(raw)
                    if 'id' in msg and msg['id'] in pending:
                        pending.pop(msg['id']).set_result(msg.get('result', {}))
                    elif msg.get('method') == 'Runtime.exceptionThrown':
                        errs.append(json.dumps(msg.get('params', {})))

            rd = asyncio.create_task(reader())
            await send('Page.enable')
            await send('Runtime.enable')

            async def ev(expr):
                res = await send('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
                return res.get('result', {}).get('value')

            async def wait_for(expr, timeout_s=18.0):
                deadline = time.time() + timeout_s
                while time.time() < deadline:
                    if await ev(expr):
                        return True
                    await asyncio.sleep(0.08)
                diag = await ev("""(() => ({
                    search: window.location.search,
                    activeTab: document.querySelector('.w-win-tab.active')?.textContent?.trim() || '',
                    mobLbl: document.querySelector('.w-win-mobile-label')?.textContent?.trim() || '',
                    selectedCard: document.querySelector('[data-slot-pool-selected-card]')?.getAttribute('data-slot-pool-selected-card') || '',
                    cards: Array.from(document.querySelectorAll('[data-slot-pool-card]')).map(e => e.getAttribute('data-slot-pool-card')),
                    tabs: Array.from(document.querySelectorAll('[data-tab-id]')).map(e => [e.getAttribute('data-tab-id'), e.getAttribute('aria-selected')]),
                }))()""")
                raise AssertionError(f'Timed out waiting for: {expr}; diag={diag}')

            # 1) Seed persisted localStorage with window=Impromptu and switch server window to Channels (w7).
            await wait_for("Boolean(document.getElementById('statusText')?.textContent === 'live' && document.querySelector('.w-win-tab.active'))")
            await asyncio.sleep(0.35)
            await ev("window.TMUX_RUN_CMD('select-window -t w7')")
            await wait_for("document.querySelector('.w-win-tab.active')?.textContent?.trim() === 'Channels'")
            await ev("""(() => {
                for (let i = 0; i < localStorage.length; i++) {
                    const k = localStorage.key(i);
                    if (k && k.startsWith('imp_view_state_v1:')) {
                        const obj = JSON.parse(localStorage.getItem(k) || '{}');
                        obj.windowId = 'w2';
                        obj.windowName = 'Impromptu';
                        localStorage.setItem(k, JSON.stringify(obj));
                    }
                }
            })()""")

            # 2) Desktop 1440x900 cold navigation to deep-link with persisted Impromptu + server on Channels.
            deep_url = f'{base_url}/?window=Usage&mode=slots&tw=24h&metric=tokens_all&group=model&focus=pool-slot3-shared'
            await send('Page.navigate', {'url': deep_url})
            await wait_for("""Boolean(
                document.querySelector('.w-win-tab.active')?.textContent?.trim() === 'Usage' &&
                document.querySelector('[data-slot-pool-selected-card="pool-slot3-shared"]')
            )""")
            await asyncio.sleep(0.4)
            desk = await ev("""(() => {
                const activeTab = document.querySelector('.w-win-tab.active')?.textContent?.trim() || '';
                const selectedCard = document.querySelector('[data-slot-pool-selected-card]')?.getAttribute('data-slot-pool-selected-card') || '';
                const activeSubtab = document.querySelector('[data-tab-id][aria-selected="true"]')?.getAttribute('data-tab-id') || '';
                return {
                    activeTab,
                    selectedCard,
                    activeSubtab,
                    search: window.location.search,
                };
            })()""")
            assert desk['activeTab'] == 'Usage', desk
            assert desk['activeSubtab'] == 'slots', desk
            assert desk['selectedCard'] == 'pool-slot3-shared', desk
            assert 'mode=slots' in desk['search'] and 'focus=pool-slot3-shared' in desk['search'], desk

            # 3) Deep-link WITHOUT explicit window=Usage while persisted localStorage is Impromptu.
            await ev("""(() => {
                for (let i = 0; i < localStorage.length; i++) {
                    const k = localStorage.key(i);
                    if (k && k.startsWith('imp_view_state_v1:')) {
                        const obj = JSON.parse(localStorage.getItem(k) || '{}');
                        obj.windowId = 'w2';
                        obj.windowName = 'Impromptu';
                        localStorage.setItem(k, JSON.stringify(obj));
                    }
                }
            })()""")
            await ev("window.TMUX_RUN_CMD('select-window -t w7')")
            await wait_for("document.querySelector('.w-win-tab.active')?.textContent?.trim() === 'Channels'")
            await send('Page.navigate', {'url': f'{base_url}/?mode=slots&tw=24h&metric=tokens_all&group=model&focus=pool-slot3-shared'})
            await wait_for("""Boolean(
                document.querySelector('.w-win-tab.active')?.textContent?.trim() === 'Usage' &&
                document.querySelector('[data-slot-pool-selected-card="pool-slot3-shared"]')
            )""")

            # 3b) Models Observatory ?window=Models&model=... and ?mobsView=catalog&model=... must stay on Models (NOT hijack to Usage).
            await send('Page.navigate', {'url': f'{base_url}/?window=Models&model=pool-slot3-shared'})
            await wait_for("document.querySelector('.w-win-tab.active')?.textContent?.trim() === 'Models'")
            await asyncio.sleep(0.25)
            await send('Page.navigate', {'url': f'{base_url}/?mobsView=catalog&model=pool-slot3-shared'})
            await wait_for("document.querySelector('.w-win-tab.active')?.textContent?.trim() === 'Models'")

            # 3c) Explicit string select-window right after deep-link boot must switch immediately (not pinned by bootHoldUntil).
            await send('Page.navigate', {'url': deep_url})
            await wait_for("document.querySelector('.w-win-tab.active')?.textContent?.trim() === 'Usage'")
            await ev("window.TMUX_RUN_CMD('select-window -t w6')")
            await wait_for("document.querySelector('.w-win-tab.active')?.textContent?.trim() === 'Models'")

            # 4) Mobile 443x511: reset persisted Impromptu + server Channels, then cold-navigate to deep-link.
            await send('Emulation.setDeviceMetricsOverride', {'width': 443, 'height': 511, 'deviceScaleFactor': 2, 'mobile': True, 'hasTouch': True})
            await ev("""(() => {
                for (let i = 0; i < localStorage.length; i++) {
                    const k = localStorage.key(i);
                    if (k && k.startsWith('imp_view_state_v1:')) {
                        const obj = JSON.parse(localStorage.getItem(k) || '{}');
                        obj.windowId = 'w2';
                        obj.windowName = 'Impromptu';
                        localStorage.setItem(k, JSON.stringify(obj));
                    }
                }
            })()""")
            await ev("window.TMUX_RUN_CMD('select-window -t w7')")
            await asyncio.sleep(0.25)
            await send('Page.navigate', {'url': deep_url})
            await wait_for("""Boolean(
                document.querySelector('header .w-win-mobile-label')?.textContent?.trim() === 'Usage' &&
                document.querySelector('[data-slot-pool-selected-card="pool-slot3-shared"]')
            )""")
            await asyncio.sleep(0.35)

            # Check mobile topbar label fit across all 5 windows (Usage, Agents, Models, Channels, Impromptu)
            # at BOTH 443x511 and 390x844 with unread inbox badge visible ('2') and active pet count (>= 2).
            for vw, vh in [(443, 511), (390, 844)]:
                await send('Emulation.setDeviceMetricsOverride', {'width': vw, 'height': vh, 'deviceScaleFactor': 2, 'mobile': True, 'hasTouch': True})
                await asyncio.sleep(0.15)
                for win_id, win_name in [('w8', 'Usage'), ('w5', 'Agents'), ('w6', 'Models'), ('w7', 'Channels'), ('w3', 'Impromptu')]:
                    await ev(f"window.TMUX_RUN_CMD('select-window -t {win_id}')")
                    await wait_for(f"document.querySelector('header .w-win-mobile-label')?.textContent?.trim() === {json.dumps(win_name)}")
                    await asyncio.sleep(0.12)
                    check = await ev("""(() => {
                        const bdg = document.getElementById('inboxPendingBadge');
                        if (bdg) { bdg.textContent = '2'; bdg.hidden = false; }
                        const lbl = document.querySelector('header .w-win-mobile-label');
                        const pet = document.getElementById('impPetBtn');
                        const petCnt = pet?.querySelector('.imp-pet-count')?.textContent?.trim() || '';
                        const inb = document.getElementById('inboxToggleBtn');
                        const lr = lbl ? lbl.getBoundingClientRect() : null;
                        const pr = pet ? pet.getBoundingClientRect() : null;
                        const ir = inb ? inb.getBoundingClientRect() : null;
                        const btns = Array.from(document.querySelectorAll('header button')).filter((b) => {
                            const r = b.getBoundingClientRect();
                            return getComputedStyle(b).display !== 'none' && r.width > 0;
                        });
                        const minBtnW = btns.reduce((m, b) => Math.min(m, Math.round(b.getBoundingClientRect().width)), 999);
                        return {
                            txt: lbl?.textContent?.trim() || '',
                            lblW: lr ? Math.round(lr.width) : 0,
                            lblScrollW: lbl ? Math.round(lbl.scrollWidth) : 0,
                            lblClientW: lbl ? Math.round(lbl.clientWidth) : 0,
                            lblNotClipped: lbl ? (lbl.scrollWidth <= lbl.clientWidth + 1) : false,
                            lblRight: lr ? Math.round(lr.right) : 0,
                            petLeft: pr ? Math.round(pr.left) : 999,
                            petCnt,
                            inbW: ir ? Math.round(ir.width) : 0,
                            minBtnW,
                            overflow: document.documentElement.scrollWidth - window.innerWidth,
                            search: window.location.search,
                        };
                    })()""")
                    assert check['txt'] == win_name, (vw, win_name, check)
                    assert check['petCnt'] in ('2', '3') or (check['petCnt'].isdigit() and int(check['petCnt']) >= 2), (vw, win_name, check)
                    assert check['lblNotClipped'] and check['lblW'] >= 32, f"{vw}x{vh} mobile window title clipped for {win_name}: {check}"
                    assert check['lblRight'] <= check['petLeft'] + 1, (vw, win_name, check)
                    min_w = 30 if vw <= 420 else 33
                    assert check['inbW'] >= min_w and check['minBtnW'] >= min_w, (vw, win_name, check)
                    assert check['overflow'] <= 0, (vw, win_name, check)
                    if vw == 443 and win_name == 'Usage':
                        assert 'mode=slots' in check['search'] and 'focus=pool-slot3-shared' in check['search'], check

            assert len(errs) == 0, f'Unexpected JS errors: {errs}'
            rd.cancel()

    asyncio.run(run())
finally:
    if p is not None:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
            p.wait()
    shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&base_url]).await {
        assert!(
            out.status.success(),
            "usage_deep_link_overrides_persisted_state_and_mobile_topbar_no_clip_cdp_test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
    u.end().await;
}

/// Regression test for `task-5586` & `node-1797179770539-3`:
/// 1. Restores explicit `Yours (totaled local sources) vs Limit vs Pool Total` figures and an
///    unambiguous `% of Limit` (`Yours ÷ Limit`, never bare `Used` or `% of Total`) column across
///    metrics (`QPS`, `In tok/s`, `Out tok/s`, `Tokens`, `Input / Cached`, `Output + Thinking`,
///    `Errors / 429s`) and endpoints on Layer 1 slot overview cards AND Layer 2 focused slot card.
/// 2. Aligns `slotPoolTelemetryWin` with URL `tw=24h` (`24h` active pill on load, `1h`/`7d` sync + reload).
/// 3. Promotes focused slot card first on `443x511` mobile (`focus=pool-slot3-shared`) with zero
///    horizontal overflow and sufficient `.uq-shell` bottom clearance.
#[tokio::test]
async fn slot_pool_yours_threshold_total_and_mobile_deep_link_cdp_test() {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;

    let (u, _db_path, _store) = Ui::start_seeded(
        "slot_pool_yours_threshold_total_5586.db",
        move |store, _db_path| {
            ensure_model_tables(store).unwrap();
            ensure_usage_tables(store).unwrap();
            let caller = Caller::new("task-5586-seed");
            upsert_agent(
                store,
                "worker-slot3",
                "worker",
                Some("pool-slot3-shared"),
                Some(json!({"status": "working", "model": "pool-slot3-shared"})),
                None,
            );

            let step_ms = 300_000_i64;
            let start_24h = now_ms - 287 * step_ms;
            let bounds_json = json!({
                "max_qps": 1.0,
                "max_qps_share": 0.25,
                "max_input_tps": 25_000.0,
                "max_input_tps_share": 0.25,
                "max_output_tps": 500.0,
                "max_output_tps_share": 0.25,
                "min_user_requests_in_window": 20,
                "window_seconds": 300,
                "clamp_hours": 2.0,
                "overload_error_rate_threshold": 0.05
            });

            let make_pts = |mq: f64, mi: f64, mo: f64, eq: f64, ei: f64, eo: f64, ovl_rate: f64, ovl_flag: bool| -> Vec<serde_json::Value> {
                (0..288)
                    .map(|i| {
                        // Vary recent 1h vs earlier 23h so 5m/1h/6h/24h rate changes are observable in CDP tests.
                        let boost = if i == 287 {
                            0.5
                        } else if i >= 276 {
                            1.5
                        } else {
                            1.0
                        };
                        json!({
                            "ts_ms": start_24h + i * step_ms,
                            "mine_requests": (mq * boost * 300.0).round() as i64,
                            "mine_qps": mq * boost,
                            "mine_input_tps": mi * boost,
                            "mine_uncached_input_tps": mi * boost * 0.2,
                            "mine_output_tps": mo * boost,
                            "endpoint_qps": eq * boost,
                            "endpoint_input_tps": ei * boost,
                            "endpoint_uncached_input_tps": ei * boost * 0.1,
                            "endpoint_output_tps": eo * boost,
                            "endpoint_overloaded": ovl_flag,
                            "volume_floor_met": mq * boost > 1.0 || mi * boost > 25_000.0 || mo * boost > 500.0,
                            "would_trigger": false,
                            "overload_error_rate": ovl_rate
                        })
                    })
                    .collect()
            };

            let make_tel = |slot_id: &str, u_reqs: i64, u_tok: i64, u_429: i64, p_reqs: i64, p_tok: i64, p_429: i64| {
                let win_obj = |scale: i64| {
                    json!({
                        "ts_ms": now_ms,
                        "user_observed_hours": 24,
                        "pool_observed_hours": 24,
                        "pool_in_observed_hours": 24,
                        "pool_out_observed_hours": 24,
                        "pool_think_observed_hours": 24,
                        "pool_denied_observed_hours": 24,
                        "total_hours": 24,
                        "user": {
                            "requests": u_reqs * scale,
                            "errors_429": u_429 * scale,
                            "tokens_in": (u_tok * 8 / 10) * scale,
                            "tokens_cached": (u_tok * 6 / 10) * scale,
                            "tokens_out": (u_tok * 15 / 100) * scale,
                            "tokens_thought": (u_tok * 5 / 100) * scale,
                            "total_tokens": u_tok * scale,
                            "cache_hit_pct": 75.0,
                            "denied_pct": 0.2
                        },
                        "fair_share": {
                            "requests": (p_reqs * scale) / 4,
                            "denied_429": (p_429 * scale) / 4,
                            "tokens_in": ((p_tok * 8 / 10) * scale) / 4,
                            "tokens_out": ((p_tok * 15 / 100) * scale) / 4,
                            "tokens_thought": ((p_tok * 5 / 100) * scale) / 4,
                            "total_tokens": (p_tok * scale) / 4
                        },
                        "pool": {
                            "requests": p_reqs * scale,
                            "denied_429": p_429 * scale,
                            "tokens_in": (p_tok * 8 / 10) * scale,
                            "tokens_out": (p_tok * 15 / 100) * scale,
                            "tokens_thought": (p_tok * 5 / 100) * scale,
                            "total_tokens": p_tok * scale,
                            "cache_hit_pct": 80.0,
                            "denied_pct": 0.5,
                            "ttft_p50_ms": 130.0,
                            "decode_slot_util_pct": 38.0
                        }
                    })
                };
                json!({
                    "slot_id": slot_id,
                    "label": slot_id,
                    "status": "ok",
                    "fair_share_fraction": 0.25,
                    "updated_ms": now_ms,
                    "windows": {
                        "w1h": win_obj(1),
                        "w6h": win_obj(2),
                        "w24h": win_obj(4),
                        "w7d": win_obj(12),
                        "peak_hour": win_obj(1)
                    },
                    "series_7d": []
                })
            };

            let specs = [
                ("pool-slot1-shared", "Slot 1 · Flash", "/pool/slot-1-flash", make_pts(0.0, 0.0, 0.0, 12.0, 2_400_000.0, 24_000.0, 0.0, false), make_tel("pool-slot1-shared", 0, 0, 0, 12_000, 200_000_000, 0)),
                ("pool-slot2-shared", "Slot 2 · Beta", "/pool/slot-2-beta", make_pts(0.08, 8_000.0, 120.0, 10.0, 2_000_000.0, 20_000.0, 1.0, true), make_tel("pool-slot2-shared", 40, 600_000, 0, 8_000, 120_000_000, 10)),
                ("pool-slot3-shared", "Slot 3 · Ultra", "/pool/slot-3-ultra", make_pts(0.42, 180_000.0, 1_600.0, 16.0, 5_200_000.0, 36_000.0, 0.0, false), make_tel("pool-slot3-shared", 1_100, 42_000_000, 3, 96_000, 1_200_000_000, 120)),
                ("pool-slot4-shared", "Slot 4 · Gamma", "/pool/slot-4-gamma", make_pts(0.05, 4_000.0, 80.0, 8.0, 1_600_000.0, 16_000.0, 0.0, false), make_tel("pool-slot4-shared", 20, 300_000, 0, 4_000, 80_000_000, 0)),
            ];

            let mut models = Vec::new();
            let mut usage_recs = Vec::new();
            for (slot_id, label, ep, pts, tel) in specs {
                let gb = json!({
                    "status": "ok",
                    "user_source": "central",
                    "user_source_label": "Central Telemetry",
                    "endpoint_source": "remote",
                    "endpoint_source_label": "Pool Monitor",
                    "agent_scope_note": "Your local agents only (user: alex) — not other directory users; Pool Total counts all users",
                    "endpoint": ep,
                    "slot_id": slot_id,
                    "window_seconds": 300,
                    "updated_ms": now_ms,
                    "bounds": bounds_json,
                    "series_24h": pts,
                });
                let mut meta_obj = json!({
                    "surface": ep,
                    "bucket_key": format!("primary:{ep}:{slot_id}"),
                    "slot_family": slot_id,
                    "slot_label": label,
                    "guardrail_bounds": gb,
                    "slot_telemetry": tel,
                });
                if slot_id == "pool-slot3-shared" {
                    meta_obj["aggregate_samples"] = json!([
                        {
                            "surface": "gateway:prod",
                            "reqs_1h": 2_600.0,
                            "rpm": 43.33,
                            "reqs_24h": 60_000.0,
                            "tokens_24h": 20_000_000_000.0,
                            "capacity_429_1h": 0.0,
                            "errors_5xx_1h": 0.0
                        },
                        {
                            "surface": "gateway:canary",
                            "reqs_1h": 1_400.0,
                            "rpm": 23.33,
                            "reqs_24h": 80_000.0,
                            "tokens_24h": 8_000_000_000.0,
                            "capacity_429_1h": 0.0,
                            "errors_5xx_1h": 0.0
                        },
                        {
                            "surface": "gateway:daily",
                            "reqs_1h": 40_000.0,
                            "rpm": 666.67,
                            "reqs_24h": 800_000.0,
                            "tokens_24h": 240_000_000_000.0,
                            "capacity_429_1h": 0.0,
                            "errors_5xx_1h": 80.0
                        }
                    ]);
                    meta_obj["my_usage"] = json!({
                        "w1h": { "requests": 1_100, "tokens_in": 41_000_000, "tokens_cached": 39_000_000, "tokens_out": 1_000_000, "total_tokens": 42_000_000, "errors_429": 3 },
                        "w24h": { "requests": 4_400, "tokens_in": 164_000_000, "tokens_cached": 156_000_000, "tokens_out": 4_000_000, "total_tokens": 168_000_000, "errors_429": 12 },
                        "endpoints": {
                            "gateway:prod": {
                                "w1h": { "requests": 900, "tokens_in": 34_000_000, "tokens_cached": 32_000_000, "tokens_out": 800_000, "total_tokens": 34_800_000, "errors_429": 2 },
                                "w24h": { "requests": 3_600, "tokens_in": 136_000_000, "tokens_cached": 130_000_000, "tokens_out": 3_200_000, "total_tokens": 139_200_000, "errors_429": 10 }
                            },
                            "gateway:canary": {
                                "w1h": { "requests": 200, "tokens_in": 7_000_000, "tokens_cached": 7_000_000, "tokens_out": 200_000, "total_tokens": 7_200_000, "errors_429": 1 },
                                "w24h": { "requests": 800, "tokens_in": 28_000_000, "tokens_cached": 26_000_000, "tokens_out": 800_000, "total_tokens": 28_800_000, "errors_429": 2 }
                            }
                        }
                    });
                }
                let m = model_from_json(&json!({
                    "id": slot_id,
                    "display_name": label,
                    "provider": "primary",
                    "surface": ep,
                    "bucket_id": slot_id,
                    "status": "live",
                    "available": true,
                    "no_limit": true,
                    "meta": meta_obj
                }))
                .unwrap();
                models.push(m);
                upsert_quota_bucket(
                    store,
                    &caller,
                    QuotaBucket {
                        bucket_key: format!("primary:{ep}:{slot_id}"),
                        provider: "primary".into(),
                        surface: ep.into(),
                        bucket_id: slot_id.into(),
                        display_name: label.into(),
                        no_limit: true,
                        updated_ms: now_ms,
                        ..Default::default()
                    },
                )
                .unwrap();

                if slot_id != "pool-slot1-shared" {
                    for (src, reqs, tok_in, tok_out) in [
                        ("client_a", 25, 40_000, 6_000),
                        ("client_b", 55, 90_000, 14_000),
                        ("impromptu", 12, 20_000, 3_000),
                    ] {
                        usage_recs.push(UsageRecord {
                            ts_ms: now_ms - 120_000,
                            agent_id: "worker-slot3".into(),
                            source: src.into(),
                            model: slot_id.into(),
                            provider: "primary".into(),
                            endpoint: ep.into(),
                            bucket_key: format!("primary:{ep}:{slot_id}"),
                            requests: reqs,
                            tokens_in: tok_in,
                            tokens_out: tok_out,
                            ..Default::default()
                        });
                    }
                }
                if slot_id == "pool-slot3-shared" {
                    // 30m-ago record with 429s: MUST be excluded from 5m window/mine_5m and included in 1h.
                    usage_recs.push(UsageRecord {
                        ts_ms: now_ms - 30 * 60_000,
                        agent_id: "worker-older".into(),
                        source: "impromptu".into(),
                        model: slot_id.into(),
                        provider: "primary".into(),
                        endpoint: ep.into(),
                        bucket_key: format!("primary:{ep}:{slot_id}"),
                        requests: 40,
                        tokens_in: 500_000,
                        tokens_out: 50_000,
                        errors_429: 5,
                        ..Default::default()
                    });
                }
            }
            // Also seed a 4th local client source older than 1h (within 24h) on Slot 4 so switching
            // to `1h` keeps all combined local client sources visible via `per_source_24h` / `mine_usage_summary`.
            usage_recs.push(UsageRecord {
                ts_ms: now_ms - 3 * 3_600_000,
                agent_id: "worker-slot3".into(),
                source: "client_c".into(),
                model: "pool-slot4-shared".into(),
                provider: "primary".into(),
                endpoint: "/pool/slot-4-gamma".into(),
                bucket_key: "primary:/pool/slot-4-gamma:pool-slot4-shared".into(),
                requests: 4,
                tokens_in: 12_000,
                tokens_out: 800,
                ..Default::default()
            });
            upsert_models_for_provider(store, &caller, "primary", &models, now_ms).unwrap();
            append_usage_batch(store, &caller, &usage_recs).unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 50;
            cfg
        },
    )
    .await;

    u.req(
        "POST",
        "/api/windows/activate",
        Some(r#"{"id":"preset:default"}"#),
        200,
    )
    .await;

    let base_url = format!("http://{}", u.addr);
    let script = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

base_url = sys.argv[1]
tmp_root = os.environ.get('SWARM_TMP_ROOT') or os.environ.get('TEST_TMPDIR') or None
chrome_profile = tempfile.mkdtemp(prefix='imp_slot_pool_5586_cdp_', dir=tmp_root)
p = None
try:
    with open(os.devnull, 'wb') as dn:
        p = subprocess.Popen(
            [
                '/usr/bin/google-chrome', '--headless=new', '--no-sandbox', '--disable-gpu',
                '--remote-debugging-port=0', f'--user-data-dir={chrome_profile}',
                '--window-size=1440,900', 'about:blank',
            ],
            stdout=dn, stderr=subprocess.PIPE, text=True,
        )
        ws_url = None
        for _ in range(80):
            line = p.stderr.readline()
            if 'DevTools listening on ' in line:
                ws_url = line.strip().split('DevTools listening on ', 1)[1]
                break
            if p.poll() is not None:
                raise RuntimeError('chrome exited early')
        assert ws_url, 'chrome devtools URL missing'

        async def run():
            base = ws_url.replace('ws://', 'http://').split('/devtools/')[0]
            pages = json.loads(urllib.request.urlopen(f'{base}/json').read())
            page_ws = next(x['webSocketDebuggerUrl'] for x in pages if x.get('type') == 'page')
            async with websockets.connect(page_ws, max_size=2**24) as ws:
                seq = 0
                errs = []
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    cid = seq
                    await ws.send(json.dumps({'id': cid, 'method': method, 'params': params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get('method') == 'Runtime.exceptionThrown':
                            errs.append(msg.get('params'))
                        if msg.get('id') == cid:
                            if 'error' in msg:
                                raise RuntimeError(msg['error'])
                            return msg.get('result', {})
                async def ev(expr):
                    res = await call('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
                    if 'exceptionDetails' in res:
                        raise RuntimeError(res['exceptionDetails'])
                    return res.get('result', {}).get('value')
                async def wait_for(expr, timeout=8.0):
                    import time
                    deadline = time.time() + timeout
                    while time.time() < deadline:
                        if await ev(expr):
                            return True
                        await asyncio.sleep(0.08)
                    dbg = await ev("({ href: window.location.href, activeWin: document.querySelector('.w-win-tab.active')?.textContent || '', hasWidget: Boolean(document.querySelector('[data-widget=\"usage-quota\"]')), widgetTxt: document.querySelector('[data-widget=\"usage-quota\"]')?.textContent || '', cards: document.querySelectorAll('[data-slot-pool-card]').length, matrices: document.querySelectorAll('[data-slot-pool-matrix]').length, l2: document.querySelectorAll('[data-slot-pool-layer2-metrics]').length, legend: document.querySelectorAll('[data-slot-pool-bar-legend]').length })")
                    raise AssertionError(f'Timed out waiting for: {expr}; dbg={dbg}; errs={errs}')

                await call('Runtime.enable')
                await call('Page.enable')
                await call('Emulation.setDeviceMetricsOverride', {'width': 1440, 'height': 900, 'deviceScaleFactor': 1, 'mobile': False})

                deep_url = f'{base_url}/?window=Usage&mode=slots&tw=24h&metric=tokens_all&group=model&focus=pool-slot3-shared'
                await call('Page.navigate', {'url': deep_url})
                await wait_for("document.querySelectorAll('[data-slot-pool-matrix]').length === 4 && !!document.querySelector('[data-slot-pool-layer2-metrics=\"pool-slot3-shared\"]')")
                await asyncio.sleep(0.2)

                desk = await ev("""(() => {
                    const root = document.querySelector('[data-usage-mode="slots"]');
                    const legend = root.querySelector('[data-slot-pool-bar-legend="1"]')?.textContent || '';
                    const winPressed = Array.from(root.querySelectorAll('[data-slot-pool-topbar="1"] [data-slot-pool-telemetry-win]'))
                        .filter(b => b.getAttribute('aria-pressed') === 'true')
                        .map(b => b.dataset.slotPoolTelemetryWin);
                    const winRange = root.querySelector('[data-slot-pool-window-range="1"]')?.textContent || '';
                    const endpoints = Array.from(root.querySelectorAll('[data-slot-pool-endpoint-line]')).map(el => el.textContent || '');
                    const matrices = Array.from(root.querySelectorAll('[data-slot-pool-matrix]')).map(m => ({
                        slot: m.dataset.slotPoolMatrix,
                        hdr: m.querySelector('.slot-pool-matrix-hdr')?.textContent || '',
                        hdrCols: Array.from(m.querySelectorAll('.slot-pool-matrix-hdr > span')).map(s => (s.textContent || '').trim()),
                        hdrTitles: Array.from(m.querySelectorAll('.slot-pool-matrix-hdr > span')).map(s => s.getAttribute('title') || ''),
                        rows: Array.from(m.querySelectorAll('[data-slot-pool-matrix-row]')).map(r => r.dataset.slotPoolMatrixRow),
                        usedCells: Array.from(m.querySelectorAll('[data-slot-pool-matrix-row]')).map(r => {
                            const u = r.querySelector('.slot-pool-m-used');
                            return {
                                id: r.dataset.slotPoolMatrixRow,
                                txt: (u?.textContent || '').trim(),
                                title: u?.getAttribute('title') || '',
                                aria: u?.getAttribute('aria-label') || '',
                                rowTitle: r.getAttribute('title') || '',
                            };
                        }),
                        txt: m.textContent || '',
                    }));
                    const l2 = root.querySelector('[data-slot-pool-layer2-metrics="pool-slot3-shared"]');
                    const l2Ths = l2 ? Array.from(l2.querySelectorAll('thead th')).map(th => (th.textContent || '').trim()) : [];
                    const l2Ep = root.querySelector('[data-slot-pool-layer2-endpoints="pool-slot3-shared"]');
                    const pillTitles = Object.fromEntries(
                        Array.from(root.querySelectorAll('[data-slot-pool-quick-pill]')).map(p => [p.dataset.slotPoolQuickPill, p.getAttribute('title') || ''])
                    );
                    const whoTile = root.querySelector('[data-slot-pool-tile="who"]')?.textContent || '';
                    return {
                        legend,
                        winPressed,
                        winRange,
                        endpoints,
                        matrices,
                        l2Txt: l2?.textContent || '',
                        l2Ths,
                        l2Rows: l2 ? l2.querySelectorAll('tbody tr').length : 0,
                        l2EpTxt: l2Ep?.textContent || '',
                        l2EpRows: l2Ep ? l2Ep.querySelectorAll('tbody tr').length : 0,
                        pillTitles,
                        whoTile,
                        unifiedCount: root.querySelectorAll('[data-slot-pool-unified-table="1"]').length,
                    };
                })()""")
                assert desk['winPressed'] == ['24h'], f"tw=24h must activate 24h pill: {desk['winPressed']}"
                assert desk['winRange'].startswith('Last 24 hours ('), desk['winRange']
                assert 'Client A' in desk['legend'] and 'Client B' in desk['legend'] and 'Impromptu' in desk['legend'] and 'totaled' in desk['legend'], desk['legend']
                assert len(desk['endpoints']) == 4 and any('slot-3-ultra' in e for e in desk['endpoints']) and any('slot-1-flash' in e for e in desk['endpoints']), desk['endpoints']
                assert len(desk['matrices']) == 4, desk['matrices']
                for m in desk['matrices']:
                    assert m['hdrCols'] == ['Metric', 'Yours', 'Limit', 'Total', '% of Limit'], f"Expected explicit Limit / % of Limit headers (never bare Used): {m}"
                    assert 'used' not in m['hdr'].lower(), f"Ambiguous Used header leaked: {m}"
                    assert 'threshold/limit' in m['hdrTitles'][2] and '25%' in m['hdrTitles'][2], m['hdrTitles']
                    assert 'Yours ÷ Limit' in m['hdrTitles'][4] and 'not % of Total pool' in m['hdrTitles'][4], m['hdrTitles']
                    assert m['rows'] == ['qps', 'input_tps', 'output_tps', 'tokens', 'errors'], m
                s1m = next(m for m in desk['matrices'] if m['slot'] == 'pool-slot1-shared')
                s3m = next(m for m in desk['matrices'] if m['slot'] == 'pool-slot3-shared')
                s2m = next(m for m in desk['matrices'] if m['slot'] == 'pool-slot2-shared')
                s3_used = {c['id']: c for c in s3m['usedCells']}
                s1_used = {c['id']: c for c in s1m['usedCells']}
                # 168M / 1.2B (25% share limit) = 14.0%, NOT 168M / 4.8B (pool total) = 3.5%.
                assert s3_used['tokens']['txt'] == '14.0%', s3_used['tokens']
                assert '14.0% of 25% pool-share limit' in s3_used['tokens']['title'] and '3.5% of pool total' in s3_used['tokens']['title'], s3_used['tokens']
                assert s3_used['tokens']['aria'] == s3_used['tokens']['title'], s3_used['tokens']
                assert '14.0% of 25% pool-share limit' in s3_used['tokens']['rowTitle'], s3_used['tokens']
                # 0.42 / (0.25 * 16.0) = 10.5% of limit, NOT 0.42 / 16.0 = 2.6% of pool total.
                assert s3_used['qps']['txt'] == '10.5%', s3_used['qps']
                assert '10.5% of your limit' in s3_used['qps']['title'] and '2.6% of pool total' in s3_used['qps']['title'], s3_used['qps']
                assert s3_used['qps']['aria'] == s3_used['qps']['title'], s3_used['qps']
                assert s3_used['errors']['txt'] == '12 err' and 'not a % of limit' in s3_used['errors']['title'], s3_used['errors']
                assert s1_used['qps']['txt'] == '0%' and '0% of your limit' in s1_used['qps']['title'] and '0% of pool total' in s1_used['qps']['title'], s1_used['qps']
                assert s1_used['tokens']['txt'] == '0%' and '0% of 25% pool-share limit' in s1_used['tokens']['title'] and '0% of pool total' in s1_used['tokens']['title'], s1_used['tokens']
                assert 'of your 5m live limit' in desk['pillTitles'].get('pool-slot3-shared', ''), desk['pillTitles']
                assert '168M' in s3m['txt'] and '1.2B' in s3m['txt'] and '4.8B' in s3m['txt'], f'Expected 24h user/limit/pool token figures in Slot 3 matrix: {s3m}'
                assert '5% ovl' in s3m['txt'] and '12 err' in s3m['txt'], f'Expected 5% ovl gate and 12 err on Slot 3 errors row: {s3m}'
                assert '5% ovl' in s2m['txt'] and '100%' in s2m['txt'] and 'Ovl' in s2m['txt'], f'Expected 5% ovl gate, 100% pool err, and Ovl status on Slot 2 errors row: {s2m}'
                assert desk['l2Rows'] >= 8, desk
                assert desk['l2Ths'] == ['Metric', 'Yours (totaled)', 'Your Limit', 'Pool Total', '% of Limit'], desk['l2Ths']
                assert 'Metrics vs Your Limit & Pool Total' in desk['l2Txt'], desk['l2Txt']
                assert 'Input / Cached (24h)' in desk['l2Txt'] and 'Output + Thinking (24h)' in desk['l2Txt'] and 'Errors / 429s (24h)' in desk['l2Txt'], desk['l2Txt']
                assert '5% ovl' in desk['l2Txt'] and '12 429s' in desk['l2Txt'], f'Expected 5% ovl gate and user 429 count in Layer 2 breakdown: {desk["l2Txt"]}'
                assert 'Client B' in desk['whoTile'] and 'Client A' in desk['whoTile'] and 'Impromptu' in desk['whoTile'] and 'Client C: 0 req' in desk['whoTile'], desk['whoTile']
                assert 'Client C' in desk['legend'], f'Expected 24h-only 4th source in combined Yours legend: {desk["legend"]}'
                assert desk['l2EpRows'] == 4, f'Expected 3 endpoints + All endpoints rollup row in Layer 2 By Endpoint table: {desk}'
                for tok in ('By Endpoint (24h)', 'Yours (totaled)', 'Your Limit', 'Endpoint Total', '% of Limit', 'gateway:prod', 'gateway:canary', 'gateway:daily', 'All endpoints (3)', '3.6K req', '20B tok', '5B tok'):
                    assert tok in desk['l2EpTxt'], f'Missing {tok!r} in Layer 2 By Endpoint table: {desk["l2EpTxt"]}'
                assert 'Your agents & tools on this slot (not other users)' in desk['whoTile'], desk['whoTile']
                assert '1 of your agents active now' in desk['whoTile'], desk['whoTile']
                assert 'Your local agents only (user: alex) — not other directory users; Pool Total counts all users' in desk['whoTile'], desk['whoTile']
                assert 'Pool Total (all users)' in desk['legend'], desk['legend']
                assert 'Limit: higher of 25% share or min floor' in desk['legend'], desk['legend']
                assert '≥100% of limit (throttles only if pool errors ≥5%)' in desk['legend'], desk['legend']
                assert desk['unifiedCount'] == 0, 'Layer 3 unified table must remain tucked inside collapsed drawer'

                # Edge cases for % of Limit denominator copy (non-overload-gated 50% share, unavailable pool,
                # remote zero-endpoint hole, tiny <0.1% pool share, zero bounds, and local-only slot).
                denom_edges = await ev("""(async () => {
                    const slotPoolMod = await import('/widgets/usage/slot_pool_view.js');
                    const ueMod = await import('/widgets/usage/usage_explorer.js');
                    const refNow = 1796914800000;
                    const host = { fmtCompact: (n) => String(n), fmtTokens: (n) => String(n), fmtPct: (n) => String(n) };
                    const renderOne = (rollup) => {
                        const payload = ueMod.normalizeQuotaHistoryPayload({ now_ms: refNow, slot_rollups: [rollup] }, {}, '24h');
                        const st = ueMod.readStateFromSearch(`?mode=slots&tw=5m&focus=${rollup.slot_id}`);
                        st.slotPoolTelemetryWin = '5m';
                        const el = slotPoolMod.renderSlotPoolView(payload, st, host, { onSelectSlot: () => {}, onOpenGuardrail: () => {} });
                        const m = el.querySelector('[data-slot-pool-matrix]');
                        const hdrs = Array.from(m.querySelectorAll('.slot-pool-matrix-hdr > span'));
                        const cell = (id) => {
                            const u = m.querySelector(`[data-slot-pool-matrix-row="${id}"] .slot-pool-m-used`);
                            return u ? { txt: u.textContent, title: u.getAttribute('title') || '' } : null;
                        };
                        return {
                            cols: hdrs.map(s => (s.textContent || '').trim()),
                            limitTip: hdrs[2]?.getAttribute('title') || '',
                            pctTip: hdrs[4]?.getAttribute('title') || '',
                            legend: el.querySelector('[data-slot-pool-bar-legend="1"]')?.textContent || '',
                            qps: cell('qps'),
                            tokens: cell('tokens'),
                        };
                    };
                    const mkGb = (epSrc, bounds, pt) => ({
                        status: 'ok',
                        user_source: 'local',
                        endpoint_source: epSrc,
                        updated_ms: refNow,
                        bounds: { max_qps: 1.0, max_qps_share: 0.25, max_input_tps: 25000, max_input_tps_share: 0.25, max_output_tps: 500, max_output_tps_share: 0.25, window_seconds: 300, overload_error_rate_threshold: 0.05, ...bounds },
                        series_24h: [{ ts_ms: refNow, mine_qps: 0, endpoint_qps: 0, mine_input_tps: 0, endpoint_input_tps: 0, mine_output_tps: 0, endpoint_output_tps: 0, ...pt }],
                    });
                    return {
                        noOvl50: renderOne({ slot_id: 'pool-slot1-a', label: 'S1', guardrail_bounds: mkGb('remote', { max_qps_share: 0.5, require_endpoint_overload: false }, { mine_qps: 1.0, endpoint_qps: 10.0 }) }),
                        unavailPool: renderOne({ slot_id: 'pool-slot1-b', label: 'S2', guardrail_bounds: mkGb('unavailable', {}, { mine_qps: 0.25, endpoint_qps: 0 }) }),
                        remoteHole: renderOne({ slot_id: 'pool-slot1-c', label: 'S3', guardrail_bounds: mkGb('remote', {}, { mine_qps: 0.5, endpoint_qps: 0 }) }),
                        tinyShare: renderOne({ slot_id: 'pool-slot1-d', label: 'S4', guardrail_bounds: mkGb('remote', {}, { mine_qps: 0.001, endpoint_qps: 100.0 }) }),
                        zeroBounds: renderOne({ slot_id: 'pool-slot1-e', label: 'S5', guardrail_bounds: mkGb('unavailable', { max_qps: 0, max_qps_share: 0 }, { mine_qps: 0, endpoint_qps: 0 }) }),
                        localOnly: (() => {
                            const payload = ueMod.normalizeQuotaHistoryPayload({ now_ms: refNow, slot_rollups: [{ slot_id: 'pool-slot1-f', label: 'S6' }] }, {}, '24h');
                            const st = ueMod.readStateFromSearch('?mode=slots&tw=24h&focus=pool-slot1-f');
                            const el = slotPoolMod.renderSlotPoolView(payload, st, host, { onSelectSlot: () => {}, onOpenGuardrail: () => {} });
                            const m = el.querySelector('[data-slot-pool-matrix]');
                            const u = m.querySelector('[data-slot-pool-matrix-row="tokens"] .slot-pool-m-used');
                            const e = m.querySelector('[data-slot-pool-matrix-row="errors"] .slot-pool-m-used');
                            return {
                                cols: Array.from(m.querySelectorAll('.slot-pool-matrix-hdr > span')).map(s => (s.textContent || '').trim()),
                                tokens: { txt: u?.textContent || '', title: u?.getAttribute('title') || '' },
                                errors: { txt: e?.textContent || '', title: e?.getAttribute('title') || '' },
                            };
                        })(),
                    };
                })()""")
                assert '50%' in denom_edges['noOvl50']['limitTip'] and 'pool errors' not in denom_edges['noOvl50']['pctTip'], denom_edges['noOvl50']
                assert '≥100% of limit (throttles when exceeded)' in denom_edges['noOvl50']['legend'], denom_edges['noOvl50']
                assert denom_edges['noOvl50']['qps']['txt'] == '20.0%' and '10.0% of pool total' in denom_edges['noOvl50']['qps']['title'], denom_edges['noOvl50']
                assert denom_edges['unavailPool']['qps']['txt'] == '25.0%' and '0.250 ÷ 1.00; pool total unavailable' in denom_edges['unavailPool']['qps']['title'], denom_edges['unavailPool']
                assert denom_edges['unavailPool']['tokens']['txt'] == '—' and 'Limit percentage unavailable' in denom_edges['unavailPool']['tokens']['title'], denom_edges['unavailPool']
                assert denom_edges['remoteHole']['qps']['txt'] == '0%' and 'remote pool total is 0; proximity suppressed' in denom_edges['remoteHole']['qps']['title'], denom_edges['remoteHole']
                assert '<0.1% of pool total' in denom_edges['tinyShare']['qps']['title'], denom_edges['tinyShare']
                assert denom_edges['zeroBounds']['qps']['txt'] == '—' and 'no limit configured' in denom_edges['zeroBounds']['qps']['title'] and '÷' not in denom_edges['zeroBounds']['qps']['title'], denom_edges['zeroBounds']
                assert denom_edges['localOnly']['cols'] == ['Metric', 'Yours', 'Limit', 'Total', '% of Limit'], denom_edges['localOnly']
                assert denom_edges['localOnly']['tokens']['txt'] == '—' and 'local usage only' in denom_edges['localOnly']['tokens']['title'], denom_edges['localOnly']
                assert 'Pool error rate unavailable' in denom_edges['localOnly']['errors']['title'] and 'not a % of limit' in denom_edges['localOnly']['errors']['title'], denom_edges['localOnly']

                # Verify backend /api/quota/history?window=5m vs window=1h strictly filters 2m vs 30m records.
                api_cmp = await ev("""(async () => {
                    const r5 = await fetch('/api/quota/history?window=5m').then(r => r.json());
                    const r1 = await fetch('/api/quota/history?window=1h').then(r => r.json());
                    const u5 = r5.usage_summary || r5.summary || {};
                    const u1 = r1.usage_summary || r1.summary || {};
                    return {
                        w5: r5.window, w1: r1.window,
                        step5: r5.step_ms, step1: r1.step_ms,
                        tok5: u5.total_tokens, tok1: u1.total_tokens,
                        err5: u5.errors_429, err1: u1.errors_429,
                        b5: (r5.trace_buckets || []).length, b1: (r1.trace_buckets || []).length,
                    };
                })()""")
                assert api_cmp['w5'] == '5m' and api_cmp['w1'] == '1h', api_cmp
                assert api_cmp['step5'] == 60_000 and api_cmp['b5'] <= 6 and api_cmp['b1'] >= 60, api_cmp
                assert api_cmp['tok5'] == 3 * 173_000 and api_cmp['tok1'] == api_cmp['tok5'] + 550_000, api_cmp
                assert api_cmp['err5'] == 0 and api_cmp['err1'] == 5, api_cmp
                await ev("performance.clearResourceTimings()")

                # Verify limit vs throttle-trigger clarity + Slot 1 empty agent footer + drawer attribution.
                clarity = await ev("""(() => {
                    const root = document.querySelector('[data-usage-mode="slots"]');
                    return {
                        limitTile: root.querySelector('[data-slot-pool-tile="limit"]')?.textContent || '',
                        triggerNote: root.querySelector('[data-slot-pool-trigger-note="1"]')?.textContent || '',
                        explainer: root.querySelector('[data-slot-pool-floor-explainer="1"]')?.textContent || '',
                        s1Footer: root.querySelector('[data-slot-pool-card-footer="pool-slot1-shared"]')?.textContent || '',
                        s3AgentsLine: root.querySelector('[data-slot-pool-agents-line="pool-slot3-shared"]')?.textContent || '',
                        allTxt: (root.textContent || '').toLowerCase(),
                    };
                })()""")
                assert 'min floor' in clarity['limitTile'] and '25% of shared pool' in clarity['limitTile'], clarity
                assert clarity['triggerNote'] == 'Throttles only if you exceed this (with ≥20 reqs/5m) AND pool errors ≥5%.', clarity
                assert 'How Your Limit & Minimum Activity Floor Work' in clarity['explainer'], clarity
                assert 'fair share' in clarity['explainer'] and 'pool errors ≥5%' in clarity['explainer'] and 'at least 20 requests' in clarity['explainer'], clarity
                assert 'None of your agents active' in clarity['s1Footer'], clarity
                assert '1 of your agents active now' in clarity['s3AgentsLine'], clarity
                assert 'fair-share limit' not in clarity['allTxt'] and 'trigger limit' not in clarity['allTxt'] and 'who is using this slot' not in clarity['allTxt'], clarity

                await ev("document.querySelector('[data-slot-pool-drawer-toggle=\"agents\"]')?.click()")
                await wait_for("!!document.querySelector('[data-guardrail-agent-scope=\"1\"]')")
                drawer_scope = await ev("""(() => ({
                    scope: document.querySelector('[data-guardrail-agent-scope="1"]')?.textContent || '',
                    z4: document.querySelector('[data-guardrail-zone="4"]')?.textContent || '',
                }))()""")
                assert 'Your local agents only (user: alex) — not other directory users' in drawer_scope['scope'], drawer_scope
                assert 'Your local agents active now (1)' in drawer_scope['z4'], drawer_scope
                await ev("document.querySelector('[data-slot-pool-drawer-toggle=\"agents\"]')?.click()")

                cap_dir = os.environ.get('IMP_SLOT_POOL_CAPTURE_DIR', '').strip()
                async def maybe_shot(name):
                    if not cap_dir:
                        return
                    import base64
                    os.makedirs(cap_dir, exist_ok=True)
                    res = await call('Page.captureScreenshot', {'format': 'png'})
                    with open(os.path.join(cap_dir, name), 'wb') as fh:
                        fh.write(base64.b64decode(res['data']))

                async def check_matrix_non_overlap(label, expect_single_row=False, expect_pct_lines=None):
                    res = await ev("""(() => {
                        const cards = Array.from(document.querySelectorAll('[data-slot-pool-card]'));
                        const cardTops = cards.map(c => Math.round(c.getBoundingClientRect().top));
                        const cardOverflows = cards.map(c => ({
                            slot: c.dataset.slotPoolCard,
                            sw: c.scrollWidth,
                            cw: c.clientWidth,
                        })).filter(x => x.sw > x.cw + 1);
                        const failures = [];
                        const clipped = [];
                        const pctLines = [];
                        let minFont = 99;
                        for (const m of document.querySelectorAll('[data-slot-pool-matrix]')) {
                            const slot = m.dataset.slotPoolMatrix;
                            const checkRow = (kind, rowEl) => {
                                const fs = parseFloat(getComputedStyle(rowEl).fontSize || '99');
                                if (fs < minFont) minFont = fs;
                                const cells = Array.from(rowEl.children).map(el => {
                                    const r = el.getBoundingClientRect();
                                    if (el.scrollWidth > el.clientWidth + 1) {
                                        clipped.push({ slot, kind, txt: (el.textContent || '').trim(), sw: el.scrollWidth, cw: el.clientWidth });
                                    }
                                    return {
                                        txt: (el.textContent || '').trim(),
                                        left: r.left,
                                        right: r.right,
                                        width: r.width,
                                    };
                                });
                                if (cells.length !== 5) {
                                    failures.push({ slot, kind, err: 'expected 5 cells', cells });
                                    return;
                                }
                                if (kind === 'hdr') {
                                    const cols = cells.map(c => c.txt);
                                    if (JSON.stringify(cols) !== JSON.stringify(['Metric', 'Yours', 'Limit', 'Total', '% of Limit'])) {
                                        failures.push({ slot, kind, err: 'unexpected hdr cols', cols });
                                    }
                                    const pctEl = rowEl.children[4];
                                    const bands = [];
                                    const walker = document.createTreeWalker(pctEl, NodeFilter.SHOW_TEXT);
                                    let tn;
                                    while ((tn = walker.nextNode())) {
                                        if (!tn.nodeValue || !tn.nodeValue.trim()) continue;
                                        const rng = document.createRange();
                                        rng.selectNodeContents(tn);
                                        for (const rr of rng.getClientRects()) {
                                            if (rr.width < 1 || rr.height < 1) continue;
                                            const mid = (rr.top + rr.bottom) / 2;
                                            if (!bands.some(b => Math.abs(b - mid) <= 4)) bands.push(mid);
                                        }
                                    }
                                    pctLines.push(bands.length);
                                }
                                for (let i = 0; i < cells.length - 1; i++) {
                                    const a = cells[i];
                                    const b = cells[i + 1];
                                    if (a.right + 4 > b.left) {
                                        failures.push({
                                            slot,
                                            kind,
                                            colA: i,
                                            colB: i + 1,
                                            a,
                                            b,
                                            gap: b.left - a.right,
                                        });
                                    }
                                }
                            };
                            const hdr = m.querySelector('.slot-pool-matrix-hdr');
                            if (hdr) checkRow('hdr', hdr);
                            for (const row of m.querySelectorAll('.slot-pool-matrix-cells')) {
                                checkRow(row.parentElement?.dataset?.slotPoolMatrixRow || 'row', row);
                            }
                        }
                        return {
                            cardCount: cards.length,
                            cardTops,
                            cardOverflows,
                            docOverflow: document.documentElement.scrollWidth - window.innerWidth,
                            failures,
                            clipped,
                            pctLines,
                            minFont,
                        };
                    })()""")
                    assert res['cardCount'] == 4, f'{label}: {res}'
                    if expect_single_row:
                        assert max(res['cardTops']) - min(res['cardTops']) <= 2, f'{label}: 4 cards must fit side-by-side in 1 row: {res}'
                    assert res['docOverflow'] <= 0, f'{label}: doc horizontal overflow: {res}'
                    assert len(res['cardOverflows']) == 0, f'{label}: card overflow: {res}'
                    assert len(res['failures']) == 0, f'{label}: matrix cell overlap/gap failure: {res["failures"]}'
                    assert len(res['clipped']) == 0, f'{label}: matrix cell clipped/truncated: {res["clipped"]}'
                    assert res['minFont'] >= 10.0, f'{label}: matrix font below 10px floor: {res["minFont"]}'
                    assert all(1 <= n <= 2 for n in res['pctLines']), f'{label}: % of Limit header must be 1-2 lines: {res["pctLines"]}'
                    if expect_pct_lines is not None:
                        assert all(n == expect_pct_lines for n in res['pctLines']), f'{label}: expected {expect_pct_lines}-line % of Limit header, got {res["pctLines"]}'

                await check_matrix_non_overlap('desktop_1440x900', expect_single_row=True, expect_pct_lines=2)

                await call('Emulation.setDeviceMetricsOverride', {'width': 1280, 'height': 800, 'deviceScaleFactor': 1, 'mobile': False})
                await asyncio.sleep(0.15)
                await check_matrix_non_overlap('desktop_1280x800', expect_single_row=False, expect_pct_lines=1)

                await call('Emulation.setDeviceMetricsOverride', {'width': 768, 'height': 1024, 'deviceScaleFactor': 1, 'mobile': False})
                await asyncio.sleep(0.15)
                await check_matrix_non_overlap('tablet_768x1024', expect_single_row=False, expect_pct_lines=2)

                await call('Emulation.setDeviceMetricsOverride', {'width': 1440, 'height': 900, 'deviceScaleFactor': 1, 'mobile': False})
                await asyncio.sleep(0.12)

                # Focus zero-traffic Slot 1: global per_source counts must NOT be misattributed to Slot 1
                await ev("document.querySelector('[data-slot-pool-card=\"pool-slot1-shared\"] [data-slot-pool-focus]')?.click() || document.querySelector('[data-slot-pool-quick-pill=\"pool-slot1-shared\"]')?.click()")
                await wait_for("!!document.querySelector('[data-slot-pool-layer2-metrics=\"pool-slot1-shared\"]')")
                s1_who = await ev("({ who: document.querySelector('[data-slot-pool-tile=\"who\"]')?.textContent || '', legend: document.querySelector('[data-slot-pool-bar-legend=\"1\"]')?.textContent || '' })")
                assert '0 local requests on this slot' in s1_who['who'], f'Zero-traffic Slot 1 must not misattribute global per_source counts: {s1_who}'
                assert 'Client B' in s1_who['who'] and 'Client A' in s1_who['who'] and 'Impromptu' in s1_who['who'], s1_who
                assert 'Client B' in s1_who['legend'] and 'Client A' in s1_who['legend'] and 'Impromptu' in s1_who['legend'], s1_who
                await ev("document.querySelector('[data-slot-pool-quick-pill=\"pool-slot3-shared\"]')?.click()")
                await wait_for("!!document.querySelector('[data-slot-pool-layer2-metrics=\"pool-slot3-shared\"]')")

                # Click 5m live -> 1h -> 7d interval pills -> Layer 1 matrix + primary % + Layer 2 rate/breakdown must update across intervals, URL tw/ltw stays synced across reload, and Quota Pools reloads 1h payload
                await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"5m\"]')?.click()")
                await asyncio.sleep(0.12)
                s5m = await ev("""(() => ({
                    primary: document.querySelector('[data-slot-pool-primary-metric="pool-slot3-shared"]')?.textContent || '',
                    s3Txt: document.querySelector('[data-slot-pool-matrix="pool-slot3-shared"]')?.textContent || '',
                    s3TokRow: document.querySelector('[data-slot-pool-matrix="pool-slot3-shared"] [data-slot-pool-matrix-row="tokens"]')?.textContent || '',
                    s3ErrRow: document.querySelector('[data-slot-pool-matrix="pool-slot3-shared"] [data-slot-pool-matrix-row="errors"]')?.textContent || '',
                    rateTile: document.querySelector('[data-slot-pool-tile="rate"]')?.textContent || '',
                    l2Txt: document.querySelector('[data-slot-pool-layer2-metrics="pool-slot3-shared"]')?.textContent || '',
                    chartTitles: Array.from(document.querySelectorAll('[data-slot-pool-selected-card] .uq-card-hdr strong')).map(e => e.textContent || ''),
                    chartX: Array.from(document.querySelectorAll('[data-slot-pool-selected-card] svg text')).map(e => e.textContent || '').join('|'),
                }))()""")
                assert 'QPS (5m)' in s5m['s3Txt'] and 'In tok/s (5m)' in s5m['s3Txt'] and 'Out tok/s (5m)' in s5m['s3Txt'], s5m
                assert 'Tok (5m)' in s5m['s3TokRow'] and 'Tok (1h)' not in s5m['s3Txt'], f'5m matrix must display Tok (5m), never Tok (1h): {s5m}'
                assert '27.2M' in s5m['s3TokRow'] and '42M' not in s5m['s3TokRow'], f'5m token row must reflect latest 5m bucket (27.2M), not 1h (42M): {s5m}'
                assert 'OK' in s5m['s3ErrRow'] and '5 err' not in s5m['s3ErrRow'] and '3 err' not in s5m['s3ErrRow'], f'5m error row must exclude 30m-ago/1h 429s: {s5m}'
                assert 'QPS (5m live)' in s5m['l2Txt'] and '0.21' in s5m['s3Txt'], f'5m live must show latest 5m bucket rates (~0.21 QPS): {s5m}'
                for req_lbl in ('Requests (5m)', 'Total Tokens (5m)', 'Input / Cached (5m)', 'Output + Thinking (5m)', 'Errors / 429s (5m)'):
                    assert req_lbl in s5m['l2Txt'], f'Missing {req_lbl} in 5m Layer 2 breakdown: {s5m["l2Txt"]}'
                assert 'Total Tokens (1h)' not in s5m['l2Txt'] and 'Requests (1h)' not in s5m['l2Txt'], s5m['l2Txt']
                assert any(t.startswith('5m live ') for t in s5m['chartTitles']), s5m['chartTitles']
                await check_matrix_non_overlap('desktop_1440x900_5m', expect_single_row=True)
                await maybe_shot('after_desktop_5m_1440x900.png')
                await ev("document.querySelector('[data-slot-pool-selected-card]')?.scrollIntoView({block:'start'})")
                await asyncio.sleep(0.1)
                await maybe_shot('after_desktop_layer2_5m_1440x900.png')
                await ev("window.scrollTo(0, 0); document.querySelector('.uq-shell')?.scrollTo?.(0, 0); document.querySelector('[data-slot-pool-topbar=\"1\"]')?.scrollIntoView({block:'start'})")
                await asyncio.sleep(0.08)

                await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"1h\"]')?.click()")
                await asyncio.sleep(0.12)
                s1h = await ev("""(() => ({
                    search: window.location.search,
                    primary: document.querySelector('[data-slot-pool-primary-metric="pool-slot3-shared"]')?.textContent || '',
                    s3Txt: document.querySelector('[data-slot-pool-matrix="pool-slot3-shared"]')?.textContent || '',
                    s3TokRow: document.querySelector('[data-slot-pool-matrix="pool-slot3-shared"] [data-slot-pool-matrix-row="tokens"]')?.textContent || '',
                    rateTile: document.querySelector('[data-slot-pool-tile="rate"]')?.textContent || '',
                    l2Txt: document.querySelector('[data-slot-pool-layer2-metrics="pool-slot3-shared"]')?.textContent || '',
                    chartTitles: Array.from(document.querySelectorAll('[data-slot-pool-selected-card] .uq-card-hdr strong')).map(e => e.textContent || ''),
                    chartX: Array.from(document.querySelectorAll('[data-slot-pool-selected-card] svg text')).map(e => e.textContent || '').join('|'),
                }))()""")
                assert 'tw=1h' in s1h['search'], s1h
                assert 'Tok (1h)' in s1h['s3TokRow'] and s1h['s3TokRow'] != s5m['s3TokRow'], f'5m and 1h token rows must differ: 5m={s5m["s3TokRow"]}, 1h={s1h["s3TokRow"]}'
                assert '42M' in s1h['s3Txt'] and '300M' in s1h['s3Txt'] and '1.2B' in s1h['s3Txt'], s1h
                assert 'QPS (1h)' in s1h['s3Txt'] and 'In tok/s (1h)' in s1h['s3Txt'], s1h
                assert 'QPS (1h)' in s1h['l2Txt'] and 'Requests (1h)' in s1h['l2Txt'] and 'Total Tokens (1h)' in s1h['l2Txt'], s1h
                assert any(t.startswith('1h ') for t in s1h['chartTitles']) and s1h['chartX'] != s5m['chartX'], f'5m and 1h chart axis/titles must differ: 5m={s5m["chartX"]}, 1h={s1h["chartX"]}'
                assert s1h['s3Txt'] != s5m['s3Txt'] and s1h['rateTile'] != s5m['rateTile'], f'Switching 5m -> 1h must update rate numbers: 5m={s5m}, 1h={s1h}'
                assert '(1h)' in s1h['primary'], s1h
                await check_matrix_non_overlap('desktop_1440x900_1h', expect_single_row=True)
                await maybe_shot('after_desktop_1h_1440x900.png')

                # Switching from Slot Pools (1h) to Quota Pools must trigger a 1h payload reload (no stale 24h data),
                # and returning to Slot Pools (1h) must retain 24h-only sibling source (Client C) + 1h By Endpoint breakdown.
                await ev("Array.from(document.querySelectorAll('[data-widget=\"usage-quota\"] imp-tabs [role=\"tab\"]')).find(t => (t.textContent || '').includes('Quota Pools'))?.click()")
                await wait_for("!!document.querySelector('[data-usage-mode=\"pools\"]') && document.querySelector('[data-usage-tw=\"1h\"]')?.getAttribute('aria-pressed') === 'true' && performance.getEntriesByType('resource').some(e => e.name.includes('/api/quota/history') && e.name.includes('window=1h'))")
                await ev("Array.from(document.querySelectorAll('[data-widget=\"usage-quota\"] imp-tabs [role=\"tab\"]')).find(t => (t.textContent || '').includes('Slot Pools & Guardrails'))?.click()")
                await wait_for("!!document.querySelector('[data-slot-pool-layer2-metrics=\"pool-slot3-shared\"]')")
                s1h_after = await ev("""(() => ({
                    legend: document.querySelector('[data-slot-pool-bar-legend="1"]')?.textContent || '',
                    epTxt: document.querySelector('[data-slot-pool-layer2-endpoints="pool-slot3-shared"]')?.textContent || '',
                }))()""")
                assert 'Client C' in s1h_after['legend'], f'1h payload must still surface all 24h local client sources via per_source_24h: {s1h_after}'
                assert 'By Endpoint (1h)' in s1h_after['epTxt'] and '900 req' in s1h_after['epTxt'] and 'gateway:prod' in s1h_after['epTxt'], s1h_after

                await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"7d\"]')?.click()")
                await asyncio.sleep(0.12)
                s7d = await ev("""(() => ({
                    search: window.location.search,
                    primary: document.querySelector('[data-slot-pool-primary-metric="pool-slot3-shared"]')?.textContent || '',
                    s3Txt: document.querySelector('[data-slot-pool-matrix="pool-slot3-shared"]')?.textContent || '',
                    rateTile: document.querySelector('[data-slot-pool-tile="rate"]')?.textContent || '',
                    l2Txt: document.querySelector('[data-slot-pool-layer2-metrics="pool-slot3-shared"]')?.textContent || '',
                }))()""")
                assert 'ltw=7d' in s7d['search'], s7d
                assert 'QPS (7d)' in s7d['s3Txt'] and 'QPS (7d)' in s7d['l2Txt'] and '(7d)' in s7d['primary'], s7d
                assert s7d['rateTile'] != s1h['rateTile'] and s7d['s3Txt'] != s1h['s3Txt'], f'Switching 1h -> 7d must update rate numbers: 1h={s1h}, 7d={s7d}'
                await call('Page.reload', {})
                await wait_for("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"7d\"]')?.getAttribute('aria-pressed') === 'true'")

                # Mobile 443x511 with focus=pool-slot3-shared: Slot 3 must appear first visually, zero horizontal overflow, bottom padding & >=10px fonts present
                await call('Emulation.setDeviceMetricsOverride', {'width': 443, 'height': 511, 'deviceScaleFactor': 2, 'mobile': True, 'hasTouch': True})
                await call('Page.navigate', {'url': deep_url})
                await wait_for("document.querySelectorAll('[data-slot-pool-matrix]').length === 4 && !!document.querySelector('[data-slot-pool-layer2-metrics=\"pool-slot3-shared\"]')")
                await asyncio.sleep(0.2)
                mob = await ev("""(() => {
                    const cards = Array.from(document.querySelectorAll('[data-slot-pool-card]'));
                    const rects = cards.map(c => ({ id: c.dataset.slotPoolCard, top: Math.round(c.getBoundingClientRect().top) }));
                    const s1 = rects.find(r => r.id === 'pool-slot1-shared');
                    const s3 = rects.find(r => r.id === 'pool-slot3-shared');
                    const shell = document.querySelector('.uq-shell');
                    const shellPadB = shell ? parseFloat(getComputedStyle(shell).paddingBottom || '0') : 0;
                    const winPressed = Array.from(document.querySelectorAll('[data-slot-pool-topbar="1"] [data-slot-pool-telemetry-win]'))
                        .filter(b => b.getAttribute('aria-pressed') === 'true')
                        .map(b => b.dataset.slotPoolTelemetryWin);
                    const minFontPx = Math.min(...[
                        '.slot-pool-status-bar',
                        '.slot-pool-bar-legend',
                        '.slot-pool-card-endpoint',
                        '.slot-pool-matrix-hdr',
                        '.slot-pool-compact-pool-line',
                    ].map(sel => {
                        const el = document.querySelector(sel);
                        return el ? parseFloat(getComputedStyle(el).fontSize || '99') : 99;
                    }));
                    return {
                        domOrder: cards.map(c => c.dataset.slotPoolCard),
                        s1Top: s1?.top ?? 9999,
                        s3Top: s3?.top ?? 9999,
                        overflow: document.documentElement.scrollWidth - window.innerWidth,
                        shellPadB,
                        winPressed,
                        minFontPx,
                    };
                })()""")
                assert mob['domOrder'] == ['pool-slot1-shared', 'pool-slot2-shared', 'pool-slot3-shared', 'pool-slot4-shared'], mob
                assert mob['s3Top'] < mob['s1Top'], f'Focused Slot 3 must render above Slot 1 on mobile 443x511: {mob}'
                assert mob['overflow'] <= 0, f'Mobile 443x511 overflowed horizontally: {mob}'
                assert mob['shellPadB'] >= 48.0, f'Mobile .uq-shell needs bottom clearance: {mob}'
                assert mob['minFontPx'] >= 10.0, f'Mobile fonts must respect >=10px legibility floor: {mob}'
                assert mob['winPressed'] == ['24h'], mob
                await check_matrix_non_overlap('mobile_443x511', expect_single_row=False, expect_pct_lines=1)
                await maybe_shot('after_mobile_24h_443x511.png')
                await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"5m\"]')?.click()")
                await asyncio.sleep(0.12)
                await check_matrix_non_overlap('mobile_443x511_5m', expect_single_row=False, expect_pct_lines=1)
                mob_l2_ovf = await ev("""(() => {
                    const els = Array.from(document.querySelectorAll('[data-slot-pool-tile], [data-slot-pool-floor-explainer="1"], [data-slot-pool-selected-card]'));
                    return els.map(e => ({ cls: e.className, sw: e.scrollWidth, cw: e.clientWidth })).filter(x => x.sw > x.cw + 1);
                })()""")
                assert len(mob_l2_ovf) == 0, f'Mobile 443x511 Layer 2 tiles/callout overflowed: {mob_l2_ovf}'
                await maybe_shot('after_mobile_5m_443x511.png')
                await ev("document.querySelector('[data-slot-pool-selected-card]')?.scrollIntoView({block:'start'})")
                await asyncio.sleep(0.1)
                await maybe_shot('after_mobile_layer2_5m_443x511.png')
                await ev("document.querySelector('[data-slot-pool-topbar=\"1\"]')?.scrollIntoView({block:'start'})")
                await ev("document.querySelector('[data-slot-pool-topbar=\"1\"] [data-slot-pool-telemetry-win=\"1h\"]')?.click()")
                await asyncio.sleep(0.12)
                await check_matrix_non_overlap('mobile_443x511_1h', expect_single_row=False, expect_pct_lines=1)
                await maybe_shot('after_mobile_1h_443x511.png')

                # 443x511 stays compact nowrap (preserving >=2 cards above the fold), while
                # taller 390x844 mobile wraps status bar & legend cleanly with zero clipping.
                wrap_443 = await ev("""(() => ({
                    sb: getComputedStyle(document.querySelector('.slot-pool-status-bar')).flexWrap,
                    lg: getComputedStyle(document.querySelector('.slot-pool-bar-legend')).flexWrap,
                }))()""")
                assert wrap_443 == {'sb': 'nowrap', 'lg': 'nowrap'}, wrap_443

                await call('Emulation.setDeviceMetricsOverride', {'width': 390, 'height': 844, 'deviceScaleFactor': 2, 'mobile': True, 'hasTouch': True})
                await asyncio.sleep(0.15)
                for theme in ('light', 'dark'):
                    await ev(f"document.documentElement.dataset.theme = '{theme}'")
                    await asyncio.sleep(0.08)
                    mob_390 = await ev("""(() => {
                        const sb = document.querySelector('.slot-pool-status-bar');
                        const lg = document.querySelector('.slot-pool-bar-legend');
                        const ovf = Array.from(document.querySelectorAll('[data-slot-pool-card], [data-slot-pool-tile], [data-slot-pool-floor-explainer="1"]'))
                            .map(e => ({ cls: e.className, sw: e.scrollWidth, cw: e.clientWidth }))
                            .filter(x => x.sw > x.cw + 1);
                        return {
                            docOvf: document.documentElement.scrollWidth - window.innerWidth,
                            sbWrap: sb ? getComputedStyle(sb).flexWrap : '',
                            sbOvf: sb ? sb.scrollWidth - sb.clientWidth : 999,
                            lgWrap: lg ? getComputedStyle(lg).flexWrap : '',
                            lgOvf: lg ? lg.scrollWidth - lg.clientWidth : 999,
                            ovf,
                        };
                    })()""")
                    assert mob_390['docOvf'] <= 0, f'390x844 {theme} doc overflow: {mob_390}'
                    assert mob_390['sbWrap'] == 'wrap' and mob_390['sbOvf'] <= 1, f'390x844 {theme} status bar clipped: {mob_390}'
                    assert mob_390['lgWrap'] == 'wrap' and mob_390['lgOvf'] <= 1, f'390x844 {theme} legend clipped: {mob_390}'
                    assert len(mob_390['ovf']) == 0, f'390x844 {theme} card/tile overflow: {mob_390}'
                    await maybe_shot(f'after_mobile_390x844_{theme}.png')
                await check_matrix_non_overlap('mobile_390x844_1h', expect_single_row=False, expect_pct_lines=2)
                await call('Emulation.setDeviceMetricsOverride', {'width': 360, 'height': 740, 'deviceScaleFactor': 2, 'mobile': True, 'hasTouch': True})
                await asyncio.sleep(0.12)
                await check_matrix_non_overlap('mobile_360x740_1h', expect_single_row=False, expect_pct_lines=2)

                # requireEndpointOverload=false and absent share/overload thresholds never fabricate 25%/5%/NaN/null%.
                thresh_cases = await ev("""(async () => {
                    const slotPoolMod = await import('/widgets/usage/slot_pool_view.js');
                    const telMod = await import('/widgets/usage/slot_telemetry_section.js');
                    const ueMod = await import('/widgets/usage/usage_explorer.js');
                    const host = { fmtCompact: (n) => String(n), fmtTokens: (n) => String(n), fmtPct: (n) => String(n) };
                    const cbs = {
                        onSelectSlot: () => {},
                        onOpenGuardrail: () => {},
                        guardrail: { onSelectSlot: () => {}, onToggleHighlight: () => {}, onExploreSlotUsage: () => {}, onSwitchAgents: () => {} },
                    };
                    const renderCase = (bounds) => {
                        const pt = { ts_ms: 1797000000000, mine_qps: 0.2, endpoint_qps: 10, mine_input_tps: 1000, endpoint_input_tps: 100000, mine_output_tps: 10, endpoint_output_tps: 1000, mine_requests: 60, overload_error_pct: 0 };
                        const p = ueMod.normalizeQuotaHistoryPayload({
                            slot_rollups: [{
                                slot_id: 'slot-alpha',
                                label: 'Slot Alpha',
                                tier: 'Standard',
                                by_endpoint: [{ endpoint: 'gateway:alpha', mine_1h: { requests: 10 }, mine_24h: { requests: 100 }, all_users_1h: { reqs_1h: 1000, rpm: 16.67 } }],
                                guardrail_bounds: { status: 'ok', endpoint_source: 'remote', user_source: 'local', bounds, latest: pt, series_24h: [pt] },
                            }],
                        }, {}, '5m');
                        const st = { ...ueMod.readStateFromSearch('?mode=slots&focus=slot-alpha'), slotPoolTelemetryWin: '5m' };
                        const el = slotPoolMod.renderSlotPoolView(p, st, host, cbs);
                        const tbl = telMod.renderUnifiedSlotComparisonTable(p.slotRollups, new Map(), '5m', host, () => {});
                        const hdrTips = Array.from(el.querySelectorAll('.slot-pool-matrix-hdr span')).map(s => s.title).join(' | ');
                        const usedTips = Array.from(el.querySelectorAll('.slot-pool-m-used')).map(s => s.title).join(' | ');
                        const errRow = el.querySelector('[data-slot-pool-matrix-row="errors"]');
                        return {
                            legend: el.querySelector('[data-slot-pool-bar-legend]')?.textContent || '',
                            hdrTips,
                            errTxt: errRow?.textContent || '',
                            errTip: errRow?.title || '',
                            primaryTip: el.querySelector('[data-slot-pool-primary-metric="slot-alpha"]')?.title || '',
                            limitTile: el.querySelector('[data-slot-pool-tile="limit"]')?.textContent || '',
                            explainer: el.querySelector('[data-slot-pool-floor-explainer="1"]')?.textContent || '',
                            l2: el.querySelector('[data-slot-pool-layer2-metrics="slot-alpha"]')?.textContent || '',
                            l2Ep: el.querySelector('[data-slot-pool-layer2-endpoints="slot-alpha"]')?.textContent || '',
                            sbs: tbl.textContent || '',
                            all: (el.textContent || '') + ' ' + (tbl.textContent || '') + ' ' + hdrTips + ' ' + usedTips,
                        };
                    };
                    return {
                        noOvl: renderCase({ window_seconds: 300, min_user_requests_in_window: 20, max_qps: 1, max_qps_share: 0.25, max_input_tps: 25000, max_input_tps_share: 0.25, max_output_tps: 500, max_output_tps_share: 0.25, overload_error_rate_threshold: 0.05, require_endpoint_overload: false }),
                        floorOnly: renderCase({ window_seconds: 300, min_user_requests_in_window: 0, max_qps: 1, max_qps_share: null, max_input_tps: 25000, max_input_tps_share: null, max_output_tps: 500, max_output_tps_share: null, overload_error_rate_threshold: null, require_endpoint_overload: true }),
                        shareOnly: renderCase({ window_seconds: 300, min_user_requests_in_window: 0, max_qps: 0, max_qps_share: 0.3, max_input_tps: 0, max_input_tps_share: 0.3, max_output_tps: 0, max_output_tps_share: 0.3, overload_error_rate_threshold: null }),
                    };
                })()""")
                for name, tc in thresh_cases.items():
                    assert 'NaN' not in tc['all'] and 'null%' not in tc['all'] and 'undefined' not in tc['all'], (name, tc)
                no_ovl = thresh_cases['noOvl']
                assert 'throttles when exceeded' in no_ovl['legend'] and 'pool errors' not in no_ovl['legend'], no_ovl
                assert 'pool errors' not in no_ovl['hdrTips'] and 'Overload gate: not required' in no_ovl['errTip'], no_ovl
                assert '5% ovl' not in no_ovl['errTxt'] and '5% ovl' not in no_ovl['l2'], no_ovl
                assert 'throttles when exceeded' in no_ovl['sbs'] and 'Ovl Gate' not in no_ovl['sbs'] and 'pool errors' not in no_ovl['sbs'], no_ovl
                fl_only = thresh_cases['floorOnly']
                assert 'Limit: min floor' in fl_only['legend'] and 'the pool is overloaded' in fl_only['legend'], fl_only
                assert '25%' not in fl_only['legend'] and '25%' not in fl_only['hdrTips'] and '25%' not in fl_only['limitTile'] and '25%' not in fl_only['explainer'] and '25%' not in fl_only['primaryTip'] and '25%' not in fl_only['l2Ep'] and 'Floor' in fl_only['l2Ep'], fl_only
                assert '5% ovl' not in fl_only['all'] and '≥5%' not in fl_only['all'] and 'Ovl Gate' not in fl_only['sbs'], fl_only
                assert 'min floor; throttles only when the pool is overloaded' in fl_only['sbs'], fl_only
                assert 'One limit per metric: the minimum floor' in fl_only['explainer'], fl_only
                sh_only = thresh_cases['shareOnly']
                assert 'Limit: 30% pool share' in sh_only['legend'] and 'min floor' not in sh_only['legend'], sh_only
                assert '25%' not in sh_only['all'] and '5% ovl' not in sh_only['all'] and '≥5%' not in sh_only['all'], sh_only
                assert 'One limit per metric: your 30% pool share (fair share).' in sh_only['explainer'], sh_only
                assert 'pool share; throttles when exceeded' in sh_only['sbs'], sh_only
                assert len(errs) == 0, f'Unexpected JS errors: {errs}'

        asyncio.run(run())
finally:
    if p is not None:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
            p.wait()
    shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&base_url]).await {
        assert!(
            out.status.success(),
            "slot_pool_yours_threshold_total_and_mobile_deep_link_cdp_test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
    u.end().await;
}

/// Regression test for `task-5593`:
/// 1. Cold navigation to `/?window=Usage&mode=slots&focus=pool-slot2-shared` while both `/api/models`
///    and `/api/quota/history` are still loading (past `USAGE_COLD_WARMUP_MS`) renders a clean
///    loading indicator and NEVER flashes `"No slot pools or guardrail-backed slots discovered"`.
/// 2. As soon as `/api/models` (or `/api/quota/history`) resolves, Slot 2 (`pool-slot2-shared`) is
///    selected automatically.
/// 3. In a genuinely empty Store with 0 slot pools after loading completes, the empty-state message
///    `"No slot pools or guardrail-backed slots discovered"` IS rendered.
#[tokio::test]
async fn slot_pool_cold_deeplink_loading_before_empty_state_cdp_test() {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;

    let (u, _db_path, _store) = Ui::start_seeded(
        "slot_pool_cold_deeplink_5593.db",
        move |store, _db_path| {
            ensure_model_tables(store).unwrap();
            ensure_usage_tables(store).unwrap();
            let caller = Caller::new("task-5593-seed");
            let mk_slot = |id: &str, label: &str, ep: &str| {
                let gb = json!({
                    "endpoint_overloaded": false,
                    "endpoint_source": "remote",
                    "effective_window_secs": 300,
                    "endpoint_qps": 12.0,
                    "endpoint_input_tps": 1_800_000.0,
                    "endpoint_output_tps": 10_000.0,
                    "mine_qps": 0.05,
                    "mine_input_tps": 2_000.0,
                    "mine_output_tps": 100.0,
                    "theta": 0.25,
                    "min_qps": 1.0,
                    "min_input_tps": 50_000.0,
                    "min_output_tps": 2_000.0,
                    "series_24h": [{
                        "ts_ms": now_ms - 300_000,
                        "mine_requests": 15,
                        "mine_qps": 0.05,
                        "mine_input_tps": 2_000.0,
                        "mine_output_tps": 100.0,
                        "endpoint_qps": 12.0,
                        "endpoint_input_tps": 1_800_000.0,
                        "endpoint_output_tps": 10_000.0,
                        "endpoint_overloaded": false,
                        "volume_floor_met": false,
                        "would_trigger": false,
                        "overload_error_rate": 0.0
                    }]
                });
                let m = model_from_json(&json!({
                    "id": id,
                    "display_name": label,
                    "provider": "primary",
                    "surface": ep,
                    "bucket_id": id,
                    "status": "live",
                    "available": true,
                    "no_limit": true,
                    "meta": {
                        "surface": ep,
                        "bucket_key": format!("primary:{ep}:{id}"),
                        "slot_family": id,
                        "slot_label": label,
                        "guardrail_bounds": gb,
                    }
                }))
                .unwrap();
                let b = QuotaBucket {
                    bucket_key: format!("primary:{ep}:{id}"),
                    provider: "primary".into(),
                    surface: ep.into(),
                    bucket_id: id.into(),
                    display_name: label.into(),
                    no_limit: true,
                    updated_ms: now_ms,
                    ..Default::default()
                };
                (m, b)
            };
            let (m1, b1) = mk_slot("pool-slot1-shared", "Slot 1 · Flash", "/pool/slot-1");
            let (m2, b2) = mk_slot("pool-slot2-shared", "Slot 2 · Backup", "/pool/slot-2");
            upsert_models_for_provider(store, &caller, "primary", &[m1, m2], now_ms).unwrap();
            upsert_quota_bucket(store, &caller, b1).unwrap();
            upsert_quota_bucket(store, &caller, b2).unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 50;
            cfg
        },
    )
    .await;

    let (u_empty, _db_empty, _store_empty) = Ui::start_seeded(
        "slot_pool_cold_deeplink_empty_5593.db",
        |store, _| {
            ensure_model_tables(store).unwrap();
            ensure_usage_tables(store).unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 50;
            cfg
        },
    )
    .await;

    let base_url = format!("http://{}", u.addr);
    let empty_url = format!("http://{}", u_empty.addr);

    let script = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

base_url = sys.argv[1]
empty_url = sys.argv[2]
tmp_root = os.environ.get('SWARM_TMP_ROOT') or os.environ.get('TEST_TMPDIR') or None
chrome_profile = tempfile.mkdtemp(prefix='imp_cold_dl_5593_', dir=tmp_root)
p = None
try:
    with open(os.devnull, 'wb') as dn:
        p = subprocess.Popen(
            [
                '/usr/bin/google-chrome', '--headless=new', '--no-sandbox', '--disable-gpu',
                '--remote-debugging-port=0', f'--user-data-dir={chrome_profile}',
                '--window-size=1440,900', 'about:blank',
            ],
            stdout=dn, stderr=subprocess.PIPE, text=True,
        )
        ws_url = None
        for _ in range(80):
            line = p.stderr.readline()
            if 'DevTools listening on ' in line:
                ws_url = line.strip().split('DevTools listening on ', 1)[1]
                break
            if p.poll() is not None:
                raise RuntimeError('chrome exited early')
        assert ws_url, 'chrome devtools URL missing'

        async def run():
            base = ws_url.replace('ws://', 'http://').split('/devtools/')[0]
            pages = json.loads(urllib.request.urlopen(f'{base}/json').read())
            page_ws = next(x['webSocketDebuggerUrl'] for x in pages if x.get('type') == 'page')
            async with websockets.connect(page_ws, max_size=2**24) as ws:
                seq = 0
                pending = {}
                errs = []
                delayed_tasks = []
                hold_enabled = True
                hold_models_secs = 1.4
                hold_hist_secs = 2.4

                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    cid = seq
                    fut = asyncio.get_event_loop().create_future()
                    pending[cid] = fut
                    await ws.send(json.dumps({'id': cid, 'method': method, 'params': params or {}}))
                    return await fut

                async def reader():
                    async for raw in ws:
                        msg = json.loads(raw)
                        if 'id' in msg and msg['id'] in pending:
                            pending.pop(msg['id']).set_result(msg.get('result', {}))
                        elif msg.get('method') == 'Runtime.exceptionThrown':
                            errs.append(msg.get('params'))
                        elif msg.get('method') == 'Fetch.requestPaused':
                            req_id = msg['params']['requestId']
                            req_url = msg['params'].get('request', {}).get('url', '')
                            delay = 0.0
                            if hold_enabled:
                                if '/api/models' in req_url:
                                    delay = hold_models_secs
                                elif '/api/quota/history' in req_url:
                                    delay = hold_hist_secs
                            async def release(rid=req_id, d=delay):
                                if d > 0:
                                    await asyncio.sleep(d)
                                try:
                                    await call('Fetch.continueRequest', {'requestId': rid})
                                except Exception:
                                    pass
                            delayed_tasks.append(asyncio.create_task(release()))

                rd = asyncio.create_task(reader())
                await call('Page.enable')
                await call('Runtime.enable')
                await call('Fetch.enable', {
                    'patterns': [
                        {'urlPattern': '*/api/quota/history*', 'requestStage': 'Request'},
                        {'urlPattern': '*/api/models*', 'requestStage': 'Request'},
                    ]
                })

                async def ev(expr):
                    res = await call('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
                    return res.get('result', {}).get('value')

                deep_url = f'{base_url}/?window=Usage&mode=slots&focus=pool-slot2-shared'
                await call('Page.navigate', {'url': deep_url})

                # Wait for usage-quota widget mount, then sample past USAGE_COLD_WARMUP_MS (0.8s)
                # while BOTH /api/models (1.4s) and /api/quota/history (2.4s) are still in-flight.
                for _ in range(50):
                    if await ev("Boolean(document.querySelector('[data-widget=\"usage-quota\"]'))"):
                        break
                    await asyncio.sleep(0.04)

                seen_empty_flash = False
                seen_loading_card = False
                for _ in range(25):
                    snap = await ev("""(() => ({
                        txt: document.querySelector('[data-widget="usage-quota"]')?.innerText || '',
                        hasLoadingCard: Boolean(document.querySelector('[data-usage-mode="slots"] .imp-state-card.is-loading')) || Boolean(document.querySelector('[data-usage-loading="1"]')),
                        hasSlot2: Boolean(document.querySelector('[data-slot-pool-card="pool-slot2-shared"]')),
                    }))()""")
                    if 'No slot pools or guardrail-backed slots discovered' in snap['txt']:
                        seen_empty_flash = True
                    if snap['hasLoadingCard']:
                        seen_loading_card = True
                    if snap['hasSlot2']:
                        break
                    await asyncio.sleep(0.08)

                assert not seen_empty_flash, 'Cold Slot Pools deep-link must NEVER flash "No slot pools or guardrail-backed slots discovered" while loading'
                assert seen_loading_card, 'Cold Slot Pools deep-link must show a loading state while telemetry/models are loading'

                # As soon as /api/models resolves (before /api/quota/history finishes!), Slot 2 must become focused.
                hydrated_slot2 = None
                for _ in range(50):
                    st = await ev("""(() => {
                        const pill = document.querySelector('[data-slot-pool-quick-pill="pool-slot2-shared"]');
                        const card = document.querySelector('[data-slot-pool-card="pool-slot2-shared"]');
                        return {
                            pillActive: Boolean(pill && (pill.classList.contains('is-active') || pill.getAttribute('aria-pressed') === 'true')),
                            cardFocused: Boolean(card && card.classList.contains('is-focused')),
                            txt: document.querySelector('[data-widget="usage-quota"]')?.innerText || '',
                        };
                    })()""")
                    assert 'No slot pools or guardrail-backed slots discovered' not in st['txt'], st
                    if st['pillActive'] and st['cardFocused']:
                        hydrated_slot2 = st
                        break
                    await asyncio.sleep(0.08)
                assert hydrated_slot2 is not None, 'focus=pool-slot2-shared did not select Slot 2 after data arrived'

                # Verify genuine empty Store (0 slot pools after load finishes) shows empty state cleanly.
                hold_enabled = False
                await call('Page.navigate', {'url': f'{empty_url}/?window=Usage&mode=slots'})
                empty_ok = False
                for _ in range(50):
                    txt = await ev("document.querySelector('[data-widget=\"usage-quota\"]')?.innerText || ''")
                    if 'No slot pools or guardrail-backed slots discovered' in txt:
                        empty_ok = True
                        break
                    await asyncio.sleep(0.08)
                assert empty_ok, 'Empty Store must render "No slot pools or guardrail-backed slots discovered" once loaded'
                assert len(errs) == 0, f'Unexpected JS errors: {errs}'

                for t in delayed_tasks:
                    t.cancel()
                rd.cancel()

        asyncio.run(run())
finally:
    if p is not None:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
            p.wait()
    shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&base_url, &empty_url]).await {
        assert!(
            out.status.success(),
            "slot_pool_cold_deeplink_loading_before_empty_state_cdp_test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
    u.end().await;
    u_empty.end().await;
}
