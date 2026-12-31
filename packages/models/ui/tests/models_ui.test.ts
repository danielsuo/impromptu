// Deterministic behavioral unit tests for packages/models/ui quota projection, risk/hysteresis, 429 honesty,
// shared-slot guardrails, URL/JSON sanitization, filtering, conditional plot series, omnibox ranking & controller.

import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { register } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

// Map @imp/{core,components,theme} and relative SDK imports to compiled dist/*.js in bare Node,
// and relative .js imports from packages/models/ui/*.ts to sibling .ts sources so V8 measures
// unminified TypeScript coverage (while keeping explicit dist/ imports intact).
const REPO_FILE_URL = new URL('../../../../', import.meta.url).href;
register(
  `data:text/javascript,${encodeURIComponent(`
const ROOT = ${JSON.stringify(REPO_FILE_URL)};
export async function resolve(specifier, context, nextResolve) {
  if (specifier === '@imp/theme') {
    return nextResolve(new URL('clients/web/theme/dist/index.js', ROOT).href, context);
  }
  const m = /^@imp\\/(core|components|theme)\\/(.+)$/.exec(specifier);
  if (m) {
    const sub = m[2].endsWith('.js') ? m[2] : m[2] + '.js';
    const seg = sub.includes('/')
      ? 'clients/web/' + m[1] + '/' + sub.replace(/\\/([^/]+\\.js)$/, '/dist/$1')
      : 'clients/web/' + m[1] + '/dist/' + sub;
    return nextResolve(new URL(seg, ROOT).href, context);
  }
  try {
    return await nextResolve(specifier, context);
  } catch (err) {
    if (context.parentURL && specifier.startsWith('.') && !specifier.includes('/dist/')) {
      if (context.parentURL.endsWith('.ts') && !context.parentURL.includes('/dist/')) {
        const stem = specifier.endsWith('.js') ? specifier.slice(0, -3) : specifier;
        try {
          return await nextResolve(stem + '.ts', context);
        } catch {}
      }
    }
    if (context.parentURL && specifier.startsWith('.') && specifier.endsWith('.js') && !specifier.includes('/dist/')) {
      const logicalBase = context.parentURL.replace(/\\/dist\\/([^/]+)$/, '/$1');
      const target = new URL(specifier, logicalBase);
      const mapped = target.pathname
        .replace(/\\/clients\\/web\\/(core|components|theme)\\/([^/]+\\.js)$/, '/clients/web/$1/dist/$2')
        .replace(/\\/clients\\/web\\/core\\/((?!dist\\b)[^/]+)\\/([^/]+\\.js)$/, '/clients/web/core/$1/dist/$2');
      if (mapped !== target.pathname) {
        target.pathname = mapped;
        return nextResolve(target.href, context);
      }
    }
    throw err;
  }
}
`)}`,
  import.meta.url,
);

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const PLUGIN_DIR = resolve(UI_DIR, '..');
const REPO_ROOT = resolve(PLUGIN_DIR, '../..');

// Verify pure model & query modules import in bare Node with zero DOM globals (no HTMLElement/document/window).
assert.equal(typeof globalThis.HTMLElement, 'undefined');
const {
  COARSE_QUOTA_STALE_AFTER_MS,
  DEFAULT_QUOTA_STALE_AFTER_MS,
  DEFAULT_QUOTA_WINDOW,
  MODELS_OMNIBOX_PROVIDER_ID,
  RESET_PASSED_LABEL,
  UNTRACKED_429_HINT,
  cleanPercent,
  cleanUnitFraction,
  computeBurnPctPerHr1h,
  evaluateQuotaRisk: rawEvaluateQuotaRisk,
  evaluateSlotMetrics,
  normalizeSlotPlotDim,
  normalizeWindowId,
  parseJsonRecord,
  parseSlotAgentAttachments,
  resolveSlotCapacity,
  sanitizeHttpUrl,
  sanitizeSourceLinks,
  slotGuardrailsSignature,
  summarizeGuardrailEnforcement,
} = await import('../quota_model.ts');
const {
  collectGuardrailTransitions,
  renderSlotGuardrailsPanel,
} = await import('../quota_guardrails.ts');
const {
  buildQuotaPlotSpec,
  createModelsOmniboxProvider,
  filterQuotaBuckets,
  rankOmniboxModels,
  sortSharedSlotBuckets,
} = await import('../quota_query.ts');

// Load index.js (which also exports DOM custom elements inheriting HTMLElement) with minimal class stub.
(globalThis as Record<string, unknown>).HTMLElement = class {};
const {
  ImpModelsQuotaView,
  MODELS_QUOTA_PARAMS_SCHEMA,
  MODELS_QUOTA_PILL_ID,
  MODELS_QUOTA_PILL_MANIFEST,
  MODELS_QUOTA_VIEW_ID,
  MODELS_QUOTA_VIEW_MANIFEST,
  buildChromeSummaryQuotaSnapshot,
  createHttpQuotaTransport,
  createModelsQuotaController,
  formatDialPctNumber,
  formatQuotaRoute,
  mergeBucketHistoryDetails,
  parseQuotaParams,
  parseQuotaRoute,
  registerModelsWidgets,
} = await import('../index.ts');
const { createWidgetRegistry, validateWidgetManifest } = await import('../../../../clients/web/core/dist/widgets.js');
const { validateJsonSchema } = await import('../../../../clients/web/core/dist/dispatch.js');
const { signal } = await import('../../../../clients/web/core/dist/reactive.js');

const NOW = 1_800_000_000_000;
const MIN = 60_000;
const HR = 3_600_000;

/** Builds a strict canonical `QuotaProfile` wire row (`constraints: [...]`) matching `impromptu_turn::quota_contract`. */
function mkProfile(row: Record<string, unknown>): Record<string, unknown> {
  if (Array.isArray(row['constraints'])) return row;
  const metaRaw = row['meta'];
  let meta: Record<string, unknown> = {};
  if (typeof metaRaw === 'string' && metaRaw.length > 0) {
    try {
      const parsed = JSON.parse(metaRaw);
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) meta = { ...parsed };
    } catch {
      return row;
    }
  } else if (metaRaw && typeof metaRaw === 'object' && !Array.isArray(metaRaw)) {
    meta = { ...(metaRaw as Record<string, unknown>) };
  }
  const asOf =
    typeof row['updated_ms'] === 'number' && Number.isFinite(row['updated_ms'])
      ? Math.trunc(row['updated_ms'])
      : NOW;
  const constraints: Record<string, unknown>[] = [];
  const winStr = typeof row['window'] === 'string' ? row['window'] : '';
  const winMsMap: Record<string, number> = {
    '1s': 1_000, '1m': 60_000, '5m': 300_000, '15m': 900_000,
    '1h': HR, '4h': 4 * HR, '5h': 5 * HR, '6h': 6 * HR,
    '20h': 20 * HR, '24h': 24 * HR, '7d': 7 * 24 * HR, '30d': 30 * 24 * HR,
  };
  const winMs = winMsMap[winStr] ?? 24 * HR;
  const cap = typeof row['capacity'] === 'number' && Number.isFinite(row['capacity']) ? row['capacity'] : null;
  const remFrac =
    typeof row['remaining_fraction'] === 'number' && Number.isFinite(row['remaining_fraction'])
      ? Math.max(0, Math.min(1, row['remaining_fraction']))
      : null;
  const usedEst =
    typeof row['used_units_est'] === 'number' && Number.isFinite(row['used_units_est']) && row['used_units_est'] >= 0
      ? row['used_units_est']
      : null;
  const remUnits =
    cap !== null && usedEst !== null ? Math.max(0, cap - usedEst) : cap !== null && remFrac !== null ? cap * remFrac : null;
  const effRemFrac =
    remFrac !== null ? remFrac : cap !== null && cap > 0 && remUnits !== null ? Math.max(0, Math.min(1, remUnits / cap)) : null;
  const unit = typeof row['capacity_unit'] === 'string' && row['capacity_unit'] ? row['capacity_unit'] : 'requests';
  const resetMs =
    typeof row['reset_time_ms'] === 'number' && Number.isFinite(row['reset_time_ms']) && row['reset_time_ms'] > 0
      ? Math.trunc(row['reset_time_ms'])
      : null;
  const burn =
    typeof row['burn_pct_per_hr'] === 'number' && Number.isFinite(row['burn_pct_per_hr'])
      ? row['burn_pct_per_hr']
      : null;
  const noLimit = row['no_limit'] === true || meta['regime'] === 'unmetered';
  const gr = meta['guardrail'] as Record<string, unknown> | undefined;
  const rpmLimit =
    typeof meta['rpmLimit'] === 'number' ? meta['rpmLimit'] : typeof meta['rpm_limit'] === 'number' ? meta['rpm_limit'] : null;
  const tpmLimit =
    typeof meta['tpmLimit'] === 'number' ? meta['tpmLimit'] : typeof meta['tpm_limit'] === 'number' ? meta['tpm_limit'] : null;
  const utilPct =
    typeof meta['utilizationPct15m'] === 'number'
      ? meta['utilizationPct15m']
      : typeof meta['utilization_pct_15m'] === 'number'
        ? meta['utilization_pct_15m']
        : null;

  if (noLimit) {
    constraints.push({ kind: 'unmetered', id: 'unmetered', reason: 'local_hardware' });
  } else if (gr && typeof gr === 'object') {
    const grTs = typeof gr['updatedMs'] === 'number' ? Math.trunc(gr['updatedMs']) : asOf;
    const unavail = { origin: 'unavailable', reason: 'provider_does_not_report' };
    const dims = (gr['dims'] && typeof gr['dims'] === 'object' ? gr['dims'] : {}) as Record<string, Record<string, unknown>>;
    const axes: Record<string, unknown>[] = [];
    for (const axName of ['qps', 'input_tps', 'uncached_input_tps', 'output_tps', 'weighted_tps']) {
      const d = dims[axName];
      if (!d || typeof d !== 'object') continue;
      const mine = typeof d['mine'] === 'number' && Number.isFinite(d['mine']) ? d['mine'] : null;
      const pool = typeof d['pool'] === 'number' && Number.isFinite(d['pool']) ? d['pool'] : null;
      const sf = typeof d['shareFraction'] === 'number' && Number.isFinite(d['shareFraction']) ? d['shareFraction'] : null;
      const mf = typeof d['minFloor'] === 'number' && Number.isFinite(d['minFloor']) ? d['minFloor'] : null;
      axes.push({
        axis: axName,
        local_mine: unavail,
        account_mine: mine !== null ? { origin: 'reported', value: mine, as_of_ms: grTs } : unavail,
        pool_total: pool !== null ? { origin: 'reported', value: pool, as_of_ms: grTs } : unavail,
        share:
          mine !== null && pool !== null && pool > 0
            ? { origin: 'reported', value: mine / pool, as_of_ms: grTs }
            : unavail,
        ...(sf !== null ? { limit_share: sf } : {}),
        ...(mf !== null ? { min_floor: mf } : {}),
      });
    }
    if (Array.isArray(gr['sourceLinks']) && !meta['source_links']) meta['source_links'] = gr['sourceLinks'];
    if (Array.isArray(gr['series24h']) && !meta['series24h']) meta['series24h'] = gr['series24h'];
    if (gr['windows'] && typeof gr['windows'] === 'object' && !meta['windows']) meta['windows'] = gr['windows'];
    if (gr['health'] && typeof gr['health'] === 'object' && !meta['guardrailHealth']) meta['guardrailHealth'] = gr['health'];
    if (typeof gr['slotId'] === 'string' && !meta['slot_id']) meta['slot_id'] = gr['slotId'];
    const grSampleTs = typeof gr['sampleTsMs'] === 'number' ? Math.trunc(gr['sampleTsMs']) : grTs;
    constraints.push({
      kind: 'shared_pool_guardrail',
      id: 'guardrail',
      window_ms: 300_000,
      require_overload: gr['requireOverload'] !== false,
      endpoint_overloaded: gr['endpointOverloaded'] === true,
      volume_floor_met: gr['volumeFloorMet'] === true,
      would_trigger: gr['wouldTrigger'] === true,
      sample_ts_ms: grSampleTs,
      ...(typeof gr['clampHours'] === 'number' ? { clamp_hours: gr['clampHours'] } : {}),
      completeness: 'upstream_only',
      axes,
    });
  } else if (rpmLimit !== null || tpmLimit !== null || unit === 'rpm' || unit === 'tpm' || unit === 'qpm' || meta['regime'] === 'rate_ceiling') {
    const axes: Record<string, unknown>[] = [];
    const remRatio = utilPct !== null ? Math.max(0, Math.min(1, 1 - utilPct / 100)) : remFrac;
    if (rpmLimit !== null && rpmLimit > 0) {
      axes.push({
        unit: 'rpm',
        limit: rpmLimit,
        ...(remRatio !== null ? { remaining: rpmLimit * remRatio } : {}),
        ...(resetMs !== null ? { reset_at_ms: resetMs } : {}),
      });
    }
    if (tpmLimit !== null && tpmLimit > 0) {
      axes.push({
        unit: 'tpm',
        limit: tpmLimit,
        ...(remRatio !== null ? { remaining: tpmLimit * remRatio } : {}),
        ...(resetMs !== null ? { reset_at_ms: resetMs } : {}),
      });
    }
    if (axes.length === 0 && cap !== null && cap > 0) {
      axes.push({
        unit: unit === 'rpm' || unit === 'tpm' || unit === 'qpm' ? unit : 'rpm',
        limit: cap,
        ...(remRatio !== null ? { remaining: cap * remRatio } : {}),
        ...(resetMs !== null ? { reset_at_ms: resetMs } : {}),
      });
    }
    constraints.push({
      kind: 'rate_limit',
      id: 'rate',
      window_ms: winStr ? winMs : 60_000,
      source: 'provider_api',
      axes,
    });
  } else if (effRemFrac !== null || remUnits !== null || cap !== null || resetMs !== null || burn !== null) {
    constraints.push({
      kind: 'rolling_budget',
      id: 'primary',
      window_ms: winMs,
      unit,
      ...(effRemFrac !== null ? { remaining_fraction: effRemFrac } : {}),
      ...(cap !== null ? { limit_units: cap } : {}),
      ...(remUnits !== null ? { remaining_units: remUnits } : {}),
      ...(usedEst !== null ? { used_units: usedEst } : {}),
      ...(resetMs !== null ? { reset_at_ms: resetMs } : {}),
      ...(burn !== null ? { burn_pct_per_hr: burn } : {}),
    });
  }

  const staleAfter =
    typeof row['stale_after_ms'] === 'number'
      ? row['stale_after_ms']
      : typeof meta['staleAfterMs'] === 'number'
        ? meta['staleAfterMs']
        : typeof meta['stale_after_ms'] === 'number'
          ? meta['stale_after_ms']
          : undefined;
  const poolKind = row['pool_kind'] ?? meta['poolKind'] ?? meta['pool_kind'] ?? (gr ? 'slot' : 'model');
  const circuitOpen =
    row['circuit_open_until_ms'] ??
    (typeof meta['circuitOpenUntilMs'] === 'number'
      ? meta['circuitOpenUntilMs']
      : meta['circuitOpen'] === true
        ? asOf + 10 * MIN
        : undefined);
  const cap429 = typeof meta['capacity429Pct1h'] === 'number' ? meta['capacity429Pct1h'] : undefined;
  const uq429 = typeof meta['userQuota429Count1h'] === 'number' ? meta['userQuota429Count1h'] : undefined;
  const uq429Pct = typeof meta['userQuota429Pct1h'] === 'number' ? meta['userQuota429Pct1h'] : undefined;
  const tracked429 =
    typeof row['errors_429_tracked'] === 'boolean'
      ? row['errors_429_tracked']
      : typeof meta['errors429Tracked'] === 'boolean'
        ? meta['errors429Tracked']
        : typeof meta['errors_429_tracked'] === 'boolean'
          ? meta['errors_429_tracked']
          : uq429 !== undefined;
  const healthSignals =
    cap429 !== undefined || uq429 !== undefined || uq429Pct !== undefined
      ? {
          errors_429:
            uq429 !== undefined
              ? { origin: 'reported', value: uq429, as_of_ms: asOf }
              : { origin: 'unavailable', reason: tracked429 ? 'no_requests' : 'transcript_omits_429_retries' },
          latency_p50_ms: { origin: 'unavailable', reason: 'timing_not_recorded' },
          errors_429_tracked: tracked429,
          ...(cap429 !== undefined ? { capacity_429_pct_1h: cap429 } : {}),
          ...(uq429 !== undefined ? { user_quota_429_count_1h: uq429 } : {}),
          ...(uq429Pct !== undefined ? { user_quota_429_pct_1h: uq429Pct } : {}),
        }
      : undefined;
  delete meta['regime'];
  delete meta['guardrail'];
  const bk = String(row['bucket_key'] ?? '');
  const out: Record<string, unknown> = {
    ...row,
    bucket_key: bk,
    provider: row['provider'] ?? (bk.split(':')[0] || 'unknown'),
    pool_kind: poolKind,
    sharing_scope: row['sharing_scope'] ?? (poolKind === 'slot' ? 'shared_pool' : 'isolated'),
    errors_429_tracked: tracked429,
    constraints,
    ...(staleAfter !== undefined ? { stale_after_ms: staleAfter } : {}),
    ...(circuitOpen !== undefined ? { circuit_open_until_ms: circuitOpen } : {}),
    ...(healthSignals !== undefined ? { health_signals: healthSignals } : {}),
  };
  for (const k of ['remaining_fraction', 'remaining_units_est', 'used_units_est', 'capacity', 'capacity_unit', 'reset_time_ms', 'burn_pct_per_hr', 'no_limit', 'window']) {
    delete out[k];
  }
  if (Object.keys(meta).length > 0) out['meta'] = meta;
  else if (typeof metaRaw !== 'string') delete out['meta'];
  return out;
}

function evaluateQuotaRisk(input: Record<string, unknown>, opts?: Record<string, unknown>) {
  const next = { ...input };
  if (Array.isArray(next['profiles'])) {
    next['profiles'] = (next['profiles'] as Record<string, unknown>[]).map((r) =>
      r && typeof r === 'object' && !('fields' in r) ? mkProfile(r) : r,
    );
  }
  return rawEvaluateQuotaRisk(next, opts);
}

function makeGuardrail(overrides = {}) {
  return {
    slotId: 'slot-alpha',
    updatedMs: NOW - 2 * MIN,
    requireOverload: true,
    endpointOverloaded: false,
    volumeFloorMet: true,
    wouldTrigger: false,
    dims: {
      qps: { mine: 0.4, pool: 20, minFloor: 0.5, shareFraction: 0.1, effectiveCeiling: 2.0, proximity: 0.2 },
      input_tps: { mine: 8000, pool: 100000, minFloor: 2000, shareFraction: 0.1, effectiveCeiling: 10000, proximity: 0.8 },
      output_tps: { mine: 600, pool: 40000, minFloor: 500, shareFraction: 0.1, effectiveCeiling: 4000, proximity: 0.15 },
    },
    sourceLinks: [{ label: 'Telemetry console', url: 'https://metrics.example.org/slots/alpha' }],
    ...overrides,
  };
}

describe('Edge case 1: all 5 regimes, numeric clamping, sparse/missing fields & scope detection', () => {
  it('clamps fractions/percents and rejects NaN, Infinity, and non-numbers', () => {
    assert.equal(cleanUnitFraction(-0.25), 0);
    assert.equal(cleanUnitFraction(0), 0);
    assert.equal(cleanUnitFraction(0.42), 0.42);
    assert.equal(cleanUnitFraction(1.75), 1);
    assert.equal(cleanUnitFraction(Number.NaN), null);
    assert.equal(cleanUnitFraction(Number.POSITIVE_INFINITY), null);
    assert.equal(cleanUnitFraction(Number.NEGATIVE_INFINITY), null);
    assert.equal(cleanUnitFraction('0.5'), null);
    assert.equal(cleanUnitFraction(null), null);

    assert.equal(cleanPercent(-5), 0);
    assert.equal(cleanPercent(140), 100);
    assert.equal(cleanPercent(Number.NaN), null);
  });

  it('classifies windowed_pool, shared_guardrail, rate_ceiling, unmetered, and unknown without fake 0%', () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'alpha:pro',
            display_name: 'Alpha Pro',
            provider: 'alpha',
            sharing_scope: 'shared_user',
            remaining_fraction: 0.64,
            capacity: 1000,
            capacity_unit: 'requests',
            reset_time_ms: NOW + 3 * HR,
            updated_ms: NOW - 2 * MIN,
          },
          {
            bucket_key: 'slot:alpha',
            display_name: 'Shared Slot Alpha',
            provider: 'beta',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - 2 * MIN,
            meta: JSON.stringify({ regime: 'shared_guardrail', poolKind: 'slot', guardrail: makeGuardrail({
              dims: {
                qps: { mine: 0.2, pool: 20, minFloor: 0.5, shareFraction: 0.1, effectiveCeiling: 2.0, proximity: 0.1 },
                input_tps: { mine: 3000, pool: 100000, minFloor: 2000, shareFraction: 0.1, effectiveCeiling: 10000, proximity: 0.3 },
                output_tps: { mine: 400, pool: 40000, minFloor: 500, shareFraction: 0.1, effectiveCeiling: 4000, proximity: 0.1 },
              },
            }) }),
          },
          {
            bucket_key: 'gamma:rpm',
            display_name: 'Gamma Standard',
            provider: 'gamma',
            window: '1m',
            capacity_unit: 'rpm',
            updated_ms: NOW - MIN,
            meta: JSON.stringify({ rpmLimit: 1000, tpmLimit: 2000000, utilizationPct15m: 35 }),
          },
          {
            bucket_key: 'local:unlimited',
            display_name: 'Local Unlimited',
            provider: 'local',
            no_limit: true,
            remaining_fraction: 0.0,
            reset_time_ms: NOW + HR,
            burn_pct_per_hr: 50,
            updated_ms: NOW - MIN,
          },
          {
            bucket_key: 'delta:mystery',
            display_name: 'Delta Unreported',
            provider: 'delta',
            remaining_fraction: null,
            reset_time_ms: null,
            capacity: null,
            updated_ms: NOW - MIN,
          },
        ],
      },
      { nowMs: NOW },
    );

    const byKey = new Map(snap.visibleBuckets.map((b) => [b.bucketKey, b]));
    assert.equal(byKey.get('alpha:pro').constraints[0]?.kind, 'rolling_budget');
    assert.equal(byKey.get('alpha:pro').remainingPct, 64);
    assert.equal(byKey.get('alpha:pro').health, 'ok');

    assert.equal(byKey.get('slot:alpha').constraints[0]?.kind, 'shared_pool_guardrail');
    assert.equal(byKey.get('slot:alpha').poolKind, 'slot');
    assert.equal(byKey.get('slot:alpha').scopeCategory, 'shared-slot');
    assert.equal(byKey.get('slot:alpha').health, 'ok');

    assert.equal(byKey.get('gamma:rpm').constraints[0]?.kind, 'rate_limit');
    assert.equal(byKey.get('gamma:rpm').health, 'ok');
    assert.match(byKey.get('gamma:rpm').remainingText, /65% headroom/);

    const unm = byKey.get('local:unlimited');
    assert.equal(unm.constraints[0]?.kind, 'unmetered');
    assert.equal(unm.health, 'unmetered');
    assert.equal(unm.remainingFraction, null);
    assert.equal(unm.resetTimeMs, null);
    assert.equal(unm.burnPctPerHr, null);
    assert.equal(unm.remainingText, 'Unmetered');
    assert.equal(unm.topbarEligible, false);

    const unk = byKey.get('delta:mystery');
    assert.equal(unk.constraints.length, 0);
    assert.equal(unk.remainingFraction, null);
    assert.equal(unk.remainingText, '—');
    assert.equal(unk.resetText, '—');
    assert.equal(unk.errors429Text, '—');
    assert.equal(unk.topbarEligible, false);

    // Quota exposes only the shared-slot scope; topbar stays quiet 'ok' with zero glyph.
    assert.deepEqual(snap.scopes.availableFilters, ['shared-slot']);
    assert.equal(snap.pill.severity, 'ok');
    assert.equal(snap.pill.marker, 'none');
    assert.equal(snap.pill.glyph, undefined);
    assert.equal(snap.kpi.constrainedCount, 0);
    assert.equal(snap.kpi.lowestRemainingPct, 64);
    assert.equal(snap.kpi.verified429Count1h, null);
  });

  it('always exposes only the shared-slot scope even for single-scope workspaces', () => {
    const single = evaluateQuotaRisk(
      { profiles: [{ bucket_key: 'a:one', provider: 'a', remaining_fraction: 0.9, updated_ms: NOW - MIN }] },
      { nowMs: NOW },
    );
    assert.deepEqual(single.scopes.availableFilters, ['shared-slot']);
  });
});

describe('Edge case 2: reset boundary rollover (reset_time_ms <= now_ms)', () => {
  it('marks pre-reset exhausted sample as stale/awaiting refresh instead of 0% exhausted', () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'alpha:expired',
            display_name: 'Alpha Expired',
            provider: 'alpha',
            remaining_fraction: 0.0,
            reset_time_ms: NOW - 30_000,
            updated_ms: NOW - 2 * MIN,
          },
        ],
      },
      { nowMs: NOW },
    );
    const b = snap.visibleBuckets[0];
    assert.equal(b.windowExpired, true);
    assert.equal(b.health, 'stale');
    assert.equal(b.severity, 'stale');
    assert.equal(b.remainingFraction, null);
    assert.equal(b.remainingPct, null);
    assert.equal(b.resetInMs, null);
    assert.equal(b.remainingText, RESET_PASSED_LABEL);
    assert.equal(b.resetText, 'Reset passed');
    assert.equal(snap.pill.severity, 'stale');
    assert.equal(snap.pill.marker, 'ring');
    assert.equal(snap.kpi.constrainedCount, 0);
    assert.equal(snap.kpi.lowestRemainingPct, null);
    assert.equal(snap.kpi.lowestDetail, RESET_PASSED_LABEL);
  });
});

describe('Edge case 3: freshness SLAs (default 15m, coarse 45m) & stale escalation gating', () => {
  it('enforces default 15m and per-bucket 45m staleAfterMs boundaries accurately', () => {
    assert.equal(DEFAULT_QUOTA_STALE_AFTER_MS, 900_000);
    assert.equal(COARSE_QUOTA_STALE_AFTER_MS, 2_700_000);
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'a:exact',
            display_name: 'Exact 15m',
            provider: 'a',
            remaining_fraction: 0.8,
            updated_ms: NOW - DEFAULT_QUOTA_STALE_AFTER_MS,
          },
          {
            bucket_key: 'a:over',
            display_name: 'Over 15m',
            provider: 'a',
            remaining_fraction: 0.8,
            updated_ms: NOW - DEFAULT_QUOTA_STALE_AFTER_MS - 1,
          },
          {
            bucket_key: 'b:coarse-fresh',
            display_name: 'Coarse 30m',
            provider: 'b',
            remaining_fraction: 0.7,
            updated_ms: NOW - 30 * MIN,
            meta: { staleAfterMs: COARSE_QUOTA_STALE_AFTER_MS },
          },
          {
            bucket_key: 'b:coarse-stale',
            display_name: 'Coarse 50m',
            provider: 'b',
            remaining_fraction: 0.7,
            updated_ms: NOW - 50 * MIN,
            meta: { staleAfterMs: COARSE_QUOTA_STALE_AFTER_MS },
          },
        ],
        models: [
          { id: 'a:m1', provider: 'a', bucket_id: 'a:exact', is_default: true },
          { id: 'a:m2', provider: 'a', bucket_id: 'a:over', meta: { in_config: true } },
          { id: 'b:m3', provider: 'b', bucket_id: 'b:coarse-fresh', meta: { in_config: true } },
          { id: 'b:m4', provider: 'b', bucket_id: 'b:coarse-stale', meta: { in_config: true } },
        ],
      },
      { nowMs: NOW },
    );
    const byKey = new Map(snap.visibleBuckets.map((b) => [b.bucketKey, b]));
    assert.equal(byKey.get('a:exact').isStale, false);
    assert.equal(byKey.get('a:over').isStale, true);
    assert.equal(byKey.get('a:over').health, 'stale');
    assert.equal(byKey.get('b:coarse-fresh').isStale, false);
    assert.equal(byKey.get('b:coarse-stale').isStale, true);

    assert.equal(snap.kpi.freshPools, 2);
    assert.equal(snap.kpi.stalePools, 2);
    assert.equal(snap.kpi.freshnessCompleteness, 'stale');
    assert.equal(snap.kpi.freshnessValue, '2 / 4');
    // Default pool is fresh & ok, so non-default stale pool does not cry wolf in topbar.
    assert.equal(snap.pill.severity, 'ok');
    assert.equal(snap.pill.hasStale, true);
  });

  it('suppresses burn-only escalation when stale, while keeping hard <=10% danger', () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'a:stale-burn',
            provider: 'a',
            remaining_fraction: 0.45,
            burn_pct_per_hr: 20,
            reset_time_ms: NOW + 3 * HR,
            updated_ms: NOW - 25 * MIN,
          },
          {
            bucket_key: 'a:stale-low',
            provider: 'a',
            remaining_fraction: 0.06,
            reset_time_ms: NOW + 3 * HR,
            updated_ms: NOW - 25 * MIN,
          },
        ],
      },
      { nowMs: NOW },
    );
    const byKey = new Map(snap.visibleBuckets.map((b) => [b.bucketKey, b]));
    assert.equal(byKey.get('a:stale-burn').health, 'stale');
    assert.equal(byKey.get('a:stale-low').health, 'danger');
    assert.equal(snap.pill.severity, 'danger');
    assert.equal(snap.pill.marker, 'dot');
  });
});

describe('Edge case 4: 1h burn-rate gating & pre-reset discard', () => {
  it('suppresses burn rate with <2 samples, <10m span, <1% drop, and drops pre-reset samples', () => {
    assert.equal(computeBurnPctPerHr1h([], NOW), null);
    assert.equal(computeBurnPctPerHr1h([{ bucket_key: 'k', ts_ms: NOW - 15 * MIN, remaining_fraction: 0.8 }], NOW), null);
    // Only 5m span (< 10m minimum)
    assert.equal(
      computeBurnPctPerHr1h(
        [
          { bucket_key: 'k', ts_ms: NOW - 5 * MIN, remaining_fraction: 0.8 },
          { bucket_key: 'k', ts_ms: NOW, remaining_fraction: 0.7 },
        ],
        NOW,
      ),
      null,
    );
    // Only 0.5% drop (< 1% minimum)
    assert.equal(
      computeBurnPctPerHr1h(
        [
          { bucket_key: 'k', ts_ms: NOW - 30 * MIN, remaining_fraction: 0.8 },
          { bucket_key: 'k', ts_ms: NOW, remaining_fraction: 0.795 },
        ],
        NOW,
      ),
      null,
    );
    // Valid 30m 10% drop -> 20%/h
    assert.equal(
      computeBurnPctPerHr1h(
        [
          { bucket_key: 'k', ts_ms: NOW - 30 * MIN, remaining_fraction: 0.8 },
          { bucket_key: 'k', ts_ms: NOW, remaining_fraction: 0.7 },
        ],
        NOW,
      ),
      20,
    );
    // Reset jump mid-hour discards pre-reset drop (0.1 -> 1.0 -> 0.94 over 30m = 12%/h)
    assert.equal(
      computeBurnPctPerHr1h(
        [
          { bucket_key: 'k', ts_ms: NOW - 50 * MIN, remaining_fraction: 0.1 },
          { bucket_key: 'k', ts_ms: NOW - 30 * MIN, remaining_fraction: 1.0 },
          { bucket_key: 'k', ts_ms: NOW, remaining_fraction: 0.94 },
        ],
        NOW,
      ),
      12,
    );
  });

  it('escalates windowed_pool to warn/danger on verified depletion before reset', () => {
    const warnSnap = evaluateQuotaRisk(
      {
        profiles: [
          { bucket_key: 'a:burn', provider: 'a', remaining_fraction: 0.4, reset_time_ms: NOW + 3 * HR, updated_ms: NOW - MIN },
        ],
        snapshots: [
          { bucket_key: 'a:burn', ts_ms: NOW - 30 * MIN, remaining_fraction: 0.5 },
          { bucket_key: 'a:burn', ts_ms: NOW - MIN, remaining_fraction: 0.4 },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(warnSnap.visibleBuckets[0].health, 'warn');
    assert.equal(warnSnap.pill.marker, 'triangle');

    const dangerSnap = evaluateQuotaRisk(
      {
        profiles: [
          { bucket_key: 'a:fast', provider: 'a', remaining_fraction: 0.15, reset_time_ms: NOW + 4 * HR, updated_ms: NOW - MIN },
        ],
        snapshots: [
          { bucket_key: 'a:fast', ts_ms: NOW - 30 * MIN, remaining_fraction: 0.3 },
          { bucket_key: 'a:fast', ts_ms: NOW - MIN, remaining_fraction: 0.15 },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(dangerSnap.visibleBuckets[0].health, 'danger');
    assert.equal(dangerSnap.pill.marker, 'dot');
  });
});

describe('Edge case 5: anti-flicker hysteresis across updates & immediate reset clearing', () => {
  it('holds danger until >=12% and warn until >=28%, and clears immediately on new reset window', () => {
    const reset1 = NOW + 2 * HR;
    const mk = (frac, reset = reset1, prev) =>
      evaluateQuotaRisk(
        { profiles: [{ bucket_key: 'a:osc', provider: 'a', remaining_fraction: frac, reset_time_ms: reset, updated_ms: NOW }] },
        { nowMs: NOW, previous: prev },
      );

    const s1 = mk(0.095);
    assert.equal(s1.pill.severity, 'danger');
    // 10.8% (< 12%) stays danger
    const s2 = mk(0.108, reset1, s1.hysteresis);
    assert.equal(s2.pill.severity, 'danger');
    // 14% (>= 12%, < 28%) steps to warn
    const s3 = mk(0.14, reset1, s2.hysteresis);
    assert.equal(s3.pill.severity, 'warn');
    // 26.5% (> 25% entry, < 28% exit) stays warn
    const s4 = mk(0.265, reset1, s3.hysteresis);
    assert.equal(s4.pill.severity, 'warn');
    // 28.5% (>= 28%) clears to ok
    const s5 = mk(0.285, reset1, s4.hysteresis);
    assert.equal(s5.pill.severity, 'ok');

    // Reset boundary jump clears hysteresis immediately even at 26.5%
    const sWarn = mk(0.22);
    assert.equal(sWarn.pill.severity, 'warn');
    const sAfterReset = mk(0.265, reset1 + 5 * HR, sWarn.hysteresis);
    assert.equal(sAfterReset.pill.severity, 'ok');
  });
});

describe('Edge case 6: verified user-quota 429s vs untracked sources vs capacity 429s', () => {
  it('never fabricates 0 for untracked sources and never conflates capacity429Pct1h into user 429s', () => {
    const untracked = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'a:untracked',
            provider: 'a',
            remaining_fraction: 0.75,
            updated_ms: NOW - MIN,
            meta: { errors429Tracked: false, capacity429Pct1h: 18.4 },
          },
          {
            bucket_key: 'b:omitted',
            provider: 'b',
            remaining_fraction: 0.85,
            updated_ms: NOW - MIN,
          },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(untracked.kpi.verified429Count1h, null);
    assert.equal(untracked.kpi.errors429Completeness, 'unknown');
    assert.equal(untracked.kpi.capacity429Pools, 1);
    assert.equal(untracked.visibleBuckets[0].errors429Text, '—');
    assert.match(untracked.visibleBuckets[0].capacity429Text, /Capacity 429: 18\.4%/);
    assert.equal(untracked.pill.severity, 'ok');
    assert.ok(UNTRACKED_429_HINT.includes('not tracked'));

    // Partial tracking (1 tracked with 4 user-quota 429s / 8.0%, 1 untracked)
    const partial = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'a:tracked',
            provider: 'a',
            remaining_fraction: 0.8,
            updated_ms: NOW - MIN,
            meta: { errors429Tracked: true, userQuota429Count1h: 4, userQuota429Pct1h: 8.0 },
          },
          {
            bucket_key: 'b:untracked',
            provider: 'b',
            remaining_fraction: 0.9,
            updated_ms: NOW - MIN,
            meta: { errors429Tracked: false },
          },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(partial.kpi.verified429Count1h, 4);
    assert.equal(partial.kpi.errors429Completeness, 'partial');
    assert.equal(partial.visibleBuckets[0].health, 'danger');
    assert.equal(partial.visibleBuckets[0].errors429Text, '4 (8.0%)');
    assert.equal(partial.visibleBuckets[1].errors429Text, '—');
  });
});

describe('Edge case 7: shared-slot guardrails, floor protection & idle pool overload', () => {
  it('distinguishes tripped, approaching, floor-protected, and 0%-yours pool overload', () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:tripped',
            display_name: 'Slot Tripped',
            provider: 'beta',
            updated_ms: NOW - MIN,
            meta: { guardrail: makeGuardrail({ slotId: 'slot-tripped', wouldTrigger: true, endpointOverloaded: true, clampHours: 2 }) },
          },
          {
            bucket_key: 'slot:approaching',
            display_name: 'Slot Approaching',
            provider: 'beta',
            updated_ms: NOW - MIN,
            meta: { guardrail: makeGuardrail({ slotId: 'slot-approaching' }) },
          },
          {
            bucket_key: 'slot:floor',
            display_name: 'Slot Floor Protected',
            provider: 'beta',
            updated_ms: NOW - MIN,
            meta: {
              guardrail: makeGuardrail({
                slotId: 'slot-floor',
                dims: {
                  // User is 100% of tiny pool (mine=0.2, pool=0.2), protected by minFloor=1.0 -> ceiling=1.0, prox=0.2
                  qps: { mine: 0.2, pool: 0.2, minFloor: 1.0, shareFraction: 0.1, effectiveCeiling: 1.0, proximity: 0.2 },
                  input_tps: { mine: 500, pool: 500, minFloor: 5000, shareFraction: 0.1, effectiveCeiling: 5000, proximity: 0.1 },
                  output_tps: { mine: 100, pool: 100, minFloor: 1000, shareFraction: 0.1, effectiveCeiling: 1000, proximity: 0.1 },
                },
              }),
            },
          },
          {
            bucket_key: 'slot:idle-overload',
            display_name: 'Slot Idle Overload',
            provider: 'beta',
            updated_ms: NOW - MIN,
            meta: {
              guardrail: makeGuardrail({
                slotId: 'slot-idle',
                endpointOverloaded: true,
                wouldTrigger: false,
                dims: {
                  qps: { mine: 0, pool: 80, minFloor: 0.5, shareFraction: 0.1, effectiveCeiling: 8, proximity: 0 },
                  input_tps: { mine: 0, pool: 500000, minFloor: 2000, shareFraction: 0.1, effectiveCeiling: 50000, proximity: 0 },
                  output_tps: { mine: 0, pool: 100000, minFloor: 500, shareFraction: 0.1, effectiveCeiling: 10000, proximity: 0 },
                },
              }),
            },
          },
        ],
      },
      { nowMs: NOW },
    );

    const byKey = new Map(snap.visibleBuckets.map((b) => [b.bucketKey, b]));
    assert.equal(byKey.get('slot:tripped').health, 'blocked');
    assert.equal(snap.visibleBuckets[0].bucketKey, 'slot:tripped');
    assert.equal(snap.pill.health, 'blocked');
    assert.equal(snap.pill.marker, 'blocked');

    assert.equal(byKey.get('slot:approaching').health, 'warn');
    assert.equal(byKey.get('slot:approaching').dominantDim, 'input_tps');

    assert.equal(byKey.get('slot:floor').health, 'ok');
    assert.equal(byKey.get('slot:floor').floorProtected, true);
    assert.match(byKey.get('slot:floor').remainingText, /floor/);

    const idle = byKey.get('slot:idle-overload');
    assert.equal(idle.health, 'ok');
    assert.equal(idle.poolOverloadIdle, true);
    assert.equal(idle.guardrailText, 'Pool errors (0% yours)');
    assert.equal(idle.topbarEligible, false);

    // Idle overloaded slot alone never lights up the topbar pill.
    const idleOnly = evaluateQuotaRisk(
      { profiles: [{ bucket_key: 'slot:idle-overload', provider: 'beta', updated_ms: NOW - MIN, meta: { guardrail: idle.guardrail } }] },
      { nowMs: NOW },
    );
    assert.equal(idleOnly.pill.severity, 'ok');
    assert.equal(idleOnly.pill.marker, 'none');
  });
});

describe('Edge case 8: hidden pools, disabled providers & circuit-open fallback suppression', () => {
  it('excludes hidden and disabled/idle pools from topbar and suppresses unpinned circuitOpen with healthy sibling fallback', () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'a:hidden-zero',
            display_name: 'Hidden Exhausted',
            provider: 'a',
            remaining_fraction: 0.0,
            updated_ms: NOW - MIN,
            meta: { hidden: true },
          },
          {
            bucket_key: 'disabled:zero',
            display_name: 'Disabled Exhausted',
            provider: 'disabled-prov',
            remaining_fraction: 0.0,
            updated_ms: NOW - MIN,
          },
          {
            bucket_key: 'a:unused-zero',
            display_name: 'Unused Exhausted',
            provider: 'a',
            remaining_fraction: 0.0,
            updated_ms: NOW - MIN,
          },
          {
            bucket_key: 'a:circuit-sec',
            display_name: 'Secondary Circuit Open',
            provider: 'a',
            rollup_group: 'tier-pro',
            remaining_fraction: 0.5,
            updated_ms: NOW - MIN,
            meta: { circuitOpenUntilMs: NOW + 10 * MIN },
          },
          {
            bucket_key: 'a:fallback-ok',
            display_name: 'Healthy Fallback',
            provider: 'a',
            rollup_group: 'tier-pro',
            remaining_fraction: 0.9,
            updated_ms: NOW - MIN,
          },
        ],
        models: [
          { id: 'a:sec', provider: 'a', bucket_id: 'a:circuit-sec', meta: { in_config: true } },
          { id: 'a:fb', provider: 'a', bucket_id: 'a:fallback-ok' },
          { id: 'a:unused', provider: 'a', bucket_id: 'a:unused-zero' },
          { id: 'a:hid', provider: 'a', bucket_id: 'a:hidden-zero', is_default: true },
        ],
        routing: {
          defaultModel: 'a:fb',
          fallbacks: ['a:fb'],
          disabledProviders: ['disabled-prov'],
        },
      },
      { nowMs: NOW },
    );

    assert.equal(snap.hiddenCount, 1);
    assert.equal(snap.visibleBuckets.some((b) => b.bucketKey === 'a:hidden-zero'), false);
    assert.equal(filterQuotaBuckets(snap, { includeHidden: true }).some((r) => r.bucket.bucketKey === 'a:hidden-zero'), true);
    assert.equal(rankOmniboxModels(snap).some((r) => r.model.id === 'a:hid'), false);

    // Topbar stays quiet because hidden, disabled, unused, and fallback-covered circuitOpen are all suppressed!
    assert.equal(snap.pill.severity, 'ok');
    assert.equal(snap.pill.marker, 'none');
  });
});

describe('Edge case 9: URL scheme & JSON prototype-pollution sanitization', () => {
  it('allows strictly http(s):// without credentials or control chars, and strips prototype keys', () => {
    assert.equal(sanitizeHttpUrl('https://console.example.com/quota?tab=1'), 'https://console.example.com/quota?tab=1');
    assert.equal(sanitizeHttpUrl('http://localhost:8080/health'), 'http://localhost:8080/health');
    for (const bad of [
      'javascript:alert(1)',
      'JAVASCRIPT:alert(1)',
      '  javascript:void(0)',
      'data:text/html,<script>alert(1)</script>',
      'vbscript:msgbox(1)',
      'file:///etc/passwd',
      'blob:https://example.com/abc',
      '//evil.example.com/phish',
      '/relative/path',
      'https://user:secret@example.com/x',
      'https://example.com/\nfoo',
      'https://',
      '',
      null,
      42,
    ]) {
      assert.equal(sanitizeHttpUrl(bad), null, `expected null for ${String(bad)}`);
    }

    const links = sanitizeSourceLinks([
      { label: 'Good', url: 'https://status.example.com/a' },
      { label: 'Dup', url: 'https://status.example.com/a' },
      { label: 'XSS', url: 'javascript:alert(1)' },
      { label: '', url: 'https://status.example.com/b' },
    ]);
    assert.deepEqual(links, [{ label: 'Good', url: 'https://status.example.com/a' }]);

    const rec = parseJsonRecord('{"kind":"rolling_budget","__proto__":{"polluted":true},"constructor":1,"prototype":2}');
    assert.equal(rec.kind, 'rolling_budget');
    assert.equal(Object.hasOwn(rec, '__proto__'), false);
    assert.equal(Object.hasOwn(rec, 'constructor'), false);
    assert.equal(Object.hasOwn(rec, 'prototype'), false);
    assert.equal(({}).polluted, undefined);
    assert.deepEqual(parseJsonRecord('{broken json'), {});
  });
});

describe('Edge case 10: omnibox ranking, search tokens, conditional plot, hash routing & controller', () => {
  const mixedSnap = evaluateQuotaRisk(
    {
      profiles: [
        { bucket_key: 'p:healthy', display_name: 'Healthy Pool', provider: 'alpha', remaining_fraction: 0.88, updated_ms: NOW - MIN },
        { bucket_key: 'p:low', display_name: 'Low Pool', provider: 'alpha', remaining_fraction: 0.18, reset_time_ms: NOW + 2 * HR, updated_ms: NOW - MIN },
        { bucket_key: 'p:zero', display_name: 'Zero Pool', provider: 'beta', remaining_fraction: 0.0, reset_time_ms: NOW + HR, updated_ms: NOW - MIN },
        { bucket_key: 'slot:blocked', display_name: 'Blocked Slot', provider: 'gamma', updated_ms: NOW - MIN, meta: { guardrail: makeGuardrail({ slotId: 'slot-b', wouldTrigger: true }) } },
      ],
      models: [
        { id: 'gamma:blocked-m', display_name: 'Gamma Blocked', provider: 'gamma', bucket_id: 'slot:blocked' },
        { id: 'beta:zero-m', display_name: 'Beta Zero', provider: 'beta', bucket_id: 'p:zero' },
        { id: 'alpha:low-m', display_name: 'Alpha Low', provider: 'alpha', bucket_id: 'p:low' },
        { id: 'alpha:healthy-m', display_name: 'Alpha Healthy', provider: 'alpha', bucket_id: 'p:healthy' },
        { id: 'alpha:cooldown-m', display_name: 'Alpha Cooldown', provider: 'alpha', bucket_id: 'p:healthy', cooldown_until: NOW + 5 * MIN },
        { id: 'beta:dead-m', display_name: 'Beta Dead', provider: 'beta', status: 'unavailable', available: false },
      ],
      routing: { defaultModel: 'alpha:healthy-m' },
    },
    { nowMs: NOW },
  );

  it('orders omnibox models strictly healthy > low > exhausted > blocked > unavailable', () => {
    const ranked = rankOmniboxModels(mixedSnap, '/model');
    assert.deepEqual(
      ranked.map((r) => r.model.id),
      [
        'alpha:healthy-m',
        'alpha:low-m',
        'beta:zero-m',
        'alpha:cooldown-m',
        'gamma:blocked-m',
        'beta:dead-m',
      ],
    );
    assert.match(ranked[0].badge, /Default · 88% left/);
    assert.match(ranked[1].badge, /Low · 18% left/);
    assert.match(ranked[2].badge, /Exhausted · 0%/);
    assert.match(ranked[3].badge, /Blocked · cooldown/);
    assert.match(ranked[4].badge, /Blocked · guardrail tripped/);
    assert.equal(ranked[5].item.disabled, true);

    const provider = createModelsOmniboxProvider(() => mixedSnap);
    assert.equal(provider.id, MODELS_OMNIBOX_PROVIDER_ID);
    assert.deepEqual(provider.triggers, ['?', '/']);
    const ac = new AbortController();
    const slashItems = provider.query({ trigger: '/', query: '', signal: ac.signal });
    assert.ok(slashItems.some((i) => i.label === '/quota'));
    assert.ok(slashItems.some((i) => i.label === '/refresh'));
    assert.ok(slashItems.some((i) => i.label === '/model alpha:healthy-m'));
    assert.equal(slashItems.some((i) => i.id.startsWith('models.bucket:')), false, '/ stays command-only (buckets fold into ?)');

    const modelOnly = provider.query({ trigger: '/', query: 'model alpha', signal: ac.signal });
    assert.ok(modelOnly.every((i) => i.label.startsWith('/model alpha:')));

    const paletteAll = provider.query({ trigger: '?', query: '', signal: ac.signal });
    assert.ok(paletteAll.some((i) => i.id === 'models.cmd:guardrails'));
    assert.ok(paletteAll.some((i) => i.id === 'models.cmd:quota'));
    assert.ok(paletteAll.some((i) => i.id.startsWith('models.bucket:')));
  });

  it('filters buckets by pool:, provider:, status:, regime:, model:, and omits plot when series are empty', () => {
    assert.equal(filterQuotaBuckets(mixedSnap, { query: 'pool:slot' }).length, 1);
    assert.equal(filterQuotaBuckets(mixedSnap, { query: 'provider:alpha status:low' })[0].bucket.bucketKey, 'p:low');
    assert.equal(filterQuotaBuckets(mixedSnap, { query: 'status:blocked' })[0].bucket.bucketKey, 'slot:blocked');
    const modelHit = filterQuotaBuckets(mixedSnap, { query: 'alpha:healthy-m' });
    assert.equal(modelHit.length, 1);
    assert.deepEqual(modelHit[0].matchedModelIds, ['alpha:healthy-m']);

    // Zero samples & zero series24h -> null plot (no fabricated points!)
    assert.equal(buildQuotaPlotSpec(mixedSnap, mixedSnap.visibleBuckets), null);

    // Real samples -> valid line plot with warn/danger threshold rules
    const withSamples = evaluateQuotaRisk(
      {
        profiles: [{ bucket_key: 'p:healthy', display_name: 'Healthy Pool', provider: 'alpha', remaining_fraction: 0.7, updated_ms: NOW }],
        snapshots: [
          { bucket_key: 'p:healthy', ts_ms: NOW - 2 * HR, remaining_fraction: 0.9 },
          { bucket_key: 'p:healthy', ts_ms: NOW - HR, remaining_fraction: 0.8 },
          { bucket_key: 'p:healthy', ts_ms: NOW, remaining_fraction: 0.7 },
        ],
      },
      { nowMs: NOW, window: '6h' },
    );
    const spec = buildQuotaPlotSpec(withSamples, withSamples.visibleBuckets);
    assert.ok(spec);
    assert.equal(spec.metric, 'remaining');
    assert.equal(spec.pointCount, 3);
  });

  it('parses and formats canonical ?view=quota routes and WidgetContext params cleanly', () => {
    assert.equal(parseQuotaRoute('?view=chat'), null);
    assert.equal(parseQuotaRoute('#/chat'), null);
    assert.deepEqual(parseQuotaRoute('?view=quota'), {});
    assert.deepEqual(
      parseQuotaRoute('?view=quota&tab=slots&window=6h&focus=slot%3Aalpha&model=beta%3Afast&q=pool%3Aslot'),
      {
        scope: 'shared-slot',
        window: '6h',
        pool: 'slot:alpha',
        model: 'beta:fast',
        query: 'pool:slot',
      },
    );
    assert.deepEqual(
      parseQuotaParams({ view: 'quota', q: 'gemini-2.5-pro', status: 'low', window: '1h' }),
      {
        window: '1h',
        query: 'gemini-2.5-pro status:low',
      },
    );
    assert.equal(formatQuotaRoute({ window: '5m' }), '?view=quota');
    assert.equal(formatQuotaRoute({ window: '6h' }), '?view=quota&window=6h');
    assert.equal(formatQuotaRoute({ window: '24h' }), '?view=quota&window=24h');
    assert.equal(
      formatQuotaRoute({ scope: 'shared-slot', window: '1h', pool: 'slot:a', query: 'gemini' }),
      '?view=quota&tab=slots&window=1h&q=gemini&focus=slot%3Aa',
    );
  });

  it('registers exact models.quota_pill, models.quota & models.omnibox.models IDs on clients/web/core/widgets', () => {
    assert.equal(MODELS_QUOTA_PILL_ID, 'models.quota_pill');
    assert.equal(MODELS_QUOTA_VIEW_ID, 'models.quota');
    assert.equal(MODELS_OMNIBOX_PROVIDER_ID, 'models.omnibox.models');

    assert.equal(validateWidgetManifest(MODELS_QUOTA_PILL_MANIFEST, 'first-party').ok, true);
    assert.equal(validateWidgetManifest(MODELS_QUOTA_VIEW_MANIFEST, 'first-party').ok, true);
    // Module-mode first-party manifests are rejected for untrusted sandboxed callers.
    assert.equal(validateWidgetManifest(MODELS_QUOTA_VIEW_MANIFEST, 'sandboxed').ok, false);

    const dummyState = {
      mutate: async () => ({}),
      local: (_s: string, _k: string, fb: unknown) => signal(fb),
    };
    const dummyTheme = signal({
      id: 'default',
      scheme: 'light' as const,
      contrast: 'normal' as const,
      density: 1,
      textScale: 1,
      motionScale: 1,
      reducedMotion: false,
      forcedColors: false,
    });
    const ac = new AbortController();
    const reg = createWidgetRegistry({ state: dummyState, theme: dummyTheme, allowFirstParty: true });
    registerModelsWidgets(reg, { signal: ac.signal });

    assert.equal(reg.has('models.quota_pill'), true);
    assert.equal(reg.has('models.quota'), true);
    assert.equal(reg.has('models.quota_detail'), true);
    assert.equal(reg.get('models.quota_pill')?.slot, 'bottom-nav');
    assert.equal(reg.get('models.quota_pill')?.order, 50);
    assert.equal(reg.get('models.quota')?.slot, 'main');
    assert.equal(reg.get('models.quota')?.order, 20);
    assert.equal(reg.get('models.quota_detail')?.slot, 'main');
    assert.equal(reg.get('models.quota_detail')?.order, 21);

    ac.abort();
    assert.equal(reg.has('models.quota_pill'), false);
    assert.equal(reg.has('models.quota'), false);
    assert.equal(reg.has('models.quota_detail'), false);
  });

  it('coordinates controller reload, refresh, reversible default switch & transient error recovery', async () => {
    let defaultModel = 'alpha:one';
    let refreshCalls = 0;
    let failNext = false;
    const seenWindows: string[] = [];

    const transport = {
      load: async (win: string) => {
        seenWindows.push(win);
        if (failNext) throw new Error('Store unavailable');
        return {
          routing: { defaultModel, fallbacks: ['alpha:two'] },
          models: [
            { id: 'alpha:one', provider: 'alpha', bucket_id: 'alpha:pool' },
            { id: 'alpha:two', provider: 'alpha', bucket_id: 'alpha:pool' },
          ],
          profiles: [
            mkProfile({
              bucket_key: 'alpha:pool',
              display_name: 'Alpha Pool',
              provider: 'alpha',
              remaining_fraction: 0.2,
              updated_ms: NOW,
            }),
          ],
          snapshots: [
            { bucket_key: 'alpha:pool', ts_ms: NOW - HR, remaining_fraction: 0.4 },
            { bucket_key: 'alpha:pool', ts_ms: NOW - 5 * MIN, remaining_fraction: 0.2 },
          ],
        };
      },
      refresh: async () => {
        refreshCalls += 1;
      },
      setDefaultModel: async (next: string) => {
        defaultModel = next;
      },
    };

    const ctl = createModelsQuotaController({ transport, now: () => NOW, notify: false });
    assert.equal(ctl.window.value, '5m');
    assert.equal(ctl.snapshot.value.windowId, '5m');
    const s1 = await ctl.reload();
    assert.deepEqual(seenWindows, ['5m']);
    assert.equal(s1.windowId, '5m');
    assert.equal(s1.pill.severity, 'warn');
    assert.equal(s1.defaultModel, 'alpha:one');

    await ctl.refresh();
    assert.equal(refreshCalls, 1);
    assert.deepEqual(seenWindows, ['5m', '5m']);

    // Explicit 6h & 24h selections persist across subsequent refresh/reload without snapping back to 5m.
    const s6h = await ctl.reload('6h');
    assert.equal(s6h.windowId, '6h');
    await ctl.refresh();
    assert.equal(ctl.window.value, '6h');
    assert.equal(ctl.snapshot.value.windowId, '6h');
    assert.equal(seenWindows.at(-1), '6h');
    const s24h = await ctl.reload('24h');
    assert.equal(s24h.windowId, '24h');
    await ctl.refresh();
    assert.equal(ctl.window.value, '24h');
    assert.equal(seenWindows.at(-1), '24h');

    // Unrecognized window values reset cleanly to 5m.
    const sBad = await ctl.reload('bogus' as never);
    assert.equal(sBad.windowId, '5m');
    assert.equal(ctl.window.value, '5m');
    assert.equal(seenWindows.at(-1), '5m');

    await ctl.setDefaultModel('alpha:two');
    assert.equal(ctl.snapshot.value.defaultModel, 'alpha:two');

    failNext = true;
    await ctl.reload('1h');
    assert.match(ctl.error.value, /Store unavailable/);
    assert.deepEqual(seenWindows.at(-1), '1h');
    // Prior loaded snapshot remains intact on transient error.
    assert.equal(ctl.snapshot.value.visibleBuckets.length, 1);
    ctl.dispose();
  });

  it('enforces shared-guardrail hysteresis, 15m rate-ceiling throttling & pinned circuit-open escalation', () => {
    const mkSlot = (prox: number, wouldTrigger: boolean) => ({
      profiles: [
        {
          bucket_key: 'slot:s1',
          display_name: 'Slot 1',
          provider: 'alpha',
          updated_ms: NOW - MIN,
          meta: {
            guardrail: {
              slotId: 's1',
              updatedMs: NOW - MIN,
              requireOverload: false,
              endpointOverloaded: false,
              volumeFloorMet: true,
              wouldTrigger,
              dims: {
                qps: { mine: prox, pool: 10, minFloor: 1, shareFraction: 0.1, effectiveCeiling: 1, proximity: prox },
                input_tps: { mine: 0.2, pool: 10, minFloor: 1, shareFraction: 0.1, effectiveCeiling: 1, proximity: 0.2 },
                output_tps: { mine: 0.2, pool: 10, minFloor: 1, shareFraction: 0.1, effectiveCeiling: 1, proximity: 0.2 },
              },
            },
          },
        },
      ],
    });
    const d1 = evaluateQuotaRisk(mkSlot(1.05, true), { nowMs: NOW });
    assert.equal(d1.pill.severity, 'danger');
    // Still >= 0.95 -> stays danger by hysteresis even after wouldTrigger drops.
    const d2 = evaluateQuotaRisk(mkSlot(0.96, false), { nowMs: NOW + MIN, previous: d1.hysteresis });
    assert.equal(d2.pill.severity, 'danger');
    // Drops to 0.78 (< 0.95 but >= 0.75) -> steps to warn, stays warn until < 0.75.
    const d3 = evaluateQuotaRisk(mkSlot(0.78, false), { nowMs: NOW + 2 * MIN, previous: d2.hysteresis });
    assert.equal(d3.pill.severity, 'warn');
    const d4 = evaluateQuotaRisk(mkSlot(0.74, false), { nowMs: NOW + 3 * MIN, previous: d3.hysteresis });
    assert.equal(d4.pill.severity, 'ok');

    // Rate-ceiling 15m throttle escalation: >= 5 req, >= 10% throttle, >= 3 429s -> danger.
    const rc = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'alpha:rpm',
            display_name: 'Alpha RPM',
            provider: 'alpha',
            updated_ms: NOW - MIN,
            meta: { rpmLimit: 60, errors429Tracked: true },
          },
        ],
        usage: [{ bucket_key: 'alpha:rpm', ts_ms: NOW - 5 * MIN, requests: 20, errors_429: 3 }],
      },
      { nowMs: NOW },
    );
    assert.equal(rc.visibleBuckets[0].constraints[0]?.kind, 'rate_limit');
    assert.equal(rc.pill.severity, 'danger');
    assert.equal(rc.visibleBuckets[0].userQuota429Count1h, 3);
    assert.equal(rc.visibleBuckets[0].userQuota429Pct1h, 15);
  });

  it('verifies plugin.toml [ui] + existing [config_schema] secret/order contract and strict DAG/CSS/TS hygiene', () => {
    const toml = readFileSync(join(PLUGIN_DIR, 'plugin.toml'), 'utf8');
    assert.match(toml, /entry\s*=\s*"ui\/dist\/index\.js"/);
    assert.match(toml, /styles\s*=\s*\["ui\/quota\.css"\]/);
    assert.match(toml, /^\[\[ui\.blocks\]\]/m);
    assert.match(toml, /^kind\s*=\s*"models\.quota_pill"/m);
    assert.match(toml, /^kind\s*=\s*"models\.quota"/m);
    assert.match(toml, /^kind\s*=\s*"models\.quota_detail"/m);
    assert.match(toml, /paradigm\s*=\s*"imp\.module@1"/);
    assert.match(toml, /providers\s*=\s*\["models\.omnibox\.models"\]/);
    assert.match(toml, /^\[\[ui\.pages\]\]/m);
    assert.match(toml, /^id\s*=\s*"quota"/m);
    assert.match(toml, /^nav_widget\s*=\s*"models\.quota_pill"/m);
    assert.match(toml, /^widget\s*=\s*"models\.quota"/m);
    assert.match(toml, /^layout\s*=\s*"split"/m);
    assert.match(toml, /^detail_widget\s*=\s*"models\.quota_detail"/m);
    assert.match(toml, /^detail_param\s*=\s*"focus"/m);
    assert.match(toml, /^persist_key\s*=\s*"models\.quota\.split"/m);
    assert.match(toml, /^\[\[ui\.pages\.aliases\]\][\s\S]*?id\s*=\s*"guardrails"/m);
    // No legacy [[widgets]] / [ui].widgets / [[ui.widgets]] and no invalid [[commands]] kinds (P1-5).
    assert.doesNotMatch(toml, /^\[\[(?:ui\.)?widgets\]\]/m);
    assert.doesNotMatch(toml, /^widgets\s*=/m);
    assert.doesNotMatch(toml, /^kind\s*=\s*"(?:navigate|action)"/m);
    // models keeps 2 groups (models, quota_guard) and gemini lives in peer packages/gemini/plugin.toml;
    // all 3 groups + config_schema sections carry ordered schema labels + secret masking on api_key.
    const geminiToml = readFileSync(join(REPO_ROOT, 'packages/gemini/plugin.toml'), 'utf8');
    const groupNames = (src: string) =>
      [...src.matchAll(/^\[\[groups\]\][ \t]*\r?\n(?:(?!\s*\[)[^\r\n]*\r?\n)*?name\s*=\s*"([^"]+)"/gm)].map((m) => m[1]);
    const modelsGroups = groupNames(toml);
    const geminiGroups = groupNames(geminiToml);
    for (const group of ['models', 'quota_guard']) {
      assert.ok(modelsGroups.includes(group), `packages/models/plugin.toml missing [[groups]] name = "${group}"`);
    }
    assert.ok(!modelsGroups.includes('gemini'), 'packages/models/plugin.toml must not bundle extracted gemini group');
    assert.ok(geminiGroups.includes('gemini'), 'packages/gemini/plugin.toml missing [[groups]] name = "gemini"');
    for (const sec of ['"x-section" = "models"', '"x-section" = "models.policy"', '"x-section" = "models.retry"', '"x-section" = "models.entries"', '"x-title" = "Quota Guard"']) {
      assert.ok(toml.includes(sec), `missing config_schema section ${sec}`);
    }
    assert.ok(!toml.includes('"x-section" = "gemini"'), 'packages/models/plugin.toml must not declare extracted gemini config_schema section');
    for (const sec of ['"x-section" = "gemini"', '"x-category" = "models"', '"x-title" = "Gemini"']) {
      assert.ok(geminiToml.includes(sec), `packages/gemini/plugin.toml missing config_schema entry ${sec}`);
    }
    assert.match(geminiToml, /^"x-order"\s*=\s*\d+/m, 'packages/gemini/plugin.toml missing config_schema x-order');
    for (const [label, src] of [
      ['packages/models/plugin.toml (models.entries)', toml],
      ['packages/gemini/plugin.toml (gemini)', geminiToml],
    ] as const) {
      const apiKeyLines = src.split('\n').filter((l) => /^api_key\s*=/.test(l.trim()));
      assert.ok(apiKeyLines.length >= 1, `expected api_key entry in ${label}`);
      for (const l of apiKeyLines) {
        assert.match(l, /"x-secret"\s*=\s*true/, `${label} api_key missing x-secret: ${l}`);
      }
    }

    // Strict DAG + forbidden runtime APIs across all packages/models/ui/*.ts
    const tsFiles = readdirSync(UI_DIR).filter((f) => f.endsWith('.ts'));
    assert.ok(tsFiles.length >= 4);
    for (const f of tsFiles) {
      const raw = readFileSync(join(UI_DIR, f), 'utf8');
      const code = raw.replace(/\/\/[^\n]*/g, '').replace(/\/\*[\s\S]*?\*\//g, '');
      assert.doesNotMatch(code, /from\s+['"][^'"]*(?:packages|plugins)\//, `${f} has cross-plugin import`);
      // Allow only scoped ImpClient/PrefetchContext `.fetch` members; bare/window/globalThis fetch stay banned.
      const scrubbed = code.replace(/\b(?:opts\.client|pCtx)\.fetch\b/g, '');
      assert.doesNotMatch(
        scrubbed,
        /\b(fetch|EventSource|WebSocket|localStorage|sessionStorage|innerHTML|outerHTML|insertAdjacentHTML|eval|attachShadow)\b|document\.write|new\s+Function|__IMP|@ts-(ignore|expect-error|nocheck)|:\s*any\b|<any>|as\s+any\b/,
        `${f} uses forbidden API/type`,
      );
    }

    // CSS purity: @layer widgets, @scope, 100% defined ui/theme tokens, 0 raw colors, 0 physical props, 0 !important.
    const css = readFileSync(join(UI_DIR, 'quota.css'), 'utf8');
    assert.match(css, /@layer\s+widgets\b/);
    assert.match(css, /@scope\s*\(imp-models-quota-pill\)/);
    assert.match(css, /@scope\s*\(imp-models-quota-view\)/);
    assert.match(css, /@scope\s*\(imp-models-quota-drawer\)/);
    assert.doesNotMatch(css, /!important|#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch|oklab)\s*\(/);
    const themeDefs =
      readFileSync(join(REPO_ROOT, 'clients/web/theme/tokens.css'), 'utf8') +
      '\n' +
      readFileSync(join(REPO_ROOT, 'clients/web/theme/scales.css'), 'utf8');
    const defined = new Set([...themeDefs.matchAll(/(--imp-[a-z0-9-]+)\s*:/g)].map((m) => m[1]));
    const used = new Set([...css.matchAll(/var\((--imp-[a-z0-9-]+)/g)].map((m) => m[1]));
    const undef = [...used].filter((t) => !defined.has(t));
    assert.deepEqual(undef, []);
  });
});

describe('R2 regressions: bucket_id isolation & join, omnibox execution contract, ceiling & edge polish', () => {
  const mkDim = (mine: number, pool: number, minFloor: number, shareFraction: number) => ({
    mine,
    pool,
    minFloor,
    shareFraction,
  });
  it('P1-1(a): isolates multi-env & multi-provider buckets sharing bucket_id when meta.bucket_key is explicit', () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'alpha:prod:pro',
            bucket_id: 'pro',
            display_name: 'Alpha Prod Pro',
            provider: 'alpha',
            remaining_fraction: 0.84,
            reset_time_ms: NOW + 4 * HR,
            updated_ms: NOW - MIN,
          },
          {
            bucket_key: 'alpha:staging:pro',
            bucket_id: 'pro',
            display_name: 'Alpha Staging Pro',
            provider: 'alpha',
            remaining_fraction: 0.0,
            reset_time_ms: NOW + 4 * HR,
            updated_ms: NOW - MIN,
          },
          {
            bucket_key: 'beta:api:pro',
            bucket_id: 'pro',
            display_name: 'Beta Pro',
            provider: 'beta',
            remaining_fraction: 0.02,
            reset_time_ms: NOW + 4 * HR,
            updated_ms: NOW - MIN,
          },
        ],
        models: [
          {
            id: 'alpha:pro-live',
            display_name: 'Alpha Pro Live',
            provider: 'alpha',
            bucket_id: 'pro',
            available: true,
            status: 'live',
            meta: { bucket_key: 'alpha:prod:pro', in_config: true },
          },
        ],
        agents: [{ id: 'worker-1', model: 'alpha:pro-live', status: 'working' }],
        routing: { defaultModel: 'alpha:pro-live' },
      },
      { nowMs: NOW },
    );

    const byKey = new Map(snap.buckets.map((b) => [b.bucketKey, b]));
    const prod = byKey.get('alpha:prod:pro')!;
    const staging = byKey.get('alpha:staging:pro')!;
    const beta = byKey.get('beta:api:pro')!;

    assert.deepEqual(prod.models.map((m) => m.id), ['alpha:pro-live']);
    assert.equal(prod.isDefaultOrFallback, true);
    assert.equal(prod.activeAgentsCount, 1);

    // Zero cross-contamination onto unused sibling env or sibling provider sharing bucket_id = "pro".
    assert.equal(staging.models.length, 0);
    assert.equal(staging.isDefaultOrFallback, false);
    assert.equal(staging.activeAgentsCount, 0);
    assert.equal(staging.topbarEligible, false);
    assert.equal(beta.models.length, 0);
    assert.equal(beta.topbarEligible, false);
    assert.equal(snap.pill.health, 'ok');
  });

  it('P1-1(b/c): joins bucket_id-only models by provider+bucket_id and picks worse health when paired with a blocked slot', () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'gemini:api:pro',
            bucket_id: 'pro',
            display_name: 'Gemini Pro',
            provider: 'gemini',
            remaining_fraction: 0.16,
            reset_time_ms: NOW + 2 * HR,
            updated_ms: NOW - MIN,
          },
          {
            bucket_key: 'other:api:pro',
            bucket_id: 'pro',
            display_name: 'Other Pro',
            provider: 'other',
            remaining_fraction: 0.95,
            reset_time_ms: NOW + 2 * HR,
            updated_ms: NOW - MIN,
          },
          {
            bucket_key: 'router:healthy-pool',
            bucket_id: 'tier1',
            display_name: 'Router Tier 1',
            provider: 'router',
            remaining_fraction: 0.9,
            reset_time_ms: NOW + 2 * HR,
            updated_ms: NOW - MIN,
          },
          {
            bucket_key: 'router:slot:s1',
            bucket_id: 's1',
            display_name: 'Shared Slot 1',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - MIN,
            meta: {
              poolKind: 'slot',
              guardrail: {
                slotId: 's1',
                wouldTrigger: true,
                dims: {
                  qps: mkDim(12, 100, 10, 0.1),
                  input_tps: mkDim(100, 10_000, 1000, 0.1),
                  output_tps: mkDim(50, 5000, 500, 0.1),
                },
              },
            },
          },
        ],
        models: [
          {
            id: 'gemini:gemini-2.5-pro',
            display_name: 'Gemini 2.5 Pro',
            provider: 'gemini',
            bucket_id: 'pro',
            available: true,
            status: 'live',
            meta: { in_config: true },
          },
          {
            id: 'router:slot-bound',
            display_name: 'Router Slot Bound',
            provider: 'router',
            bucket_id: 'tier1',
            available: true,
            status: 'live',
            meta: { bucket_key: 'router:healthy-pool', slot_id: 's1', in_config: true },
          },
        ],
        routing: { defaultModel: 'gemini:gemini-2.5-pro', fallbackModels: ['router:slot-bound'] },
      },
      { nowMs: NOW },
    );

    const byKey = new Map(snap.buckets.map((b) => [b.bucketKey, b]));
    assert.deepEqual(byKey.get('gemini:api:pro')!.models.map((m) => m.id), ['gemini:gemini-2.5-pro']);
    assert.equal(byKey.get('other:api:pro')!.models.length, 0);
    assert.equal(snap.pill.health, 'blocked');

    const ranked = rankOmniboxModels(snap);
    const geminiRanked = ranked.find((r) => r.model.id === 'gemini:gemini-2.5-pro')!;
    const slotRanked = ranked.find((r) => r.model.id === 'router:slot-bound')!;
    assert.equal(geminiRanked.bucket?.bucketKey, 'gemini:api:pro');
    assert.equal(geminiRanked.health, 'warn');
    // Blocked shared slot wins over healthy per-user bucket, ranking below warn model.
    assert.equal(slotRanked.bucket?.bucketKey, 'router:slot:s1');
    assert.equal(slotRanked.health, 'blocked');
    assert.ok(ranked.indexOf(geminiRanked) < ranked.indexOf(slotRanked));
  });

  it('P1-2: omnibox omits commandId when onSelect callbacks are supplied, emits {model} when standalone, and clamps readOnly', async () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'gemini:pro',
            bucket_id: 'pro',
            display_name: 'Gemini Pro',
            provider: 'gemini',
            remaining_fraction: 0.72,
            updated_ms: NOW - MIN,
          },
        ],
        models: [
          {
            id: 'gemini:gemini-2.5-pro',
            display_name: 'Gemini 2.5 Pro',
            provider: 'gemini',
            bucket_id: 'pro',
            available: true,
            status: 'live',
            meta: { in_config: true },
          },
        ],
      },
      { nowMs: NOW },
    );
    const ac = new AbortController();
    const selected: string[] = [];
    let opened = 0;
    const openedScopes: Array<string | undefined> = [];
    let refreshed = 0;
    let ro = false;
    const bound = createModelsOmniboxProvider(() => snap, {
      isReadOnly: () => ro,
      onSelectModel: (id) => {
        selected.push(id);
      },
      onOpenQuota: (scope) => {
        opened += 1;
        openedScopes.push(scope);
      },
      onRefresh: () => {
        refreshed += 1;
      },
    });
    const items = await bound.query({ trigger: '/', query: '', fullValue: '/', cursor: 1, signal: ac.signal });
    const modelItem = items.find((it) => it.id === 'models.use:gemini:gemini-2.5-pro')!;
    const quotaItem = items.find((it) => it.id === 'models.cmd:quota')!;
    const refreshItem = items.find((it) => it.id === 'models.cmd:refresh')!;
    assert.equal(modelItem.commandId, undefined);
    assert.equal(quotaItem.commandId, undefined);
    assert.equal(refreshItem.commandId, undefined);
    await modelItem.onSelect!();
    await quotaItem.onSelect!();
    await refreshItem.onSelect!();
    assert.deepEqual(selected, ['gemini:gemini-2.5-pro']);
    assert.equal(opened, 1);
    assert.deepEqual(openedScopes, [undefined], '/quota must omit explicit scope so bare ?view=quota selects its default tab');
    assert.equal(refreshed, 1);

    // Read-only / tainted mode disables model mutations while keeping /quota navigation active.
    ro = true;
    const roItems = await bound.query({ trigger: '/', query: '', fullValue: '/', cursor: 1, signal: ac.signal });
    const roModel = roItems.find((it) => it.id === 'models.use:gemini:gemini-2.5-pro')!;
    assert.equal(roModel.disabled, true);
    assert.equal(roModel.onSelect, undefined);
    assert.equal(roModel.commandId, undefined);
    assert.equal(roItems.find((it) => it.id === 'models.cmd:quota')!.disabled, undefined);

    // Standalone (no callbacks) emits canonical commandId + { model }.
    const standalone = createModelsOmniboxProvider(() => snap);
    const sItems = await standalone.query({ trigger: '/', query: '', fullValue: '/', cursor: 1, signal: ac.signal });
    const sModel = sItems.find((it) => it.id === 'models.use:gemini:gemini-2.5-pro')!;
    assert.equal(sModel.commandId, 'models.set_default');
    assert.deepEqual(sModel.args, { model: 'gemini:gemini-2.5-pro' });
  });

  it('P1-5 + P2-3 + P2-5 + P3-1: ceiling parity, windowExpired status:stale, in-window slot plot, verified-only 429 plot & __proto__ safety', async () => {
    const { checkManifestCeiling } = await import('@imp/core/mount.js');
    const hostUiCeiling = {
      capabilities: [
        'ui.read',
        'ui.navigate',
        'state.read:models',
        'state.read:quota_profiles',
        'state.read:quota_snapshots',
        'state.read:usage_events',
        'state.read:agents',
        'state.read:config',
        'plugin.action:models',
      ],
      reads: ['models', 'quota_profiles', 'quota_snapshots', 'usage_events', 'agents', 'config'],
    };
    assert.equal(checkManifestCeiling(MODELS_QUOTA_PILL_MANIFEST.capabilities, hostUiCeiling), null);
    assert.equal(checkManifestCeiling(MODELS_QUOTA_VIEW_MANIFEST.capabilities, hostUiCeiling), null);

    // windowExpired within staleAfterMs counts in pill.hasStale, kpi.stalePools, and status:stale;
    // unmetered with updated_ms = 0 is NOT counted stale; __proto__ bucket_key never pollutes Object.prototype.
    const snap = evaluateQuotaRisk(
      {
        window: '1h',
        profiles: [
          {
            bucket_key: 'alpha:rolled',
            display_name: 'Alpha Rolled',
            provider: 'alpha',
            remaining_fraction: 0.0,
            reset_time_ms: NOW - 2 * MIN,
            updated_ms: NOW - 3 * MIN,
            meta: { errors429Tracked: false },
          },
          {
            bucket_key: 'alpha:free',
            display_name: 'Alpha Unmetered',
            provider: 'alpha',
            no_limit: true,
            updated_ms: 0,
          },
          {
            bucket_key: 'slot:old',
            display_name: 'Old Slot',
            provider: 'router',
            updated_ms: NOW - MIN,
            meta: {
              poolKind: 'slot',
              guardrail: {
                slotId: 'old',
                dims: {
                  qps: mkDim(1, 100, 10, 0.1),
                  input_tps: mkDim(100, 10_000, 1000, 0.1),
                  output_tps: mkDim(50, 5000, 500, 0.1),
                },
                series24h: [{ tsMs: NOW - 3 * HR, mineInTps: 100, poolInTps: 10_000 }],
              },
            },
          },
          {
            bucket_key: 'slot:live',
            display_name: 'Live Slot',
            provider: 'router',
            updated_ms: NOW - MIN,
            meta: {
              poolKind: 'slot',
              guardrail: {
                slotId: 'live',
                dims: {
                  qps: mkDim(2, 100, 10, 0.1),
                  input_tps: mkDim(450, 10_000, 1000, 0.1),
                  output_tps: mkDim(100, 5000, 500, 0.1),
                },
                series24h: [{ tsMs: NOW - 10 * MIN, mineInTps: 450, poolInTps: 10_000 }],
              },
            },
          },
          {
            bucket_key: '__proto__',
            display_name: 'Proto Pool',
            provider: 'alpha',
            remaining_fraction: 0.5,
            updated_ms: NOW - MIN,
            hidden: true,
          },
        ],
        models: [
          { id: 'alpha:m1', provider: 'alpha', available: true, status: 'live', meta: { bucket_key: 'alpha:rolled', in_config: true } },
          { id: 'router:m2', provider: 'router', available: true, status: 'live', meta: { slot_id: 'live', in_config: true } },
        ],
        // Untracked 429 row must NOT synthesize a Verified 429 plot.
        usage: [{ bucket_key: 'alpha:rolled', ts_ms: NOW - 10 * MIN, requests: 10, errors_429: 2 }],
      },
      { nowMs: NOW, window: '1h' },
    );

    assert.equal(({} as Record<string, unknown>)['severity'], undefined);
    assert.equal(parseQuotaRoute('?view=quota&__proto__=polluted&tab=models')?.scope, 'shared-slot');
    assert.equal(({} as Record<string, unknown>)['__proto__'] !== 'polluted', true);

    assert.equal(snap.pill.hasStale, true);
    assert.equal(snap.kpi.stalePools, 1);
    const free = snap.buckets.find((b) => b.bucketKey === 'alpha:free')!;
    assert.equal(free.isStale, false);
    const staleFiltered = filterQuotaBuckets(snap, { query: 'status:stale' });
    assert.deepEqual(staleFiltered.map((r) => r.bucket.bucketKey), ['alpha:rolled']);

    // Guardrail plot skips slot:old (3h old, outside 1h window) and plots slot:live; errors429 omitted for untracked bucket.
    const plot = buildQuotaPlotSpec(snap, snap.visibleBuckets, { metric: 'guardrail' })!;
    assert.ok(plot);
    assert.match(plot.title, /Live Slot/);
    assert.equal(plot.availableMetrics.includes('errors429'), false);
  });
});

describe('Trailing 5m usage-as-%-of-level & live topbar gauge (task-6176)', () => {
  it('Edge case 1: normalizes fractional levels (2.5% of 25% = 10%, not 2.5%) + 75/90% tone boundaries + floor protection', () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:frac',
            bucket_id: 'frac',
            display_name: 'Fractional Slot',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - MIN,
            meta: {
              poolKind: 'slot',
              metrics5m: [
                {
                  id: 'qps',
                  label: 'QPS',
                  usage: 0.25,
                  level: 2.5,
                  unit: 'req/s',
                  shareLimit: 0.25,
                  shareUsage: 0.025,
                  pool: 10,
                  tsMs: NOW - MIN,
                },
              ],
            },
          },
          {
            bucket_key: 'alpha:pct-cap',
            bucket_id: 'pct-cap',
            display_name: 'Percent Cap Pool',
            provider: 'alpha',
            remaining_fraction: 0.9,
            reset_time_ms: NOW + 4 * HR,
            updated_ms: NOW - MIN,
            meta: {
              metrics5m: [{ id: 'share', label: 'Share', usage: 2.5, level: 25, unit: '%', tsMs: NOW - MIN }],
            },
          },
        ],
      },
      { nowMs: NOW },
    );

    const frac = snap.buckets.find((b) => b.bucketKey === 'slot:frac')!;
    assert.equal(frac.maxUsage5mPct, 10);
    assert.equal(frac.usage5mText, '10%');
    assert.equal(frac.maxMetric5m?.clampedFraction, 0.1);
    assert.equal(frac.maxMetric5m?.state, 'ok');
    assert.equal(frac.maxMetric5m?.tone, 'ok');
    assert.equal(frac.maxMetric5m?.rawPairText, '2.5% / 25%');
    assert.equal(frac.maxMetric5m?.summaryText, '10% of 25% level (2.5% / 25%)');

    const pctCap = snap.buckets.find((b) => b.bucketKey === 'alpha:pct-cap')!;
    assert.equal(pctCap.maxUsage5mPct, 10);
    assert.equal(pctCap.maxMetric5m?.summaryText, '10% of 25% level (2.5% / 25%)');

    // Pill dial reflects 10% (gaugeFraction=0.1, tone='ok', severity='ok'), with Percent Cap Pool (finite 90% remaining) winning the 10% tie-break.
    assert.equal(snap.pill.gaugeFraction, 0.1);
    assert.equal(snap.pill.capProximityPct, 10);
    assert.equal(snap.pill.tone, 'ok');
    assert.equal(snap.pill.severity, 'ok');
    assert.match(snap.pill.ariaLabel, /10% of cap, Percent Cap Pool, resets 4h, healthy/);
    assert.match(snap.pill.tooltip, /10% of cap · Percent Cap Pool · resets 4h/);
    assert.equal(snap.kpi.maxUsage5mText, '10%');
    assert.equal(snap.kpi.maxUsage5mTone, 'ok');

    // Threshold boundaries on normalized % of level (74% ok, 75% warn, 88% warn, 90% danger) for a 25% level.
    const evalShare = (rawShare: number) =>
      evaluateQuotaRisk(
        {
          profiles: [
            {
              bucket_key: 'slot:b',
              display_name: 'Bound Slot',
              provider: 'router',
              updated_ms: NOW - 30_000,
              meta: {
                poolKind: 'slot',
                metrics5m: [
                  {
                    id: 'input_tps',
                    label: 'Input tok/s',
                    usage: rawShare * 1000,
                    level: 250,
                    unit: 'tok/s',
                    shareLimit: 0.25,
                    shareUsage: rawShare,
                    pool: 1000,
                    tsMs: NOW - 30_000,
                  },
                ],
              },
            },
          ],
        },
        { nowMs: NOW },
      );

    const ok74 = evalShare(0.185); // 74% of 25% level
    assert.equal(ok74.pill.capProximityPct, 74);
    assert.equal(ok74.pill.tone, 'ok');
    assert.equal(ok74.pill.severity, 'ok');

    const warn75 = evalShare(0.1875); // 75% of 25% level (only 18.75% raw!)
    assert.equal(warn75.pill.capProximityPct, 75);
    assert.equal(warn75.pill.gaugeFraction, 0.75);
    assert.equal(warn75.pill.tone, 'warn');
    assert.equal(warn75.pill.severity, 'warn');

    const warn88 = evalShare(0.22); // 88% of 25% level
    assert.equal(warn88.pill.capProximityPct, 88);
    assert.equal(warn88.pill.tone, 'warn');

    const danger90 = evalShare(0.225); // 90% of 25% level (only 22.5% raw!)
    assert.equal(danger90.pill.capProximityPct, 90);
    assert.equal(danger90.pill.gaugeFraction, 0.9);
    assert.equal(danger90.pill.tone, 'danger');
    assert.equal(danger90.pill.severity, 'danger');

    // Floor-protected slot: raw share 62.5% > 25% shareLimit, but minFloor=1.0 req/s protects user (0.5/1.0 = 50% ok).
    const floorSnap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:floor',
            display_name: 'Floor Slot',
            provider: 'router',
            updated_ms: NOW - 30_000,
            meta: {
              poolKind: 'slot',
              metrics5m: [
                {
                  id: 'qps',
                  label: 'QPS',
                  usage: 0.5,
                  level: 1,
                  unit: 'req/s',
                  shareLimit: 0.25,
                  shareUsage: 0.625,
                  pool: 0.8,
                  minFloor: 1,
                  tsMs: NOW - 30_000,
                },
              ],
            },
          },
        ],
      },
      { nowMs: NOW },
    );
    const fl = floorSnap.buckets[0]!.maxMetric5m!;
    assert.equal(fl.floorProtected, true);
    assert.equal(fl.pctOfLevel, 50);
    assert.equal(fl.tone, 'ok');
    assert.match(fl.summaryText, /50% of 1 req\/s floor/);
  });

  it('Edge case 2: clamps over-level bursts (>100%, e.g. 24% on 20% = 120%) to gaugeFraction=1 while displaying unclamped 120%', () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:burst',
            display_name: 'Burst Slot',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - 20_000,
            meta: {
              poolKind: 'slot',
              metrics5m: [
                {
                  id: 'output_tps',
                  label: 'Output tok/s',
                  usage: 240,
                  level: 200,
                  unit: 'tok/s',
                  shareLimit: 0.2,
                  shareUsage: 0.24,
                  pool: 1000,
                  tsMs: NOW - 20_000,
                },
              ],
            },
          },
        ],
      },
      { nowMs: NOW },
    );

    const b = snap.buckets[0]!;
    assert.equal(b.maxUsage5mPct, 120);
    assert.equal(b.usage5mText, '120%');
    assert.equal(b.maxMetric5m?.clampedFraction, 1);
    assert.equal(b.maxMetric5m?.state, 'danger');
    assert.equal(b.maxMetric5m?.summaryText, '120% of 20% level (24% / 20%)');
    assert.equal(snap.pill.gaugeFraction, 1);
    assert.equal(snap.pill.capProximityPct, 120);
    assert.equal(snap.pill.tone, 'danger');
    assert.equal(snap.pill.severity, 'danger');
    assert.match(snap.pill.ariaLabel, /120% of 20% level \(24% \/ 20%\)/);
    assert.equal(snap.kpi.maxUsage5mText, '120%');
  });

  it('Edge case 3: handles zero level (Blocked, no NaN/Infinity), missing/unmetered, and stale (>5m) samples cleanly', () => {
    const zeroSnap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:zero-share',
            display_name: 'Zero Share Slot',
            provider: 'router',
            updated_ms: NOW - MIN,
            meta: {
              poolKind: 'slot',
              metrics5m: [
                {
                  id: 'qps',
                  label: 'QPS',
                  usage: 0,
                  level: 0,
                  unit: 'req/s',
                  shareLimit: 0,
                  shareUsage: 0,
                  pool: 10,
                  tsMs: NOW - MIN,
                },
              ],
            },
          },
          {
            bucket_key: 'api:zero-rpm',
            display_name: 'Zero RPM API',
            provider: 'beta',
            capacity: 0,
            capacity_unit: 'rpm',
            window: '1m',
            updated_ms: NOW - MIN,
            meta: {
              regime: 'rate_ceiling',
              metrics5m: [{ id: 'rpm', label: 'RPM', usage: 3, level: 0, unit: 'rpm', tsMs: NOW - MIN }],
            },
          },
        ],
      },
      { nowMs: NOW },
    );

    for (const b of zeroSnap.buckets) {
      const m = b.maxMetric5m!;
      assert.equal(m.state, 'blocked');
      assert.equal(m.tone, 'danger');
      assert.equal(m.pctText, 'Blocked');
      assert.equal(m.clampedFraction, 1);
      assert.equal(Number.isFinite(m.pctOfLevel), true);
      assert.doesNotMatch(m.summaryText, /NaN|Infinity/i);
      assert.match(m.summaryText, /Blocked · 0/);
    }
    assert.equal(zeroSnap.pill.tone, 'danger');
    assert.equal(zeroSnap.pill.gaugeFraction, 1);
    assert.equal(zeroSnap.kpi.maxUsage5mText, 'Blocked');
    assert.doesNotMatch(zeroSnap.pill.tooltip, /NaN|Infinity/i);

    // Idle shared pool (pool=0, usage=0, shareLimit=0.25) is 0% ok (NOT blocked); missing denominator is unknown (—).
    const idleAndUnknown = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:idle-pool',
            display_name: 'Idle Pool',
            provider: 'router',
            updated_ms: NOW - MIN,
            meta: {
              poolKind: 'slot',
              metrics5m: [{ id: 'qps', label: 'QPS', usage: 0, level: 0, unit: 'req/s', shareLimit: 0.25, pool: 0, tsMs: NOW - MIN }],
            },
          },
          {
            bucket_key: 'slot:no-denom',
            display_name: 'Missing Pool Telemetry',
            provider: 'router',
            updated_ms: NOW - MIN,
            meta: {
              poolKind: 'slot',
              metrics5m: [{ id: 'qps', label: 'QPS', usage: 0.5, unit: 'req/s', shareLimit: 0.25, tsMs: NOW - MIN }],
            },
          },
          {
            bucket_key: 'alpha:unmetered',
            display_name: 'Unmetered Pool',
            provider: 'alpha',
            no_limit: true,
            updated_ms: NOW - MIN,
          },
          {
            bucket_key: 'alpha:unknown',
            display_name: 'Unreported Pool',
            provider: 'alpha',
            updated_ms: NOW - MIN,
          },
        ],
      },
      { nowMs: NOW },
    );
    const idleB = idleAndUnknown.buckets.find((b) => b.bucketKey === 'slot:idle-pool')!;
    assert.equal(idleB.maxMetric5m?.state, 'ok');
    assert.equal(idleB.maxUsage5mPct, 0);
    assert.equal(idleB.maxMetric5m?.summaryText, '0% of 25% level (0% / 25%)');

    const noDenom = idleAndUnknown.buckets.find((b) => b.bucketKey === 'slot:no-denom')!;
    assert.equal(noDenom.metrics5m[0]?.state, 'unknown');
    assert.equal(noDenom.maxUsage5mPct, null);
    assert.equal(noDenom.usage5mText, '\u2014');

    const unmet = idleAndUnknown.buckets.find((b) => b.bucketKey === 'alpha:unmetered')!;
    assert.equal(unmet.metrics5m.length, 0);
    assert.equal(unmet.usage5mText, 'Unmetered');

    const unk = idleAndUnknown.buckets.find((b) => b.bucketKey === 'alpha:unknown')!;
    assert.equal(unk.maxUsage5mPct, null);
    assert.equal(unk.usage5mText, '\u2014');

    // Exact 5m freshness boundary: age === 5m is fresh; age === 5m + 1ms (and 10m) is stale & never reported as active 0%!
    const boundaryFresh = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:5m-exact',
            display_name: 'Boundary Slot',
            provider: 'router',
            updated_ms: NOW - 5 * MIN,
            meta: {
              poolKind: 'slot',
              metrics5m: [{ id: 'qps', label: 'QPS', usage: 1, level: 4, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.0625, pool: 16, tsMs: NOW - 5 * MIN }],
            },
          },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(boundaryFresh.pill.capProximityPct, 25);
    assert.equal(boundaryFresh.pill.gaugeFraction, 0.25);
    assert.equal(boundaryFresh.pill.tone, 'ok');

    const staleSnap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:stale-5m',
            display_name: 'Stale 5m Slot',
            provider: 'router',
            updated_ms: NOW - 10 * MIN,
            meta: {
              poolKind: 'slot',
              metrics5m: [
                { id: 'qps', label: 'QPS', usage: 2, level: 2.5, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.2, pool: 10, tsMs: NOW - 5 * MIN - 1 },
              ],
            },
          },
        ],
      },
      { nowMs: NOW },
    );
    const staleB = staleSnap.buckets[0]!;
    assert.equal(staleB.metrics5m[0]?.state, 'stale');
    assert.equal(staleB.metrics5m[0]?.isFresh5m, false);
    assert.equal(staleB.maxUsage5mPct, null);
    assert.equal(staleB.usage5mText, '\u2014');
    assert.match(staleB.usage5mDetailText, /Stale/);
    assert.equal(staleSnap.pill.gaugeFraction, null);
    assert.equal(staleSnap.pill.capProximityPct, null);
    assert.equal(staleSnap.pill.tone, 'neutral');
    assert.equal(staleSnap.kpi.maxUsage5mText, '\u2014');
  });

  it('Edge case 4: normalizes multi-metric buckets independently, surfaces max metric on bucket+topbar, excludes hidden/disabled, and supports 5m window routes', () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:multi',
            bucket_id: 'multi',
            display_name: 'Multi-Metric Slot',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - MIN,
            meta: {
              poolKind: 'slot',
              guardrail: {
                slotId: 'multi',
                sampleTsMs: NOW - MIN,
                dims: {
                  qps: { mine: 0.25, pool: 10, minFloor: 0.1, shareFraction: 0.25, effectiveCeiling: 2.5, proximity: 0.1 }, // 10% of 25% level
                  input_tps: { mine: 20_500, pool: 100_000, minFloor: 1000, shareFraction: 0.25, effectiveCeiling: 25_000, proximity: 0.82 }, // 82% of 25% level
                  output_tps: { mine: 800, pool: 10_000, minFloor: 100, shareFraction: 0.2, effectiveCeiling: 2000, proximity: 0.4 }, // 40% of 20% level
                },
              },
            },
          },
          {
            bucket_key: 'beta:rate',
            bucket_id: 'rate',
            display_name: 'Beta API Rate',
            provider: 'beta',
            capacity: 100,
            capacity_unit: 'rpm',
            window: '1m',
            updated_ms: NOW - MIN,
            meta: { regime: 'rate_ceiling', rpmLimit: 100, tpmLimit: 50_000 },
          },
          {
            bucket_key: 'slot:hidden-hot',
            display_name: 'Hidden Hot Slot',
            provider: 'router',
            hidden: true,
            updated_ms: NOW - MIN,
            meta: {
              poolKind: 'slot',
              metrics5m: [{ id: 'qps', label: 'QPS', usage: 2.4, level: 2.5, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.24, pool: 10, tsMs: NOW - MIN }],
            },
          },
        ],
        // 5m usage on beta:rate: 150 req over 5m = 30 rpm (30% of 100 rpm), 125k tok over 5m = 25k tpm (50% of 50k tpm); 8m-old row excluded!
        usage: [
          { bucket_key: 'beta:rate', ts_ms: NOW - 2 * MIN, requests: 150, tokens_in: 100_000, tokens_out: 25_000 },
          { bucket_key: 'beta:rate', ts_ms: NOW - 8 * MIN, requests: 9_000, tokens_in: 9_000_000, tokens_out: 0 },
        ],
      },
      { nowMs: NOW, window: '5m' },
    );

    assert.equal(snap.windowId, '5m');
    const multi = snap.buckets.find((b) => b.bucketKey === 'slot:multi')!;
    assert.deepEqual(
      multi.metrics5m.map((m) => [m.id, m.pctOfLevel, m.tone, m.summaryText]),
      [
        ['qps', 10, 'ok', '10% of 25% level (2.5% / 25%)'],
        ['input_tps', 82, 'warn', '82% of 25% level (20.5% / 25%)'],
        ['output_tps', 40, 'ok', '40% of 20% level (8% / 20%)'],
      ],
    );
    assert.equal(multi.maxMetric5m?.id, 'input_tps');
    assert.equal(multi.maxUsage5mPct, 82);
    assert.equal(multi.usage5mText, '82%');

    const rate = snap.buckets.find((b) => b.bucketKey === 'beta:rate')!;
    assert.deepEqual(
      rate.metrics5m.map((m) => [m.id, m.pctOfLevel, m.tone]),
      [
        ['rpm', 30, 'ok'],
        ['tpm', 50, 'ok'],
      ],
    );
    assert.equal(rate.maxMetric5m?.id, 'tpm');
    assert.equal(rate.maxUsage5mPct, 50);

    // Topbar gauge & KPI pick multi.input_tps (82%, warn) and ignore hidden-hot (96%, danger)!
    assert.equal(snap.pill.capProximityPct, 82);
    assert.equal(snap.pill.gaugeFraction, 0.82);
    assert.equal(snap.pill.tone, 'warn');
    assert.equal(snap.pill.severity, 'warn');
    assert.equal(snap.pill.governingBucket?.bucketKey, 'slot:multi');
    assert.equal(snap.pill.metricLabel, 'Input tok/s');
    assert.equal(snap.kpi.maxUsage5mText, '82%');
    assert.equal(snap.kpi.maxUsage5mBucketKey, 'slot:multi');

    // Default 5m window omits redundant query param while explicit ?window=5m & invalid values parse to 5m.
    assert.equal(DEFAULT_QUOTA_WINDOW, '5m');
    assert.equal(ImpModelsQuotaView.props.window.default, '5m');
    assert.equal(ImpModelsQuotaView.props.window.values[0], '5m');
    assert.equal(evaluateQuotaRisk({}, { nowMs: NOW }).windowId, '5m');
    assert.equal(parseQuotaRoute('?view=quota&window=5m')?.window, '5m');
    assert.equal(parseQuotaRoute('?view=quota&window=6H')?.window, '6h');
    for (const invalid of ['bogus', '15m', '2h', 'all', '30d']) {
      assert.equal(normalizeWindowId(invalid), '5m');
      assert.equal(parseQuotaRoute(`?view=quota&window=${invalid}`)?.window, '5m');
      assert.equal(validateJsonSchema(MODELS_QUOTA_PARAMS_SCHEMA, { view: 'quota', window: invalid }), null);
    }
    assert.equal(normalizeWindowId(undefined), '5m');
    assert.equal(normalizeWindowId(''), '5m');
    assert.equal(formatQuotaRoute({ window: '5m' }), '?view=quota');
    assert.equal(formatQuotaRoute({ window: '24h' }), '?view=quota&window=24h');
  });

  it('Exact owner oracle: Slot A [4%, 10%, 6%] of 25% + Slot B 7% (+ 12m-old 96% spike) -> green 10% dial, plus dynamic levels, 80%/95%/120% & 0% vs null', () => {
    const ownerSnap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:a',
            bucket_id: 'slot-a',
            display_name: 'Shared Slot A',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - MIN,
            meta: {
              poolKind: 'slot',
              metrics5m: [
                { id: 'qps', label: 'QPS', usage: 0.1, level: 2.5, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.01, pool: 10, tsMs: NOW - MIN }, // 1.0%/25% = 4%
                { id: 'input_tps', label: 'Input tok/s', usage: 2_500, level: 25_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.025, pool: 100_000, tsMs: NOW - MIN }, // 2.5%/25% = 10%
                { id: 'output_tps', label: 'Output tok/s', usage: 150, level: 2_500, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.015, pool: 10_000, tsMs: NOW - MIN }, // 1.5%/25% = 6%
              ],
            },
          },
          {
            bucket_key: 'slot:b',
            bucket_id: 'slot-b',
            display_name: 'Shared Slot B',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - 2 * MIN,
            meta: {
              poolKind: 'slot',
              guardrail: {
                slotId: 'slot-b',
                sampleTsMs: NOW - 2 * MIN,
                dims: {
                  qps: { mine: 0.05, pool: 10, minFloor: 0.1, shareFraction: 0.25, effectiveCeiling: 2.5, proximity: 0.02 },
                  input_tps: { mine: 1_750, pool: 100_000, minFloor: 100, shareFraction: 0.25, effectiveCeiling: 25_000, proximity: 0.07 }, // 1.75%/25% = 7%
                  output_tps: { mine: 100, pool: 10_000, minFloor: 50, shareFraction: 0.25, effectiveCeiling: 2_500, proximity: 0.04 },
                },
                // 12-minute-old 24%/25% = 96% spike MUST be excluded from trailing 5m!
                series24h: [
                  { tsMs: NOW - 12 * MIN, mineQps: 2.4, poolQps: 10, mineInTps: 24_000, poolInTps: 100_000, mineOutTps: 2_400, poolOutTps: 10_000 },
                  { tsMs: NOW - 2 * MIN, mineQps: 0.05, poolQps: 10, mineInTps: 1_750, poolInTps: 100_000, mineOutTps: 100, poolOutTps: 10_000 },
                ],
              },
            },
          },
          {
            bucket_key: 'slot:c-stale',
            bucket_id: 'slot-c',
            display_name: 'Shared Slot C',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - 12 * MIN,
            meta: {
              poolKind: 'slot',
              metrics5m: [
                { id: 'input_tps', label: 'Input tok/s', usage: 23_750, level: 25_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.2375, pool: 100_000, tsMs: NOW - 12 * MIN }, // 95% stale >5m
              ],
            },
          },
        ],
      },
      { nowMs: NOW },
    );

    assert.equal(ownerSnap.pill.capProximityPct, 10);
    assert.equal(ownerSnap.pill.gaugeFraction, 0.1);
    assert.equal(ownerSnap.pill.tone, 'ok');
    assert.equal(ownerSnap.pill.severity, 'ok');
    assert.equal(ownerSnap.pill.governingBucket?.displayName, 'Shared Slot A');
    assert.equal(ownerSnap.pill.metricLabel, 'Input tok/s');
    assert.equal(ownerSnap.pill.headlineText, '10% of 25% level (2.5% / 25%)');
    assert.match(ownerSnap.pill.subheadlineText, /Shared Slot A · Input tok\/s/);
    // Popover sorts Slot A (10%) above Slot B (7%).
    assert.deepEqual(
      ownerSnap.pill.popoverBuckets.slice(0, 2).map((b) => [b.bucketKey, b.maxUsage5mPct]),
      [['slot:a', 10], ['slot:b', 7]],
    );

    // Dynamic level change: same 2.5% raw usage under 10% level = 25%, under 50% level = 5% (never hardcoded 25%!).
    const evalLevel = (shareUsage: number, shareLimit: number) =>
      evaluateQuotaRisk(
        {
          profiles: [
            {
              bucket_key: 'slot:dyn',
              display_name: 'Dynamic Slot',
              provider: 'router',
              updated_ms: NOW - 30_000,
              meta: {
                poolKind: 'slot',
                metrics5m: [
                  {
                    id: 'input_tps',
                    label: 'Input tok/s',
                    usage: shareUsage * 100_000,
                    level: shareLimit * 100_000,
                    unit: 'tok/s',
                    shareLimit,
                    shareUsage,
                    pool: 100_000,
                    tsMs: NOW - 30_000,
                  },
                ],
              },
            },
          ],
        },
        { nowMs: NOW },
      );

    assert.equal(evalLevel(0.025, 0.1).pill.capProximityPct, 25);
    assert.equal(evalLevel(0.025, 0.5).pill.capProximityPct, 5);

    const amber80 = evalLevel(0.2, 0.25); // 80% of 25% -> amber 0.80
    assert.equal(amber80.pill.capProximityPct, 80);
    assert.equal(amber80.pill.gaugeFraction, 0.8);
    assert.equal(amber80.pill.tone, 'warn');

    const red95 = evalLevel(0.2375, 0.25); // 95% of 25% -> red 0.95
    assert.equal(red95.pill.capProximityPct, 95);
    assert.equal(red95.pill.gaugeFraction, 0.95);
    assert.equal(red95.pill.tone, 'danger');

    const burst120 = evalLevel(0.3, 0.25); // 30% / 25% = 120% -> red clamped 1.0 + 120% of 25% level (30% / 25%)
    assert.equal(burst120.pill.capProximityPct, 120);
    assert.equal(burst120.pill.gaugeFraction, 1);
    assert.equal(burst120.pill.tone, 'danger');
    assert.equal(burst120.pill.headlineText, '120% of 25% level (30% / 25%)');

    const idleZero = evalLevel(0, 0.25); // verified 0% idle -> green 0%
    assert.equal(idleZero.pill.capProximityPct, 0);
    assert.equal(idleZero.pill.gaugeFraction, 0);
    assert.equal(idleZero.pill.tone, 'ok');
    assert.equal(idleZero.kpi.maxUsage5mText, '0%');

    // Unreported null usage -> neutral unfilled gauge + '—' (never fake 0%).
    const unreported = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:null',
            display_name: 'Unreported Slot',
            provider: 'router',
            updated_ms: NOW - 30_000,
            meta: { poolKind: 'slot', metrics5m: [{ id: 'qps', label: 'QPS', usage: null, level: 2.5, unit: 'req/s', shareLimit: 0.25, tsMs: NOW - 30_000 }] },
          },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(unreported.pill.capProximityPct, null);
    assert.equal(unreported.pill.gaugeFraction, null);
    assert.equal(unreported.pill.tone, 'neutral');
    assert.equal(unreported.pill.headlineText, '\u2014');
    assert.equal(unreported.kpi.maxUsage5mText, '\u2014');
  });

  it('R2 P1-4 & P1-5: stale >5m wouldTrigger + static clampHours does not pin Blocked, and pool=0 + usage>0 never fabricates 400%', () => {
    const staleTripAndHealthy = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:stale-trip',
            bucket_id: 'stale-trip',
            display_name: 'Stale Trip Slot',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - 20 * MIN,
            meta: {
              poolKind: 'slot',
              regime: 'shared_guardrail',
              guardrail: {
                slotId: 'stale-trip',
                updatedMs: NOW - 20 * MIN,
                sampleTsMs: NOW - 20 * MIN,
                requireOverload: true,
                endpointOverloaded: true,
                volumeFloorMet: true,
                wouldTrigger: true,
                clampHours: 2.0,
                dims: {
                  qps: { mine: 3, pool: 10, minFloor: 1, shareFraction: 0.25, effectiveCeiling: 2.5, proximity: 1.2, floorProtected: false, tripped: true },
                  input_tps: { mine: 0, pool: 100_000, minFloor: 5_000, shareFraction: 0.25, effectiveCeiling: 25_000, proximity: 0, floorProtected: false, tripped: false },
                  output_tps: { mine: 0, pool: 10_000, minFloor: 500, shareFraction: 0.25, effectiveCeiling: 2_500, proximity: 0, floorProtected: false, tripped: false },
                },
              },
            },
          },
          {
            bucket_key: 'slot:live',
            bucket_id: 'live',
            display_name: 'Live Slot',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - 30_000,
            meta: {
              poolKind: 'slot',
              metrics5m: [
                { id: 'qps', label: 'QPS', usage: 0.25, level: 2.5, unit: 'req/s', shareUsage: 0.025, shareLimit: 0.25, pool: 10, tsMs: NOW - 30_000 },
                // Missing endpoint denominator (pool=0, usage>0, level=null) -> honest null, never 400%.
                { id: 'input_tps', label: 'Input tok/s', usage: 500, level: null, unit: 'tok/s', shareUsage: null, shareLimit: 0.25, pool: 0, tsMs: NOW - 30_000 },
              ],
            },
          },
        ],
      },
      { nowMs: NOW },
    );
    const staleBucket = staleTripAndHealthy.buckets.find((b) => b.bucketKey === 'slot:stale-trip')!;
    assert.equal(staleBucket.health, 'stale');
    assert.equal(staleTripAndHealthy.pill.health, 'ok');
    assert.equal(staleTripAndHealthy.pill.tone, 'ok');
    assert.equal(staleTripAndHealthy.pill.capProximityPct, 10);
    assert.equal(staleTripAndHealthy.pill.gaugeFraction, 0.1);

    // Even a 7m-old wouldTrigger (within 15m staleAfterMs, >5m sampleTsMs) without circuitOpenUntilMs expires to stale.
    const stale7mOnly = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:stale-7m',
            bucket_id: 'stale-7m',
            display_name: 'Stale 7m Slot',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - 7 * MIN,
            meta: {
              poolKind: 'slot',
              regime: 'shared_guardrail',
              guardrail: {
                slotId: 'stale-7m',
                updatedMs: NOW - 7 * MIN,
                sampleTsMs: NOW - 7 * MIN,
                requireOverload: true,
                endpointOverloaded: true,
                volumeFloorMet: true,
                wouldTrigger: true,
                clampHours: 2.0,
                dims: {
                  qps: { mine: 3, pool: 10, minFloor: 1, shareFraction: 0.25, effectiveCeiling: 2.5, proximity: 1.2, floorProtected: false, tripped: true },
                  input_tps: { mine: 0, pool: 100_000, minFloor: 5_000, shareFraction: 0.25, effectiveCeiling: 25_000, proximity: 0, floorProtected: false, tripped: false },
                  output_tps: { mine: 0, pool: 10_000, minFloor: 500, shareFraction: 0.25, effectiveCeiling: 2_500, proximity: 0, floorProtected: false, tripped: false },
                },
              },
            },
          },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(stale7mOnly.pill.health, 'stale');
    assert.equal(stale7mOnly.pill.tone, 'neutral');
    assert.equal(stale7mOnly.pill.gaugeFraction, null);

    // Missing pool denominator alone stays unknown (`—`), never 400%.
    const zeroPoolOnly = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:zero-pool',
            bucket_id: 'zero-pool',
            display_name: 'Zero Pool Slot',
            provider: 'router',
            updated_ms: NOW - 30_000,
            meta: {
              poolKind: 'slot',
              metrics5m: [{ id: 'input_tps', label: 'Input tok/s', usage: 500, level: null, unit: 'tok/s', shareLimit: 0.25, pool: 0, tsMs: NOW - 30_000 }],
            },
          },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(zeroPoolOnly.pill.capProximityPct, null);
    assert.equal(zeroPoolOnly.pill.gaugeFraction, null);
    assert.equal(zeroPoolOnly.pill.headlineText, '\u2014');
  });
});

describe('Shared-slot Quota & Guardrails parity (task-6185)', () => {
  const NOW = 1_800_000_000_000;
  const MIN = 60_000;
  const HR = 3_600_000;

  function makeLiveSchemaModel(opts: {
    id: string;
    displayName: string;
    slotId: string;
    slotLabel: string;
    updatedMs?: number;
    shareCap?: number;
    outShareCap?: number;
    userSource?: string;
    endpointSource?: string;
    extraSeriesPts?: number;
    status?: string;
    mineQps?: number;
    poolQps?: number;
    mineIn?: number;
    poolIn?: number;
    mineUnc?: number | null;
    poolUnc?: number | null;
    mineOut?: number;
    poolOut?: number;
    overloaded?: boolean;
    overloadErr?: number;
    wouldTrigger?: boolean;
    overloadedWindows?: number;
    trippedWindows?: number;
    user429s24h?: number;
    omitBounds?: boolean;
  }) {
    const upd = opts.updatedMs ?? NOW - 2 * MIN;
    const share = opts.shareCap ?? 0.25;
    const outShare = opts.outShareCap ?? share;
    const mQps = opts.mineQps ?? 0.4;
    const pQps = opts.poolQps ?? 40;
    const mIn = opts.mineIn ?? 60_000;
    const pIn = opts.poolIn ?? 2_400_000;
    const mUnc = opts.mineUnc === undefined ? 4_000 : opts.mineUnc;
    const pUnc = opts.poolUnc === undefined ? 400_000 : opts.poolUnc;
    const mOut = opts.mineOut ?? 300;
    const pOut = opts.poolOut ?? 30_000;
    const pt0 = {
      ts_ms: upd - 10 * MIN,
      endpoint_qps: pQps * 0.9,
      overload_error_rate: 0,
      endpoint_overloaded: false,
      endpoint_input_tps: pIn * 0.9,
      ...(pUnc !== null ? { endpoint_uncached_input_tps: pUnc * 0.9 } : {}),
      endpoint_output_tps: pOut * 0.9,
      mine_requests: Math.round(mQps * 240),
      mine_qps: mQps * 0.8,
      mine_input_tps: mIn * 0.8,
      ...(mUnc !== null ? { mine_uncached_input_tps: mUnc * 0.8 } : {}),
      mine_output_tps: mOut * 0.8,
      volume_floor_met: true,
      would_trigger: false,
    };
    const pt1 = {
      ts_ms: upd - MIN,
      endpoint_qps: pQps,
      overload_error_rate: opts.overloadErr ?? 0,
      endpoint_overloaded: opts.overloaded ?? false,
      endpoint_input_tps: pIn,
      ...(pUnc !== null ? { endpoint_uncached_input_tps: pUnc } : {}),
      endpoint_output_tps: pOut,
      mine_requests: Math.round(mQps * 300),
      mine_qps: mQps,
      mine_input_tps: mIn,
      ...(mUnc !== null ? { mine_uncached_input_tps: mUnc } : {}),
      mine_output_tps: mOut,
      volume_floor_met: mQps * 300 >= 20,
      would_trigger: opts.wouldTrigger ?? false,
    };
    return {
      id: opts.id,
      display_name: opts.displayName,
      provider: 'router',
      meta: {
        slot_family: opts.slotId,
        slot_label: opts.slotLabel,
        slot_telemetry: {
          slot_id: opts.slotId,
          label: opts.slotLabel,
          status: 'ok',
          updated_ms: upd,
          serving_path: `/mesh/${opts.slotId}`,
          backing_recipe: `recipe-${opts.slotId}`,
          quota_policy: 'shared_fair_share',
          ...(opts.omitBounds ? {} : { fair_share_fraction: share }),
          windows: {
            w1h: {
              duration_seconds: 3600,
              observed_hours: 1,
              total_hours: 1,
              user: {
                requests: Math.round(mQps * 3600),
                errors_429: 0,
                tokens_in: Math.round(mIn * 3600),
                ...(mUnc !== null ? { tokens_uncached_in: Math.round(mUnc * 3600) } : {}),
                tokens_out: Math.round(mOut * 3600),
                tokens_thought: 0,
              },
              pool: {
                requests: Math.round(pQps * 3600),
                errors_429: 0,
                tokens_in: Math.round(pIn * 3600),
                ...(pUnc !== null ? { tokens_uncached_in: Math.round(pUnc * 3600) } : {}),
                tokens_out: Math.round(pOut * 3600),
                tokens_thought: 0,
                cache_hit_pct: 83.3,
                ttft_p50_ms: 340,
                decode_slot_util_pct: 58.5,
              },
            },
            w24h: {
              duration_seconds: 86_400,
              observed_hours: 24,
              total_hours: 24,
              user: {
                requests: Math.round(mQps * 43_200),
                errors_429: opts.user429s24h ?? 0,
                tokens_in: Math.round(mIn * 43_200),
                ...(mUnc !== null ? { tokens_uncached_in: Math.round(mUnc * 43_200) } : {}),
                tokens_out: Math.round(mOut * 43_200),
                tokens_thought: 0,
              },
              pool: {
                requests: Math.round(pQps * 86_400),
                errors_429: 12,
                tokens_in: Math.round(pIn * 86_400),
                ...(pUnc !== null ? { tokens_uncached_in: Math.round(pUnc * 86_400) } : {}),
                tokens_out: Math.round(pOut * 86_400),
                tokens_thought: 0,
                cache_hit_pct: 81.0,
              },
            },
          },
          series_7d: [
            {
              ts_ms: upd - 2 * HR,
              user_requests: Math.round(mQps * 1800),
              pool_requests: Math.round(pQps * 3600),
              user_tokens_in: Math.round(mIn * 1800),
              pool_tokens_in: Math.round(pIn * 3600),
              ...(mUnc !== null ? { user_tokens_uncached_in: Math.round(mUnc * 1800) } : {}),
              ...(pUnc !== null ? { pool_tokens_uncached_in: Math.round(pUnc * 3600) } : {}),
              user_tokens_out: Math.round(mOut * 1800),
              pool_tokens_out: Math.round(pOut * 3600),
              user_errors_429: opts.user429s24h ?? 0,
            },
            {
              ts_ms: upd - HR,
              user_requests: Math.round(mQps * 3600),
              pool_requests: Math.round(pQps * 3600),
              user_tokens_in: Math.round(mIn * 3600),
              pool_tokens_in: Math.round(pIn * 3600),
              ...(mUnc !== null ? { user_tokens_uncached_in: Math.round(mUnc * 3600) } : {}),
              ...(pUnc !== null ? { pool_tokens_uncached_in: Math.round(pUnc * 3600) } : {}),
              user_tokens_out: Math.round(mOut * 3600),
              pool_tokens_out: Math.round(pOut * 3600),
              user_errors_429: 0,
            },
          ],
        },
        ...(opts.omitBounds
          ? {}
          : {
              guardrail_bounds: {
                status: opts.status ?? 'partial',
                status_detail: 'Using local client usage + remote pool telemetry',
                window_seconds: 300,
                updated_ms: upd,
                user_source: opts.userSource ?? 'local',
                user_source_label: opts.userSource === 'unavailable' ? 'Unavailable' : 'Local Client',
                endpoint_source: opts.endpointSource ?? 'remote',
                endpoint_source_label: 'Pool Monitor',
                agent_scope_note: 'Local workspace agents vs shared pool total',
                bounds: {
                  window_seconds: 300,
                  min_endpoint_qps: 0.5,
                  overload_error_rate_threshold: 0.05,
                  require_endpoint_overload: true,
                  min_user_requests_in_window: 20,
                  max_qps: 1.0,
                  max_qps_share: share,
                  max_input_tps: 25_000,
                  max_input_tps_share: share,
                  max_output_tps: 500,
                  max_output_tps_share: outShare,
                  clamp_hours: 2.0,
                },
                latest: pt1,
                peak_24h: {
                  max_endpoint_qps: pQps * 1.2,
                  max_overload_error_rate: opts.overloadErr ?? 0,
                  overloaded_buckets: opts.overloadedWindows ?? 0,
                  max_mine_requests: 240,
                  max_mine_qps: mQps * 2,
                  max_mine_input_tps: mIn * 2,
                  max_mine_output_tps: mOut * 2,
                  max_qps_share: (mQps * 2) / pQps,
                  max_input_tps_share: (mIn * 2) / pIn,
                  max_output_tps_share: (mOut * 2) / pOut,
                  triggered_buckets: opts.trippedWindows ?? 0,
                  bucket_count: 288,
                },
                frequency_24h: {
                  window_count: 288,
                  overloaded_windows: opts.overloadedWindows ?? 0,
                  volume_floor_windows: 64,
                  above_floor_windows: 64,
                  above_share_windows: opts.trippedWindows ?? 0,
                  above_both_windows: opts.trippedWindows ?? 0,
                  tripped_windows: opts.trippedWindows ?? 0,
                },
                series_24h: [
                  ...Array.from({ length: opts.extraSeriesPts ?? 0 }, (_, i) => ({
                    ...pt0,
                    ts_ms: upd - (60 - i) * MIN,
                  })),
                  pt0,
                  pt1,
                ],
                source_links: [
                  { label: 'Pool Monitor (24h)', url: 'https://monitor.example.org/pools/1', primary: true },
                  { label: 'Unsafe link', url: 'javascript:alert(1)' },
                ],
              },
            }),
      },
    };
  }

  it('synthesizes shared-slot buckets from live models.meta.{slot_telemetry,guardrail_bounds} with all 5 metrics across 5m/1h/24h/7d', () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'alpha:pro',
            display_name: 'Alpha Pro',
            provider: 'alpha',
            remaining_fraction: 0.72,
            updated_ms: NOW - MIN,
          },
        ],
        models: [
          makeLiveSchemaModel({
            id: 'slot-1-high',
            displayName: 'Slot 1 High',
            slotId: 'shared-slot-1',
            slotLabel: 'Slot 1 · Fast',
            mineQps: 1.0,
            poolQps: 40, // 2.5% share = 10% of 25%
            mineIn: 60_000,
            poolIn: 2_400_000, // 2.5% share = 10% of 25%
            mineUnc: 20_000,
            poolUnc: 400_000, // 5% share = 20% of 25%
            mineOut: 900,
            poolOut: 30_000, // 3% share = 12% of 25%
          }),
          makeLiveSchemaModel({
            id: 'slot-1-low',
            displayName: 'Slot 1 Low',
            slotId: 'shared-slot-1',
            slotLabel: 'Slot 1 · Fast',
            mineQps: 1.0,
            poolQps: 40,
            mineIn: 60_000,
            poolIn: 2_400_000,
            mineUnc: 20_000,
            poolUnc: 400_000,
            mineOut: 900,
            poolOut: 30_000,
          }),
          makeLiveSchemaModel({
            id: 'slot-2-high',
            displayName: 'Slot 2 High',
            slotId: 'shared-slot-2',
            slotLabel: 'Slot 2 · Backup',
            mineQps: 0,
            poolQps: 2,
            mineIn: 0,
            poolIn: 0,
            mineUnc: null,
            poolUnc: null,
            mineOut: 0,
            poolOut: 0,
            overloaded: true,
            overloadErr: 1.0,
            overloadedWindows: 287,
          }),
          makeLiveSchemaModel({
            id: 'slot-3-high',
            displayName: 'Slot 3 High',
            slotId: 'shared-slot-3',
            slotLabel: 'Slot 3 · Deep',
            shareCap: 0.15,
            userSource: 'unavailable',
            status: 'unavailable',
          }),
        ],
      },
      { nowMs: NOW, window: '5m' },
    );

    assert.deepEqual(snap.scopes.availableFilters, ['shared-slot']);
    assert.equal(snap.scopes.perUser, 1);
    assert.equal(snap.scopes.sharedSlot, 3);
    assert.equal(snap.scopes.guardrails, 3);
    assert.equal(snap.buckets.length, 4);

    // Bucket filter: shared-slot returns the 3 slot pools; unscoped leaves all 4 visible.
    assert.equal(filterQuotaBuckets(snap, { scope: 'shared-slot' }).length, 3);
    assert.equal(filterQuotaBuckets(snap, {}).length, 4);

    const slot1 = snap.buckets.find((b) => b.bucketKey === 'slot:shared-slot-1')!;
    assert.ok(slot1);
    assert.equal(slot1.displayName, 'Slot 1 · Fast');
    assert.equal(slot1.models.length, 2);
    assert.equal(slot1.metrics5m.length, 4, 'only real policy-enforced metrics in metrics5m');
    assert.equal(slot1.sourceLinks.length, 1, 'javascript: URL stripped');

    const ev5 = evaluateSlotMetrics(slot1, '5m');
    assert.deepEqual(
      ev5.map((e) => e.key),
      ['qps', 'input_tps', 'uncached_input_tps', 'output_tps', 'total_tps'],
    );
    assert.equal(ev5[0]!.levelText, '25%');
    assert.equal(ev5[0]!.pctOfLevel, 10);
    assert.equal(ev5[2]!.pctOfLevel, 20); // uncached_input_tps: 20k / (0.25 * 400k = 100k) = 20%
    assert.equal(ev5[3]!.pctOfLevel, 12); // output_tps: 900 / 7,500 = 12%
    assert.ok(ev5[4]!.pctOfLevel !== null && Math.abs(ev5[4]!.pctOfLevel - 10.02) < 0.1);

    // Multi-window parity: 1h, 24h (half user rate -> 10% uncached), 7d (168h series).
    const ev1h = evaluateSlotMetrics(slot1, '1h');
    assert.equal(ev1h[2]!.pctOfLevel, 20);
    const ev24h = evaluateSlotMetrics(slot1, '24h');
    assert.equal(ev24h[2]!.pctOfLevel, 10);
    const ev7d = evaluateSlotMetrics(slot1, '7d');
    assert.ok(ev7d[0]!.pctOfLevel !== null && ev7d[0]!.pctOfLevel > 0);

    // Topbar dial reflects real 20% uncached_input_tps peak, never synthetic total_tps or idle overload.
    assert.equal(snap.pill.capProximityPct, 20);

    // Slot 2: idle user on 100% overloaded endpoint stays neutral/ok (not false danger).
    const slot2 = snap.buckets.find((b) => b.bucketKey === 'slot:shared-slot-2')!;
    assert.equal(slot2.poolOverloadIdle, true);
    const enf2 = summarizeGuardrailEnforcement(slot2, evaluateSlotMetrics(slot2, '5m'));
    assert.equal(enf2.state, 'ok');
    assert.equal(evaluateSlotMetrics(slot2, '5m')[2]!.shareText, '\u2014');

    // Slot 3: user_source unavailable reports honest em-dash on every metric, custom 15% level, zero fake 0%.
    const slot3 = snap.buckets.find((b) => b.bucketKey === 'slot:shared-slot-3')!;
    const ev3 = evaluateSlotMetrics(slot3, '5m');
    for (const m of ev3) {
      assert.equal(m.state, 'unavailable');
      assert.equal(m.shareText, '\u2014');
      assert.equal(m.pctOfLevelText, '\u2014');
      assert.equal(m.levelText, '15%');
    }
    const enf3 = summarizeGuardrailEnforcement(slot3, ev3);
    assert.equal(enf3.sourceStatus, 'unavailable');

    // Multi-slot time-series plot builds cleanly across all 5 metric dimensions & windows (5m..7d).
    const rawModels = [
      makeLiveSchemaModel({
        id: 'slot-1-high',
        displayName: 'Slot 1 High',
        slotId: 'shared-slot-1',
        slotLabel: 'Slot 1 · Fast',
        mineQps: 1.0,
        poolQps: 40,
        mineIn: 60_000,
        poolIn: 2_400_000,
        mineUnc: 20_000,
        poolUnc: 400_000,
        mineOut: 900,
        poolOut: 30_000,
      }),
    ];
    const slotBuckets = sortSharedSlotBuckets(filterQuotaBuckets(snap, { scope: 'guardrails' }).map((f) => f.bucket));
    for (const dim of ['qps', 'input_tps', 'uncached_input_tps', 'output_tps', 'total_tps'] as const) {
      const plot = buildQuotaPlotSpec(snap, slotBuckets, { metric: 'slot', dim });
      assert.ok(plot !== null, `expected multi-slot plot for ${dim}`);
      assert.ok(plot.marks.length >= 1);
    }
    const snap7d = evaluateQuotaRisk({ models: rawModels }, { nowMs: NOW, window: '7d' });
    const plot7d = buildQuotaPlotSpec(
      snap7d,
      filterQuotaBuckets(snap7d, { scope: 'guardrails' }).map((f) => f.bucket),
      {
        metric: 'slot',
        dim: 'input_tps',
        focusBucketKey: 'slot:shared-slot-1',
      },
    );
    assert.ok(plot7d !== null && plot7d.marks.length >= 1);

    // Regression oracle: real UiState.queryTable wraps SQLite rows as `{ table, pk, fields, version }`
    // with stringified `meta` JSON — verify slot synthesis & historical plot anchoring work identically.
    const wrappedModels = rawModels.map((m) => ({
      table: 'models',
      pk: String(m['id']),
      fields: m,
      version: 1,
    }));
    const wrappedBuckets = [
      {
        table: 'quota_profiles',
        pk: 'alpha:internal',
        fields: { bucket_key: 'alpha:internal', display_name: 'Internal', provider: 'alpha', no_limit: 1, updated_ms: NOW - MIN },
        version: 1,
      },
    ];
    const wrappedSnap = evaluateQuotaRisk({ models: wrappedModels, buckets: wrappedBuckets }, { nowMs: NOW + 30 * HR, window: '24h' });
    assert.equal(wrappedSnap.scopes.sharedSlot, 1);
    assert.equal(wrappedSnap.scopes.guardrails, 1);
    const wrappedSlots = filterQuotaBuckets(wrappedSnap, { scope: 'shared-slot' }).map((f) => f.bucket);
    assert.equal(wrappedSlots.length, 1);
    assert.equal(wrappedSlots[0]!.bucketKey, 'slot:shared-slot-1');
    const stalePlot = buildQuotaPlotSpec(wrappedSnap, wrappedSlots, { dim: 'input_tps' });
    assert.ok(stalePlot !== null && stalePlot.marks.length >= 1 && /captured/.test(stalePlot.title));
  });

  it('deduplicates against explicit slot quota_buckets, never invents 25% when bounds absent, and tracks enforcement + transitions', () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:shared-slot-1',
            bucket_id: 'shared-slot-1',
            display_name: 'Slot 1 · Explicit',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - MIN,
            meta: {
              poolKind: 'slot',
              regime: 'shared_guardrail',
              circuitOpenUntilMs: NOW + 15 * MIN,
              metrics5m: [
                { id: 'qps', label: 'QPS', usage: 2.4, level: 2.5, pool: 10, minFloor: 1, shareLimit: 0.25, unit: 'req/s', tsMs: NOW - MIN },
              ],
            },
          },
        ],
        models: [
          makeLiveSchemaModel({
            id: 'slot-1-m',
            displayName: 'Slot 1 Model',
            slotId: 'shared-slot-1',
            slotLabel: 'Slot 1 · Explicit',
            outShareCap: 0.1, // distinct output cap -> total_tps does not invent blended 25%
            user429s24h: 3,
          }),
          {
            ...makeLiveSchemaModel({
              id: 'slot-tripped-m',
              displayName: 'Slot Tripped Model',
              slotId: 'shared-slot-trip',
              slotLabel: 'Slot · Tripped',
              mineQps: 12,
              poolQps: 40,
              overloaded: true,
              overloadErr: 0.12,
              wouldTrigger: true,
              overloadedWindows: 4,
              trippedWindows: 2,
            }),
            cooldown_until: NOW + 5 * MIN,
          },
          makeLiveSchemaModel({
            id: 'slot-tripped-m2',
            displayName: 'Slot Tripped Sibling',
            slotId: 'shared-slot-trip',
            slotLabel: 'Slot · Tripped',
            mineQps: 12,
            poolQps: 40,
            overloaded: true,
            overloadErr: 0.12,
            wouldTrigger: true,
            overloadedWindows: 4,
            trippedWindows: 2,
          }),
          makeLiveSchemaModel({
            id: 'slot-nobounds-m',
            displayName: 'Slot Unbounded Model',
            slotId: 'shared-slot-nobounds',
            slotLabel: 'Slot · Telemetry Only',
            omitBounds: true,
          }),
        ],
      },
      { nowMs: NOW, window: '5m' },
    );

    assert.equal(snap.buckets.filter((b) => b.bucketKey === 'slot:shared-slot-1').length, 1);
    const s1 = snap.buckets.find((b) => b.bucketKey === 'slot:shared-slot-1')!;
    const s1Ev = evaluateSlotMetrics(s1, '5m');
    assert.equal(s1Ev.find((e) => e.key === 'total_tps')!.levelText, '\u2014');
    assert.equal(summarizeGuardrailEnforcement(s1, s1Ev).state, 'blocked');

    const sTrip = snap.buckets.find((b) => b.bucketKey === 'slot:shared-slot-trip')!;
    assert.equal(summarizeGuardrailEnforcement(sTrip, evaluateSlotMetrics(sTrip, '5m')).state, 'throttled');

    const sNoBounds = snap.buckets.find((b) => b.bucketKey === 'slot:shared-slot-nobounds')!;
    for (const m of evaluateSlotMetrics(sNoBounds, '1h')) {
      assert.equal(m.levelText, '\u2014', 'never fabricates 25% when no policy bounds exist');
    }

    const slots = sortSharedSlotBuckets(snap.buckets);
    assert.equal(slots[0]!.bucketKey, 'slot:shared-slot-1'); // blocked sorts first
    assert.equal(slots[1]!.bucketKey, 'slot:shared-slot-trip'); // throttled second

    assert.equal(slots.filter((b) => summarizeGuardrailEnforcement(b, evaluateSlotMetrics(b, '5m')).state === 'blocked').length, 1);
    assert.ok(slots.some((b) => summarizeGuardrailEnforcement(b, evaluateSlotMetrics(b, '5m')).state === 'throttled'));

    const transitions = collectGuardrailTransitions(slots, [], NOW);
    const kinds = new Set(transitions.map((t) => t.kind));
    assert.ok(kinds.has('blocked'));
    assert.ok(kinds.has('throttled'));
    assert.ok(kinds.has('cooldown'));
    assert.ok(kinds.has('quota_429'));
  });

  it('keeps pure per-user OSS setups clean and normalizes legacy ?tab=models|all|user|per-user|rules|guardrails to slots', async () => {
    const { formatQuotaRoute, hasSharedSlotDefault, isLegacyQuotaTab, parseQuotaParams, parseQuotaRoute } = await import('../index.ts');
    assert.equal(parseQuotaParams({ view: 'quota' }).scope, undefined);
    assert.equal(parseQuotaParams({ view: 'quota', tab: '' }).scope, undefined);
    assert.equal(parseQuotaParams({ view: 'quota', tab: 'models' }).scope, 'shared-slot');
    assert.equal(parseQuotaParams({ view: 'quota', tab: 'slots' }).scope, 'shared-slot');
    for (const legacy of ['models', 'model', 'endpoints', 'endpoint', 'all', 'user', 'per-user', 'rules', 'guardrails', 'buckets', 'bucket']) {
      assert.equal(isLegacyQuotaTab(legacy), true, `expected ${legacy} to be flagged legacy`);
      assert.equal(parseQuotaParams({ view: 'quota', tab: legacy }).scope, 'shared-slot', `tab=${legacy}`);
      assert.equal(parseQuotaParams({ view: 'quota', scope: legacy }).scope, 'shared-slot', `scope=${legacy}`);
    }
    assert.equal(isLegacyQuotaTab('slots'), false);
    assert.equal(isLegacyQuotaTab(''), false);
    const parsed = parseQuotaParams({ view: 'quota', tab: 'guardrails', window: '24h', focus: 'slot:shared-slot-1' });
    assert.equal(parsed.scope, 'shared-slot');
    assert.equal(parsed.window, '24h');
    assert.equal(parsed.pool, 'slot:shared-slot-1');
    const route = formatQuotaRoute({ scope: 'shared-slot', window: '5m', pool: 'slot:shared-slot-1' });
    assert.equal(route, '?view=quota&tab=slots&focus=slot%3Ashared-slot-1');
    assert.equal(parseQuotaRoute(route).scope, 'shared-slot');
    assert.equal(parseQuotaRoute(route).window, undefined);
    const route24h = formatQuotaRoute({ scope: 'shared-slot', window: '24h', pool: 'slot:shared-slot-1' });
    assert.equal(route24h, '?view=quota&tab=slots&window=24h&focus=slot%3Ashared-slot-1');
    assert.equal(parseQuotaRoute(route24h).window, '24h');
    assert.equal(formatQuotaRoute({ scope: 'models', query: 'alpha' }), '?view=quota&tab=slots&q=alpha');

    const ossOnly = evaluateQuotaRisk(
      {
        profiles: [
          { bucket_key: 'p1:std', display_name: 'Provider 1', provider: 'p1', remaining_fraction: 0.8, updated_ms: NOW - MIN },
          { bucket_key: 'p2:rpm', display_name: 'Provider 2', provider: 'p2', updated_ms: NOW - MIN, meta: { regime: 'rate_ceiling', rpmLimit: 60 } },
        ],
      },
      { nowMs: NOW },
    );
    assert.deepEqual(ossOnly.scopes.availableFilters, ['shared-slot']);
    assert.equal(ossOnly.scopes.sharedSlot, 0);
    assert.equal(ossOnly.scopes.guardrails, 0);
    assert.equal(hasSharedSlotDefault(ossOnly), false);

    // Plain model-kind shared_pool buckets are excluded from shared-slot pools and do not trigger the Slots default.
    const plainSharedModel = evaluateQuotaRisk(
      {
        profiles: [
          { bucket_key: 'p1:std', display_name: 'Provider 1', provider: 'p1', remaining_fraction: 0.8, updated_ms: NOW - MIN },
          { bucket_key: 'p2:shared', display_name: 'Provider 2 Shared', provider: 'p2', sharing_scope: 'shared_pool', remaining_fraction: 0.62, updated_ms: NOW - MIN, meta: { poolKind: 'model' } },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(plainSharedModel.scopes.sharedSlot, 0);
    assert.equal(hasSharedSlotDefault(plainSharedModel), false);

    // Hidden slot buckets do not trigger the default; visible slot/guardrail buckets do.
    const hiddenSlot = evaluateQuotaRisk(
      {
        profiles: [
          { bucket_key: 'slot:hidden-1', display_name: 'Hidden Slot', provider: 'router', sharing_scope: 'shared_pool', updated_ms: NOW - MIN, meta: { poolKind: 'slot', hidden: true } },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(hasSharedSlotDefault(hiddenSlot), false);
    const visibleSlot = evaluateQuotaRisk(
      {
        profiles: [
          { bucket_key: 'p1:std', display_name: 'Provider 1', provider: 'p1', remaining_fraction: 0.8, updated_ms: NOW - MIN },
          { bucket_key: 'slot:alpha-1', display_name: 'Slot Alpha 1', provider: 'router', sharing_scope: 'shared_pool', updated_ms: NOW - MIN, meta: { poolKind: 'slot', regime: 'shared_guardrail' } },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(hasSharedSlotDefault(visibleSlot), true);

    // Zero hardcoded provider/internal slot prefixes in packages/models/ui/*.ts (exclude tests/).
    const tsFiles = readdirSync(UI_DIR).filter((f) => f.endsWith('.ts'));
    for (const f of tsFiles) {
      const src = readFileSync(join(UI_DIR, f), 'utf8');
      const banned = ['l' + 'sp', 'team' + 'food', 'mon' + 'arch', 'cloud' + 'top'];
      for (const word of banned) {
        assert.equal(new RegExp(`\\b${word}`, 'i').test(src), false, `${f} leaked "${word}"`);
      }
    }
  });

  it('never fabricates 0% on unavailable/error/w1h-only slots, never collapses null pool to minFloor, and keeps plots + KPIs honest (R2)', () => {
    // 1. P1-1: Fresh user_source:'unavailable' (+ endpoint overloaded!) & status:'error' never fabricate 0% in
    //    metrics5m, usage5mText, quota_pill, evaluateSlotMetrics, poolOverloadIdle, or all-unavailable KPI strip.
    const unavailModel = makeLiveSchemaModel({
      id: 'slot-u-model',
      displayName: 'Slot U Model',
      slotId: 'shared-slot-unavail',
      slotLabel: 'Slot U · Unavail',
      status: 'partial',
      userSource: 'unavailable',
      endpointSource: 'telemetry-pool',
      overloaded: true,
      mineQps: 0,
      poolQps: 20,
      mineIn: 0,
      poolIn: 4_000_000,
      mineUnc: null,
      poolUnc: 2_000_000,
      mineOut: 0,
      poolOut: 80_000,
    });
    const errorModel = makeLiveSchemaModel({
      id: 'slot-e-model',
      displayName: 'Slot E Model',
      slotId: 'shared-slot-err',
      slotLabel: 'Slot E · Error',
      status: 'error',
      userSource: 'telemetry-user',
      endpointSource: 'telemetry-pool',
    });
    const snapUnavail = evaluateQuotaRisk(
      { models: [unavailModel, errorModel], config: { default_model: 'slot-u-model' } },
      { nowMs: NOW, window: '5m' },
    );
    for (const b of snapUnavail.buckets) {
      assert.ok(b.metrics5m.length >= 3, `${b.bucketKey} emits unknown 5m placeholders`);
      for (const m of b.metrics5m) {
        assert.equal(m.state, 'unknown', `${b.bucketKey}.${m.id} must be unknown, not ok/0%`);
        assert.equal(m.usage, null);
        assert.equal(m.pctOfLevel, null);
      }
      assert.equal(b.maxUsage5mPct, null);
      assert.equal(b.usage5mText, '\u2014');
      assert.equal(b.maxProximity, null);
      assert.equal(b.poolOverloadIdle, false, `${b.bucketKey} must never claim 0% yours when user source is down`);
      for (const win of ['5m', '1h', '24h'] as const) {
        for (const ev of evaluateSlotMetrics(b, win)) {
          assert.equal(ev.state, 'unavailable', `${b.bucketKey}.${ev.key}@${win}`);
          assert.equal(ev.pctOfLevel, null);
          assert.equal(ev.pctOfLevelText, '\u2014');
        }
      }
    }
    assert.equal(snapUnavail.pill.capProximityPct, null, 'quota_pill never displays fabricated 0% for unavailable slot');
    assert.equal(snapUnavail.pill.gaugeFraction, null);
    assert.equal(snapUnavail.pill.metricLabel, null);
    assert.equal(snapUnavail.pill.headlineText, '\u2014');
    for (const b of snapUnavail.buckets) {
      const enf = summarizeGuardrailEnforcement(b, evaluateSlotMetrics(b, '5m'));
      assert.ok(enf.label === 'Unavailable' || enf.label === 'Error', `${b.bucketKey} must report Unavailable/Error, got ${enf.label}`);
      assert.equal(b.isStale || (b.hasStale5m && b.maxMetric5m === null), false, 'fresh partial/unavailable slots are not mislabeled stale');
    }

    // w1h-only slot (no 5m series or latest point) does not fabricate a fresh 0% 5m reading.
    const w1hOnlySnap = evaluateQuotaRisk(
      {
        models: [
          {
            id: 'slot-w1h-model',
            provider: 'shared-cloud',
            updated_ms: NOW - MIN,
            meta: JSON.stringify({
              slot_id: 'shared-slot-w1h',
              slot_label: 'Slot H · Hourly',
              guardrail_bounds: {
                slot_id: 'shared-slot-w1h',
                status: 'available',
                user_source: 'user-stream',
                endpoint_source: 'pool-stream',
                updated_ms: NOW - MIN,
                bounds: {
                  window_seconds: 300,
                  max_qps: 0.25,
                  max_qps_share: 0.25,
                  max_input_tps: 25_000,
                  max_input_tps_share: 0.25,
                  max_output_tps: 500,
                  max_output_tps_share: 0.25,
                },
                latest: null,
                series_24h: [],
              },
              slot_telemetry: {
                slot_id: 'shared-slot-w1h',
                status: 'available',
                updated_ms: NOW - MIN,
                windows: {
                  w1h: {
                    total_hours: 1,
                    user_observed_hours: 1,
                    pool_observed_hours: 1,
                    user: { requests: 360, tokens_in: 36_000_000, tokens_out: 1_800_000, tokens_thought: 1_800_000 },
                    pool: { requests: 36_000, tokens_in: 3_600_000_000, tokens_out: 360_000_000, tokens_thought: 0 },
                  },
                },
                // Sparse 7d hourly row with omitted user_tokens_out/pool_tokens_out must remain null, not 0.
                series_7d: [{ ts_ms: NOW - 2 * 3_600_000, user_tokens_in: 3_600_000, pool_tokens_in: 360_000_000 }],
              },
            }),
          },
        ],
      },
      { nowMs: NOW, window: '1h' },
    );
    const bW1h = w1hOnlySnap.buckets[0]!;
    assert.equal(bW1h.maxUsage5mPct, null, 'w1h-only slot never reports synthetic 5m pct');
    assert.ok(bW1h.metrics5m.every((m) => m.usage === null && m.pctOfLevel === null));
    // Thought tokens included in 1h output_tps: (1.8M + 1.8M) / 3600 = 1000 tok/s over 100k pool (4% of 25% ceiling).
    const w1hOut = evaluateSlotMetrics(bW1h, '1h').find((e) => e.key === 'output_tps')!;
    assert.equal(w1hOut.mineRate, 1000);
    assert.equal(w1hOut.pctOfLevel, 4);
    assert.equal(bW1h.slotDetail!.series1h[0]!.mineTokensOut, null, 'omitted series_7d field stays null');
    assert.equal(bW1h.slotDetail!.series1h[0]!.poolTokensOut, null);

    // 2. P1-2: pool === null never collapses effectiveCeiling to minFloor (neither 0% when mine=0 nor >100% Throttled
    //    during pool telemetry outage), whereas observed pool === 0 still honors minFloor and share === 0 blocks.
    const poolOutageModel = makeLiveSchemaModel({
      id: 'slot-po-model',
      displayName: 'Slot P Model',
      slotId: 'shared-slot-outage',
      slotLabel: 'Slot P · Pool Outage',
      status: 'partial',
      userSource: 'user-stream',
      endpointSource: 'unavailable',
      overloaded: false,
      mineQps: 1.0,
      poolQps: 40,
      mineIn: 50_000,
      poolIn: 4_000_000,
      mineUnc: 0,
      poolUnc: null,
      mineOut: 2_000,
      poolOut: 80_000,
    });
    // Also verify partial uncached metric (mine=0, pool=null) on a healthy slot reports '—', not '0% · floor'.
    const backupModel = {
      id: 'slot-b-model',
      display_name: 'Slot 2 Model',
      provider: 'router',
      updated_ms: NOW - MIN,
      meta: {
        slot_family: 'shared-slot-backup',
        slot_label: 'Slot 2 · Backup',
        guardrail_bounds: {
          slot_id: 'shared-slot-backup',
          status: 'available',
          updated_ms: NOW - MIN,
          bounds: {
            window_seconds: 300,
            max_qps: 1.0,
            max_qps_share: 0.25,
            max_input_tps: 25_000,
            max_input_tps_share: 0.25,
            max_output_tps: 500,
            max_output_tps_share: 0.25,
          },
          latest: {
            ts_ms: NOW - MIN,
            mine_qps: 0,
            endpoint_qps: 0,
            mine_input_tps: 0,
            endpoint_input_tps: 0,
            mine_uncached_input_tps: 0,
            mine_output_tps: 0,
            endpoint_output_tps: 0,
          },
          series_24h: [],
        },
        slot_telemetry: {
          slot_id: 'shared-slot-backup',
          status: 'ok',
          updated_ms: NOW - MIN,
          windows: {
            w24h: {
              total_hours: 24,
              observed_hours: 24,
              user: { requests: 0, tokens_in: 0, tokens_cached: 0, tokens_out: 0 },
              pool: { requests: 1000, tokens_in: 1_000_000, tokens_out: 100_000 },
            },
          },
        },
      },
    };
    // Explicit 0% share limit with 0 floor stays 0 (blocked), not coerced to null.
    const zeroShareSnap = evaluateQuotaRisk(
      {
        models: [
          poolOutageModel,
          backupModel,
          {
            id: 'slot-z-model',
            provider: 'shared-cloud',
            updated_ms: NOW - MIN,
            meta: JSON.stringify({
              slot_id: 'shared-slot-zero',
              slot_label: 'Slot Z · Blocked',
              guardrail_bounds: {
                slot_id: 'shared-slot-zero',
                status: 'available',
                updated_ms: NOW - MIN,
                bounds: {
                  window_seconds: 300,
                  max_qps: 0,
                  max_qps_share: 0,
                  max_input_tps: 0,
                  max_input_tps_share: 0,
                  max_output_tps: 0,
                  max_output_tps_share: 0,
                },
                latest: { ts_ms: NOW - MIN, mine_qps: 0, endpoint_qps: 10, mine_input_tps: 0, endpoint_input_tps: 1000, mine_output_tps: 0, endpoint_output_tps: 100 },
                series_24h: [],
              },
            }),
          },
        ],
      },
      { nowMs: NOW, window: '5m' },
    );
    const bOutage = zeroShareSnap.buckets.find((b) => b.bucketKey === 'slot:shared-slot-outage')!;
    for (const ev of evaluateSlotMetrics(bOutage, '5m')) {
      assert.equal(ev.effectiveCeiling, null, `pool outage ${ev.key} ceiling must be null, not minFloor`);
      assert.equal(ev.pctOfLevel, null, `pool outage ${ev.key} pctOfLevel must be null, not 200%`);
      assert.equal(ev.pctOfLevelText, '\u2014');
      assert.equal(ev.ceilingText, '\u2014');
    }
    assert.notEqual(summarizeGuardrailEnforcement(bOutage).state, 'throttled');

    const bBackup = zeroShareSnap.buckets.find((b) => b.bucketKey === 'slot:shared-slot-backup')!;
    const bk24 = evaluateSlotMetrics(bBackup, '24h');
    // Uncached has mineUncachedIn=0, poolUncachedIn=null -> must be '—' (null), NOT 0% · floor!
    const bkUnc = bk24.find((e) => e.key === 'uncached_input_tps')!;
    assert.equal(bkUnc.poolRate, null);
    assert.equal(bkUnc.effectiveCeiling, null);
    assert.equal(bkUnc.pctOfLevel, null);
    assert.equal(bkUnc.pctOfLevelText, '\u2014');
    // Observed idle pool (mine=0, pool=0) on input_tps still gets 25k minFloor and 0% · floor.
    const bkIn5 = evaluateSlotMetrics(bBackup, '5m').find((e) => e.key === 'input_tps')!;
    assert.equal(bkIn5.effectiveCeiling, 25_000);
    assert.equal(bkIn5.floorDominates, true);
    assert.equal(bkIn5.pctOfLevel, 0);

    const bZero = zeroShareSnap.buckets.find((b) => b.bucketKey === 'slot:shared-slot-zero')!;
    assert.equal(bZero.slotDetail!.bounds!.perMetric.input_tps!.shareFraction, 0);
    const zIn = evaluateSlotMetrics(bZero, '5m').find((e) => e.key === 'input_tps')!;
    assert.equal(zIn.effectiveCeiling, 0);
    assert.equal(zIn.pctOfLevel, 100);
    assert.equal(zIn.tone, 'danger');

    // 3. P1-3 + P2-2 + P2-3 + P2-4: Plot x-axis never forces format:'date'; 24h KPI labels average honestly while
    //    keeping live 5m enforcement state; multi-model merge prefers newer updated_ms over longer stale series.
    const staleLong = makeLiveSchemaModel({
      id: 'slot-merge-old',
      displayName: 'Slot M Old',
      slotId: 'shared-slot-merge',
      slotLabel: 'Slot M · Merge',
      updatedMs: NOW - 30 * MIN,
      extraSeriesPts: 24,
      mineIn: 10_000,
      poolIn: 4_000_000,
    });
    const freshShort = makeLiveSchemaModel({
      id: 'slot-merge-new',
      displayName: 'Slot M New',
      slotId: 'shared-slot-merge',
      slotLabel: 'Slot M · Merge',
      updatedMs: NOW - MIN,
      extraSeriesPts: 2,
      mineIn: 900_000, // 90% of 1M ceiling -> live 5m warning, even when 24h avg is low!
      poolIn: 4_000_000,
    });
    // Lower freshShort's 24h window average so 5m (90% warning) diverges sharply from 24h avg (4% ok).
    (
      freshShort.meta.slot_telemetry.windows as Record<string, { user: { tokens_in: number } }>
    )['w24h']!.user.tokens_in = Math.round(40_000 * 86_400);
    const mergeSnap = evaluateQuotaRisk({ models: [staleLong, freshShort] }, { nowMs: NOW, window: '24h' });
    const bMerge = mergeSnap.buckets[0]!;
    assert.equal(evaluateSlotMetrics(bMerge, '5m').find((e) => e.key === 'input_tps')!.pctOfLevel, 90);
    assert.equal(
      summarizeGuardrailEnforcement(bMerge, evaluateSlotMetrics(bMerge, '5m')).state,
      'warn',
      'live 5m warning is not hidden by 24h average window',
    );
    assert.equal(evaluateSlotMetrics(bMerge, '24h').find((e) => e.key === 'input_tps')!.pctOfLevel, 4);

    for (const metric of ['guardrail', 'pool'] as const) {
      const spec = buildQuotaPlotSpec(mergeSnap, [bMerge], { metric, dim: 'input_tps' });
      assert.ok(spec !== null);
      assert.equal(spec.x?.format, undefined, `${metric} plot uses plot.ts smart compact time ticks`);
    }
  });
});

describe('Generic cap-proximity default & plugin-wirable quota dial (task-6204)', () => {
  const NOW = 1_800_000_000_000;
  const MIN = 60_000;

  it('Edge case 1: standard OSS model plugins (no metrics5m, no custom dial wiring) render max used/cap proximity cleanly', () => {
    // Standard windowed pool with 1,700 / 2,000 used (85% of cap, 15% remaining) + calmer sibling pools + unmetered pool.
    const snap = evaluateQuotaRisk(
      {
        models: [
          { id: 'claude-opus-4-6', provider: 'anthropic', bucket_id: 'daily', available: true },
          { id: 'gpt-5', provider: 'openai', bucket_id: 'tier4', available: true },
          { id: 'gemini-2.5-pro', provider: 'gemini', bucket_id: 'pro', available: true },
          { id: 'local-llama', provider: 'ollama', bucket_id: 'local', available: true },
        ],
        profiles: [
          {
            bucket_key: 'anthropic:daily',
            bucket_id: 'daily',
            display_name: 'Anthropic Daily',
            provider: 'anthropic',
            capacity: 2_000,
            capacity_unit: 'requests',
            remaining_fraction: 0.15,
            remaining_units_est: 300,
            window: '24h',
            reset_time_ms: NOW + 3 * 3_600_000,
            updated_ms: NOW - 30_000,
          },
          {
            bucket_key: 'openai:tier4',
            bucket_id: 'tier4',
            display_name: 'OpenAI Tier 4',
            provider: 'openai',
            capacity: 10_000,
            capacity_unit: 'requests',
            remaining_fraction: 0.68,
            remaining_units_est: 6_800,
            window: '24h',
            reset_time_ms: NOW + 6 * 3_600_000,
            updated_ms: NOW - 30_000,
          },
          {
            bucket_key: 'gemini:pro',
            bucket_id: 'pro',
            display_name: 'Gemini Pro',
            provider: 'gemini',
            remaining_fraction: 0.9,
            window: '1h',
            reset_time_ms: NOW + 30 * MIN,
            updated_ms: NOW - 30_000,
          },
          {
            bucket_key: 'ollama:local',
            bucket_id: 'local',
            display_name: 'Local Unmetered',
            provider: 'ollama',
            no_limit: true,
            updated_ms: NOW - 30_000,
          },
        ],
        routing: {
          defaultModel: 'openai:gpt-5',
          fallbacks: ['anthropic:claude-opus-4-6', 'gemini/gemini-2.5-pro'],
        },
      },
      { nowMs: NOW },
    );

    assert.equal(snap.pill.dialMode, 'default');
    assert.equal(snap.pill.dialSource, null);
    assert.equal(snap.pill.capProximityPct, 85);
    assert.equal(snap.pill.gaugeFraction, 0.85);
    assert.equal(snap.pill.health, 'warn');
    assert.equal(snap.pill.severity, 'warn');
    assert.equal(snap.pill.tone, 'warn');
    assert.equal(snap.pill.marker, 'triangle');
    assert.equal(snap.pill.governingBucket?.bucketKey, 'anthropic:daily');
    assert.equal(snap.pill.targetPool, 'anthropic:daily');
    assert.equal(snap.pill.targetUrl, '?view=quota');
    assert.doesNotMatch(snap.pill.targetUrl, /[?&]focus=/);
    assert.match(snap.pill.headlineText, /^85% of cap/);
    assert.match(snap.pill.tooltip, /85% of cap/);
    assert.match(snap.pill.tooltip, /Anthropic Daily/);
    assert.match(snap.pill.tooltip, /resets 3h/);
    assert.match(snap.pill.ariaLabel, /85% of cap.*Anthropic Daily.*resets 3h.*warning/);
    assert.deepEqual(
      snap.pill.popoverBuckets.map((b) => [b.bucketKey, b.capProximityPct]),
      [
        ['anthropic:daily', 85],
        ['openai:tier4', 32],
        ['gemini:pro', 10],
      ],
    );

    // Low cap proximity (0% and 35%) stays calm green; 92% -> danger; 100% -> exhausted; unmetered-only -> neutral (never 100%).
    const evalUsed = (used: number, cap: number) =>
      evaluateQuotaRisk({
        models: [{ id: 'm1', provider: 'openai', bucket_id: 'p1', available: true, is_default: true }],
        profiles: [
          {
            bucket_key: 'openai:p1',
            bucket_id: 'p1',
            display_name: 'OpenAI Pool',
            provider: 'openai',
            capacity: cap,
            capacity_unit: 'tokens',
            used_units_est: used,
            window: '1h',
            reset_time_ms: NOW + 45 * MIN,
            updated_ms: NOW - 10_000,
          },
        ],
      }, { nowMs: NOW }).pill;

    const zero = evalUsed(0, 5_000);
    assert.equal(zero.capProximityPct, 0);
    assert.equal(zero.gaugeFraction, 0);
    assert.equal(zero.tone, 'ok');
    assert.equal(zero.marker, 'none');

    const calm = evalUsed(1_750, 5_000);
    assert.equal(calm.capProximityPct, 35);
    assert.equal(calm.gaugeFraction, 0.35);
    assert.equal(calm.tone, 'ok');

    const crit = evalUsed(4_600, 5_000);
    assert.equal(crit.capProximityPct, 92);
    assert.equal(crit.gaugeFraction, 0.92);
    assert.equal(crit.tone, 'danger');
    assert.equal(crit.marker, 'dot');

    const exhausted = evalUsed(5_000, 5_000);
    assert.equal(exhausted.capProximityPct, 100);
    assert.equal(exhausted.gaugeFraction, 1);
    assert.equal(exhausted.health, 'exhausted');
    assert.equal(exhausted.tone, 'danger');

    const overCap = evalUsed(6_000, 5_000);
    assert.equal(overCap.capProximityPct, 120);
    assert.equal(overCap.gaugeFraction, 1);
    assert.match(overCap.headlineText, /^120% of cap/);

    // Expired reset window never reports stale cap-proximity as live usage.
    const expired = evaluateQuotaRisk({
      models: [{ id: 'm1', provider: 'openai', bucket_id: 'p1', available: true, is_default: true }],
      profiles: [
        {
          bucket_key: 'openai:p1',
          bucket_id: 'p1',
          display_name: 'OpenAI Pool',
          provider: 'openai',
          capacity: 2_000,
          capacity_unit: 'requests',
          remaining_fraction: 0.1,
          window: '24h',
          reset_time_ms: NOW - 10 * MIN,
          updated_ms: NOW - 20 * MIN,
        },
      ],
    }, { nowMs: NOW }).pill;
    assert.equal(expired.capProximityPct, null);
    assert.equal(expired.gaugeFraction, null);
    assert.equal(expired.health, 'stale');

    const unmeteredOnly = evaluateQuotaRisk({
      models: [{ id: 'local', provider: 'ollama', bucket_id: 'local', available: true }],
      profiles: [
        {
          bucket_key: 'ollama:local',
          bucket_id: 'local',
          display_name: 'Local',
          provider: 'ollama',
          no_limit: true,
          remaining_fraction: 1,
          updated_ms: NOW,
        },
      ],
    }, { nowMs: NOW }).pill;
    assert.equal(unmeteredOnly.health, 'unmetered');
    assert.equal(unmeteredOnly.capProximityPct, null);
    assert.equal(unmeteredOnly.gaugeFraction, null);
    assert.equal(unmeteredOnly.tone, 'neutral');
  });

  it('Edge case 2: plugin-wired max-endpoint-metric dial signal covers 0%, mid, warn, >=100%, blocked, stale & unavailable + route hygiene', () => {
    const slotBucket = (
      id: string,
      name: string,
      dial: Record<string, unknown>,
      updatedMs = NOW - 15_000,
    ) => ({
      bucket_key: `slot:${id}`,
      bucket_id: id,
      display_name: name,
      provider: 'gateway',
      sharing_scope: 'shared_pool',
      window: '5m',
      updated_ms: updatedMs,
      meta: {
        regime: 'shared_guardrail',
        poolKind: 'slot',
        staleAfterMs: 900_000,
        dial: {
          source: 'slot-max',
          window: '5m',
          staleAfterMs: 300_000,
          warnPct: 75,
          dangerPct: 90,
          targetPool: `slot:${id}`,
          ...dial,
        },
      },
    });

    // Multi-endpoint selection: Slot 3 Input tok/s at 62% beats Slot 1 QPS at 18% and stale Slot 2 Output tok/s at 97%.
    const mid = evaluateQuotaRisk({
      profiles: [
        slotBucket('ep-1', 'Endpoint Slot 1', {
          value: 0.9,
          cap: 5.0,
          label: 'QPS',
          unit: 'req/s',
          tsMs: NOW - 20_000,
          targetRoute: '?view=quota&tab=slots&window=5m&focus=slot:ep-1',
        }),
        slotBucket('ep-2', 'Endpoint Slot 2', {
          value: 19_400,
          cap: 20_000,
          label: 'Output tok/s',
          unit: 'tok/s',
          tsMs: NOW - 9 * MIN,
          targetRoute: '?view=quota&tab=slots&window=5m&focus=slot:ep-2',
        }),
        slotBucket('ep-3', 'Endpoint Slot 3', {
          value: 49_600,
          cap: 80_000,
          label: 'Input tok/s',
          unit: 'tok/s',
          tsMs: NOW - 15_000,
          targetRoute: '?view=quota&tab=slots&window=5m&focus=slot:ep-3',
        }),
        // Even a 95% unrelated standard bucket does not hijack the selected plugin dial.
        {
          bucket_key: 'anthropic:daily',
          bucket_id: 'daily',
          display_name: 'Anthropic Daily',
          provider: 'anthropic',
          capacity: 1_000,
          capacity_unit: 'requests',
          remaining_fraction: 0.05,
          window: '24h',
          reset_time_ms: NOW + 3_600_000,
          updated_ms: NOW - 10_000,
        },
      ],
      routing: { quotaDial: 'slot-max' },
    }, { nowMs: NOW }).pill;

    assert.equal(mid.dialMode, 'plugin');
    assert.equal(mid.dialSource, 'slot-max');
    assert.equal(mid.capProximityPct, 62);
    assert.equal(mid.gaugeFraction, 0.62);
    assert.equal(mid.tone, 'ok');
    assert.equal(mid.severity, 'ok');
    assert.equal(mid.hasStale, true);
    assert.equal(mid.governingBucket?.bucketKey, 'slot:ep-3');
    assert.equal(mid.metricLabel, 'Input tok/s');
    assert.equal(mid.windowLabel, '5m');
    assert.equal(mid.targetPool, 'slot:ep-3');
    assert.equal(mid.targetUrl, '?view=quota&tab=slots&window=5m');
    assert.doesNotMatch(mid.targetUrl, /[?&]focus=/);
    assert.match(mid.tooltip, /62% of cap \(49\.6k \/ 80k tok\/s\) · Endpoint Slot 3 · Input tok\/s \(5m\)/);
    assert.match(mid.ariaLabel, /62% of cap.*Endpoint Slot 3 · Input tok\/s \(5m\), healthy/);

    // 0% idle, 78% warn, 125% burst (>=100% clamped arc), blocked 0-cap, custom thresholds, all-stale, unavailable & bad route.
    const idle = evaluateQuotaRisk({
      profiles: [slotBucket('ep-1', 'Endpoint Slot 1', { value: 0, cap: 50_000, label: 'Uncached input tok/s', unit: 'tok/s', tsMs: NOW - 10_000 })],
      routing: { quotaDial: 'slot-max' },
    }, { nowMs: NOW }).pill;
    assert.equal(idle.capProximityPct, 0);
    assert.equal(idle.gaugeFraction, 0);
    assert.equal(idle.tone, 'ok');

    const warn = evaluateQuotaRisk({
      profiles: [slotBucket('ep-1', 'Endpoint Slot 1', { value: 78_000, cap: 100_000, label: 'Uncached input tok/s', unit: 'tok/s', tsMs: NOW - 10_000 })],
      routing: { quotaDial: 'slot-max' },
    }, { nowMs: NOW }).pill;
    assert.equal(warn.capProximityPct, 78);
    assert.equal(warn.tone, 'warn');
    assert.equal(warn.marker, 'triangle');

    const burst = evaluateQuotaRisk({
      profiles: [slotBucket('ep-4', 'Endpoint Slot 4', { value: 25_000, cap: 20_000, label: 'Output tok/s', unit: 'tok/s', tsMs: NOW - 10_000 })],
      routing: { quotaDial: 'slot-max' },
    }, { nowMs: NOW }).pill;
    assert.equal(burst.capProximityPct, 125);
    assert.equal(burst.gaugeFraction, 1);
    assert.equal(burst.tone, 'danger');
    assert.equal(burst.marker, 'dot');
    assert.match(burst.headlineText, /^125% of cap/);

    // Custom plugin thresholds (warnPct: 60, dangerPct: 80) + unsafe route sanitization.
    const customThresh = evaluateQuotaRisk({
      profiles: [
        slotBucket('ep-1', 'Endpoint Slot 1', {
          ratio: 0.65,
          label: 'QPS',
          warnPct: 60,
          dangerPct: 80,
          tsMs: NOW - 10_000,
          targetRoute: 'javascript:alert(1)',
        }),
      ],
      routing: { quotaDial: 'slot-max' },
    }, { nowMs: NOW }).pill;
    assert.equal(customThresh.tone, 'warn');
    assert.equal(customThresh.targetUrl, '?view=quota');
    assert.doesNotMatch(customThresh.targetUrl, /[?&]focus=/);

    const blocked = evaluateQuotaRisk({
      profiles: [slotBucket('ep-1', 'Endpoint Slot 1', { value: 0, cap: 0, label: 'QPS', unit: 'req/s', tsMs: NOW - 10_000 })],
      routing: { quotaDial: 'slot-max' },
    }, { nowMs: NOW }).pill;
    assert.equal(blocked.health, 'blocked');
    assert.equal(blocked.tone, 'danger');
    assert.equal(blocked.marker, 'blocked');
    assert.equal(blocked.gaugeFraction, 1);

    const allStale = evaluateQuotaRisk({
      profiles: [slotBucket('ep-1', 'Endpoint Slot 1', { value: 70_000, cap: 80_000, label: 'Input tok/s', unit: 'tok/s', tsMs: NOW - 8 * MIN })],
      routing: { quotaDial: 'slot-max' },
    }, { nowMs: NOW }).pill;
    assert.equal(allStale.health, 'stale');
    assert.equal(allStale.severity, 'stale');
    assert.equal(allStale.tone, 'neutral');
    assert.equal(allStale.marker, 'ring');
    assert.equal(allStale.capProximityPct, null);
    assert.equal(allStale.gaugeFraction, null);
    assert.equal(allStale.headlineText, '\u2014');

    const unavailable = evaluateQuotaRisk({
      profiles: [slotBucket('ep-1', 'Endpoint Slot 1', { value: null, cap: null, ratio: null, label: null, tsMs: null })],
      routing: { quotaDial: 'slot-max' },
    }, { nowMs: NOW }).pill;
    assert.equal(unavailable.health, 'ok');
    assert.equal(unavailable.tone, 'neutral');
    assert.equal(unavailable.marker, 'none');
    assert.equal(unavailable.capProximityPct, null);
    assert.equal(unavailable.gaugeFraction, null);
    assert.equal(unavailable.headlineText, '\u2014');
    assert.match(unavailable.subheadlineText, /No usage reported/);

    const missingSource = evaluateQuotaRisk({
      profiles: [
        {
          bucket_key: 'openai:p1',
          bucket_id: 'p1',
          display_name: 'OpenAI Pool',
          provider: 'openai',
          capacity: 1_000,
          remaining_fraction: 0.1,
          window: '24h',
          reset_time_ms: NOW + 3_600_000,
          updated_ms: NOW,
        },
      ],
      routing: { quotaDial: 'unregistered-plugin' },
    }, { nowMs: NOW }).pill;
    assert.equal(missingSource.dialMode, 'plugin');
    assert.equal(missingSource.dialSource, 'unregistered-plugin');
    assert.equal(missingSource.capProximityPct, null);
    assert.equal(missingSource.gaugeFraction, null);
    assert.equal(missingSource.tone, 'neutral');
  });

  it('Edge case 3: multi-plugin coexistence obeys 3-tier precedence (explicit quotaDial -> defaultModel plugin dial -> default cap proximity)', () => {
    const baseInput = {
      models: [
        { id: 'slot-3-high', provider: 'gateway', bucket_id: 'general', available: true, meta: { slot_id: 'ep-3', in_config: true } },
        { id: 'gateway-standard', provider: 'gateway', bucket_id: 'general', available: true, meta: { in_config: true } },
        { id: 'beta-coder', provider: 'beta', bucket_id: 'credits', available: true, meta: { in_config: true } },
        { id: 'claude-opus-4-6', provider: 'anthropic', bucket_id: 'daily', available: true, meta: { in_config: true } },
      ],
      profiles: [
        {
          bucket_key: 'slot:ep-3',
          bucket_id: 'ep-3',
          display_name: 'Shared Slot 3',
          provider: 'gateway',
          sharing_scope: 'shared_pool',
          window: '5m',
          updated_ms: NOW - 10_000,
          meta: {
            regime: 'shared_guardrail',
            poolKind: 'slot',
            dial: {
              source: 'slot-max',
              value: 44_000,
              cap: 100_000,
              label: 'Input tok/s',
              unit: 'tok/s',
              window: '5m',
              tsMs: NOW - 10_000,
              staleAfterMs: 300_000,
              targetRoute: '?view=quota&tab=slots&window=5m&focus=slot:ep-3',
            },
          },
        },
        {
          bucket_key: 'gateway:general',
          bucket_id: 'general',
          display_name: 'Gateway Daily',
          provider: 'gateway',
          capacity: 5_000,
          capacity_unit: 'requests',
          remaining_fraction: 0.7,
          window: '24h',
          reset_time_ms: NOW + 3_600_000,
          updated_ms: NOW - 10_000,
        },
        {
          bucket_key: 'beta:credits',
          bucket_id: 'credits',
          display_name: 'Beta Credits',
          provider: 'beta',
          capacity: 500,
          capacity_unit: 'credits',
          remaining_fraction: 0.4,
          window: '24h',
          reset_time_ms: NOW + 3_600_000,
          updated_ms: NOW - 10_000,
          meta: {
            dial: {
              source: 'beta',
              value: 260,
              cap: 500,
              label: 'Credit burn',
              unit: 'credits',
              window: '24h',
              tsMs: NOW - 10_000,
            },
          },
        },
        {
          bucket_key: 'anthropic:daily',
          bucket_id: 'daily',
          display_name: 'Anthropic Daily',
          provider: 'anthropic',
          capacity: 2_000,
          capacity_unit: 'requests',
          remaining_fraction: 0.12,
          window: '24h',
          reset_time_ms: NOW + 3_600_000,
          updated_ms: NOW - 10_000,
        },
      ],
    };

    // Tier 2a: defaultModel on slot-3-high auto-selects 'slot-max' (44% Input tok/s).
    const autoSlot = evaluateQuotaRisk({ ...baseInput, routing: { defaultModel: 'slot-3-high' } }, { nowMs: NOW }).pill;
    assert.equal(autoSlot.dialMode, 'plugin');
    assert.equal(autoSlot.dialSource, 'slot-max');
    assert.equal(autoSlot.capProximityPct, 44);

    // Tier 2b: defaultModel on beta-coder auto-selects 'beta' (52% Credit burn).
    const autoBeta = evaluateQuotaRisk({ ...baseInput, routing: { defaultModel: 'beta-coder' } }, { nowMs: NOW }).pill;
    assert.equal(autoBeta.dialMode, 'plugin');
    assert.equal(autoBeta.dialSource, 'beta');
    assert.equal(autoBeta.capProximityPct, 52);

    // Tier 3a: defaultModel on claude-opus-4-6 (no custom dial) falls through to default max cap proximity (88% Anthropic Daily).
    const defaultAnthropic = evaluateQuotaRisk({ ...baseInput, routing: { defaultModel: 'claude-opus-4-6' } }, { nowMs: NOW }).pill;
    assert.equal(defaultAnthropic.dialMode, 'default');
    assert.equal(defaultAnthropic.dialSource, null);
    assert.equal(defaultAnthropic.capProximityPct, 88);
    assert.equal(defaultAnthropic.governingBucket?.bucketKey, 'anthropic:daily');

    // Tier 3b: defaultModel on gateway-standard (own bucket has dial=null, sibling slot has 'slot-max') does NOT get hijacked by slot-max.
    const defaultGatewayStd = evaluateQuotaRisk({ ...baseInput, routing: { defaultModel: 'gateway-standard' } }, { nowMs: NOW }).pill;
    assert.equal(defaultGatewayStd.dialMode, 'default');
    assert.equal(defaultGatewayStd.capProximityPct, 88);

    // Tier 1a: explicit quotaDial='slot-max' wins even when defaultModel is claude-opus-4-6.
    const explicitSlot = evaluateQuotaRisk({
      ...baseInput,
      routing: { defaultModel: 'claude-opus-4-6', quotaDial: 'slot-max' },
    }, { nowMs: NOW }).pill;
    assert.equal(explicitSlot.dialMode, 'plugin');
    assert.equal(explicitSlot.dialSource, 'slot-max');
    assert.equal(explicitSlot.capProximityPct, 44);

    // Tier 1b: explicit quotaDial='default' forces generic max cap proximity (88%) even when defaultModel is slot-3-high.
    const explicitDefault = evaluateQuotaRisk({
      ...baseInput,
      routing: { defaultModel: 'slot-3-high', quotaDial: 'default' },
    }, { nowMs: NOW }).pill;
    assert.equal(explicitDefault.dialMode, 'default');
    assert.equal(explicitDefault.dialSource, null);
    assert.equal(explicitDefault.capProximityPct, 88);
    assert.equal(explicitDefault.governingBucket?.bucketKey, 'anthropic:daily');

    // Tier 1c: explicit quotaDial='anthropic' scopes cap proximity to the anthropic provider.
    const explicitProv = evaluateQuotaRisk({
      ...baseInput,
      routing: { defaultModel: 'slot-3-high', quotaDial: 'anthropic' },
    }, { nowMs: NOW }).pill;
    assert.equal(explicitProv.dialMode, 'default');
    assert.equal(explicitProv.dialSource, 'anthropic');
    assert.equal(explicitProv.capProximityPct, 88);
  });

  it('R1 regressions: compareBucketsByRisk null-ETA/remaining secondary sort, one-sided warnPct, strict quotaDial=default & is_default auto-wiring', () => {
    // (a) Null-ETA buckets sort by remainingPct ascending (0.4 before 0.9), not input order (no Infinity - Infinity NaN).
    const remSorted = evaluateQuotaRisk(
      {
        profiles: [
          { bucket_key: 'p:high', bucket_id: 'high', display_name: 'High', provider: 'p', remaining_fraction: 0.9, updated_ms: NOW - 5_000 },
          { bucket_key: 'p:low', bucket_id: 'low', display_name: 'Low', provider: 'p', remaining_fraction: 0.4, updated_ms: NOW - 5_000 },
        ],
      },
      { nowMs: NOW },
    );
    assert.deepEqual(remSorted.buckets.map((b) => b.bucketKey), ['p:low', 'p:high']);

    // (b) Both etaHrs === null and remainingPct === null (unmetered & rate_ceiling) still sort by secondary displayName / 5m usage.
    const unmeteredSorted = evaluateQuotaRisk(
      {
        profiles: [
          { bucket_key: 'p:z', bucket_id: 'z', display_name: 'Zeta', provider: 'p', no_limit: true, updated_ms: NOW - 5_000 },
          { bucket_key: 'p:a', bucket_id: 'a', display_name: 'Alpha', provider: 'p', no_limit: true, updated_ms: NOW - 5_000 },
        ],
      },
      { nowMs: NOW },
    );
    assert.deepEqual(unmeteredSorted.buckets.map((b) => b.bucketKey), ['p:a', 'p:z']);

    // (c) One-sided warnPct > 90 never yields warnPct > dangerPct; is_default: true auto-wires plugin dial even without routing.defaultModel.
    const oneSided = evaluateQuotaRisk(
      {
        models: [{ id: 'ep-1-m', provider: 'gateway', bucket_id: 'ep-1', available: true, is_default: true }],
        profiles: [
          {
            bucket_key: 'gateway:ep-1',
            bucket_id: 'ep-1',
            display_name: 'Gateway 1',
            provider: 'gateway',
            updated_ms: NOW - 5_000,
            meta: { dial: { source: 'gw-dial', ratio: 0.92, warnPct: 95, tsMs: NOW - 5_000 } },
          },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(oneSided.pill.dialMode, 'plugin');
    assert.equal(oneSided.pill.dialSource, 'gw-dial');
    assert.equal(oneSided.pill.severity, 'ok');
    assert.equal(oneSided.buckets[0]?.dial?.warnPct, 95);
    assert.equal(oneSided.buckets[0]?.dial?.dangerPct, 95);

    // (d) quotaDial='default' ignores dial-only buckets that have no generic capacity/remaining/rate signal (even at 99% dial ratio),
    // and never leaks a fresh meta.dial from an expired windowed_pool.
    const forcedDefaultNoLeak = evaluateQuotaRisk(
      {
        models: [
          { id: 'dial-only', provider: 'gateway', bucket_id: 'd1', available: true, is_default: true },
          { id: 'oss-m', provider: 'openai', bucket_id: 't1', available: true, meta: { in_config: true } },
        ],
        profiles: [
          {
            bucket_key: 'gateway:d1',
            bucket_id: 'd1',
            display_name: 'Dial Only',
            provider: 'gateway',
            capacity: 100,
            updated_ms: NOW - 5_000,
            meta: { dial: { source: 'gw-dial', ratio: 0.99, tsMs: NOW - 5_000 } },
          },
          {
            bucket_key: 'openai:expired',
            bucket_id: 'expired',
            display_name: 'Expired',
            provider: 'openai',
            capacity: 100,
            remaining_fraction: 0.05,
            reset_time_ms: NOW - 60_000,
            updated_ms: NOW - 120_000,
            meta: { dial: { source: 'gw-dial', ratio: 0.95, tsMs: NOW - 5_000 } },
          },
          {
            bucket_key: 'openai:t1',
            bucket_id: 't1',
            display_name: 'OpenAI T1',
            provider: 'openai',
            capacity: 1000,
            used_units_est: 250,
            updated_ms: NOW - 5_000,
          },
        ],
        routing: { defaultModel: 'dial-only', quotaDial: 'default' },
      },
      { nowMs: NOW },
    );
    assert.equal(forcedDefaultNoLeak.pill.dialMode, 'default');
    assert.equal(forcedDefaultNoLeak.pill.capProximityPct, 25);
    assert.equal(forcedDefaultNoLeak.pill.governingBucket?.bucketKey, 'openai:t1');
  });
});

describe('Quota UX, scroll, aligned-5m freshness & drawer polish (task-6268)', () => {
  const NOW = 1_776_000_000_000;
  const MIN = 60_000;

  it('Item 1: topbar pill & overview navigation never auto-open slide-over drawer via focus param', () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:live-1',
            bucket_id: 'live-1',
            display_name: 'Live Slot 1',
            provider: 'router',
            updated_ms: NOW - 30_000,
            meta: {
              poolKind: 'slot',
              metrics5m: [
                { id: 'input_tps', label: 'Input tok/s', usage: 10_000, level: 25_000, unit: 'tok/s', tsMs: NOW - 60_000 },
              ],
            },
          },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(snap.pill.targetUrl, '?view=quota');
    assert.doesNotMatch(snap.pill.targetUrl, /[?&]focus=/);
    // Explicit focus only appears when caller passes pool directly.
    assert.equal(formatQuotaRoute({ window: '5m' }), '?view=quota');
    assert.equal(formatQuotaRoute({ window: '5m', pool: 'slot:live-1' }), '?view=quota&focus=slot%3Alive-1');
  });

  it('Item 2: live aligned-5m bin stays fresh while collector is healthy, but expires strictly when collector stalls', () => {
    // Healthy collector refreshed 45s ago; remote aligned 5m bin ended 6.5m ago -> still fresh.
    const liveRollover = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:rollover-live',
            bucket_id: 'rollover-live',
            display_name: 'Rollover Live Slot',
            provider: 'router',
            updated_ms: NOW - 45_000,
            stale_after_ms: 15 * MIN,
            meta: {
              poolKind: 'slot',
              metrics5m: [
                { id: 'input_tps', label: 'Input tok/s', usage: 12_500, level: 25_000, unit: 'tok/s', tsMs: NOW - 6.5 * MIN },
              ],
            },
          },
        ],
      },
      { nowMs: NOW },
    );
    const liveB = liveRollover.buckets[0]!;
    assert.equal(liveB.metrics5m[0]?.isFresh5m, true);
    assert.equal(liveB.metrics5m[0]?.state, 'ok');
    assert.equal(liveB.maxUsage5mPct, 50);

    // Same 6.5m-old bin, but collector itself has NOT refreshed in 6.5m -> strictly stale.
    const stalledCollector = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:rollover-stalled',
            bucket_id: 'rollover-stalled',
            display_name: 'Rollover Stalled Slot',
            provider: 'router',
            updated_ms: NOW - 6.5 * MIN,
            stale_after_ms: 15 * MIN,
            meta: {
              poolKind: 'slot',
              metrics5m: [
                { id: 'input_tps', label: 'Input tok/s', usage: 12_500, level: 25_000, unit: 'tok/s', tsMs: NOW - 6.5 * MIN },
              ],
            },
          },
        ],
      },
      { nowMs: NOW },
    );
    const stalledB = stalledCollector.buckets[0]!;
    assert.equal(stalledB.metrics5m[0]?.isFresh5m, false);
    assert.equal(stalledB.metrics5m[0]?.state, 'stale');
    assert.equal(stalledB.maxUsage5mPct, null);
  });

  it('Items 4 & 6: Quota page view and shared imp-drawer enforce vertical scrolling and non-shrinking flex children', () => {
    const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
    const quotaCss = readFileSync(join(repoRoot, 'packages/models/ui/quota.css'), 'utf8');
    const drawerCss = readFileSync(join(repoRoot, 'clients/web/components/drawer.css'), 'utf8');
    assert.match(
      quotaCss,
      /@scope\s*\(imp-models-quota-view\)[^{]*\{\s*:scope\s*\{[^}]*block-size:\s*100%;[^}]*min-block-size:\s*0;[^}]*overflow-x:\s*hidden;[^}]*overflow-y:\s*auto;[^}]*touch-action:\s*pan-y;/s,
    );
    assert.match(quotaCss, /:scope\s*>\s*:not\(imp-models-quota-drawer\)\s*\{[^}]*flex-shrink:\s*0;/s);
    assert.match(drawerCss, /overflow-y:\s*auto;[^}]*touch-action:\s*pan-y;/s);
    assert.doesNotMatch(drawerCss, /:scope\s*>\s*(?:\*|:not\([^)]*\))\s*\{\s*flex-shrink:\s*0;/s);
    assert.match(
      drawerCss,
      /\.imp-drawer-head,\s*:scope\s*>\s*\[data-slot='header'\],\s*:scope\s*>\s*\[data-slot='actions'\],\s*:scope\s*>\s*\[data-slot='footer'\]\s*\{\s*flex-shrink:\s*0;\s*\}/s,
    );
  });

  it('task-17: mobile compact-slots Refresh CSS preserves <imp-button> spinner overlay and refresh controls bind imp-action', () => {
    const quotaCss = readFileSync(join(UI_DIR, 'quota.css'), 'utf8');
    // Must never hide all direct <span> children of [data-part="refresh"] (hides <span data-part="overlay"> spinner).
    assert.doesNotMatch(quotaCss, /\[data-part=['"]refresh['"]\]\s*>\s*span\b/);
    assert.match(
      quotaCss,
      /:scope\[data-compact-slots\]\s*\[data-part='refresh'\]\s*>\s*\[data-part='refresh-label'\]\s*\{\s*display:\s*none;\s*\}/,
    );
    assert.match(
      quotaCss,
      /@media\s*\(max-width:\s*600px\)\s*\{[^}]*\[data-part='refresh'\][^}]*min-block-size:\s*var\(--imp-touch-min\);\s*min-inline-size:\s*var\(--imp-touch-min\);/s,
    );

    const quotaTs = readFileSync(join(UI_DIR, 'quota.ts'), 'utf8');
    const drawerTs = readFileSync(join(UI_DIR, 'quota_drawer.ts'), 'utf8');
    const pillTs = readFileSync(join(UI_DIR, 'quota_pill.ts'), 'utf8');
    // <imp-button> emits `imp-action` for click, tap, Enter, Space, and drivable press (not `click` on keyboard).
    assert.match(quotaTs, /this\.#refreshBtn!\.addEventListener\('imp-action'/);
    assert.match(quotaTs, /inlineRetry\.addEventListener\('imp-action'/);
    assert.match(quotaTs, /statePrimary\.addEventListener\('imp-action'/);
    assert.match(drawerTs, /this\.#refreshBtn!\.addEventListener\(\s*'imp-action'/);
    assert.match(pillTs, /this\.#refreshBtn!\.addEventListener\('imp-action'/);
    assert.match(pillTs, /this\.#staleRefreshBtn!\.addEventListener\('imp-action'/);
    // Never overwrite <imp-button>.textContent after connect, which strips its Light-DOM spinner overlay.
    assert.doesNotMatch(quotaTs, /#statePrimaryBtn!\.textContent\s*=/);
    assert.doesNotMatch(quotaTs, /#refreshBtn!\.textContent\s*=/);
    assert.doesNotMatch(drawerTs, /#refreshBtn!\.textContent\s*=/);
  });

  it('task-20: Quota Slots omits hidden pools disclosure and Guardrails button, and places window tabs above slot cards', () => {
    const quotaTs = readFileSync(join(UI_DIR, 'quota.ts'), 'utf8');
    const guardrailsTs = readFileSync(join(UI_DIR, 'quota_guardrails.ts'), 'utf8');
    const quotaCss = readFileSync(join(UI_DIR, 'quota.css'), 'utf8');

    // Hidden pools are strictly excluded from Slots and the legacy hidden-pools disclosure is gone.
    assert.match(quotaTs, /scope:\s*'shared-slot',\s*includeHidden:\s*false/);
    assert.doesNotMatch(quotaTs, /hidden-footer|toggle-hidden/);

    // Redundant Slots Guardrails button, unused callback, and bottom footer wrapper/CSS are removed.
    assert.doesNotMatch(guardrailsTs, /open-guardrails-btn|onChangeScope|slot-compact-foot/);
    assert.doesNotMatch(quotaTs, /onChangeScope/);
    assert.doesNotMatch(quotaCss, /slot-compact-foot/);
    assert.match(quotaCss, /\[data-part='slot-panel-bar'\]/);

    // Compact Slots panel appends the window-tabs header bar before the slot grid, with only Slots + Models tabs.
    const barIdx = guardrailsTs.indexOf('wrap.append(topBar);');
    const gridIdx = guardrailsTs.indexOf('wrap.append(grid);');
    assert.ok(barIdx > 0 && gridIdx > barIdx, 'slot-window-tabs topBar must be appended before slot-grid');
    assert.doesNotMatch(quotaTs, /id:\s*'(?:all|per-user|guardrails)',\s*label:\s*'(?:All|User|Rules)'/);
  });

  it('task-130: pins quota dial to 5m window across all selected durations and handles boundary cases', async () => {
    const allWindows = ['7d', '24h', '6h', '1h', '5m'] as const;
    const mkWindowedSlot = (
      id: string,
      opts: {
        readonly dial5mRatio: number | null;
        readonly dialCap?: number | null;
        readonly dialTsMs?: number | null;
        readonly w1hInPct?: number;
        readonly w6hInPct?: number;
        readonly w24hInPct?: number;
        readonly w24hQpsPct?: number;
        readonly w7dInPct?: number;
        readonly share?: number;
        readonly minFloorIn?: number;
        readonly updatedMs?: number;
        readonly withDial?: boolean;
        readonly includeW24h?: boolean;
        readonly wouldTrigger?: boolean;
        readonly missing5m?: boolean;
      },
    ) => {
      const share = opts.share ?? 0.25;
      const minFloorIn = opts.minFloorIn ?? 25_000;
      const poolIn = 4_000_000; // 25% ceiling = 1_000_000 tok/s
      const ceilIn = Math.max(minFloorIn, share * poolIn);
      const poolQps = 20; // 25% ceiling = 5 req/s
      const ceilQps = Math.max(share === 0 && minFloorIn === 0 ? 0 : 1, share * poolQps);
      const upd = opts.updatedMs ?? NOW - MIN;
      const mkWin = (hrs: number, inPct: number, qpsPct: number) => ({
        observedHours: hrs,
        totalHours: hrs,
        mineRequests: (qpsPct / 100) * ceilQps * hrs * 3600,
        poolRequests: poolQps * hrs * 3600,
        mineTokensIn: (inPct / 100) * ceilIn * hrs * 3600,
        poolTokensIn: poolIn * hrs * 3600,
        mineTokensOut: 0,
        poolTokensOut: 40_000 * hrs * 3600,
      });
      return {
        bucket_key: `slot:${id}`,
        bucket_id: id,
        display_name: `Shared ${id}`,
        provider: 'router',
        sharing_scope: 'shared_pool',
        updated_ms: upd,
        meta: {
          poolKind: 'slot',
          regime: 'shared_guardrail',
          ...(opts.missing5m
            ? {
                metrics5m: [
                  { id: 'qps', label: 'QPS', usage: null, level: null, unit: 'req/s', shareLimit: share, tsMs: upd },
                  { id: 'input_tps', label: 'Input tok/s', usage: null, level: null, unit: 'tok/s', shareLimit: share, tsMs: upd },
                  { id: 'output_tps', label: 'Output tok/s', usage: null, level: null, unit: 'tok/s', shareLimit: share, tsMs: upd },
                ],
              }
            : {}),
          guardrail: {
            slotId: id,
            updatedMs: upd,
            sampleTsMs: upd,
            requireOverload: true,
            endpointOverloaded: false,
            volumeFloorMet: true,
            wouldTrigger: opts.wouldTrigger ?? false,
            dims: {
              qps: { mine: (opts.dial5mRatio ?? 0) * ceilQps, pool: poolQps, minFloor: share === 0 && minFloorIn === 0 ? 0 : 1, shareFraction: share, effectiveCeiling: ceilQps, proximity: opts.dial5mRatio ?? 0 },
              input_tps: { mine: 0, pool: poolIn, minFloor: minFloorIn, shareFraction: share, effectiveCeiling: ceilIn, proximity: 0 },
              output_tps: { mine: 0, pool: 40_000, minFloor: share === 0 && minFloorIn === 0 ? 0 : 500, shareFraction: share, effectiveCeiling: Math.max(share === 0 && minFloorIn === 0 ? 0 : 500, share * 40_000), proximity: 0 },
            },
            windows: {
              ...(opts.w1hInPct !== undefined ? { w1h: mkWin(1, opts.w1hInPct, 0) } : {}),
              ...(opts.w6hInPct !== undefined ? { w6h: mkWin(6, opts.w6hInPct, 0) } : {}),
              ...(opts.includeW24h !== false ? { w24h: mkWin(24, opts.w24hInPct ?? 0, opts.w24hQpsPct ?? 0) } : {}),
              ...(opts.w7dInPct !== undefined ? { w7d: mkWin(168, opts.w7dInPct, 0) } : {}),
            },
          },
          ...(opts.withDial !== false
            ? {
                dial: {
                  source: 'slot-max',
                  ...(opts.dialCap !== undefined ? { value: 0, cap: opts.dialCap } : {}),
                  ratio: opts.dial5mRatio,
                  label: 'QPS',
                  unit: 'req/s',
                  window: '5m',
                  tsMs: opts.dialTsMs !== undefined ? opts.dialTsMs : upd,
                  staleAfterMs: DEFAULT_QUOTA_STALE_AFTER_MS,
                },
              }
            : {}),
        },
      };
    };
    const pickPill = (pill: ReturnType<typeof evaluateQuotaRisk>['pill']) => ({
      health: pill.health,
      severity: pill.severity,
      tone: pill.tone,
      marker: pill.marker,
      dialMode: pill.dialMode,
      dialSource: pill.dialSource,
      capProximityPct: pill.capProximityPct,
      gaugeFraction: pill.gaugeFraction,
      metricLabel: pill.metricLabel,
      windowLabel: pill.windowLabel,
      governing: pill.governingBucket?.bucketKey ?? null,
      targetUrl: pill.targetUrl,
      headlineText: pill.headlineText,
      subheadlineText: pill.subheadlineText,
      tooltip: pill.tooltip,
      ariaLabel: pill.ariaLabel,
      popover: pill.popoverBuckets.map((b) => [b.bucketKey, b.dial?.proximityPct ?? b.capProximityPct, b.dial?.window ?? b.capWindowLabel]),
    });

    // Repro: 5m plugin dial is 1.18% QPS (rounds to 1%), while 1h/6h/24h/7d slot-card peaks reach 2.8%/5.4%/8.9%/9.3% Input.
    const input = {
      profiles: [
        mkWindowedSlot('s1', { dial5mRatio: 0, w1hInPct: 0.4, w6hInPct: 0.4, w24hInPct: 0.5, w24hQpsPct: 0.3, w7dInPct: 0.5 }),
        mkWindowedSlot('s2', { dial5mRatio: 0, w1hInPct: 0, w6hInPct: 0, w24hInPct: 0, w24hQpsPct: 0, w7dInPct: 0 }),
        mkWindowedSlot('s3', { dial5mRatio: 0.0118, w1hInPct: 2.8, w6hInPct: 5.4, w24hInPct: 8.9, w24hQpsPct: 7.2, w7dInPct: 9.3 }),
        mkWindowedSlot('s4', { dial5mRatio: 0.003, w1hInPct: 0.1, w6hInPct: 0.8, w24hInPct: 1.2, w24hQpsPct: 1.2, w7dInPct: 1.4 }),
      ],
      routing: { quotaDial: 'slot-max' },
    };
    const expectedS3InPct = { '5m': 0, '1h': 2.8, '6h': 5.4, '24h': 8.9, '7d': 9.3 } as const;
    const base5m = evaluateQuotaRisk(input, { nowMs: NOW, window: '5m' });
    assert.equal(base5m.pill.dialMode, 'plugin');
    assert.equal(base5m.pill.capProximityPct, 1.18);
    assert.equal(base5m.pill.gaugeFraction, 0.0118);
    assert.equal(formatDialPctNumber(base5m.pill.capProximityPct), '1');
    assert.equal(base5m.pill.metricLabel, 'QPS');
    assert.equal(base5m.pill.windowLabel, '5m');
    assert.equal(base5m.pill.governingBucket?.bucketKey, 'slot:s3');
    assert.equal(base5m.pill.tone, 'ok');
    assert.equal(base5m.pill.targetUrl, '?view=quota');
    assert.equal(base5m.pill.subheadlineText, 'Shared s3 · QPS · 5m');
    assert.match(base5m.pill.tooltip, /1\.18% of cap.*Shared s3 · QPS \(5m\)/);
    assert.match(base5m.pill.ariaLabel, /1\.18% of cap.*Shared s3 · QPS \(5m\), healthy/);
    assert.equal(base5m.pill.popoverBuckets[0]?.dial?.proximityPct, 1.18);
    assert.equal(base5m.pill.popoverBuckets[0]?.dial?.window, '5m');

    for (const win of allWindows) {
      const snap = evaluateQuotaRisk(input, { nowMs: NOW, window: win });
      assert.equal(snap.windowId, win);
      assert.deepEqual(pickPill(snap.pill), pickPill(base5m.pill), `dial must stay pinned to 5m on window=${win}`);
      const s3 = snap.buckets.find((b) => b.bucketKey === 'slot:s3')!;
      const s3In = evaluateSlotMetrics(s3, win).find((e) => e.key === 'input_tps')!;
      assert.equal(s3In.pctOfLevel, expectedS3InPct[win], `slot card metric must still track window=${win}`);
    }

    // Loading directly on 7d and switching windows via controller keeps the dial anchored to 5m.
    const ctl = createModelsQuotaController({
      transport: { load: async () => input, refresh: async () => {} },
      initialWindow: '7d',
      now: () => NOW,
      notify: false,
    });
    for (const win of allWindows) {
      const snap = await ctl.reload(win);
      assert.equal(snap.windowId, win);
      assert.deepEqual(pickPill(snap.pill), pickPill(base5m.pill));
    }
    ctl.dispose();

    // Generic default mode (no plugin dial) also stays pinned to 5m across every selected window.
    const defInput = {
      profiles: [mkWindowedSlot('s3', { dial5mRatio: 0.01, w1hInPct: 2.8, w6hInPct: 5.4, w24hInPct: 8.9, w7dInPct: 9.3, withDial: false })],
    };
    const def5m = evaluateQuotaRisk(defInput, { nowMs: NOW, window: '5m' });
    assert.equal(def5m.pill.dialMode, 'default');
    assert.equal(def5m.pill.capProximityPct, 1);
    assert.equal(def5m.pill.gaugeFraction, 0.01);
    assert.equal(def5m.pill.windowLabel, '5m');
    assert.equal(def5m.pill.tone, 'ok');
    assert.match(def5m.pill.tooltip, /Shared s3 · QPS · 5m/);
    assert.match(def5m.pill.ariaLabel, /Shared s3, QPS, 5m, healthy/);
    for (const win of allWindows) {
      assert.deepEqual(pickPill(evaluateQuotaRisk(defInput, { nowMs: NOW, window: win }).pill), pickPill(def5m.pill));
    }

    // Boundary cases on non-5m windows (with conflicting 24h/7d averages): 0%, sub-1%, missing/unprobed 5m,
    // warn, 100%, >100% clamped arc, 0% blocked cap, tripped/throttled 5m, mixed missing-24h/stale, stale-only, empty.
    for (const win of allWindows) {
      const zeroSnap = evaluateQuotaRisk(
        { profiles: [mkWindowedSlot('z', { dial5mRatio: 0, w24hInPct: 8.9, w7dInPct: 9.3 })], routing: { quotaDial: 'slot-max' } },
        { nowMs: NOW, window: win },
      );
      assert.equal(zeroSnap.pill.capProximityPct, 0);
      assert.equal(zeroSnap.pill.gaugeFraction, 0);
      assert.equal(zeroSnap.pill.tone, 'ok');
      assert.equal(zeroSnap.pill.windowLabel, '5m');
      assert.match(zeroSnap.pill.tooltip, /0% of cap.*\(5m\)/);

      const missingPlugin = evaluateQuotaRisk(
        { profiles: [mkWindowedSlot('m', { dial5mRatio: null, dialTsMs: null, w24hInPct: 8.9, w7dInPct: 9.3 })], routing: { quotaDial: 'slot-max' } },
        { nowMs: NOW, window: win },
      );
      assert.equal(missingPlugin.pill.capProximityPct, null);
      assert.equal(missingPlugin.pill.gaugeFraction, null);
      assert.equal(missingPlugin.pill.tone, 'neutral');
      assert.equal(missingPlugin.pill.headlineText, '\u2014');
      assert.equal(missingPlugin.pill.windowLabel, '5m');
      assert.match(missingPlugin.pill.tooltip, /no usage reported · Shared m \(5m\)/);
      assert.match(missingPlugin.pill.ariaLabel, /no usage reported for Shared m \(5m\)/);

      const missingDefault = evaluateQuotaRisk(
        { profiles: [mkWindowedSlot('md', { dial5mRatio: null, missing5m: true, withDial: false, w24hInPct: 8.9, w24hQpsPct: 5, w7dInPct: 9.3 })] },
        { nowMs: NOW, window: win },
      );
      assert.equal(missingDefault.pill.capProximityPct, null);
      assert.equal(missingDefault.pill.gaugeFraction, null);
      assert.equal(missingDefault.pill.tone, 'neutral');
      assert.equal(missingDefault.pill.headlineText, '\u2014');
      assert.equal(missingDefault.pill.windowLabel, '5m');

      const overSnap = evaluateQuotaRisk(
        { profiles: [mkWindowedSlot('o', { dial5mRatio: 1.25, w24hInPct: 2, w7dInPct: 1.5 })], routing: { quotaDial: 'slot-max' } },
        { nowMs: NOW, window: win },
      );
      assert.equal(overSnap.pill.capProximityPct, 125);
      assert.equal(overSnap.pill.gaugeFraction, 1);
      assert.equal(overSnap.pill.tone, 'danger');
      assert.equal(overSnap.pill.marker, 'dot');
      assert.equal(overSnap.pill.windowLabel, '5m');
      assert.match(overSnap.pill.tooltip, /125% of cap.*\(5m\)/);
    }

    const sub1Snap = evaluateQuotaRisk({ profiles: [mkWindowedSlot('sub', { dial5mRatio: 0.003, w7dInPct: 9.3 })], routing: { quotaDial: 'slot-max' } }, { nowMs: NOW, window: '7d' });
    assert.equal(sub1Snap.pill.capProximityPct, 0.3);
    assert.equal(sub1Snap.pill.gaugeFraction, 0.003);
    assert.equal(formatDialPctNumber(0), '0');
    assert.equal(formatDialPctNumber(0.3), '<1');
    assert.equal(formatDialPctNumber(0.01), '<1');
    assert.equal(formatDialPctNumber(0.8), '1');

    const warnSnap = evaluateQuotaRisk({
      profiles: [
        mkWindowedSlot('low5m-high7d', { dial5mRatio: 0.01, w24hInPct: 95, w7dInPct: 95 }),
        mkWindowedSlot('w', { dial5mRatio: 0.8, w24hInPct: 2, w7dInPct: 2 }),
      ],
      routing: { quotaDial: 'slot-max' },
    }, { nowMs: NOW, window: '7d' });
    assert.equal(warnSnap.pill.governingBucket?.bucketKey, 'slot:w');
    assert.equal(warnSnap.pill.capProximityPct, 80);
    assert.equal(warnSnap.pill.gaugeFraction, 0.8);
    assert.equal(warnSnap.pill.tone, 'warn');
    assert.equal(warnSnap.pill.marker, 'triangle');

    const fullSnap = evaluateQuotaRisk({ profiles: [mkWindowedSlot('f', { dial5mRatio: 1, w7dInPct: 2 })], routing: { quotaDial: 'slot-max' } }, { nowMs: NOW, window: '7d' });
    assert.equal(fullSnap.pill.capProximityPct, 100);
    assert.equal(fullSnap.pill.gaugeFraction, 1);
    assert.equal(fullSnap.pill.tone, 'danger');
    assert.equal(formatDialPctNumber(100), '100');
    assert.equal(formatDialPctNumber(125), '125');

    const blkSnap = evaluateQuotaRisk({ profiles: [mkWindowedSlot('b', { dial5mRatio: null, dialCap: 0, w7dInPct: 2, share: 0, minFloorIn: 0 })], routing: { quotaDial: 'slot-max' } }, { nowMs: NOW, window: '7d' });
    assert.equal(blkSnap.pill.health, 'blocked');
    assert.equal(blkSnap.pill.tone, 'danger');
    assert.equal(blkSnap.pill.marker, 'blocked');
    assert.equal(blkSnap.pill.gaugeFraction, 1);
    assert.equal(blkSnap.pill.windowLabel, '5m');
    assert.equal(formatDialPctNumber(50, true), '100');

    const trippedSnap = evaluateQuotaRisk({ profiles: [mkWindowedSlot('t', { dial5mRatio: 1.1, wouldTrigger: true, w7dInPct: 2 })], routing: { quotaDial: 'slot-max' } }, { nowMs: NOW, window: '7d' });
    assert.equal(trippedSnap.pill.health, 'blocked');
    assert.equal(trippedSnap.pill.tone, 'danger');
    assert.equal(trippedSnap.pill.gaugeFraction, 1);
    assert.equal(trippedSnap.pill.capProximityPct, 110);
    assert.equal(trippedSnap.pill.windowLabel, '5m');
    assert.match(trippedSnap.pill.tooltip, /Blocked · 110% of cap.*\(5m\)/);

    const mixedSnap = evaluateQuotaRisk({
      profiles: [
        mkWindowedSlot('s-ok', { dial5mRatio: 0.01, w24hInPct: 8.9, w7dInPct: 9.3 }),
        mkWindowedSlot('s-no24', { dial5mRatio: 0.5, includeW24h: false }),
        mkWindowedSlot('s-stale', { dial5mRatio: 0.9, w24hInPct: 95, w7dInPct: 95, updatedMs: NOW - 20 * MIN }),
      ],
      routing: { quotaDial: 'slot-max' },
    }, { nowMs: NOW, window: '7d' });
    assert.equal(mixedSnap.pill.capProximityPct, 50);
    assert.equal(mixedSnap.pill.governingBucket?.bucketKey, 'slot:s-no24');
    assert.equal(mixedSnap.pill.windowLabel, '5m');
    assert.equal(mixedSnap.pill.hasStale, true);

    const staleOnly = evaluateQuotaRisk({ profiles: [mkWindowedSlot('st', { dial5mRatio: 0.5, w7dInPct: 50, updatedMs: NOW - 20 * MIN })], routing: { quotaDial: 'slot-max' } }, { nowMs: NOW, window: '7d' });
    assert.equal(staleOnly.pill.health, 'stale');
    assert.equal(staleOnly.pill.gaugeFraction, null);
    assert.equal(staleOnly.pill.windowLabel, '5m');
    assert.match(staleOnly.pill.tooltip, /Shared st \(5m\)/);

    const emptySnap = evaluateQuotaRisk({}, { nowMs: NOW, window: '7d' });
    assert.equal(emptySnap.pill.gaugeFraction, null);
    assert.equal(formatDialPctNumber(null), null);
    assert.equal(formatDialPctNumber(Number.NaN), null);
    assert.equal(formatDialPctNumber(Number.POSITIVE_INFINITY), null);
  });

  it('populates Uncached Mine tok/s and My % across 5m/1h/6h/24h/7d with clamping, 25k* floor, 0 vs missing, and merge preservation (task-93)', () => {
    const slotId = 'shared-slot-unc';
    const sampleTs = NOW - 30_000;
    const explicitBucket = {
      bucket_key: `slot:${slotId}`,
      bucket_id: slotId,
      display_name: 'Shared Slot Uncached',
      provider: 'shared-cloud',
      surface: 'prod',
      sharing_scope: 'shared_pool',
      window: '5m',
      updated_ms: NOW - 10_000,
      meta: {
        regime: 'shared_guardrail',
        poolKind: 'slot',
        staleAfterMs: 900_000,
        metrics5m: [
          { id: 'qps', label: 'QPS', usage: 1, level: 5, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.05, pool: 20, minFloor: 1, tsMs: sampleTs },
          { id: 'input_tps', label: 'Input tok/s', usage: 50_000, level: 500_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.025, pool: 2_000_000, minFloor: 25_000, tsMs: sampleTs },
          // 5m: pool 25% dominates (0.25 * 400k = 100k > 25k floor); 12k / 100k = 12%.
          { id: 'uncached_input_tps', label: 'Uncached input tok/s', usage: 12_000, level: 100_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.03, pool: 400_000, minFloor: 25_000, tsMs: sampleTs },
          { id: 'output_tps', label: 'Output tok/s', usage: 500, level: 10_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.0125, pool: 40_000, minFloor: 500, tsMs: sampleTs },
        ],
        guardrail: {
          slotId,
          updatedMs: NOW - 10_000,
          sampleTsMs: sampleTs,
          requireOverload: true,
          endpointOverloaded: false,
          volumeFloorMet: true,
          wouldTrigger: false,
          dims: {
            qps: { mine: 1, pool: 20, minFloor: 1, shareFraction: 0.25 },
            input_tps: { mine: 50_000, pool: 2_000_000, minFloor: 25_000, shareFraction: 0.25 },
            output_tps: { mine: 500, pool: 40_000, minFloor: 500, shareFraction: 0.25 },
          },
          series24h: [
            { tsMs: NOW - 5 * MIN, mineQps: 1, poolQps: 20, mineInTps: 50_000, poolInTps: 2_000_000, mineUncachedInTps: 12_000, poolUncachedInTps: 400_000, mineOutTps: 500, poolOutTps: 40_000 },
          ],
          windows: {
            w5m: {
              tsMs: sampleTs,
              mineRequests: 300, poolRequests: 6_000,
              mineTokensIn: 15_000_000, poolTokensIn: 600_000_000,
              mineTokensCached: 11_400_000, mineUncachedIn: 3_600_000, poolUncachedIn: 120_000_000,
              mineTokensOut: 150_000, poolTokensOut: 12_000_000,
            },
            // 1h: derived from mineTokensIn - mineTokensCached (no explicit mineUncachedIn);
            // pool uncached = 80k tok/s -> 25% = 20k < 25k* min floor -> 5k / 25k = 20%.
            w1h: {
              observedHours: 1, totalHours: 1,
              mineRequests: 360, poolRequests: 36_000,
              mineTokensIn: 180_000_000, mineTokensCached: 162_000_000,
              poolTokensIn: 3_600_000_000, poolUncachedIn: 80_000 * 3600,
              mineTokensOut: 1_800_000, poolTokensOut: 144_000_000,
            },
            // 6h: tokens_cached > tokens_in clamps to 0 (not negative, not missing).
            w6h: {
              observedHours: 6, totalHours: 6,
              mineRequests: 100, poolRequests: 216_000,
              mineTokensIn: 1_000_000, mineTokensCached: 2_500_000,
              poolTokensIn: 21_600 * 1_000_000, cacheHitPct: 90, // 100k tok/s uncached -> 25k ceiling
              mineTokensOut: 10_000, poolTokensOut: 21_600 * 10_000,
            },
            // 24h: explicit per-bucket clamped mineUncachedIn = 10k tok/s; pool 25% = 50k -> 20%.
            w24h: {
              observedHours: 24, totalHours: 24,
              mineRequests: 864, poolRequests: 864_000,
              mineTokensIn: 86_400 * 100_000, mineTokensCached: 86_400 * 95_000,
              mineUncachedIn: 86_400 * 10_000,
              poolTokensIn: 86_400 * 2_000_000, poolUncachedIn: 86_400 * 200_000,
              mineTokensOut: 86_400 * 1_000, poolTokensOut: 86_400 * 20_000,
            },
            // 7d: true 0 uncached usage with pool uncached reported (40k -> 25k* floor) -> 0 / 0%.
            w7d: {
              observedHours: 168, totalHours: 168,
              mineRequests: 0, poolRequests: 6_048_000,
              mineTokensIn: 0, mineTokensCached: 0, mineUncachedIn: 0,
              poolTokensIn: 604_800 * 500_000, poolUncachedIn: 604_800 * 40_000,
              mineTokensOut: 0, poolTokensOut: 604_800 * 10_000,
            },
          },
        },
      },
    };

    // Missing telemetry (no mineUncachedIn / mineTokensCached) stays '—', while 5m guardrail-only
    // bucket with w5m.mineUncachedIn and no metrics5m still populates 5m Uncached; unreported pool
    // keeps Mine populated and Thr / My % as '—'.
    const missingBucket = {
      bucket_key: 'slot:shared-slot-miss',
      bucket_id: 'shared-slot-miss',
      display_name: 'Shared Slot Missing',
      provider: 'shared-cloud',
      sharing_scope: 'shared_pool',
      window: '5m',
      updated_ms: NOW - 10_000,
      meta: {
        regime: 'shared_guardrail',
        poolKind: 'slot',
        guardrail: {
          slotId: 'shared-slot-miss',
          updatedMs: NOW - 10_000,
          sampleTsMs: sampleTs,
          dims: {
            qps: { mine: 0, pool: 2, minFloor: 1, shareFraction: 0.25 },
            input_tps: { mine: 0, pool: 0, minFloor: 25_000, shareFraction: 0.25 },
            output_tps: { mine: 0, pool: 0, minFloor: 500, shareFraction: 0.25 },
          },
          windows: {
            w5m: { tsMs: sampleTs, mineRequests: 0, poolRequests: 600, mineTokensIn: 0, poolTokensIn: 0, mineUncachedIn: 0, mineTokensOut: 0, poolTokensOut: 0 },
            w1h: { observedHours: 1, totalHours: 1, mineRequests: 10, poolRequests: 1000, mineTokensIn: 3_600_000, poolTokensIn: 360_000_000, cacheHitPct: 80, mineTokensOut: 0, poolTokensOut: 0 },
          },
        },
      },
    };

    // Fresher explicit `slot:*` row (grSample = bucket end > model latest.ts_ms = bucket start)
    // without uncached fields must preserve matching modelFallback uncached data, and must NOT
    // leak stale uncached data when mineTokensIn differs.
    const modelBacked = {
      id: 'slot-compat-m',
      display_name: 'Slot Compat',
      provider: 'shared-cloud',
      updated_ms: NOW - 2 * MIN,
      meta: JSON.stringify({
        slot_id: 'shared-slot-compat',
        slot_label: 'Slot Compat',
        guardrail_bounds: {
          slot_id: 'shared-slot-compat',
          status: 'available',
          user_source: 'local',
          endpoint_source: 'remote',
          updated_ms: NOW - 2 * MIN,
          bounds: {
            window_seconds: 300,
            max_qps: 1, max_qps_share: 0.25,
            max_input_tps: 25_000, max_input_tps_share: 0.25,
            max_output_tps: 500, max_output_tps_share: 0.25,
          },
          latest: {
            ts_ms: NOW - 2 * MIN,
            mine_qps: 1, endpoint_qps: 20,
            mine_input_tps: 100_000, endpoint_input_tps: 2_000_000,
            mine_uncached_input_tps: 10_000, endpoint_uncached_input_tps: 400_000,
            mine_output_tps: 500, endpoint_output_tps: 20_000,
          },
          series_24h: [
            {
              ts_ms: NOW - 2 * MIN,
              mine_qps: 1, endpoint_qps: 20,
              mine_input_tps: 100_000, endpoint_input_tps: 2_000_000,
              mine_uncached_input_tps: 10_000, endpoint_uncached_input_tps: 400_000,
              mine_output_tps: 500, endpoint_output_tps: 20_000,
            },
          ],
        },
        slot_telemetry: {
          slot_id: 'shared-slot-compat',
          status: 'ok',
          fair_share_fraction: 0.25,
          updated_ms: NOW - 2 * MIN,
          windows: {
            w1h: {
              user_observed_hours: 1, pool_observed_hours: 1, total_hours: 1,
              user: { requests: 3600, tokens_in: 360_000_000, tokens_cached: 324_000_000, tokens_out: 0 },
              pool: { requests: 72_000, tokens_in: 7_200_000_000, cache_hit_pct: 80, tokens_out: 0 },
            },
            w24h: {
              user_observed_hours: 24, pool_observed_hours: 24, total_hours: 24,
              user: { requests: 86_400, tokens_in: 8_640_000_000, tokens_cached: 7_776_000_000, tokens_out: 0 },
              pool: { requests: 1_728_000, tokens_in: 172_800_000_000, cache_hit_pct: 80, tokens_out: 0 },
            },
          },
        },
      }),
    };
    const modelOnlySnap = evaluateQuotaRisk({ models: [modelBacked] }, { nowMs: NOW, window: '1h' });
    const mfW1 = modelOnlySnap.buckets[0]!.slotDetail!.windowsRich.w1h!;
    const mfW24 = modelOnlySnap.buckets[0]!.slotDetail!.windowsRich.w24h!;
    const legacyExplicitBucket = {
      bucket_key: 'slot:shared-slot-compat',
      bucket_id: 'shared-slot-compat',
      display_name: 'Slot Compat',
      provider: 'shared-cloud',
      sharing_scope: 'shared_pool',
      window: '5m',
      updated_ms: NOW,
      meta: {
        regime: 'shared_guardrail',
        poolKind: 'slot',
        guardrail: {
          slotId: 'shared-slot-compat',
          updatedMs: NOW,
          sampleTsMs: NOW, // strictly greater than modelFallback.sampleTsMs
          dims: {
            qps: { mine: 1, pool: 20, minFloor: 1, shareFraction: 0.25 },
            input_tps: { mine: 100_000, pool: 2_000_000, minFloor: 25_000, shareFraction: 0.25 },
            output_tps: { mine: 500, pool: 20_000, minFloor: 500, shareFraction: 0.25 },
          },
          windows: {
            w1h: { observedHours: 1, totalHours: 1, mineRequests: mfW1.mineRequests!, poolRequests: mfW1.poolRequests!, mineTokensIn: mfW1.mineTokensIn!, poolTokensIn: mfW1.poolTokensIn!, mineTokensOut: 0, poolTokensOut: 0 },
            w24h: { observedHours: 24, totalHours: 24, mineRequests: 999, poolRequests: mfW24.poolRequests!, mineTokensIn: (mfW24.mineTokensIn ?? 0) + 123_456, poolTokensIn: mfW24.poolTokensIn!, mineTokensOut: 0, poolTokensOut: 0 },
          },
        },
      },
    };

    const snap = evaluateQuotaRisk(
      { profiles: [explicitBucket, missingBucket, legacyExplicitBucket], models: [modelBacked] },
      { nowMs: NOW, window: '5m' },
    );
    const b = snap.buckets.find((x) => x.bucketKey === `slot:${slotId}`)!;
    const unc = (win: '5m' | '1h' | '6h' | '24h' | '7d') =>
      evaluateSlotMetrics(b, win).find((e) => e.key === 'uncached_input_tps')!;

    const u5 = unc('5m');
    assert.equal(u5.unit, 'tok/s');
    assert.equal(u5.mineRate, 12_000);
    assert.equal(u5.effectiveCeiling, 100_000);
    assert.equal(u5.floorDominates, false);
    assert.equal(u5.pctOfLevel, 12);
    assert.equal(u5.pctOfLevelText, '12%');
    // No regression to QPS / Input / Output / Total.
    const ev5 = evaluateSlotMetrics(b, '5m');
    assert.equal(ev5.find((e) => e.key === 'qps')!.pctOfLevel, 20);
    assert.equal(ev5.find((e) => e.key === 'input_tps')!.pctOfLevel, 10);
    assert.equal(ev5.find((e) => e.key === 'output_tps')!.pctOfLevel, 5);
    assert.equal(ev5.find((e) => e.key === 'total_tps')!.mineRate, 50_500);

    const u1 = unc('1h');
    assert.equal(u1.mineRate, 5_000);
    assert.equal(u1.effectiveCeiling, 25_000);
    assert.equal(u1.floorDominates, true);
    assert.equal(u1.pctOfLevel, 20);
    assert.equal(u1.ceilingText, '25k tok/s');

    const u6 = unc('6h');
    assert.equal(u6.state, 'available');
    assert.equal(u6.mineRate, 0);
    assert.equal(u6.effectiveCeiling, 25_000);
    assert.equal(u6.pctOfLevel, 0);
    assert.equal(u6.pctOfLevelText, '0%');

    const u24 = unc('24h');
    assert.equal(u24.mineRate, 10_000);
    assert.equal(u24.effectiveCeiling, 50_000);
    assert.equal(u24.floorDominates, false);
    assert.equal(u24.pctOfLevel, 20);

    const u7 = unc('7d');
    assert.equal(u7.state, 'available');
    assert.equal(u7.mineRate, 0);
    assert.equal(u7.effectiveCeiling, 25_000);
    assert.equal(u7.floorDominates, true);
    assert.equal(u7.pctOfLevel, 0);

    // series24h retains uncached rates on explicit guardrail bucket.
    assert.equal(b.guardrail!.series24h![0]!.mineUncachedInTps, 12_000);
    assert.equal(b.guardrail!.series24h![0]!.poolUncachedInTps, 400_000);
    assert.equal(b.slotDetail!.series5m[0]!.mineUncachedInTps, 12_000);

    const bm = snap.buckets.find((x) => x.bucketKey === 'slot:shared-slot-miss')!;
    const bm5 = evaluateSlotMetrics(bm, '5m').find((e) => e.key === 'uncached_input_tps')!;
    assert.equal(bm5.state, 'available');
    assert.equal(bm5.mineRate, 0);
    assert.equal(bm5.poolRate, null);
    assert.equal(bm5.effectiveCeiling, null);
    assert.equal(bm5.pctOfLevel, null);
    assert.equal(bm5.pctOfLevelText, '\u2014');
    const bm1 = evaluateSlotMetrics(bm, '1h').find((e) => e.key === 'uncached_input_tps')!;
    assert.equal(bm1.state, 'unavailable');
    assert.equal(bm1.mineRate, null);
    assert.equal(bm1.pctOfLevel, null);

    const bc = snap.buckets.find((x) => x.bucketKey === 'slot:shared-slot-compat')!;
    const bc1 = evaluateSlotMetrics(bc, '1h').find((e) => e.key === 'uncached_input_tps')!;
    assert.equal(bc1.mineRate, mfW1.mineUncachedIn! / mfW1.durationSeconds);
    assert.equal(bc1.pctOfLevel, 10);
    const bc24 = evaluateSlotMetrics(bc, '24h').find((e) => e.key === 'uncached_input_tps')!;
    assert.equal(bc24.mineRate, null);
  });

  it('counts standing, ephemeral pool, and prefix-forked agents on slot:* buckets while excluding idle from active and exited/stale ephemerals (task-94)', () => {
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'prov:prod:shared',
            provider: 'prov',
            bucket_id: 'shared',
            display_name: 'Shared pool',
            no_limit: true,
            updated_ms: NOW,
          },
          {
            bucket_key: 'slot:pool-a',
            provider: 'prov',
            bucket_id: 'pool-a',
            display_name: 'Pool A',
            no_limit: true,
            updated_ms: NOW,
            meta: { poolKind: 'shared_slot', regime: 'shared_guardrail', guardrail: { slotId: 'pool-a', updatedMs: NOW } },
          },
          {
            bucket_key: 'slot:pool-b',
            provider: 'prov',
            bucket_id: 'pool-b',
            display_name: 'Pool B',
            no_limit: true,
            updated_ms: NOW,
            meta: { poolKind: 'shared_slot', regime: 'shared_guardrail', guardrail: { slotId: 'pool-b', updatedMs: NOW } },
          },
        ],
        models: [
          {
            id: 'pool-a-high',
            provider: 'prov',
            bucket_id: 'shared',
            status: 'live',
            available: true,
            meta: { bucket_key: 'prov:prod:shared', slot_id: 'pool-a', aliases: ['prov:pool-a-high'] },
          },
          {
            id: 'pool-b-high',
            provider: 'prov',
            bucket_id: 'shared',
            status: 'live',
            available: true,
            meta: { bucket_key: 'prov:prod:shared', slot_id: 'pool-b' },
          },
          {
            id: 'alt:pool-b-high',
            provider: 'alt',
            bucket_id: 'alt-cli',
            status: 'live',
            available: true,
            meta: { bucket_key: 'alt:cli:alt-cli', slot_id: 'pool-b' },
          },
        ],
        agents: [
          // Standing active lead on pool-a via meta.model + active_turn
          { id: 'lead', tags: ['actor', 'agent', 'role:lead'], heartbeat_ms: NOW - 5_000, meta: { model: 'pool-a-high', active_turn: true } },
          // Standing idle reviewer on pool-a (assigned, NOT active)
          { id: 'reviewer-standing', tags: ['actor', 'agent', 'role:reviewer'], heartbeat_ms: NOW - 10_000, meta: { model: 'prov:pool-a-high', active_turn: false } },
          // Prefix-forked ephemeral agent inheriting parent lead's model, active
          { id: 'lead-f-1234', tags: ['actor', 'agent', 'ephemeral', 'fork_of:lead'], heartbeat_ms: NOW - 3_000, live_status: 'working', meta: { parent_agent_id: 'lead' } },
          // Standing offline agent on pool-a (still assigned, NOT active)
          { id: 'planner', tags: ['actor', 'agent', 'offline', 'model:pool-a-high'], offline: true, heartbeat_ms: NOW - 3_600_000 },
          // Active ephemeral pool reviewer on pool-a via model: tag
          { id: 'reviewer-task-1', tags: ['actor', 'agent', 'ephemeral', 'pool:reviewer', 'model:pool-a-high'], heartbeat_ms: NOW - 2_000, live_status: 'working' },
          // Retired ephemeral reviewer on pool-a (excluded from both)
          { id: 'reviewer-task-0', tags: ['actor', 'agent', 'ephemeral', 'retired', 'offline', 'model:pool-a-high'], retired: true, offline: true, heartbeat_ms: NOW - 2_000 },
          // Active ephemeral worker on pool-b
          { id: 'worker-task-1', tags: ['actor', 'agent', 'ephemeral', 'pool:worker', 'model:pool-b-high'], heartbeat_ms: NOW - 2_000, meta: { model: 'pool-b-high', active_turn: true } },
          // Active ephemeral worker on alt provider mapped to same slot:pool-b
          { id: 'worker-task-2', tags: ['actor', 'agent', 'ephemeral', 'pool:worker'], provider: 'alt', heartbeat_ms: NOW - 2_000, live_status: 'working', spec: { model: 'pool-b-high' } },
          // Idle ephemeral worker on pool-b with fresh heartbeat (assigned, NOT active)
          { id: 'worker-task-3', tags: ['actor', 'agent', 'ephemeral', 'pool:worker', 'model:pool-b-high'], heartbeat_ms: NOW - 2_000, live_status: 'idle' },
          // Stale ephemeral worker on pool-b (excluded from both)
          { id: 'worker-task-dead', tags: ['actor', 'agent', 'ephemeral', 'pool:worker', 'model:pool-b-high'], heartbeat_ms: NOW - 15 * MIN, meta: { active_turn: true } },
          // Exited ephemeral worker on pool-b (excluded from both)
          { id: 'worker-task-exit', tags: ['actor', 'agent', 'ephemeral', 'pool:worker', 'model:pool-b-high'], status: 'exited', heartbeat_ms: NOW - 1_000 },
          // Offline ephemeral worker via online:false (excluded from both)
          { id: 'worker-task-off', tags: ['actor', 'agent', 'ephemeral', 'pool:worker', 'model:pool-b-high'], online: false, heartbeat_ms: NOW - 1_000 },
        ],
      },
      { nowMs: NOW },
    );
    const byKey = new Map(snap.buckets.map((b) => [b.bucketKey, b]));
    const slotA = byKey.get('slot:pool-a')!;
    const slotB = byKey.get('slot:pool-b')!;
    const shared = byKey.get('prov:prod:shared')!;
    // pool-a: assigned = lead, reviewer-standing, lead-f-1234, planner, reviewer-task-1 (5); active = lead, lead-f-1234, reviewer-task-1 (3)
    assert.equal(slotA.assignedAgentsCount, 5);
    assert.equal(slotA.activeAgentsCount, 3);
    // pool-b: assigned = worker-task-1, worker-task-2, worker-task-3 (3); active = worker-task-1, worker-task-2 (2)
    assert.equal(slotB.assignedAgentsCount, 3);
    assert.equal(slotB.activeAgentsCount, 2);
    // shared (prov only, excludes alt:pool-b-high): assigned = 5 + 2 = 7; active = 3 + 1 = 4
    assert.equal(shared.assignedAgentsCount, 7);
    assert.equal(shared.activeAgentsCount, 4);
  });
});

describe('Smooth loading & zero-CLS hydration (task-146)', () => {
  it('keeps Quota loading across partial-cache hydration and assigns snapshot before clearing loading (task-146)', async () => {
    const syncSig = signal({
      storeId: 'default',
      phase: 'live' as 'live' | 'offline' | 'error',
      lastSeq: 1,
      pendingCount: 0,
      conflictCount: 0,
      unknownCount: 0,
    });
    const bucketsSig = signal<{ items: Record<string, unknown>[]; completeness: 'loading' | 'partial-cache' | 'complete' }>({
      items: [],
      completeness: 'partial-cache',
    });
    const modelsSig = signal<{ items: Record<string, unknown>[]; completeness: 'loading' | 'partial-cache' | 'complete' }>({
      items: [],
      completeness: 'partial-cache',
    });
    const emptySig = signal({ items: [] as Record<string, unknown>[], completeness: 'complete' as const });

    const writes: string[] = [];
    let curLoading = false;
    let curSnap: { profiles: unknown[]; models: unknown[] } = { profiles: [], models: [] };
    const fakeView: Record<string, unknown> = {
      readOnly: false,
      refreshing: false,
      error: '',
      window: '24h',
      scope: 'shared-slot',
      get loading() { return curLoading; },
      set loading(v: boolean) { curLoading = v; writes.push(`loading:${v}`); },
      get snapshot() { return curSnap; },
      set snapshot(v: { profiles: unknown[]; models: unknown[] }) {
        curSnap = v;
        writes.push(`snap:${v.buckets.length}/${v.models.length}`);
      },
      applyRoute() {},
      addEventListener() {},
      closeDrawer() {},
    };
    const attrs = new Map<string, string>();
    const fakeRoot = {
      ownerDocument: { createElement: () => fakeView },
      setAttribute: (k: string, v: string) => { attrs.set(k, v); },
      getAttribute: (k: string) => attrs.get(k) ?? null,
      removeAttribute: (k: string) => { attrs.delete(k); },
      closest: () => null,
      replaceChildren() {},
      addEventListener() {},
    } as unknown as HTMLElement;

    const ac = new AbortController();
    const state = {
      sync: syncSig,
      queryTable: (spec: { table: string }) =>
        spec.table === 'quota_profiles' ? bucketsSig : spec.table === 'models' ? modelsSig : emptySig,
      mutate: async () => ({ ok: true }),
      local: <T,>(_s: string, _k: string, fb: T) => signal(fb),
    };
    const theme = signal({
      id: 'default', scheme: 'dark' as const, contrast: 'normal' as const,
      density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false,
    });
    const reg = createWidgetRegistry({ state: state as never, theme, allowFirstParty: true });
    registerModelsWidgets(reg, { now: () => NOW, tickMs: 0, signal: ac.signal });
    const mounted = await reg.mount({ kind: 'models.quota', paneId: 'pane-quota', root: fakeRoot, signal: ac.signal });
    const flush = async () => { await Promise.resolve(); await Promise.resolve(); };
    await flush();

    // Empty partial-cache while live must stay loading (no premature "No model providers configured").
    assert.equal(curLoading, true);
    assert.equal(fakeView['error'], '');

    // Models completing before quota_buckets still stays loading while buckets are empty partial-cache.
    modelsSig.value = { items: [{ id: 'alpha:one', provider: 'alpha', status: 'ok' }], completeness: 'complete' };
    await flush();
    assert.equal(curLoading, true);

    // Populating buckets writes snapshot before clearing loading=false.
    writes.length = 0;
    bucketsSig.value = {
      items: [{ bucket_key: 'alpha:b1', provider: 'alpha', remaining_fraction: 0.8, updated_ms: NOW }],
      completeness: 'complete',
    };
    await flush();
    assert.equal(curLoading, false);
    const snapIdx = writes.findIndex((w) => w.startsWith('snap:1/'));
    const clearIdx = writes.lastIndexOf('loading:false');
    assert.ok(snapIdx >= 0 && clearIdx > snapIdx, `expected snap before loading:false, got ${writes.join(',')}`);

    // Genuinely empty complete state settles cleanly out of loading with no error.
    modelsSig.value = { items: [], completeness: 'complete' };
    bucketsSig.value = { items: [], completeness: 'complete' };
    await flush();
    assert.equal(curLoading, false);
    assert.equal(fakeView['error'], '');

    // Offline empty partial-cache does not hang in loading; surfaces offline error.
    bucketsSig.value = { items: [], completeness: 'partial-cache' };
    syncSig.value = { ...syncSig.peek(), phase: 'offline' };
    await flush();
    assert.equal(curLoading, false);
    assert.match(String(fakeView['error']), /offline/i);

    mounted.unmount();
    ac.abort();

    // Controller bindView also orders snapshot before loading=false on load completion.
    const ctlWrites: string[] = [];
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    const ctl = createModelsQuotaController({
      transport: {
        load: async () => {
          await gate;
          return { profiles: [{ bucket_key: 'alpha:b1', provider: 'alpha', remaining_fraction: 0.5, updated_ms: NOW }] };
        },
        refresh: async () => {},
      },
      now: () => NOW,
      notify: false,
    });
    const ctlAc = new AbortController();
    ctl.bindView({
      refreshing: false, error: '', window: '24h',
      set loading(v: boolean) { ctlWrites.push(`loading:${v}`); },
      set snapshot(v: { profiles: unknown[] }) { ctlWrites.push(`snap:${v.buckets.length}`); },
      addEventListener() {},
    } as never, ctlAc.signal);
    const p = ctl.reload();
    await flush();
    ctlWrites.length = 0;
    release();
    await p;
    await flush();
    assert.ok(
      ctlWrites.indexOf('snap:1') >= 0 && ctlWrites.lastIndexOf('loading:false') > ctlWrites.indexOf('snap:1'),
      `expected controller snap:1 before loading:false, got ${ctlWrites.join(',')}`,
    );
    ctlAc.abort();
    ctl.dispose();

    const quotaCss = readFileSync(resolve(dirname(fileURLToPath(import.meta.url)), '..', 'quota.css'), 'utf8');
    const iconCss = readFileSync(join(REPO_ROOT, 'clients/web/components/icon.css'), 'utf8');
    assert.match(iconCss, /\[data-part='dial-pct'\]\s*\{[^}]*min-inline-size:\s*72%;/s);
    assert.match(quotaCss, /scrollbar-gutter:\s*stable;/);
  });

  it('keeps quota dial readout centering owned by shared clients/web/components/icon.css with zero plugin dial overrides', () => {
    const stripComments = (css: string): string => css.replace(/\/\*[\s\S]*?\*\//g, '');
    const iconCss = stripComments(readFileSync(join(REPO_ROOT, 'clients/web/components/icon.css'), 'utf8'));
    const dialScope = /@scope\s*\(imp-icon\[data-imp-dial\],\s*\[data-imp-dial\]\)\s*\{([\s\S]*)\}/.exec(iconCss)?.[1] ?? '';
    const stageRule = /:scope\s*\{([^}]*)\}/.exec(dialScope)?.[1] ?? '';
    assert.match(stageRule, /inline-size:\s*var\(--imp-space-8\);/);
    assert.match(stageRule, /block-size:\s*var\(--imp-space-8\);/);
    assert.match(stageRule, /place-items:\s*center;/);
    assert.match(stageRule, /contain:\s*layout style;/);

    const pctRule = /\[data-part='dial-pct'\]\s*\{([^}]*)\}/.exec(dialScope)?.[1] ?? '';
    assert.match(pctRule, /display:\s*block;/);
    assert.match(pctRule, /text-align:\s*center;/);
    assert.match(pctRule, /min-inline-size:\s*72%;/);
    assert.match(pctRule, /font-variant-numeric:\s*tabular-nums lining-nums;/);
    assert.match(pctRule, /direction:\s*ltr;/);
    assert.match(pctRule, /unicode-bidi:\s*isolate;/);
    assert.match(pctRule, /font-size:\s*min\(var\(--imp-fs-2xs\),\s*calc\(var\(--imp-space-8\)\s*\*\s*11\s*\/\s*32\)\);/);

    const emptyRule = /\[data-part='dial-pct'\]\[data-empty\]\s*\{([^}]*)\}/.exec(dialScope)?.[1] ?? '';
    assert.match(emptyRule, /letter-spacing:\s*0;/);
    const symRule = /\[data-part='dial-pct-sym'\]\s*\{([^}]*)\}/.exec(dialScope)?.[1] ?? '';
    assert.match(symRule, /letter-spacing:\s*0;/);
    assert.match(symRule, /line-height:\s*0;/);
    assert.doesNotMatch(dialScope, /\[data-part=['"]dial-pct-num['"]\]\s*\{[^}]*(?:min-inline-size|text-align:\s*(?:end|right))/s);

    const pluginsDir = join(REPO_ROOT, 'packages');
    const pluginUiRoots = [
      { rel: 'agent/ui', uiDir: join(REPO_ROOT, 'agent', 'ui') },
      ...readdirSync(pluginsDir, { withFileTypes: true })
        .filter((plugin) => plugin.isDirectory())
        .map((plugin) => ({ rel: `packages/${plugin.name}/ui`, uiDir: join(pluginsDir, plugin.name, 'ui') })),
    ];
    for (const { rel, uiDir } of pluginUiRoots) {
      let entries: string[] = [];
      try {
        entries = readdirSync(uiDir);
      } catch {
        continue;
      }
      for (const file of entries) {
        if (!file.endsWith('.css')) continue;
        const css = stripComments(readFileSync(join(uiDir, file), 'utf8'));
        assert.doesNotMatch(
          css,
          /data-part=['"]dial-(?:stage|pct|pct-num|pct-sym|track|arc)['"]/,
          `${rel}/${file} must not duplicate or override shared [data-imp-dial] internals`,
        );
      }
    }
  });
});

describe('HTTP Quota Summary Transport & Regression Gates', () => {
  it('passes cache: "no-cache" (never "no-store") so browser ETag 304 validation works', async () => {
    const calls: Array<{ url: string; cache: RequestCache | undefined }> = [];
    const fakeClient = {
      async json<T>(url: string, init?: RequestInit): Promise<T> {
        calls.push({ url, cache: init?.cache });
        if (url.startsWith('/api/quota/summary')) {
          return { ok: true, window: '5m', default_model: 'm1', quota_profiles: [], switch_plan: [] } as T;
        }
        if (url.startsWith('/api/models/catalog')) {
          return { models: [], default_model: 'm1' } as T;
        }
        return { quota_snapshots: [], quota_profiles: [] } as T;
      },
      fetch: async () => new Response('{}', { status: 200 }),
    } as unknown as Parameters<typeof createHttpQuotaTransport>[0]['client'];

    const transport = createHttpQuotaTransport({ client: fakeClient });
    await transport.load('5m');
    await transport.loadBucketHistory('slot:pool-a', '5m');

    assert.equal(calls.length, 3);
    for (const c of calls) {
      assert.equal(c.cache, 'no-cache', `expected cache=no-cache on ${c.url}, got ${String(c.cache)}`);
    }
  });

  it('trusts backend active_agents/assigned_agents/working_agents authoritatively over local sum', () => {
    const snap = evaluateQuotaRisk(
      {
        window: '24h',
        profiles: [
          {
            bucket_key: 'slot:multi',
            provider: 'prov',
            surface: 'slot',
            bucket_id: 'multi',
            display_name: 'Multi-model slot',
            sharing_scope: 'slot',
            remaining_fraction: 0.8,
            updated_ms: NOW,
            assigned_agents: 2,
            active_agents: 1,
            working_agents: 0,
            meta: { poolKind: 'slot', regime: 'shared_guardrail' },
          },
        ],
        models: [
          { id: 'm1', provider: 'prov', status: 'live', available: true, meta: { bucket_key: 'slot:multi' } },
          { id: 'm2', provider: 'prov', status: 'live', available: true, meta: { bucket_key: 'slot:multi' } },
        ],
        agents: [
          { id: 'a1', tags: ['actor', 'agent'], heartbeat_ms: NOW - 1_000, meta: { model: 'm1' } },
          { id: 'a2', tags: ['actor', 'agent', 'offline'], offline: true, heartbeat_ms: NOW - 3_600_000, meta: { model: 'm2' } },
        ],
      },
      { nowMs: NOW, window: '24h' },
    );
    const b = snap.buckets.find((x) => x.bucketKey === 'slot:multi')!;
    assert.equal(b.assignedAgentsCount, 2);
    assert.equal(b.activeAgentsCount, 1);
    assert.equal(b.workingAgentsCount, 0);
  });

  it('mergeBucketHistoryDetails merges drawer details without overwriting summary counts or axes', () => {
    const summaryBucket = {
      bucket_key: 'slot:pool-a',
      assigned_agents: 4,
      active_agents: 3,
      working_agents: 1,
      uncached_input_tps: { axis: 'uncached_input_tps', account_mine: 30_000 },
      guardrail_axes: [{ axis: 'qps', account_mine: 1.0 }],
      meta: {
        poolKind: 'slot',
        metrics5m: [{ id: 'uncached_input_tps', usage: 30_000 }],
        guardrail: { slotId: 'pool-a', windows: { w5m: { mine: 1.0 } } },
      },
    };
    const historyBucket = {
      bucket_key: 'slot:pool-a',
      active_agents_count: 99,
      assigned_agents_count: 99,
      source_links: [{ label: 'Dash', url: 'https://example.com/dash' }],
      meta: {
        poolKind: 'slot',
        source_links: [{ label: 'Spec', url: 'https://example.com/spec' }],
        surface_aggregate_totals: { requests_24h: 1200 },
        how_usage_affects_quota: 'Shared pool explanation',
        guardrail: {
          slotId: 'pool-a',
          series24h: [{ ts_ms: NOW - 60_000, mine_qps: 1.0 }],
          windows: { w1h: { mine: 2.0 }, w24h: { mine: 3.0 } },
        },
      },
    };
    const merged = mergeBucketHistoryDetails(summaryBucket, historyBucket);
    assert.equal(merged['assigned_agents'], 4);
    assert.equal(merged['active_agents'], 3);
    assert.equal(merged['working_agents'], 1);
    assert.deepEqual(merged['uncached_input_tps'], { axis: 'uncached_input_tps', account_mine: 30_000 });
    assert.deepEqual(merged['source_links'], [{ label: 'Dash', url: 'https://example.com/dash' }]);
    const meta = merged['meta'] as Record<string, unknown>;
    assert.equal(meta['how_usage_affects_quota'], 'Shared pool explanation');
    assert.deepEqual(meta['metrics5m'], [{ id: 'uncached_input_tps', usage: 30_000 }]);
    const gr = meta['guardrail'] as Record<string, unknown>;
    assert.equal(Array.isArray(gr['series24h']), true);
    const wins = gr['windows'] as Record<string, unknown>;
    assert.deepEqual(Object.keys(wins).sort(), ['w1h', 'w24h', 'w5m']);
  });
});

describe('M4 Compositional QuotaProfile, 3-Series GuardrailAxis & Legacy Hard Cutover', () => {
  it('deletes QuotaRegime/synthesizeConstraintsFromLegacy and ignores legacy-only flat bucket fields', async () => {
    const cMod = (await import('../quota_constraints.ts')) as Record<string, unknown>;
    const mMod = (await import('../index.ts')) as Record<string, unknown>;
    for (const removed of [
      'LEGACY_REGIME_SYNTHESIS_USED',
      'resetLegacyRegimeSynthesisFlag',
      'synthesizeConstraintsFromLegacy',
      'resolveQuotaRegime',
      'QUOTA_REGIMES',
    ]) {
      assert.equal(cMod[removed], undefined, `${removed} must be deleted from quota_constraints`);
      assert.equal(mMod[removed], undefined, `${removed} must be deleted from index`);
    }

    // Passing unmigrated legacy-only flat fields without `constraints` never synthesizes fake budgets or 0%.
    const snap = rawEvaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'legacy:flat',
            display_name: 'Unmigrated Flat Row',
            provider: 'openai',
            remaining_fraction: 0.42,
            capacity: 1000,
            regime: 'windowed_pool',
            updated_ms: NOW,
          },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(snap.visibleBuckets.length, 1);
    const b = snap.visibleBuckets[0]!;
    assert.equal((b as Record<string, unknown>)['regime'], undefined);
    assert.equal(b.constraints.length, 0);
    assert.equal(b.remainingFraction, null);
    assert.equal(b.remainingText, '—');
    assert.equal(b.hasMeteredConstraint, false);
  });

  it('evaluates multi-constraint profiles (Anthropic 5h+7d+rate, OpenAI rate+credit, local vLLM, provisioned PTU) compositionally', () => {
    const snap = rawEvaluateQuotaRisk(
      {
        models: [
          {
            id: 'anthropic:claude-opus-4-6',
            provider: 'anthropic',
            bucket_keys: ['anthropic:sub:5h', 'anthropic:api:tier4'],
            available: true,
            is_default: true,
          },
          { id: 'openai:gpt-5', provider: 'openai', bucket_keys: ['openai:api:org'], available: true },
          { id: 'vllm:qwen3-coder', provider: 'vllm', bucket_keys: ['vllm:local:gpu0'], available: true },
          { id: 'vertex:gemini-ptu', provider: 'vertex', bucket_keys: ['vertex:ptu:us-central1'], available: true },
        ],
        profiles: [
          {
            bucket_key: 'anthropic:sub:5h',
            provider: 'anthropic',
            surface: 'subscription',
            display_name: 'Anthropic Subscription',
            pool_kind: 'model',
            sharing_scope: 'shared_user',
            updated_ms: NOW - MIN,
            constraints: [
              {
                kind: 'rolling_budget',
                id: '5h',
                label: '5h session',
                window_ms: 5 * HR,
                unit: 'fraction',
                remaining_fraction: 0.72,
                reset_at_ms: NOW + 3 * HR,
              },
              {
                kind: 'rolling_budget',
                id: '7d',
                label: '7d weekly',
                window_ms: 7 * 24 * HR,
                unit: 'fraction',
                remaining_fraction: 0.14,
                reset_at_ms: NOW + 48 * HR,
              },
            ],
          },
          {
            bucket_key: 'anthropic:api:tier4',
            provider: 'anthropic',
            surface: 'api',
            display_name: 'Anthropic API Tier 4',
            pool_kind: 'model',
            sharing_scope: 'isolated',
            updated_ms: NOW - MIN,
            constraints: [
              {
                kind: 'rate_limit',
                id: 'headers',
                label: 'API rate limits',
                window_ms: 60_000,
                source: 'response_headers',
                axes: [
                  { unit: 'rpm', limit: 4_000, remaining: 3_600, reset_at_ms: NOW + 30_000 },
                  { unit: 'itpm', limit: 2_000_000, remaining: 1_800_000, reset_at_ms: NOW + 30_000 },
                  { unit: 'otpm', limit: 400_000, remaining: 360_000, reset_at_ms: NOW + 30_000 },
                ],
              },
            ],
          },
          {
            bucket_key: 'openai:api:org',
            provider: 'openai',
            surface: 'api',
            display_name: 'OpenAI Org',
            pool_kind: 'model',
            sharing_scope: 'org',
            updated_ms: NOW - MIN,
            constraints: [
              {
                kind: 'rate_limit',
                id: 'x-ratelimit',
                window_ms: 60_000,
                source: 'response_headers',
                axes: [
                  { unit: 'rpm', limit: 10_000, remaining: 9_200, reset_at_ms: NOW + 20_000 },
                  { unit: 'tpm', limit: 30_000_000, remaining: 27_000_000, reset_at_ms: NOW + 20_000 },
                ],
              },
              {
                kind: 'credit_balance',
                id: 'prepaid',
                unit: 'USD',
                limit: 500,
                remaining: 312.5,
                spend_window_ms: 30 * 24 * HR,
              },
            ],
          },
          {
            bucket_key: 'vllm:local:gpu0',
            provider: 'vllm',
            surface: 'local',
            display_name: 'Local vLLM GPU 0',
            pool_kind: 'model',
            sharing_scope: 'isolated',
            updated_ms: NOW - 15_000,
            constraints: [
              {
                kind: 'local_capacity',
                id: 'gpu0',
                kv_cache_util_pct: 62,
                concurrency_limit: 32,
                running_requests: 12,
                queue_depth: 0,
                loaded_vram_bytes: 58_000_000_000,
                decode_tok_per_s: 142.5,
              },
            ],
            meta: { vram_total_bytes: 80_000_000_000 },
          },
          {
            bucket_key: 'vertex:ptu:us-central1',
            provider: 'vertex',
            surface: 'vertex',
            display_name: 'Vertex PTU us-central1',
            pool_kind: 'model',
            sharing_scope: 'org',
            updated_ms: NOW - 30_000,
            constraints: [
              {
                kind: 'provisioned_capacity',
                id: 'ptu',
                unit_name: 'PTU',
                allocated_units: 100,
                utilization_pct: 81,
                overflow_policy: 'spillover_paygo',
              },
            ],
          },
        ],
        snapshots: [
          // Pre-reset epoch sample (different reset_at_ms) must NOT corrupt current-epoch burn slope.
          { bucket_key: 'anthropic:sub:5h', constraint_id: '5h', ts_ms: NOW - 2 * HR, remaining_fraction: 0.05, reset_at_ms: NOW - 90 * MIN },
          { bucket_key: 'anthropic:sub:5h', constraint_id: '5h', ts_ms: NOW - HR, remaining_fraction: 0.82, reset_at_ms: NOW + 3 * HR },
          { bucket_key: 'anthropic:sub:5h', constraint_id: '5h', ts_ms: NOW - MIN, remaining_fraction: 0.72, reset_at_ms: NOW + 3 * HR },
        ],
      },
      { nowMs: NOW },
    );

    const byKey = new Map(snap.visibleBuckets.map((b) => [b.bucketKey, b]));
    // 7d weekly (14% remaining, warn) beats 5h session (72% remaining, ok) as binding constraint.
    const anthSub = byKey.get('anthropic:sub:5h')!;
    assert.equal(anthSub.constraintRows.length, 2);
    assert.equal(anthSub.bindingConstraint?.id, '7d');
    assert.equal(anthSub.health, 'warn');
    // 5h epoch burn is ~10%/hr (0.82 -> 0.72 over 59m), ignoring pre-reset 0.05 sample.
    const row5h = anthSub.constraintRows.find((r) => r.id === '5h')!;
    assert.ok(row5h.burnPctPerHr !== null && row5h.burnPctPerHr > 9 && row5h.burnPctPerHr < 11, `expected ~10%/hr, got ${row5h.burnPctPerHr}`);

    const openai = byKey.get('openai:api:org')!;
    assert.equal(openai.constraintRows.length, 2);
    assert.deepEqual(openai.constraintRows.map((r) => r.kind), ['rate_limit', 'credit_balance']);
    assert.equal(openai.health, 'ok');

    const vllm = byKey.get('vllm:local:gpu0')!;
    assert.equal(vllm.constraintRows[0]?.kind, 'local_capacity');
    assert.equal(vllm.health, 'ok');
    assert.equal(vllm.constraintRows[0]?.proximityPct, 72.5); // max(62% KV, 37.5% conc, 72.5% VRAM)

    const ptu = byKey.get('vertex:ptu:us-central1')!;
    assert.equal(ptu.constraintRows[0]?.kind, 'provisioned_capacity');
    assert.equal(ptu.constraintRows[0]?.proximityPct, 81);
    assert.equal(ptu.health, 'warn');
  });

  it('preserves 3-series GuardrailAxis separation (local_mine / account_mine / pool_total) and explicit UnavailableReason', () => {
    const snap = rawEvaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'slot:alpha-sc',
            provider: 'router',
            surface: 'shared-sc',
            display_name: 'Shared Pool Alpha (-sc)',
            pool_kind: 'slot',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - 30_000,
            constraints: [
              {
                kind: 'shared_pool_guardrail',
                id: 'guardrail',
                window_ms: 300_000,
                require_overload: true,
                endpoint_overloaded: false,
                volume_floor_met: true,
                would_trigger: false,
                completeness: 'local_only',
                sample_ts_ms: NOW - 30_000,
                axes: [
                  {
                    axis: 'input_tps',
                    limit_share: 0.25,
                    local_mine: { origin: 'reported', value: 12_000 },
                    account_mine: { origin: 'unavailable', reason: 'collector_only' },
                    pool_total: { origin: 'reported', value: 200_000 },
                    share: { origin: 'derived', value: 0.06, formula: 'account_fallback_to_local_mine' },
                  },
                  {
                    axis: 'output_tps',
                    limit_share: 0.25,
                    local_mine: { origin: 'unavailable', reason: 'no_samples_in_epoch' },
                    account_mine: { origin: 'unavailable', reason: 'stale_or_unreachable' },
                    pool_total: { origin: 'unavailable', reason: 'dynamic_shared_quota_no_static_cap' },
                    share: { origin: 'unavailable', reason: 'stale_or_unreachable' },
                  },
                ],
              },
            ],
          },
        ],
      },
      { nowMs: NOW },
    );

    const b = snap.visibleBuckets[0]!;
    const subs = b.constraintRows[0]!.subRows;
    assert.equal(subs.length, 2);
    const inSub = subs.find((s) => s.id === 'input_tps')!;
    assert.match(inSub.localText ?? '', /12/);
    assert.match(inSub.accountText ?? '', /N\/A \(Collector-only telemetry\)/);
    assert.match(inSub.poolText ?? '', /200/);
    assert.equal(inSub.isDerived, true);
    assert.equal(inSub.proximityPct, 24);

    // Unavailable axis renders explicit UnavailableReason — NEVER fake 0%.
    const outSub = subs.find((s) => s.id === 'output_tps')!;
    assert.equal(outSub.proximityPct, null);
    assert.equal(outSub.unavailableReason, 'stale_or_unreachable');
    assert.match(outSub.accountText ?? '', /N\/A \(Stale or unreachable\)/);
    assert.match(outSub.poolText ?? '', /N\/A \(Dynamic shared quota \(no static cap\)\)/);
    assert.doesNotMatch(outSub.valueText, /^0%/);
    // Compact slot card & 5m metrics also render `—` (never fake `0` / `0%`) on an all-unavailable axis.
    assert.equal(b.metrics5m.find((m) => m.id === 'output_tps'), undefined);
    const slotEval = evaluateSlotMetrics(b, '5m');
    const outMetric = slotEval.find((m) => m.key === 'output_tps')!;
    assert.equal(outMetric.state, 'unavailable');
    assert.equal(outMetric.mineRate, null);
    assert.equal(outMetric.poolRate, null);
    assert.equal(outMetric.pctOfLevel, null);
  });

  it('preserves server burn_pct_per_hr=0.0 and camelCase meta.slotId/meta.sourceLinks across the wire', () => {
    const resetAtMs = NOW + 3 * HR;
    const snap = rawEvaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'anthropic:api.anthropic.com:claude',
            provider: 'anthropic',
            surface: 'api.anthropic.com',
            bucket_id: 'claude',
            display_name: 'Anthropic Claude',
            pool_kind: 'subscription',
            sharing_scope: 'account',
            stale_after_ms: 900_000,
            updated_ms: NOW,
            constraints: [
              {
                kind: 'rolling_budget',
                id: 'rolling_5h',
                label: '5h rolling',
                window_ms: 5 * HR,
                unit: 'percent',
                remaining_fraction: 0.72,
                reset_at_ms: resetAtMs,
                burn_pct_per_hr: 0.0,
              },
            ],
          },
          {
            bucket_key: 'slot:pool-slot-7',
            provider: 'router',
            surface: 'slot',
            bucket_id: 'pool-slot-7',
            display_name: 'Slot 7',
            pool_kind: 'slot',
            sharing_scope: 'shared_pool',
            stale_after_ms: 900_000,
            updated_ms: NOW,
            constraints: [
              {
                kind: 'shared_pool_guardrail',
                id: 'guardrail',
                window_ms: 300_000,
                require_overload: true,
                endpoint_overloaded: false,
                volume_floor_met: true,
                would_trigger: false,
                sample_ts_ms: NOW,
                axes: [],
              },
            ],
            meta: {
              slotId: 'pool-slot-7',
              sourceLinks: [{ label: 'Metrics', url: 'https://example.test/metrics' }],
            },
          },
        ],
        // Even if older local snapshots exist in the same epoch, authoritative server 0.0%/hr wins.
        snapshots: [
          {
            bucket_key: 'anthropic:api.anthropic.com:claude',
            constraint_id: 'rolling_5h',
            ts_ms: NOW - 30 * MIN,
            remaining_fraction: 0.9,
            reset_at_ms: resetAtMs,
          },
        ],
      },
      { nowMs: NOW },
    );

    const byKey = new Map(snap.visibleBuckets.map((b) => [b.bucketKey, b]));
    const idle = byKey.get('anthropic:api.anthropic.com:claude')!;
    const rb = idle.constraints[0]!;
    assert.equal(rb.kind, 'rolling_budget');
    assert.equal(rb.burnRatePerHour.origin, 'derived');
    assert.equal(rb.burnRatePerHour.value, 0);
    assert.equal(rb.burnRatePerHour.formula, 'quota_slope_within_reset_epoch');
    const rbRow = idle.constraintRows[0]!;
    assert.equal(rbRow.burnPctPerHr, 0);
    assert.equal(rbRow.etaHrs, null);

    // Rust `QuotaProfileMeta` serializes `slotId` and `sourceLinks` in camelCase.
    const guard = byKey.get('slot:pool-slot-7')!;
    const gc = guard.constraints[0]!;
    assert.equal(gc.kind, 'shared_pool_guardrail');
    assert.equal(gc.poolId, 'pool-slot-7');
    assert.deepEqual(gc.sourceLinks, [{ label: 'Metrics', url: 'https://example.test/metrics' }]);
    assert.deepEqual(guard.sourceLinks, [
      { label: 'Metrics', url: 'https://example.test/metrics' },
    ]);
  });

  it('projects Quota # search tags and filters shared slots by #tag tokens (task-317)', async () => {
    const qMod = await import('../quota_query.ts');
    const tags = qMod.QUOTA_SEARCH_TAGS.map((t: { tag: string }) => t.tag);
    for (const want of ['healthy', 'configured', 'warn', 'danger', 'stale', 'blocked', 'throttled', 'overloaded', 'partial', 'unavailable', 'pool:slot']) {
      assert.ok(tags.includes(want), `missing Quota tag ${want}`);
    }
    const snap = evaluateQuotaRisk(
      {
        routing: { defaultModel: 'alpha:ok' },
        profiles: [
          { bucket_key: 'slot:alpha-1', bucket_id: 'alpha-1', display_name: 'Alpha Slot 1', provider: 'alpha', sharing_scope: 'shared_pool', updated_ms: NOW - MIN, meta: { poolKind: 'slot', guardrail: { slotId: 'alpha-1', updatedMs: NOW - MIN, dims: { qps: { mine: 0.2, pool: 10, minFloor: 1, shareFraction: 0.1 } } } } },
          { bucket_key: 'slot:beta-2', bucket_id: 'beta-2', display_name: 'Beta Slot 2', provider: 'beta', sharing_scope: 'shared_pool', updated_ms: NOW - 30 * MIN, meta: { poolKind: 'slot', guardrail: { slotId: 'beta-2', updatedMs: NOW - 30 * MIN, endpointOverloaded: true, dims: { qps: { mine: 0.2, pool: 10, minFloor: 1, shareFraction: 0.1 } } } } },
          { bucket_key: 'gamma:model-pool', bucket_id: 'model-pool', display_name: 'Gamma Model', provider: 'gamma', sharing_scope: 'shared_pool', remaining_fraction: 0.9, updated_ms: NOW - MIN, meta: { poolKind: 'model' } },
        ],
        models: [
          { id: 'alpha:ok', provider: 'alpha', display_name: 'Alpha OK', bucket_id: 'alpha-1', status: 'available', meta: { in_config: true, slot_id: 'alpha-1' } },
        ],
      },
      { nowMs: NOW },
    );
    const okSlot = snap.buckets.find((b: { bucketKey: string }) => b.bucketKey === 'slot:alpha-1')!;
    const okTags = qMod.collectSlotSearchTags(okSlot);
    assert.ok(okTags.includes('healthy') && okTags.includes('configured') && okTags.includes('pool:slot') && okTags.includes('provider:alpha'));
    assert.deepEqual(
      filterQuotaBuckets(snap, { scope: 'shared-slot', query: '#healthy #configured #provider:alpha' }).map((r: { bucket: { bucketKey: string } }) => r.bucket.bucketKey),
      ['slot:alpha-1'],
    );
    assert.deepEqual(
      filterQuotaBuckets(snap, { scope: 'shared-slot', query: '#stale #overloaded #provider:beta' }).map((r: { bucket: { bucketKey: string } }) => r.bucket.bucketKey),
      ['slot:beta-2'],
    );
    assert.deepEqual(
      filterQuotaBuckets(snap, { scope: 'shared-slot', query: '#provider:gamma' }).map((r: { bucket: { bucketKey: string } }) => r.bucket.bucketKey),
      [],
    );
  });

  it('resolves models.quota_detail responsive layout bands and docks/releases cleanly (task-334)', async () => {
    const drwMod = await import('../quota_drawer.ts');
    assert.equal(drwMod.MODELS_QUOTA_DETAIL_ID, 'models.quota_detail');
    assert.equal(validateWidgetManifest(drwMod.MODELS_QUOTA_DETAIL_MANIFEST, 'first-party').ok, true);
    assert.equal(drwMod.resolveQuotaDetailLayout(375), 'stack');
    assert.equal(drwMod.resolveQuotaDetailLayout(767), 'stack');
    assert.equal(drwMod.resolveQuotaDetailLayout(768), 'drawer');
    assert.equal(drwMod.resolveQuotaDetailLayout(1024), 'drawer');
    assert.equal(drwMod.resolveQuotaDetailLayout(1119), 'drawer');
    assert.equal(drwMod.resolveQuotaDetailLayout(1120), 'split');
    assert.equal(drwMod.resolveQuotaDetailLayout(1440), 'split');

    const shellScope = {};
    const mkNode = () => ({ ownerDocument: {}, closest: () => shellScope }) as unknown as HTMLElement;
    const dockA = drwMod.acquireQuotaDetailDock(mkNode());
    const dockB = drwMod.acquireQuotaDetailDock(mkNode());
    assert.equal(dockA, dockB);

    const events: string[] = [];
    const srcAc = new AbortController();
    const hostAc = new AbortController();
    const hostEl = mkNode();
    dockA.attachSource({
      onHostChange: (h: HTMLElement | null) => { events.push(h ? 'attach' : 'detach'); },
      release: (h: HTMLElement | null) => { events.push(h ? 'release' : 'release-null'); },
    }, srcAc.signal);
    dockB.attachHost(hostEl, hostAc.signal);
    assert.equal(dockA.host(), hostEl);
    hostAc.abort();
    assert.equal(dockA.host(), null);
    assert.deepEqual(events, ['attach', 'release', 'detach']);
    srcAc.abort();

    // registerWorkbenchPlugin owns quota split detail gating (focus/pool, not bare model) and 1-step unwind.
    const idxMod = await import('../index.ts');
    let hook: {
      isDetailOpen: (p: Readonly<Record<string, string>>) => boolean;
      onUnwindDetail: (p: Readonly<Record<string, string>>) => Readonly<Record<string, string>> | null;
    } | undefined;
    const disposeWb = idxMod.registerWorkbenchPlugin({
      navigateView: () => {},
      registerPlugin: (c: { pageHooks: readonly [typeof hook & object] }) => {
        hook = c.pageHooks[0];
        return () => {};
      },
    });
    assert.ok(hook, 'quota page hook must be registered');
    assert.equal(hook.isDetailOpen({ view: 'quota', focus: 'slot:a', pool: '', model: '' }), true);
    assert.equal(hook.isDetailOpen({ view: 'quota', focus: '', pool: 'slot:a', model: '' }), true);
    assert.equal(hook.isDetailOpen({ view: 'quota', focus: '', pool: '', model: 'm-1' }), false);
    assert.equal(hook.isDetailOpen({ view: 'agents', focus: 'lead', pool: '', model: '' }), false);
    assert.deepEqual(hook.onUnwindDetail({ view: 'quota', focus: 'slot:a', model: 'm-1', q: 'keep' }), { focus: '', pool: '', model: '' });
    assert.equal(hook.onUnwindDetail({ view: 'quota', tab: 'models', q: 'keep' }), null);
    disposeWb();
  });
  it('coalesces reactive quotaVersion bursts into one summary fetch and pauses while tab is hidden', async () => {
    let summaryFetches = 0;
    let catalogFetches = 0;
    const client = {
      json: async (url: string) => {
        if (url.includes('/api/quota/summary')) {
          summaryFetches += 1;
          return {
            window: '24h',
            fetched_at_ms: NOW + summaryFetches,
            quota_profiles: [],
            buckets: [],
            totals: {},
          };
        }
        if (url.includes('/api/models/catalog')) {
          catalogFetches += 1;
          return { models: [], providers: [], default_model: null };
        }
        return {};
      },
    };

    const listeners = new Map<string, Set<() => void>>();
    const fakeView: Record<string, unknown> = {
      readOnly: false,
      refreshing: false,
      error: '',
      window: '24h',
      scope: 'shared-slot',
      loading: false,
      snapshot: { profiles: [], buckets: [], models: [] },
      applyRoute() {},
      addEventListener() {},
      closeDrawer() {},
    };
    const fakeDoc = {
      visibilityState: 'visible' as 'visible' | 'hidden',
      createElement: () => fakeView,
      addEventListener(ev: string, fn: () => void, opts?: { signal?: AbortSignal }) {
        let s = listeners.get(ev);
        if (!s) { s = new Set(); listeners.set(ev, s); }
        s.add(fn);
        opts?.signal?.addEventListener('abort', () => s?.delete(fn), { once: true });
      },
      removeEventListener(ev: string, fn: () => void) { listeners.get(ev)?.delete(fn); },
    };
    const setVis = (v: 'visible' | 'hidden') => {
      fakeDoc.visibilityState = v;
      for (const fn of [...(listeners.get('visibilitychange') ?? [])]) fn();
    };
    const attrs = new Map<string, string>();
    const fakeRoot = {
      ownerDocument: fakeDoc,
      setAttribute: (k: string, v: string) => { attrs.set(k, v); },
      getAttribute: (k: string) => attrs.get(k) ?? null,
      removeAttribute: (k: string) => { attrs.delete(k); },
      closest: () => null,
      replaceChildren() {},
      addEventListener() {},
    } as unknown as HTMLElement;

    const quotaVersion = signal(0);
    const catalogVersion = signal(0);
    const emptySig = signal({ items: [], completeness: 'complete' as const });
    const state = {
      sync: signal({ phase: 'live' as const, storeId: 'default', lastSeq: 1 }),
      queryTable: () => emptySig,
      mutate: async () => ({ ok: true }),
      local: <T,>(_s: string, _k: string, fb: T) => signal(fb),
    };
    const theme = signal({
      id: 'default', scheme: 'dark' as const, contrast: 'normal' as const,
      density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false,
    });
    const ac2 = new AbortController();
    type RegState = Parameters<typeof createWidgetRegistry>[0]['state'];
    type RegClient = NonNullable<Parameters<typeof registerModelsWidgets>[1]>['client'];
    const reg = createWidgetRegistry({ state: state as unknown as RegState, theme, allowFirstParty: true });
    registerModelsWidgets(reg, {
      client: client as unknown as RegClient,
      quotaVersion,
      catalogVersion,
      signal: ac2.signal,
      document: fakeDoc as unknown as Document,
      reactiveMinIntervalMs: 60,
      tickMs: 0,
      notify: false,
    });
    const mounted = await reg.mount({ kind: 'models.quota', paneId: 'pane-q-coalesce', root: fakeRoot, signal: ac2.signal });
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(summaryFetches, 1, 'single initial /api/quota/summary fetch');
    assert.equal(catalogFetches, 1, 'single initial /api/models/catalog fetch');

    // Burst of 15 rapid quotaVersion ticks within reactiveMinIntervalMs coalesces into 1 trailing summary fetch (0 catalog fetches).
    for (let i = 1; i <= 15; i++) quotaVersion.value = i;
    await new Promise((r) => setTimeout(r, 110));
    assert.equal(summaryFetches, 2, '15 rapid quotaVersion ticks coalesce into 1 trailing fetch');
    assert.equal(catalogFetches, 1, 'quotaVersion ticks do not refetch model catalog');

    // Hidden tab suppresses all background summary fetches until foregrounded, then issues 1 catch-up fetch.
    setVis('hidden');
    for (let i = 16; i <= 25; i++) quotaVersion.value = i;
    await new Promise((r) => setTimeout(r, 110));
    assert.equal(summaryFetches, 2, 'zero /api/quota/summary fetches while tab is hidden');

    setVis('visible');
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(summaryFetches, 3, 'single catch-up summary fetch when tab returns to foreground');

    mounted.unmount();
    ac2.abort();
  });
});

describe('Instant Loads S5c: zero HTTP usage_events, single-flight GETs, peekPage SWR & scoped wipes (task-343)', () => {
  const CACHE_SYM = Symbol.for('imp.offlineCache.v1');
  const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));
  const flush = async () => {
    for (let i = 0; i < 16; i++) await Promise.resolve();
    await sleep(0);
  };
  type SnapLike = {
    buckets: Array<{ bucketKey: string; displayName: string; requestsWindow: number; userQuota429Count1h: number | null; meta?: Record<string, unknown> }>;
    models: Array<{ id: string; requestsWindow: number }>;
    usage: unknown[];
    snapshots: unknown[];
    defaultModel: string | null;
    windowId: string;
  };
  const mkTheme = () => signal({
    id: 'default', scheme: 'dark' as const, contrast: 'normal' as const,
    density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false,
  });
  const mkHost = () => {
    const writes: string[] = [];
    const listeners = new Map<string, Array<(ev: unknown) => void>>();
    let curLoading = false;
    let curSnap: SnapLike = { buckets: [], models: [], usage: [], snapshots: [], defaultModel: null, windowId: '5m' };
    let connected = false;
    let snapAtConnect: { loading: boolean; buckets: number; models: number } | null = null;
    const el: Record<string, unknown> = {
      readOnly: false,
      refreshing: false,
      offline: false,
      error: '',
      window: '5m',
      scope: 'shared-slot',
      query: '',
      dataset: {} as Record<string, string>,
      get loading() { return curLoading; },
      set loading(v: boolean) { curLoading = v; writes.push(`loading:${v}`); },
      get snapshot() { return curSnap; },
      set snapshot(v: SnapLike) { curSnap = v; writes.push(`snap:${v.buckets.length}/${v.models.length}`); },
      applyRoute() {},
      closePopover() {},
      addEventListener(type: string, fn: (ev: unknown) => void) {
        const arr = listeners.get(type) ?? [];
        arr.push(fn);
        listeners.set(type, arr);
      },
    };
    const attrs = new Map<string, string>();
    const root = {
      ownerDocument: { createElement: () => el },
      setAttribute: (k: string, v: string) => { attrs.set(k, v); },
      getAttribute: (k: string) => attrs.get(k) ?? null,
      removeAttribute: (k: string) => { attrs.delete(k); },
      closest: () => null,
      replaceChildren(...nodes: unknown[]) {
        if (nodes.length > 0 && !connected) {
          connected = true;
          snapAtConnect = { loading: curLoading, buckets: curSnap.buckets.length, models: curSnap.models.length };
          writes.push('connect');
        }
      },
      addEventListener() {},
    } as unknown as HTMLElement;
    const emit = (type: string, detail?: unknown) => {
      for (const fn of listeners.get(type) ?? []) fn({ detail });
    };
    return {
      root,
      el,
      writes,
      emit,
      get snap() { return curSnap; },
      get loading() { return curLoading; },
      get snapAtConnect() { return snapAtConnect; },
    };
  };
  const mkState = (opts?: {
    storeId?: string;
    phase?: 'live' | 'offline' | 'reconnecting' | 'paused_auth' | 'error';
    authRequired?: boolean;
    tables?: Record<string, Record<string, unknown>[]>;
  }) => {
    const sync = signal({
      storeId: opts?.storeId ?? 'default',
      phase: (opts?.phase ?? 'live') as 'live' | 'offline' | 'reconnecting' | 'paused_auth' | 'error',
      lastSeq: 1,
      pendingCount: 0,
      conflictCount: 0,
      unknownCount: 0,
      authRequired: opts?.authRequired ?? false,
    });
    const queries: Array<{ table: string; limit?: number; orderBy?: unknown }> = [];
    const state = {
      sync,
      queryTable: (spec: { table: string; limit?: number; orderBy?: unknown }) => {
        queries.push({ table: spec.table, limit: spec.limit, orderBy: spec.orderBy });
        return signal({ items: opts?.tables?.[spec.table] ?? [], completeness: 'complete' as const });
      },
      query: () => signal({ items: [] as Record<string, unknown>[], completeness: 'complete' as const }),
      row: () => signal(undefined),
      mutate: async () => ({ ok: true }),
      local: <T,>(_s: string, _k: string, fb: T) => signal(fb),
    };
    return { sync, queries, state };
  };
  const mkFakeCache = (
    part: { instanceId: string; principalHash: string; storeId: string } | null,
    opts?: { getDelayMs?: number },
  ) => {
    const l1 = new Map<string, { payload: unknown }>();
    const idb = new Map<string, { payload: unknown }>();
    const counts = { peek: 0, get: 0, put: 0, del: 0, authWipe: 0 };
    const partition = part
      ? {
          ...part,
          dbName: `imp-ui-v2:${encodeURIComponent(part.instanceId)}:${encodeURIComponent(part.principalHash)}:${encodeURIComponent(part.storeId)}`,
        }
      : undefined;
    const cache = {
      ...(partition ? { partition } : {}),
      peekPage: (k: string, pOpts?: { instanceId?: string; principalHash?: string; storeId?: string }) => {
        counts.peek += 1;
        if (
          partition &&
          ((pOpts?.instanceId !== undefined && pOpts.instanceId !== partition.instanceId) ||
            (pOpts?.principalHash !== undefined && pOpts.principalHash !== partition.principalHash) ||
            (pOpts?.storeId !== undefined && pOpts.storeId !== partition.storeId))
        ) {
          return null;
        }
        return l1.get(k) ?? null;
      },
      getPage: async (k: string) => {
        counts.get += 1;
        if (opts?.getDelayMs) await sleep(opts.getDelayMs);
        const hit = idb.get(k) ?? null;
        if (hit) l1.set(k, hit);
        return hit;
      },
      putPage: async (inp: { key: string; payload: unknown }) => {
        counts.put += 1;
        const rec = { payload: inp['payload'] };
        l1.set(inp['key'], rec);
        idb.set(inp['key'], rec);
        return true;
      },
      deletePage: async (k: string) => {
        counts.del += 1;
        l1.delete(k);
        idb.delete(k);
      },
      handleAuthRequired: async () => {
        counts.authWipe += 1;
        l1.clear();
        idb.clear();
      },
    };
    return { cache, l1, idb, counts };
  };
  const mkDeferred = <T,>() => {
    let resolve!: (v: T) => void;
    let reject!: (e: unknown) => void;
    const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
    return { promise, resolve, reject };
  };
  const mkClient = (
    handler: (url: string, init?: RequestInit) => Promise<unknown>,
    instanceId = 'inst_s5c',
  ) => ({
    baseUrl: '',
    instanceId,
    json: <T,>(url: string, init?: RequestInit) => handler(url, init) as Promise<T>,
  }) as unknown as NonNullable<Parameters<typeof createHttpQuotaTransport>[0]>['client'] & object;
  const mkPool = (key: string, name: string, rem = 0.8) =>
    mkProfile({ bucket_key: key, display_name: name, provider: 'alpha', remaining_fraction: rem, updated_ms: NOW - MIN });

  it('drops usage_events(2000) in HTTP mode while keeping Store-only fallback projection intact', async () => {
    const idxMod = await import('../index.ts');
    const calls: string[] = [];
    const client = mkClient(async (url) => {
      calls.push(url);
      if (url.startsWith('/api/quota/summary')) {
        return { ok: true, default_model: 'alpha:m1', quota_profiles: [mkPool('alpha:p1', 'HTTP Pool')] };
      }
      if (url.startsWith('/api/models/catalog')) {
        return { default_model: 'alpha:m1', models: [{ id: 'alpha:m1', provider: 'alpha', bucket_keys: ['alpha:p1'], available: true }] };
      }
      return { ok: true };
    });
    const httpEnv = mkState({
      tables: {
        usage_events: [{ ts_ms: NOW - 1_000, quota_bucket: 'alpha:p1', model_id: 'alpha:m1', requests: 99, errors_429: 5 }],
      },
    });
    const ac = new AbortController();
    const reg = createWidgetRegistry({ state: httpEnv.state as never, theme: mkTheme(), allowFirstParty: true });
    registerModelsWidgets(reg, { now: () => NOW, tickMs: 0, signal: ac.signal, client, offlineCache: null });
    const pillH = mkHost();
    const viewH = mkHost();
    const mp = await reg.mount({ kind: 'models.quota_pill', paneId: 'p-pill', root: pillH.root, signal: ac.signal });
    const mv = await reg.mount({ kind: 'models.quota', paneId: 'p-view', root: viewH.root, signal: ac.signal });
    await flush();

    const httpTables = httpEnv.queries.map((q) => q.table);
    assert.equal(httpTables.filter((t) => t === 'usage_events').length, 0, `unexpected usage_events query: ${httpTables.join(',')}`);
    assert.equal(httpTables.filter((t) => t === 'quota_profiles' || t === 'models' || t === 'quota_snapshots').length, 0);
    assert.equal(pillH.snap.buckets[0]?.displayName, 'HTTP Pool');
    assert.equal(viewH.snap.buckets[0]?.displayName, 'HTTP Pool');
    assert.equal(viewH.snap.models[0]?.id, 'alpha:m1');
    assert.equal(viewH.snap.usage.length, 0);

    // registerWorkbenchPlugin skips usage_events refreshTables while an HTTP feed is active, keeps it when none is active.
    const refreshedTables: Array<readonly string[]> = [];
    let refreshCmd: (() => Promise<unknown>) | undefined;
    const disposeWb = idxMod.registerWorkbenchPlugin({
      client,
      state: { sync: httpEnv.sync },
      navigateView: () => {},
      refreshTables: async (tables: readonly string[]) => { refreshedTables.push(tables); },
      registerPlugin: (c: { commands: ReadonlyArray<{ id: string; run: () => Promise<unknown> }> }) => {
        refreshCmd = c.commands.find((cmd) => cmd.id === 'models.refresh')?.run;
        return () => {};
      },
    });
    await refreshCmd!();
    assert.deepEqual(refreshedTables[0], []);
    mv.unmount();
    mp.unmount();
    await refreshCmd!();
    assert.ok(refreshedTables[1]?.includes('usage_events'), 'Store-only refresh still requests usage_events');
    disposeWb();
    ac.abort();

    // Pure Store-only fallback mode (no client) queries usage_events(2000) and projects counts/429s identically.
    const storeEnv = mkState({
      tables: {
        quota_profiles: [mkProfile({
          bucket_key: 'alpha:p1', display_name: 'Store Pool', provider: 'alpha',
          remaining_fraction: 0.7, updated_ms: NOW - MIN, meta: { errors429Tracked: true },
        })],
        models: [{ id: 'alpha:m1', provider: 'alpha', bucket_keys: ['alpha:p1'], available: true }],
        usage_events: [{
          ts_ms: NOW - 10_000, quota_bucket: 'alpha:p1', model_id: 'alpha:m1',
          requests: 7, input_tokens: 1000, output_tokens: 200, errors_429: 2,
        }],
      },
    });
    const sac = new AbortController();
    const sreg = createWidgetRegistry({ state: storeEnv.state as never, theme: mkTheme(), allowFirstParty: true });
    registerModelsWidgets(sreg, { now: () => NOW, tickMs: 0, signal: sac.signal });
    const sView = mkHost();
    const smv = await sreg.mount({ kind: 'models.quota', paneId: 's-view', root: sView.root, signal: sac.signal });
    await flush();
    const uq = storeEnv.queries.filter((q) => q.table === 'usage_events');
    assert.equal(uq.length, 1);
    assert.equal(uq[0]?.limit, 2000);
    assert.deepEqual(
      (uq[0]?.orderBy as Array<Record<string, unknown>>).map((o) => ({ ...o })),
      [{ col: 'ts_ms', dir: 'desc' }],
    );
    assert.equal(sView.snap.usage.length, 1);
    assert.equal(sView.snap.buckets[0]?.requestsWindow, 7);
    assert.equal(sView.snap.buckets[0]?.userQuota429Count1h, 2);
    assert.equal(sView.snap.models[0]?.requestsWindow, 7);
    smv.unmount();
    sac.abort();
  });

  it('skips agents/config table reads in HTTP and direct-store mode and filters non-actor nodes from qAgentNodes', async () => {
    const client = mkClient(async (url) => {
      if (url.startsWith('/api/quota/summary')) {
        return { ok: true, default_model: 'alpha:m1', quota_profiles: [mkPool('alpha:p1', 'HTTP Pool')] };
      }
      if (url.startsWith('/api/models/catalog')) {
        return { default_model: 'alpha:m1', models: [{ id: 'alpha:m1', provider: 'alpha', bucket_keys: ['alpha:p1'], available: true }] };
      }
      return { ok: true };
    });
    const nodeItems: Record<string, unknown>[] = [
      { id: 'agent:lead', tags: ['actor', 'agent'], body: { model: 'alpha:m1', status: 'working' } },
      { id: 'agent:legacy', tags: ['agent'], body: { model: 'alpha:m1', status: 'idle' } },
      { id: 'worker-actor', tags: ['actor'], body: { model: 'alpha:m1', status: 'working' } },
      { id: 'task-42', tags: ['agent', 'task'], body: { model: 'alpha:m1', status: 'working' } },
      { id: 'goal-7', tags: ['actor', 'goal'], body: { model: 'alpha:m1', status: 'working' } },
      { id: 'msg-9', tags: ['agent', 'message'], body: { model: 'alpha:m1', status: 'working' } },
      { id: 'note-1', tags: ['agent'], body: { model: 'alpha:m1', status: 'working' } },
      { id: 'human:alice', tags: ['actor', 'human'], body: { model: 'alpha:m1', status: 'working' } },
      { id: 'agent:gone', tags: ['actor', 'agent'], deleted: true, body: { model: 'alpha:m1', status: 'working' } },
    ];
    const httpEnv = mkState();
    const rowCalls: Array<[string, string]> = [];
    const nodeQueries: Array<Record<string, unknown>> = [];
    const httpState = {
      ...httpEnv.state,
      query: (spec: Record<string, unknown>) => {
        nodeQueries.push(spec);
        return signal({ items: nodeItems, completeness: 'complete' as const });
      },
      row: (table: string, pk: string) => {
        rowCalls.push([table, pk]);
        return signal(undefined);
      },
    };
    const ac = new AbortController();
    const reg = createWidgetRegistry({ state: httpState as never, theme: mkTheme(), allowFirstParty: true });
    registerModelsWidgets(reg, {
      now: () => NOW,
      tickMs: 0,
      signal: ac.signal,
      client,
      offlineCache: null,
      getRouting: () => ({ default: 'alpha:m1', fallbacks: [] }),
    });
    const viewH = mkHost();
    const mv = await reg.mount({ kind: 'models.quota', paneId: 'p-no-agents-tbl', root: viewH.root, signal: ac.signal });
    await flush();

    assert.deepEqual(httpEnv.queries.map((q) => q.table), [], 'HTTP mode must not query agents or other Store tables');
    assert.deepEqual(rowCalls, [], 'HTTP mode must not read config row');
    assert.equal(nodeQueries.length, 1);
    assert.deepEqual(nodeQueries[0]?.['excludeTags'], ['task', 'goal', 'message', 'human']);
    assert.equal(viewH.snap.models[0]?.activeAgents, 2, 'only agent:lead and worker-actor are active');
    assert.equal(viewH.snap.models[0]?.assignedAgents, 3, 'only agent:lead, agent:legacy, and worker-actor are assigned');
    mv.unmount();
    ac.abort();

    // Non-HTTP Store-only mode still reads seeded agents table & config row when not in direct-store mode.
    const storeEnv = mkState({
      tables: {
        quota_profiles: [mkPool('alpha:p1', 'Store Pool')],
        models: [{ id: 'alpha:m1', provider: 'alpha', bucket_keys: ['alpha:p1'], available: true }],
        agents: [{ id: 'w-table', model: 'alpha:m1', status: 'working' }],
      },
    });
    const storeRowCalls: Array<[string, string]> = [];
    const storeState = {
      ...storeEnv.state,
      row: (table: string, pk: string) => {
        storeRowCalls.push([table, pk]);
        return signal(table === 'config' ? { default: 'alpha:m1' } : undefined);
      },
    };
    const sac = new AbortController();
    const sreg = createWidgetRegistry({ state: storeState as never, theme: mkTheme(), allowFirstParty: true });
    registerModelsWidgets(sreg, { now: () => NOW, tickMs: 0, signal: sac.signal });
    const sView = mkHost();
    const smv = await sreg.mount({ kind: 'models.quota', paneId: 'p-store-agents-tbl', root: sView.root, signal: sac.signal });
    await flush();
    assert.ok(storeEnv.queries.some((q) => q.table === 'agents'));
    assert.deepEqual(storeRowCalls, [['config', 'models']]);
    assert.equal(sView.snap.models[0]?.activeAgents, 1);
    assert.equal(sView.snap.defaultModel, 'alpha:m1');
    smv.unmount();
    sac.abort();

    // Direct-store mode (even without an HTTP client) skips unregistered agents/config reads.
    const dsEnv = mkState();
    const dsRowCalls: Array<[string, string]> = [];
    const dsState = {
      ...dsEnv.state,
      row: (table: string, pk: string) => {
        dsRowCalls.push([table, pk]);
        return signal(undefined);
      },
    };
    (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] = {
      stores: [{ id: 'default', url: '/stores/default' }],
    };
    try {
      const dac = new AbortController();
      const dreg = createWidgetRegistry({ state: dsState as never, theme: mkTheme(), allowFirstParty: true });
      registerModelsWidgets(dreg, { now: () => NOW, tickMs: 0, signal: dac.signal });
      const dView = mkHost();
      const dmv = await dreg.mount({ kind: 'models.quota', paneId: 'p-ds-no-agents', root: dView.root, signal: dac.signal });
      await flush();
      assert.equal(dsEnv.queries.some((q) => q.table === 'agents' || q.table === 'config'), false);
      assert.deepEqual(dsRowCalls, []);
      dmv.unmount();
      dac.abort();
    } finally {
      delete (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
    }
  });

  it('coalesces concurrent transport GETs with ref-counted abort safety and bypasses stale in-flight on POST /api/models/refresh', async () => {
    const reqs: Array<{ url: string; method: string; signal: AbortSignal | undefined; d: ReturnType<typeof mkDeferred<unknown>> }> = [];
    const client = mkClient((url, init) => {
      const d = mkDeferred<unknown>();
      reqs.push({ url, method: init?.method ?? 'GET', signal: init?.signal ?? undefined, d });
      init?.signal?.addEventListener('abort', () => d.reject(Object.assign(new Error('Aborted'), { name: 'AbortError' })), { once: true });
      return d.promise;
    });
    const t = createHttpQuotaTransport({ client, offlineCache: null, getStoreId: () => 'default' });

    // Pre-aborted caller issues 0 requests.
    const pre = new AbortController();
    pre.abort();
    await assert.rejects(() => t.load('5m', pre.signal), { name: 'AbortError' });
    assert.equal(reqs.length, 0);

    // Concurrent callers share 1 summary (per window), 1 catalog, and 1 series GET.
    const ac1 = new AbortController();
    const ac2 = new AbortController();
    const ac24 = new AbortController();
    const h1 = new AbortController();
    const h2 = new AbortController();
    const p1 = t.load('5m', ac1.signal);
    const p2 = t.load('5m', ac2.signal);
    const p24 = t.load('24h', ac24.signal);
    const ph1 = t.loadBucketHistory!('slot:a', '5m', h1.signal);
    const ph2 = t.loadBucketHistory!('slot:a', '5m', h2.signal);
    assert.deepEqual(reqs.map((r) => r.url), [
      '/api/quota/summary?window=5m',
      '/api/models/catalog?include_unavailable=true',
      '/api/quota/summary?window=24h',
      '/api/usage/series?window=5m&bucket=slot%3Aa',
    ]);

    // Aborting one caller rejects only that caller and keeps sibling + upstream alive.
    ac1.abort();
    h1.abort();
    await assert.rejects(() => p1, { name: 'AbortError' });
    await assert.rejects(() => ph1, { name: 'AbortError' });
    assert.equal(reqs.some((r) => r.signal?.aborted), false);

    reqs[0]!.d.resolve({ default_model: 'm1', quota_profiles: [mkPool('a:1', 'V1-5m')] });
    reqs[1]!.d.resolve({ default_model: 'm1', models: [{ id: 'm1' }] });
    reqs[2]!.d.resolve({ default_model: 'm1', quota_profiles: [mkPool('a:1', 'V1-24h')] });
    reqs[3]!.d.resolve({ quota_snapshots: [{ ts_ms: NOW }], quota_profiles: [] });
    const [r2, r24, rh2] = await Promise.all([p2, p24, ph2]);
    assert.equal(r2.profiles?.[0]?.['display_name'], 'V1-5m');
    assert.equal(r24.profiles?.[0]?.['display_name'], 'V1-24h');
    assert.equal(rh2.snapshots.length, 1);

    // Aborting ALL callers aborts the underlying request.
    reqs.length = 0;
    const x1 = new AbortController();
    const x2 = new AbortController();
    const px1 = t.loadBucketHistory!('slot:b', '5m', x1.signal);
    const px2 = t.loadBucketHistory!('slot:b', '5m', x2.signal);
    x1.abort();
    assert.equal(reqs[0]!.signal?.aborted, false);
    x2.abort();
    assert.equal(reqs[0]!.signal?.aborted, true);
    await assert.rejects(() => px1, { name: 'AbortError' });
    await assert.rejects(() => px2, { name: 'AbortError' });

    // POST /api/models/refresh detaches stale in-flight GETs so next load gets fresh v2.
    reqs.length = 0;
    const staleP = t.load('5m', new AbortController().signal);
    const refP = t.refresh(new AbortController().signal);
    assert.equal(reqs[2]?.method, 'POST');
    assert.equal(reqs[2]?.url, '/api/models/refresh');
    reqs[2]!.d.resolve({ ok: true });
    await refP;
    const freshP = t.load('5m', new AbortController().signal);
    assert.equal(reqs.length, 5, 'post-refresh load must bypass pre-refresh in-flight summary & catalog');
    reqs[0]!.d.resolve({ quota_profiles: [mkPool('a:1', 'Stale')] });
    reqs[1]!.d.resolve({ models: [{ id: 'm-stale' }] });
    reqs[3]!.d.resolve({ quota_profiles: [mkPool('a:1', 'Fresh')] });
    reqs[4]!.d.resolve({ models: [{ id: 'm-fresh' }] });
    assert.equal((await staleP).profiles?.[0]?.['display_name'], 'Stale');
    assert.equal((await freshP).profiles?.[0]?.['display_name'], 'Fresh');
  });

  it('dedups pill+page across registries, reuses catalog on window switch, debounces SSE bursts & reconnects, and bypasses L1 on refresh', async () => {
    const idxMod = await import('../index.ts');
    const { createDispatcher } = await import('../../../../clients/web/core/dist/dispatch.js');
    let version = 1;
    let delayMs = 40;
    const calls: string[] = [];
    const active = new Map<string, number>();
    let maxPerUrl = 0;
    const client = mkClient(async (url, init) => {
      const method = init?.method ?? 'GET';
      calls.push(`${method} ${url}`);
      if (method === 'POST') {
        version += 1;
        return { ok: true };
      }
      const n = (active.get(url) ?? 0) + 1;
      active.set(url, n);
      maxPerUrl = Math.max(maxPerUrl, n);
      try {
        await new Promise<void>((res, rej) => {
          const tm = setTimeout(res, delayMs);
          init?.signal?.addEventListener('abort', () => {
            clearTimeout(tm);
            rej(Object.assign(new Error('Aborted'), { name: 'AbortError' }));
          }, { once: true });
        });
        const v = version;
        if (url.startsWith('/api/quota/summary')) {
          return { ok: true, default_model: `m-${v}`, quota_profiles: [mkPool('slot:a', `Pool v${v}`)] };
        }
        if (url.startsWith('/api/models/catalog')) {
          return { default_model: `m-${v}`, models: [{ id: `m-${v}`, provider: 'alpha', bucket_keys: ['slot:a'], available: true }] };
        }
        return { quota_snapshots: [{ bucket_key: 'slot:a', ts_ms: NOW - 1_000, remaining_fraction: 0.7 }], quota_profiles: [] };
      } finally {
        active.set(url, Math.max(0, (active.get(url) ?? 1) - 1));
      }
    });

    const env = mkState();
    const qVer = signal(0);
    const cVer = signal(0);
    const ac = new AbortController();
    const disp = createDispatcher();
    const reg1 = createWidgetRegistry({ state: env.state as never, theme: mkTheme(), dispatcher: disp, allowFirstParty: true });
    const reg2 = createWidgetRegistry({ state: env.state as never, theme: mkTheme(), dispatcher: disp, allowFirstParty: true });
    const sharedOpts = {
      now: () => NOW, tickMs: 0, notify: false, signal: ac.signal, client,
      offlineCache: null, quotaVersion: qVer, catalogVersion: cVer, getStoreId: () => 'default',
      reactiveMinIntervalMs: 150,
    };
    registerModelsWidgets(reg1, sharedOpts);
    registerModelsWidgets(reg2, sharedOpts);
    const disposeWb = idxMod.registerWorkbenchPlugin({
      client,
      state: { sync: env.sync },
      navigateView: () => {},
      registerPlugin: (c: { commands: readonly Parameters<typeof disp.registerCommand>[1][] }) => {
        for (const cmd of c.commands) disp.registerCommand(null, cmd, ac.signal);
        return () => {};
      },
    });

    const pillH = mkHost();
    const viewH = mkHost();
    const view2H = mkHost();
    const mp = await reg1.mount({ kind: 'models.quota_pill', paneId: 'pill', root: pillH.root, signal: ac.signal });
    const mv = await reg1.mount({ kind: 'models.quota', paneId: 'view', root: viewH.root, signal: ac.signal });
    const mv2 = await reg2.mount({ kind: 'models.quota', paneId: 'view2', root: view2H.root, signal: ac.signal });
    assert.deepEqual(calls, [
      'GET /api/quota/summary?window=5m',
      'GET /api/models/catalog?include_unavailable=true',
    ]);
    await sleep(70);
    assert.equal(viewH.snap.buckets[0]?.displayName, 'Pool v1');
    assert.equal(view2H.snap.buckets[0]?.displayName, 'Pool v1');
    mv2.unmount();

    // Unmount + remount page while pill remains mounted: 0 extra GETs, frame-0 snapshot.
    calls.length = 0;
    mv.unmount();
    const revisitH = mkHost();
    const mvR = await reg1.mount({ kind: 'models.quota', paneId: 'view-r', root: revisitH.root, signal: ac.signal });
    assert.deepEqual(revisitH.snapAtConnect, { loading: false, buckets: 1, models: 1 });
    assert.deepEqual(calls, []);

    // Second registry mounting within fresh L1 window shares cached summary+catalog with 0 extra GETs.
    const view3H = mkHost();
    const mv3 = await reg2.mount({ kind: 'models.quota', paneId: 'view3', root: view3H.root, signal: ac.signal });
    assert.deepEqual(view3H.snapAtConnect, { loading: false, buckets: 1, models: 1 });
    assert.deepEqual(calls, []);
    mv3.unmount();

    // Burst of 8 quotaVersion + 4 catalogVersion bumps coalesces into 1 summary + 1 catalog.
    calls.length = 0;
    version = 2;
    for (let i = 0; i < 8; i++) {
      qVer.value += 1;
      if (i % 2 === 0) cVer.value += 1;
      await sleep(15);
    }
    await sleep(260);
    assert.deepEqual(calls, [
      'GET /api/quota/summary?window=5m',
      'GET /api/models/catalog?include_unavailable=true',
    ]);
    assert.equal(revisitH.snap.buckets[0]?.displayName, 'Pool v2');

    // Targeted single-signal bumps skip the untouched endpoint.
    calls.length = 0;
    qVer.value += 1;
    await sleep(240);
    assert.deepEqual(calls, ['GET /api/quota/summary?window=5m']);
    calls.length = 0;
    cVer.value += 1;
    await sleep(240);
    assert.deepEqual(calls, ['GET /api/models/catalog?include_unavailable=true']);

    // Reconnect + resync version bumps with both pill and page mounted -> 1 summary + 1 catalog.
    calls.length = 0;
    env.sync.value = { ...env.sync.peek(), phase: 'reconnecting' };
    await sleep(10);
    env.sync.value = { ...env.sync.peek(), phase: 'live' };
    qVer.value += 1;
    cVer.value += 1;
    await sleep(260);
    assert.deepEqual(calls, [
      'GET /api/quota/summary?window=5m',
      'GET /api/models/catalog?include_unavailable=true',
    ]);

    // Duplicate concurrent /api/usage/series requests (setParams + imp-quota-inspect) coalesce to 1.
    calls.length = 0;
    mvR.setParams({ view: 'quota', focus: 'slot:a' });
    revisitH.emit('imp-quota-inspect', { bucketKey: 'slot:a', window: '5m' });
    revisitH.emit('imp-quota-inspect', { bucketKey: 'slot:a', window: '5m' });
    await sleep(80);
    assert.deepEqual(calls, ['GET /api/usage/series?window=5m&bucket=slot%3Aa']);

    // Explicit refresh (POST /api/models/refresh) bypasses fresh L1 cache and cancels pending debounce.
    calls.length = 0;
    qVer.value += 1;
    revisitH.emit('imp-quota-refresh');
    await sleep(260);
    assert.deepEqual(calls, [
      'POST /api/models/refresh',
      'GET /api/quota/summary?window=5m',
      'GET /api/models/catalog?include_unavailable=true',
    ]);
    assert.equal(revisitH.snap.buckets[0]?.displayName, 'Pool v3');
    assert.equal(maxPerUrl, 1, `expected max 1 concurrent GET per URL, got ${maxPerUrl}`);

    mvR.unmount();
    mp.unmount();
    disposeWb();
    ac.abort();

    // Window switch while catalog is still in flight reuses the single catalog GET without aborting it.
    calls.length = 0;
    delayMs = 60;
    const wac = new AbortController();
    const wEnv = mkState();
    const wReg = createWidgetRegistry({ state: wEnv.state as never, theme: mkTheme(), allowFirstParty: true });
    registerModelsWidgets(wReg, { now: () => NOW, tickMs: 0, signal: wac.signal, client, offlineCache: null });
    const wp = await wReg.mount({ kind: 'models.quota_pill', paneId: 'wp', root: mkHost().root, signal: wac.signal });
    await sleep(10);
    const wvH = mkHost();
    const wv = await wReg.mount({ kind: 'models.quota', paneId: 'wv', root: wvH.root, params: { view: 'quota', window: '24h' }, signal: wac.signal });
    await sleep(100);
    assert.deepEqual(calls, [
      'GET /api/quota/summary?window=5m',
      'GET /api/models/catalog?include_unavailable=true',
      'GET /api/quota/summary?window=24h',
    ]);
    assert.equal(wvH.snap.models.length, 1);
    wv.unmount();
    wp.unmount();
    wac.abort();
  });

  it('hydrates synchronously on frame 0 via peekPage SWR, falls back to parallel getPage on cold L1 miss, and rejects mismatched/dropped caches', async () => {
    const part = { instanceId: 'inst_swr', principalHash: 'a'.repeat(32), storeId: 'default' };
    const fc = mkFakeCache(part, { getDelayMs: 20 });
    const seed = {
      store_id: 'default',
      instance_id: 'inst_swr',
      principal_hash: 'a'.repeat(32),
      viewer: 'alice',
      window: '5m',
      default_model: 'm-cached',
      quota_profiles: [mkPool('slot:c', 'Cached Pool')],
      models: [{ id: 'm-cached', provider: 'alpha', bucket_keys: ['slot:c'], available: true }],
    };
    fc.l1.set('snap:quota_summary', { payload: seed });
    fc.idb.set('snap:quota_summary', { payload: seed });

    const netGate = mkDeferred<void>();
    let warming = true;
    const calls: string[] = [];
    const client = mkClient(async (url) => {
      calls.push(url);
      await netGate.promise;
      if (url.startsWith('/api/quota/summary')) {
        return { ok: true, default_model: 'm-live', quota_profiles: [mkPool('slot:c', 'Live Pool')] };
      }
      return { warming, default_model: 'm-live', models: [{ id: 'm-live', provider: 'alpha', bucket_keys: ['slot:c'], available: true }] };
    }, 'inst_swr');

    const env = mkState();
    const ac = new AbortController();
    const reg = createWidgetRegistry({ state: env.state as never, theme: mkTheme(), allowFirstParty: true });
    registerModelsWidgets(reg, {
      now: () => NOW, tickMs: 0, signal: ac.signal, client,
      offlineCache: fc.cache, getStoreId: () => 'default', getViewerUserName: () => 'alice',
    });
    const vh = mkHost();
    const mv = await reg.mount({ kind: 'models.quota', paneId: 'swr-v', root: vh.root, signal: ac.signal });
    assert.deepEqual(vh.snapAtConnect, { loading: false, buckets: 1, models: 1 });
    assert.equal(vh.writes.includes('loading:true'), false, `unexpected loading flash: ${vh.writes.join(',')}`);
    assert.equal(vh.snap.buckets[0]?.displayName, 'Cached Pool');
    assert.equal(fc.counts.get, 0, 'warm peekPage hit must skip async getPage');
    assert.equal(calls.length, 2, 'SWR revalidation starts immediately');

    // Warming response updates view but is NOT persisted to offline cache.
    netGate.resolve();
    await flush();
    assert.equal(vh.snap.buckets[0]?.displayName, 'Live Pool');
    assert.equal(fc.counts.put, 0, 'warming catalog must not be persisted');
    mv.unmount();
    ac.abort();

    // Cold L1 miss: network starts in parallel with getPage, getPage hydrates first, then non-warming network writes putPage.
    fc.l1.clear();
    warming = false;
    calls.length = 0;
    const coldGate = mkDeferred<void>();
    const coldClient = mkClient(async (url) => {
      calls.push(url);
      await coldGate.promise;
      if (url.startsWith('/api/quota/summary')) {
        return { ok: true, default_model: 'm-fresh', quota_profiles: [mkPool('slot:c', 'Fresh Pool')] };
      }
      return { default_model: 'm-fresh', models: [{ id: 'm-fresh', provider: 'alpha', bucket_keys: ['slot:c'], available: true }] };
    }, 'inst_swr');
    const cac = new AbortController();
    const cReg = createWidgetRegistry({ state: mkState().state as never, theme: mkTheme(), allowFirstParty: true });
    registerModelsWidgets(cReg, {
      now: () => NOW, tickMs: 0, signal: cac.signal, client: coldClient,
      offlineCache: fc.cache, getStoreId: () => 'default', getViewerUserName: () => 'alice',
    });
    const cvh = mkHost();
    const cmv = await cReg.mount({ kind: 'models.quota', paneId: 'cold-v', root: cvh.root, signal: cac.signal });
    assert.equal(cvh.loading, true);
    assert.equal(calls.length, 2, 'network must not wait behind cold async getPage');
    await sleep(35);
    assert.equal(cvh.loading, false);
    assert.equal(cvh.snap.buckets[0]?.displayName, 'Cached Pool');
    coldGate.resolve();
    await flush();
    assert.equal(cvh.snap.buckets[0]?.displayName, 'Fresh Pool');
    assert.equal(fc.counts.put, 1);

    // Dropping the entry from host L1 prevents resurrection when a sibling mounts.
    fc.l1.clear();
    fc.idb.clear();
    const sibH = mkHost();
    const sib = await cReg.mount({ kind: 'models.quota_pill', paneId: 'sib-p', root: sibH.root, signal: cac.signal });
    assert.equal(sibH.snapAtConnect?.buckets, 0, 'dropped host L1 entry must not be resurrected');
    sib.unmount();
    cmv.unmount();
    cac.abort();

    // Mismatched viewer envelope and mismatched partition are rejected fail-closed.
    fc.l1.set('snap:quota_summary', { payload: seed });
    fc.idb.set('snap:quota_summary', { payload: seed });
    const badAc = new AbortController();
    const badGate = mkDeferred<void>();
    const badClient = mkClient(async () => { await badGate.promise; return {}; }, 'inst_other');
    const badReg = createWidgetRegistry({ state: mkState().state as never, theme: mkTheme(), allowFirstParty: true });
    registerModelsWidgets(badReg, {
      now: () => NOW, tickMs: 0, signal: badAc.signal, client: badClient,
      offlineCache: fc.cache, getStoreId: () => 'default', getViewerUserName: () => 'alice',
    });
    const badH = mkHost();
    const badM = await badReg.mount({ kind: 'models.quota', paneId: 'bad-v', root: badH.root, signal: badAc.signal });
    await sleep(30);
    assert.equal(badH.snap.buckets.length, 0, 'cross-instance cache partition must be ignored');
    badM.unmount();

    const viewerReg = createWidgetRegistry({ state: mkState().state as never, theme: mkTheme(), allowFirstParty: true });
    const viewerClient = mkClient(async () => { await badGate.promise; return {}; }, 'inst_swr');
    registerModelsWidgets(viewerReg, {
      now: () => NOW, tickMs: 0, signal: badAc.signal, client: viewerClient,
      offlineCache: fc.cache, getStoreId: () => 'default', getViewerUserName: () => 'bob',
    });
    const bobH = mkHost();
    const bobM = await viewerReg.mount({ kind: 'models.quota', paneId: 'bob-v', root: bobH.root, signal: badAc.signal });
    await sleep(30);
    assert.equal(bobH.snap.buckets.length, 0, 'cross-viewer cached envelope must be ignored');
    bobM.unmount();
    badAc.abort();

    // Offline legacy envelope via Symbol.for('imp.offlineCache.v1') with empty client.instanceId hydrates frame 0 with 0 GETs.
    const legFc = mkFakeCache({ instanceId: 'inst_leg', principalHash: 'd'.repeat(32), storeId: 'default' });
    legFc.l1.set('snap:quota_summary', {
      payload: { store_id: 'default', window: '24h', quota_profiles: [mkPool('leg:1', 'Legacy')], models: [{ id: 'm1', provider: 'alpha' }] },
    });
    const g = globalThis as Record<symbol, unknown>;
    const prevG = g[CACHE_SYM];
    g[CACHE_SYM] = legFc.cache;
    try {
      let offCalls = 0;
      const offClient = mkClient(async () => { offCalls += 1; throw new Error('offline'); }, '');
      const offEnv = mkState({ phase: 'offline' });
      const oac = new AbortController();
      const oReg = createWidgetRegistry({ state: offEnv.state as never, theme: mkTheme(), allowFirstParty: true });
      registerModelsWidgets(oReg, {
        now: () => NOW, tickMs: 0, signal: oac.signal, client: offClient,
        isOffline: () => true, getStoreId: () => 'default',
      });
      const oh = mkHost();
      const om = await oReg.mount({ kind: 'models.quota', paneId: 'off-v', root: oh.root, signal: oac.signal });
      assert.deepEqual(oh.snapAtConnect, { loading: false, buckets: 1, models: 1 });
      assert.equal(offCalls, 0);
      om.unmount();
      oac.abort();
    } finally {
      if (prevG === undefined) delete g[CACHE_SYM]; else g[CACHE_SYM] = prevG;
    }
  });

  it('isolates (instanceId, principalHash, storeId) and wipes synchronously on store switch, 401, authRequired/paused_auth, purgeInstance & unmount', async () => {
    const { purgeInstance } = await import('../../../../clients/web/core/dist/idb.js');
    const authErr = () => Object.assign(new Error('Unauthorized'), { name: 'AuthRequiredError', status: 401, code: 'auth_required' });

    // 1. Store switch aborts prior in-flight GET, wipes synchronously, and rejects late resolution bleed.
    let curStore = 'store-a';
    const pending: Array<{ url: string; sig: AbortSignal | undefined; d: ReturnType<typeof mkDeferred<unknown>> }> = [];
    const sClient = mkClient((url, init) => {
      const d = mkDeferred<unknown>();
      pending.push({ url, sig: init?.signal ?? undefined, d });
      return d.promise;
    }, 'inst_st');
    const sEnv = mkState({ storeId: 'store-a' });
    const sac = new AbortController();
    const sReg = createWidgetRegistry({ state: sEnv.state as never, theme: mkTheme(), allowFirstParty: true });
    registerModelsWidgets(sReg, {
      now: () => NOW, tickMs: 0, signal: sac.signal, client: sClient,
      offlineCache: null, getStoreId: () => curStore,
    });
    const sh = mkHost();
    const sm = await sReg.mount({ kind: 'models.quota', paneId: 'st-v', root: sh.root, signal: sac.signal });
    pending[0]!.d.resolve({ quota_profiles: [mkPool('a:1', 'Store A Pool')] });
    pending[1]!.d.resolve({ models: [{ id: 'a:m1', provider: 'alpha' }] });
    await flush();
    assert.equal(sh.snap.buckets[0]?.displayName, 'Store A Pool');

    // Start an in-flight store-a request, then switch to store-b.
    sh.emit('imp-quota-window-change', { window: '1h' });
    const storeAReq = pending.at(-1)!;
    assert.match(storeAReq.url, /store_id=store-a/);
    curStore = 'store-b';
    sEnv.sync.value = { ...sEnv.sync.peek(), storeId: 'store-b' };
    assert.equal(sh.snap.buckets.length, 0, 'store switch must wipe prior store snapshot synchronously');
    assert.equal(storeAReq.sig?.aborted, true, 'store switch must abort prior store in-flight GET');
    // Late resolution of store-a cannot bleed into store-b.
    storeAReq.d.resolve({ quota_profiles: [mkPool('a:late', 'Leaked A')] });
    await flush();
    assert.equal(sh.snap.buckets.length, 0);
    const bSum = pending.find((p) => p.url.includes('quota/summary') && p.url.includes('store_id=store-b'))!;
    const bCat = pending.find((p) => p.url.includes('models/catalog') && p.url.includes('store_id=store-b'))!;
    bSum.d.resolve({ quota_profiles: [mkPool('b:1', 'Store B Pool')] });
    bCat.d.resolve({ models: [{ id: 'b:m1', provider: 'beta' }] });
    await flush();
    assert.equal(sh.snap.buckets[0]?.displayName, 'Store B Pool');

    // Unmount wipes in-memory L1 so remount (with no offlineCache) starts empty and re-fetches.
    const beforeRemount = pending.length;
    sm.unmount();
    const sh2 = mkHost();
    const sm2 = await sReg.mount({ kind: 'models.quota', paneId: 'st-v2', root: sh2.root, signal: sac.signal });
    assert.deepEqual(sh2.snapAtConnect, { loading: true, buckets: 0, models: 0 });
    assert.equal(pending.length, beforeRemount + 2);
    sm2.unmount();
    sac.abort();

    // 2. Principal isolation + HTTP 401 wipes only alice (and preserves AuthRequiredError on transport.load).
    let failAlice = false;
    let nextLabel = 'alice';
    const pCalls: string[] = [];
    const pClient = mkClient(async (url) => {
      const who = nextLabel;
      pCalls.push(`${who}:${url}`);
      if (failAlice && who === 'alice' && url.startsWith('/api/quota/summary')) throw authErr();
      await sleep(10);
      if (url.startsWith('/api/quota/summary')) return { quota_profiles: [mkPool(`${who}:p`, `${who} Pool`)] };
      return { models: [{ id: `${who}:m`, provider: who }] };
    }, 'inst_p');
    const aliceCache = mkFakeCache({ instanceId: 'inst_p', principalHash: 'a'.repeat(32), storeId: 'default' });
    const bobCache = mkFakeCache({ instanceId: 'inst_p', principalHash: 'b'.repeat(32), storeId: 'default' });
    const pac = new AbortController();
    const aEnv = mkState();
    const bEnv = mkState();
    const aReg = createWidgetRegistry({ state: aEnv.state as never, theme: mkTheme(), allowFirstParty: true });
    const bReg = createWidgetRegistry({ state: bEnv.state as never, theme: mkTheme(), allowFirstParty: true });
    registerModelsWidgets(aReg, { now: () => NOW, tickMs: 0, signal: pac.signal, client: pClient, offlineCache: aliceCache.cache });
    registerModelsWidgets(bReg, { now: () => NOW, tickMs: 0, signal: pac.signal, client: pClient, offlineCache: bobCache.cache });
    const ah = mkHost();
    const bh = mkHost();
    nextLabel = 'alice';
    const am = await aReg.mount({ kind: 'models.quota', paneId: 'a', root: ah.root, signal: pac.signal });
    nextLabel = 'bob';
    const bm = await bReg.mount({ kind: 'models.quota', paneId: 'b', root: bh.root, signal: pac.signal });
    assert.equal(pCalls.length, 4, 'distinct principalHash scopes must never coalesce GETs');
    await sleep(30);
    assert.equal(ah.snap.buckets[0]?.displayName, 'alice Pool');
    assert.equal(bh.snap.buckets[0]?.displayName, 'bob Pool');

    failAlice = true;
    nextLabel = 'alice';
    const aTransport = createHttpQuotaTransport({ client: pClient, offlineCache: aliceCache.cache });
    await assert.rejects(() => aTransport.load('5m', new AbortController().signal), { name: 'AuthRequiredError' });
    assert.equal(ah.snap.buckets.length, 0, '401 wipes alice snapshot');
    assert.match(String(ah.el['error']), /Authentication required/);
    assert.equal(aliceCache.counts.authWipe, 1);
    assert.equal(aliceCache.l1.size, 0);
    assert.equal(bh.snap.buckets[0]?.displayName, 'bob Pool', 'alice 401 must not wipe bob');
    assert.equal(bobCache.counts.authWipe, 0);

    // 3. paused_auth / authRequired synchronously wipes bob.
    bEnv.sync.value = { ...bEnv.sync.peek(), phase: 'paused_auth' };
    assert.equal(bh.snap.buckets.length, 0);
    assert.match(String(bh.el['error']), /Authentication required/);
    assert.equal(bobCache.counts.authWipe, 1);
    am.unmount();
    bm.unmount();
    pac.abort();

    // 4. purgeInstance('inst_a') synchronously wipes inst_a while leaving inst_b intact.
    const iClient = mkClient(async (url) => (
      url.startsWith('/api/quota/summary')
        ? { quota_profiles: [mkPool('x:1', 'Inst Pool')] }
        : { models: [{ id: 'x:m', provider: 'x' }] }
    ), '');
    const iac = new AbortController();
    const iaReg = createWidgetRegistry({ state: mkState().state as never, theme: mkTheme(), allowFirstParty: true });
    const ibReg = createWidgetRegistry({ state: mkState().state as never, theme: mkTheme(), allowFirstParty: true });
    registerModelsWidgets(iaReg, { now: () => NOW, tickMs: 0, signal: iac.signal, client: iClient, offlineCache: null, getInstanceId: () => 'inst_a' });
    registerModelsWidgets(ibReg, { now: () => NOW, tickMs: 0, signal: iac.signal, client: iClient, offlineCache: null, getInstanceId: () => 'inst_b' });
    const iah = mkHost();
    const ibh = mkHost();
    const iam = await iaReg.mount({ kind: 'models.quota', paneId: 'ia', root: iah.root, signal: iac.signal });
    const ibm = await ibReg.mount({ kind: 'models.quota', paneId: 'ib', root: ibh.root, signal: iac.signal });
    await flush();
    assert.equal(iah.snap.buckets.length, 1);
    assert.equal(ibh.snap.buckets.length, 1);
    const purgeP = purgeInstance('inst_a', { indexedDB: null, clearLocal: false, clearSession: false });
    assert.equal(iah.snap.buckets.length, 0, 'purgeInstance must wipe inst_a synchronously');
    assert.equal(ibh.snap.buckets.length, 1, 'purgeInstance must leave inst_b intact');
    await purgeP;
    iam.unmount();
    ibm.unmount();
    iac.abort();
  });

  it('task-365: applies default model at 0ms with single-flight dedup, 409/500/E_TAINT_BLOCKED rollback (preserving newer SSE), offline gate & 401/abort cleanup', async () => {
    const idxMod = await import('../index.ts');
    const { createDispatcher } = await import('../../../../clients/web/core/dist/dispatch.js');
    const { MODELS_QUOTA_CAPABILITIES } = idxMod;

    // 1. Store-mode: 0ms overlay across pill+view, strips stale is_default, dedups double-tap,
    //    preserves newer SSE config on 500 rollback, clamps readOnly on E_TAINT_BLOCKED, fails closed offline.
    const cfgSig = signal<Record<string, unknown>>({ default: 'alpha:m1' });
    const sEnv = mkState({
      tables: {
        quota_profiles: [mkPool('alpha:p1', 'Alpha Pool')],
        models: [
          { id: 'alpha:m1', provider: 'alpha', bucket_keys: ['alpha:p1'], available: true, is_default: true },
          { id: 'alpha:m2', provider: 'alpha', bucket_keys: ['alpha:p1'], available: true },
          { id: 'alpha:m3', provider: 'alpha', bucket_keys: ['alpha:p1'], available: true },
        ],
      },
    });
    const stateWithCfg = { ...sEnv.state, row: (t: string) => (t === 'config' ? cfgSig : signal(undefined)) };
    const setCalls: Array<{ id: string; prev: string | null; d: ReturnType<typeof mkDeferred<void>> }> = [];
    const sac = new AbortController();
    const sDisp = createDispatcher();
    const sReg = createWidgetRegistry({ state: stateWithCfg as never, theme: mkTheme(), dispatcher: sDisp, allowFirstParty: true });
    registerModelsWidgets(sReg, {
      now: () => NOW,
      tickMs: 0,
      notify: false,
      signal: sac.signal,
      onSetDefaultModel: (id: string, prev: string | null) => {
        const d = mkDeferred<void>();
        setCalls.push({ id, prev, d });
        return d.promise;
      },
    });
    const sp = mkHost();
    const sv = mkHost();
    const msp = await sReg.mount({ kind: 'models.quota_pill', paneId: 't365-sp', root: sp.root, signal: sac.signal });
    const msv = await sReg.mount({ kind: 'models.quota', paneId: 't365-sv', root: sv.root, signal: sac.signal });
    assert.equal(sv.snap.defaultModel, 'alpha:m1');

    sv.emit('imp-model-set-default', { modelId: 'alpha:m2', previousModelId: 'alpha:m1' });
    sv.emit('imp-model-set-default', { modelId: 'alpha:m2', previousModelId: 'alpha:m1' });
    assert.equal(setCalls.length, 1, 'double-tap on same target model dedups single-flight');
    assert.equal(sv.snap.defaultModel, 'alpha:m2', 'view updates synchronously at 0ms');
    assert.equal(sp.snap.defaultModel, 'alpha:m2', 'sibling pill updates synchronously at 0ms');
    const defaultsAt0 = (sv.snap.models as Array<{ id: string; isDefault?: boolean }>).filter((m) => m.isDefault).map((m) => m.id);
    assert.deepEqual(defaultsAt0, ['alpha:m2'], 'stale is_default flag must not stay active during overlay');

    // Newer SSE config arrives while m2 is in flight; 500 rolls back to m3 (never stale m1).
    cfgSig.value = { default: 'alpha:m3' };
    assert.equal(sv.snap.defaultModel, 'alpha:m2', 'pending overlay holds until response');
    setCalls[0]!.d.reject(Object.assign(new Error('boom 500'), { status: 500 }));
    await flush();
    assert.equal(sv.snap.defaultModel, 'alpha:m3', 'rollback preserves newer SSE default model');
    assert.equal(sp.snap.defaultModel, 'alpha:m3');
    assert.equal(sv.el['readOnly'], false);

    // E_TAINT_BLOCKED rolls back and latches readOnly.
    sv.emit('imp-model-set-default', { modelId: 'alpha:m2', previousModelId: 'alpha:m3' });
    assert.equal(sv.snap.defaultModel, 'alpha:m2');
    setCalls[1]!.d.reject(Object.assign(new Error('tainted'), { code: 'E_TAINT_BLOCKED' }));
    await flush();
    assert.equal(sv.snap.defaultModel, 'alpha:m3');
    assert.equal(sv.el['readOnly'], true);

    // Offline gate fails fast with E_OFFLINE_ONE_WAY without applying overlay.
    sEnv.sync.value = { ...sEnv.sync.peek(), phase: 'offline' };
    Object.assign(sv.root, { nodeType: 1, parentElement: null });
    const offRes = await sDisp.dispatch('models.set_default', { model: 'alpha:m1' }, { target: sv.root, manifest: MODELS_QUOTA_CAPABILITIES });
    assert.equal(offRes.ok, false);
    if (!offRes.ok) assert.equal(offRes.code, 'E_OFFLINE_ONE_WAY');
    assert.equal(setCalls.length, 2);
    assert.equal(sv.snap.defaultModel, 'alpha:m3');
    msv.unmount();
    msp.unmount();
    sac.abort();

    // 2. HTTP-mode + registerWorkbenchPlugin models.set_default: 0ms overlay on direct command,
    //    409 (both structured and lossy baseHash message) rolls back + hydrates settings + single re-sync,
    //    ok holds overlay across slow reload without flicker, 401 wipes auth & clears overlay, abort drops overlay.
    let serverDefault = 'alpha:m1';
    let hydrateCalls = 0;
    const httpGets: string[] = [];
    let reloadGate: ReturnType<typeof mkDeferred<void>> | null = null;
    const hClient = mkClient(async (url) => {
      httpGets.push(url);
      if (reloadGate) await reloadGate.promise;
      if (url.startsWith('/api/quota/summary')) {
        return { ok: true, default_model: serverDefault, quota_profiles: [mkPool('alpha:p1', 'HTTP Pool')] };
      }
      return {
        default_model: serverDefault,
        models: [
          { id: 'alpha:m1', provider: 'alpha', bucket_keys: ['alpha:p1'], available: true, is_default: serverDefault === 'alpha:m1' },
          { id: 'alpha:m2', provider: 'alpha', bucket_keys: ['alpha:p1'], available: true, is_default: serverDefault === 'alpha:m2' },
          { id: 'alpha:m3', provider: 'alpha', bucket_keys: ['alpha:p1'], available: true, is_default: serverDefault === 'alpha:m3' },
        ],
      };
    }, 'inst_t365');
    type PersistRes = { ok: boolean; error?: string; status?: number; code?: string; prevModified?: boolean; prevValue?: unknown };
    const persistCalls: Array<{ value: unknown; reset: boolean; d: ReturnType<typeof mkDeferred<PersistRes>> }> = [];
    const hEnv = mkState();
    const hac = new AbortController();
    const hDisp = createDispatcher();
    const hReg = createWidgetRegistry({ state: hEnv.state as never, theme: mkTheme(), dispatcher: hDisp, allowFirstParty: true });
    registerModelsWidgets(hReg, { now: () => NOW, tickMs: 0, notify: false, signal: hac.signal, client: hClient, offlineCache: null, getStoreId: () => 'default' });
    const disposeWb = idxMod.registerWorkbenchPlugin({
      client: hClient,
      dispatcher: hDisp,
      state: { sync: hEnv.sync },
      offlineCache: null,
      getStoreId: () => 'default',
      navigateView: () => {},
      hydrateSettings: async () => { hydrateCalls += 1; },
      persistSetting: (_path: string, value: unknown, pOpts?: { reset?: boolean }) => {
        const d = mkDeferred<PersistRes>();
        persistCalls.push({ value, reset: pOpts?.reset === true, d });
        return d.promise;
      },
      registerPlugin: (c: { commands: readonly Parameters<typeof hDisp.registerCommand>[1][] }) => {
        for (const cmd of c.commands) hDisp.registerCommand(null, cmd, hac.signal);
        return () => {};
      },
    });
    const hv = mkHost();
    const mhv = await hReg.mount({ kind: 'models.quota', paneId: 't365-hv', root: hv.root, signal: hac.signal });
    await flush();
    assert.equal(hv.snap.defaultModel, 'alpha:m1');

    // Direct models.set_default -> 0ms overlay, then 200 holds overlay while post-200 reload is gated.
    httpGets.length = 0;
    const okP = hDisp.dispatch('models.set_default', { model: 'alpha:m2' }, { manifest: MODELS_QUOTA_CAPABILITIES });
    assert.equal(hv.snap.defaultModel, 'alpha:m2', 'models.set_default applies overlay at 0ms');
    reloadGate = mkDeferred<void>();
    serverDefault = 'alpha:m2';
    persistCalls[0]!.d.resolve({ ok: true, prevModified: true, prevValue: 'alpha:m1' });
    const okRes = await okP;
    assert.equal(okRes.ok, true);
    assert.equal(hv.snap.defaultModel, 'alpha:m2', 'overlay stays pinned during post-200 reload');
    reloadGate.resolve();
    reloadGate = null;
    await flush();
    assert.equal(hv.snap.defaultModel, 'alpha:m2');
    assert.equal(httpGets.length, 2);

    // Widget-triggered 409 (lossy shell.ts baseHash error) -> rolls back, hydrates settings, single summary+catalog re-sync.
    httpGets.length = 0;
    hv.emit('imp-model-set-default', { modelId: 'alpha:m1', previousModelId: 'alpha:m2' });
    assert.equal(hv.snap.defaultModel, 'alpha:m1');
    serverDefault = 'alpha:m3';
    persistCalls[1]!.d.resolve({ ok: false, error: 'config.toml changed on disk since baseHash was read; reload and retry' });
    await flush();
    assert.equal(hydrateCalls, 1, '409 must call hydrateSettings');
    assert.equal(httpGets.length, 2, '409 re-sync must share one summary+catalog reload');
    assert.equal(hv.snap.defaultModel, 'alpha:m3', '409 re-sync lands fresh server default');

    // Abort mid-flight drops overlay immediately and ignores late response.
    const cmdAc = new AbortController();
    const abP = hDisp.dispatch('models.set_default', { model: 'alpha:m1' }, { manifest: MODELS_QUOTA_CAPABILITIES, signal: cmdAc.signal });
    assert.equal(hv.snap.defaultModel, 'alpha:m1');
    cmdAc.abort();
    assert.equal(hv.snap.defaultModel, 'alpha:m3');
    persistCalls[2]!.d.resolve({ ok: true, prevModified: true, prevValue: 'alpha:m3' });
    const abRes = await abP;
    assert.equal(abRes.ok, false);
    assert.equal(hv.snap.defaultModel, 'alpha:m3');

    // 401 wipes auth and clears overlay.
    hv.emit('imp-model-set-default', { modelId: 'alpha:m2', previousModelId: 'alpha:m3' });
    assert.equal(hv.snap.defaultModel, 'alpha:m2');
    persistCalls[3]!.d.resolve({ ok: false, status: 401, code: 'auth_required', error: 'session expired' });
    await flush();
    assert.equal(hv.snap.defaultModel, null);
    assert.equal(hv.snap.buckets.length, 0);
    assert.match(String(hv.el['error']), /Authentication required/);

    mhv.unmount();
    disposeWb();
    hac.abort();
  });

  it('task-fw-15c64f614c06084a: hydrates slots_only=1 lazily, merges slot_rollups & meta.series24h, retries errors, and wipes on scope/auth change', async () => {
    const mkSlotProfile = (id: string, name: string) => ({
      bucket_key: `slot:${id}`,
      bucket_id: id,
      display_name: name,
      provider: 'router',
      surface: 'slot',
      pool_kind: 'slot',
      sharing_scope: 'shared_pool',
      updated_ms: NOW - 15_000,
      constraints: [{
        kind: 'shared_pool_guardrail',
        id: 'shared_guardrail',
        pool_id: id,
        window_ms: 300_000,
        sample_ts_ms: NOW - 15_000,
        require_overload: true,
        endpoint_overloaded: false,
        volume_floor_met: false,
        would_trigger: false,
        axes: [
          { axis: 'qps', limit_share: 0.25, min_floor: 1, account_mine: { origin: 'reported', value: 0.5 }, pool_total: { origin: 'reported', value: 20 } },
          { axis: 'input_tps', limit_share: 0.25, min_floor: 25_000, account_mine: { origin: 'reported', value: 10_000 }, pool_total: { origin: 'reported', value: 200_000 } },
          { axis: 'output_tps', limit_share: 0.25, min_floor: 500, account_mine: { origin: 'reported', value: 100 }, pool_total: { origin: 'reported', value: 10_000 } },
        ],
      }],
      meta: { slot_id: id, windows: { w5m: { mineRequests: 150, poolRequests: 6000, mineTokensIn: 3_000_000, poolTokensIn: 60_000_000, mineTokensOut: 30_000, poolTokensOut: 3_000_000 } } },
    });
    const calls: string[] = [];
    let failSeries = true;
    let viewer = 'alice';
    let seriesGate: ReturnType<typeof mkDeferred<void>> | null = null;
    const client = mkClient(async (url) => {
      calls.push(url);
      if (url.startsWith('/api/quota/summary')) {
        return {
          ok: true,
          default_model: 'router:s1-high',
          quota_profiles: [
            mkSlotProfile('s1', `${viewer}-slot-1`),
            mkProfile({ bucket_key: 'router:prod:shared-m', display_name: 'Shared Model', provider: 'router', sharing_scope: 'shared_pool', remaining_fraction: 0.5, updated_ms: NOW - MIN, meta: { poolKind: 'model' } }),
          ],
        };
      }
      if (url.startsWith('/api/models/catalog')) {
        return {
          default_model: 'router:s1-high',
          models: [
            { id: 'router:s1-high', provider: 'router', available: true, meta: { slot_id: 's1' } },
            { id: 'router:s2-synth', provider: 'router', available: true, meta: { slot_family: 's2', slot_label: 'Synth Slot 2', guardrail_bounds: { status: 'ok', updated_ms: NOW - 15_000 } } },
          ],
        };
      }
      if (url.startsWith('/api/usage/series')) {
        if (seriesGate) await seriesGate.promise;
        if (failSeries) throw new Error('series backend 503');
        const snapRow = { id: 'snap-1', bucket_key: 'slot:s1', constraint_id: 'shared_guardrail', ts_ms: NOW - 10 * MIN, remaining_fraction: 0.8 };
        return {
          ok: true,
          slots_only: true,
          quota_profiles: [{
            bucket_key: 'slot:s1',
            meta: {
              slot_id: 's1',
              series24h: [
                { tsMs: NOW - 10 * MIN, accountMineQps: 0.4, poolQps: 16, accountMineInTps: 8_000, poolInTps: 160_000, accountMineOutTps: 80, poolOutTps: 8_000 },
                { tsMs: NOW - 5 * MIN, accountMineQps: 0.5, poolQps: 20, accountMineInTps: 10_000, poolInTps: 200_000, accountMineOutTps: 100, poolOutTps: 10_000 },
              ],
              windows: { w1h: { mineRequests: 900, poolRequests: 36_000, mineTokensIn: 18_000_000, poolTokensIn: 360_000_000, mineTokensOut: 180_000, poolTokensOut: 18_000_000 } },
            },
          }],
          quota_snapshots: [snapRow],
          slot_rollups: [
            {
              slot_id: 's1',
              guardrail_bounds: {
                status: 'partial',
                user_source: 'local',
                endpoint_source: 'remote',
                updated_ms: NOW - 15_000,
                bounds: { window_seconds: 300, max_qps: 1, max_qps_share: 0.25, max_input_tps: 25_000, max_input_tps_share: 0.25, max_output_tps: 500, max_output_tps_share: 0.25 },
                series_24h: [
                  { ts_ms: NOW - 10 * MIN, mine_qps: 0.4, endpoint_qps: 16, mine_input_tps: 8_000, endpoint_input_tps: 160_000, mine_uncached_input_tps: 400, endpoint_uncached_input_tps: 20_000, mine_output_tps: 80, endpoint_output_tps: 8_000 },
                  { ts_ms: NOW - 5 * MIN, mine_qps: 0.5, endpoint_qps: 20, mine_input_tps: 10_000, endpoint_input_tps: 200_000, mine_uncached_input_tps: 500, endpoint_uncached_input_tps: 25_000, mine_output_tps: 100, endpoint_output_tps: 10_000 },
                ],
              },
              slot_telemetry: {
                slot_id: 's1',
                status: 'ok',
                series_7d: [
                  { ts_ms: NOW - 3 * HR, user_requests: 100, pool_requests: 4_000, user_tokens_in: 36_000_000, pool_tokens_in: 720_000_000, user_tokens_out: 360_000, pool_tokens_out: 36_000_000 },
                  { ts_ms: NOW - 2 * HR, pool_requests: 4_100, pool_tokens_in: 730_000_000, pool_tokens_out: 37_000_000 },
                  { ts_ms: NOW - HR, user_requests: 120, pool_requests: 4_200, user_tokens_in: 40_000_000, pool_tokens_in: 740_000_000, user_tokens_out: 400_000, pool_tokens_out: 38_000_000 },
                ],
              },
            },
            {
              slot_id: 's2',
              guardrail_bounds: {
                status: 'ok',
                updated_ms: NOW - 15_000,
                series_24h: [
                  { ts_ms: NOW - 5 * MIN, mine_qps: 0.1, endpoint_qps: 10, mine_input_tps: 1_000, endpoint_input_tps: 100_000, mine_output_tps: 20, endpoint_output_tps: 2_000 },
                ],
              },
            },
          ],
        };
      }
      return { ok: true };
    }, 'inst_slots_hist');

    const env = mkState();
    const ac = new AbortController();
    const reg = createWidgetRegistry({ state: env.state as never, theme: mkTheme(), allowFirstParty: true });
    registerModelsWidgets(reg, {
      now: () => NOW, tickMs: 0, signal: ac.signal, client, offlineCache: null,
      getStoreId: () => 'default', getViewerUserName: () => viewer,
    });

    // Pill alone issues 0 /api/usage/series requests (cold non-Quota view safety).
    const pillH = mkHost();
    const mp = await reg.mount({ kind: 'models.quota_pill', paneId: 'sh-pill', root: pillH.root, signal: ac.signal });
    await flush();
    assert.equal(calls.filter((u) => u.includes('/api/usage/series')).length, 0);

    // Hidden quota view issues 0 /api/usage/series requests until revealed.
    const viewH = mkHost();
    let hidden = true;
    (viewH.root as unknown as { closest: (sel: string) => unknown }).closest = (sel) =>
      hidden && sel.includes('[hidden]') ? viewH.root : null;
    const mv = await reg.mount({ kind: 'models.quota', paneId: 'sh-view', root: viewH.root, params: { view: 'quota' }, signal: ac.signal });
    await flush();
    assert.equal(calls.filter((u) => u.includes('/api/usage/series')).length, 0);

    // Reveal triggers 1 slots_only=1 fetch; failure records historyError without retry loop.
    hidden = false;
    viewH.emit('imp-quota-history-request', { window: '5m', force: false });
    await flush();
    assert.deepEqual(calls.filter((u) => u.includes('/api/usage/series')), ['/api/usage/series?window=24h&slots_only=1']);
    assert.match(String(viewH.el['historyError'] ?? ''), /503/);
    viewH.emit('imp-quota-history-request', { window: '5m', force: false });
    await flush();
    assert.equal(calls.filter((u) => u.includes('/api/usage/series')).length, 1, 'failed fetch must not loop');

    // Forced retry is single-flight and hydrates both slot:s1 and synthesized slot:s2.
    calls.length = 0;
    failSeries = false;
    seriesGate = mkDeferred<void>();
    viewH.emit('imp-quota-history-request', { window: '5m', force: true });
    viewH.emit('imp-quota-history-request', { window: '5m', force: false });
    assert.equal(viewH.el['historyLoading'], true);
    seriesGate.resolve();
    seriesGate = null;
    await flush();
    assert.deepEqual(calls.filter((u) => u.includes('/api/usage/series')), ['/api/usage/series?window=24h&slots_only=1']);
    assert.equal(viewH.el['historyLoading'], false);
    assert.equal(viewH.el['historyError'], '');
    const s1 = viewH.snap.buckets.find((b) => b.bucketKey === 'slot:s1') as unknown as {
      slotDetail?: { series5m: unknown[]; series1h: Array<{ mineTokensIn: number | null }> };
    };
    const s2 = viewH.snap.buckets.find((b) => b.bucketKey === 'slot:s2') as unknown as {
      slotDetail?: { series5m: unknown[] };
    };
    assert.equal(s1?.slotDetail?.series5m.length, 2);
    assert.equal(s1?.slotDetail?.series1h.length, 3);
    assert.equal(s1?.slotDetail?.series1h[1]?.mineTokensIn, null);
    assert.equal(s2?.slotDetail?.series5m.length, 1);

    // Inspecting a real slot uses slots_only=1 and deduplicates identical quota_snapshots.
    calls.length = 0;
    viewH.emit('imp-quota-inspect', { bucketKey: 'slot:s1', window: '5m' });
    await flush();
    assert.deepEqual(calls, ['/api/usage/series?window=5m&bucket=slot%3As1&slots_only=1']);
    assert.equal(viewH.snap.snapshots.length, 1);

    // 5m -> 1h -> 6h -> 24h reuses cached 24h slots_only; 7d fetches 7d slots_only.
    calls.length = 0;
    for (const w of ['1h', '6h', '24h'] as const) {
      viewH.emit('imp-quota-window-change', { window: w });
      await flush();
    }
    assert.equal(calls.filter((u) => u.includes('/api/usage/series')).length, 0);
    viewH.emit('imp-quota-window-change', { window: '7d' });
    await flush();
    assert.deepEqual(calls.filter((u) => u.includes('/api/usage/series')), ['/api/usage/series?window=7d&slots_only=1']);

    // Viewer switch clears prior history and re-fetches under the new scope; authRequired wipes everything.
    calls.length = 0;
    viewer = 'bob';
    mv.setParams({ view: 'quota', window: '7d' });
    assert.equal(viewH.snap.snapshots.length, 0);
    await flush();
    assert.ok(calls.includes('/api/usage/series?window=7d&slots_only=1'));

    // Non-slot provider tab suppresses ensureSlotsHistory until switching back to a slot tab.
    calls.length = 0;
    viewer = 'carol';
    mv.setParams({ view: 'quota', tab: 'claude', window: '5m' });
    await flush();
    viewH.emit('imp-quota-history-request', { window: '5m', force: false });
    await flush();
    assert.equal(calls.filter((u) => u.includes('/api/usage/series')).length, 0, 'non-slot tab must not fetch slot history');
    mv.setParams({ view: 'quota', tab: 'slots', window: '5m' });
    await flush();
    assert.deepEqual(calls.filter((u) => u.includes('/api/usage/series')), ['/api/usage/series?window=24h&slots_only=1']);
    env.sync.value = { ...env.sync.peek(), authRequired: true };
    assert.equal(viewH.snap.snapshots.length, 0);
    assert.equal(viewH.snap.buckets.length, 0);

    mv.unmount();
    mp.unmount();
    ac.abort();
  });
});

describe('Shared-slot-only Quota & historical line plots (task-fw-15c64f614c06084a)', () => {
  it('excludes non-slot shared_pool model profiles, normalizes legacy models routes, and round-trips plot params', async () => {
    const schemaMod = await import('../quota_schema.ts');
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          ...([1, 2, 3, 4] as const).map((i) => ({
            bucket_key: `slot:pool-slot-${i}`,
            bucket_id: `pool-slot-${i}`,
            display_name: `pool-slot-${i}`,
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - MIN,
            meta: { poolKind: 'slot', guardrail: { slotId: `pool-slot-${i}`, updatedMs: NOW - MIN, dims: {} } },
          })),
          { bucket_key: 'prov:prod:shared-budget', display_name: 'Shared Budget', provider: 'prov', sharing_scope: 'shared_pool', remaining_fraction: 0.7, updated_ms: NOW - MIN, meta: { poolKind: 'model' } },
          { bucket_key: 'prov:prod:shared-rate', display_name: 'Shared Rate', provider: 'prov', sharing_scope: 'shared_pool', pool_kind: 'model', updated_ms: NOW - MIN, constraints: [{ kind: 'rate_limit', id: 'rpm', axes: [] }] },
          { bucket_key: 'prov:prod:iso', display_name: 'Isolated Model', provider: 'prov', sharing_scope: 'isolated', remaining_fraction: 0.9, updated_ms: NOW - MIN, meta: { poolKind: 'model' } },
        ],
        models: [
          { id: 'router:slot-1-m', provider: 'router', available: true, status: 'live', meta: { slot_id: 'pool-slot-1', in_config: true } },
          { id: 'prov:other-m', provider: 'prov', available: true, status: 'live', meta: { bucket_key: 'prov:prod:shared-budget' } },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(snap.scopes.sharedSlot, 4);
    assert.equal(snap.scopes.perUser, 3);
    assert.deepEqual(snap.scopes.availableFilters, ['shared-slot']);
    const slotKeys = filterQuotaBuckets(snap, { scope: 'shared-slot' }).map((r) => r.bucket.bucketKey).sort();
    assert.deepEqual(slotKeys, ['slot:pool-slot-1', 'slot:pool-slot-2', 'slot:pool-slot-3', 'slot:pool-slot-4']);

    // Omnibox ? lists only shared-slot buckets while /model keeps all models selectable.
    const omni = createModelsOmniboxProvider(() => snap);
    const ac = new AbortController();
    const qItems = omni.query({ trigger: '?', query: '', signal: ac.signal });
    const bucketIds = qItems.filter((i) => i.id.startsWith('models.bucket:')).map((i) => i.id).sort();
    assert.deepEqual(bucketIds, slotKeys.map((k) => `models.bucket:${k}`));
    const mItems = omni.query({ trigger: '/', query: 'model', signal: ac.signal });
    assert.ok(mItems.some((i) => i.label === '/model prov:other-m'));

    // Legacy tab/scope=models normalize to shared-slot; plot params round-trip cleanly.
    for (const raw of ['models', 'model', 'endpoints', 'endpoint']) {
      assert.equal(schemaMod.isLegacyQuotaTab(raw), true, raw);
      assert.equal(schemaMod.normalizeScopeFilter(raw), 'shared-slot', raw);
    }
    assert.deepEqual(parseQuotaRoute('?view=quota&tab=models&q=slot-2'), { scope: 'shared-slot', query: 'slot-2' });
    assert.deepEqual(parseQuotaRoute('?view=quota&scope=models'), { scope: 'shared-slot' });
    assert.equal(
      formatQuotaRoute({ scope: 'shared-slot', window: '5m', metric: 'input_tps', series: 'guardrail', slot: '' } as never),
      '?view=quota&tab=slots',
    );
    const richUrl = formatQuotaRoute({
      scope: 'shared-slot',
      window: '7d',
      metric: 'uncached_input_tps',
      series: 'mine',
      slot: 'slot:pool-slot-2',
    } as never);
    assert.equal(richUrl, '?view=quota&tab=slots&window=7d&metric=uncached_input_tps&series=mine&slot=slot%3Apool-slot-2');
    assert.deepEqual(parseQuotaRoute(richUrl), {
      scope: 'shared-slot',
      window: '7d',
      metric: 'uncached_input_tps',
      series: 'mine',
      slot: 'slot:pool-slot-2',
    });
  });

  it('preserves meta.series24h without faking 0s and builds lossless gapMs slot plots across windows, dims, and modes', () => {
    const merged = mergeBucketHistoryDetails(
      { bucket_key: 'slot:a', meta: { slot_id: 'a', windows: { w5m: { mineRequests: 9 } } } },
      {
        bucket_key: 'slot:a',
        meta: {
          series24h: [
            { tsMs: NOW - 15 * MIN, accountMineQps: 0.5, poolQps: 20, accountMineInTps: 10_000, poolInTps: 200_000, accountMineOutTps: 100, poolOutTps: 10_000 },
            { tsMs: NOW - 10 * MIN, accountMineQps: null, poolQps: 20, accountMineInTps: null, poolInTps: 200_000, accountMineOutTps: null, poolOutTps: 10_000 },
            { tsMs: NOW - 5 * MIN, accountMineQps: 1.0, poolQps: 20, accountMineInTps: 20_000, poolInTps: 200_000, accountMineOutTps: 200, poolOutTps: 10_000 },
          ],
          windows: { w5m: { mineRequests: 1 }, w24h: { mineRequests: 99 } },
        },
      },
    );
    const mMeta = merged['meta'] as Record<string, unknown>;
    assert.equal((mMeta['series24h'] as unknown[])?.length, 3);
    assert.deepEqual(mMeta['windows'], { w5m: { mineRequests: 9 }, w24h: { mineRequests: 99 } });

    const nullSnap = rawEvaluateQuotaRisk(
      {
        profiles: [{
          bucket_key: 'slot:a',
          bucket_id: 'a',
          display_name: 'Slot A',
          provider: 'router',
          pool_kind: 'slot',
          sharing_scope: 'shared_pool',
          updated_ms: NOW - MIN,
          constraints: [{
            kind: 'shared_pool_guardrail',
            id: 'g',
            pool_id: 'a',
            window_ms: 300_000,
            sample_ts_ms: NOW - MIN,
            axes: [
              { axis: 'qps', limit_share: 0.25, min_floor: 1, account_mine: { origin: 'reported', value: 1 }, pool_total: { origin: 'reported', value: 20 } },
              { axis: 'input_tps', limit_share: 0.25, min_floor: 5_000, account_mine: { origin: 'reported', value: 20_000 }, pool_total: { origin: 'reported', value: 200_000 } },
              { axis: 'output_tps', limit_share: 0.25, min_floor: 500, account_mine: { origin: 'reported', value: 200 }, pool_total: { origin: 'reported', value: 10_000 } },
            ],
          }],
          meta: mMeta,
        }],
      },
      { nowMs: NOW, window: '5m' },
    );
    const slotA = nullSnap.visibleBuckets[0]!;
    assert.equal(slotA.slotDetail?.series5m[1]?.mineInTps, null, 'missing accountMineInTps must stay null, never 0');
    const aPlot = buildQuotaPlotSpec(nullSnap, [slotA], { metric: 'guardrail', dim: 'input_tps', strictPct: true, strictDim: true } as never)!;
    assert.equal(aPlot.pointCount, 2, 'null sample must be omitted rather than plotted as 0');
    assert.equal(aPlot.marks[0]?.gapMs, 450_000);
    assert.equal(aPlot.y.unit, '%');
    assert.equal(
      buildQuotaPlotSpec(nullSnap, [slotA], { metric: 'guardrail', dim: 'uncached_input_tps', strictDim: true, strictMetric: true } as never),
      null,
      'strictDim must return null when selected metric has 0 points',
    );

    // 4 slots x 288 5m points (24h) stay lossless with gapMs=450_000; 7d hourly omits missing hour with gapMs=5_400_000.
    const mkRichModel = (i: number) => ({
      id: `router:slot-${i}`,
      provider: 'router',
      available: true,
      meta: {
        slot_family: `slot-${i}`,
        slot_label: `Slot ${i}`,
        guardrail_bounds: {
          status: 'ok',
          updated_ms: NOW - MIN,
          bounds: { window_seconds: 300, max_qps: 1, max_qps_share: 0.25, max_input_tps: 25_000, max_input_tps_share: 0.25, max_output_tps: 500, max_output_tps_share: 0.25 },
          series_24h: Array.from({ length: 288 }, (_, k) => ({
            ts_ms: NOW - (287 - k) * 5 * MIN,
            mine_qps: 0.2 * i,
            endpoint_qps: 20,
            mine_input_tps: 10_000 * i,
            endpoint_input_tps: 400_000,
            mine_uncached_input_tps: 1_000 * i,
            endpoint_uncached_input_tps: 100_000,
            mine_output_tps: 100 * i,
            endpoint_output_tps: 10_000,
          })),
        },
        slot_telemetry: {
          slot_id: `slot-${i}`,
          status: 'ok',
          series_7d: Array.from({ length: 168 }, (_, k) => ({
            ts_ms: NOW - (167 - k) * HR,
            ...(k === 12 ? {} : {
              user_requests: 360 * i,
              user_tokens_in: 36_000_000 * i,
              user_tokens_uncached_in: 3_600_000 * i,
              user_tokens_out: 360_000 * i,
            }),
            pool_requests: 36_000,
            pool_tokens_in: 1_440_000_000,
            pool_orig_prefill_tokens: 1_000_000_000,
            pool_cache_hit_tokens: 640_000_000,
            pool_tokens_out: 36_000_000,
          })),
        },
      },
    });
    const models = [1, 2, 3, 4].map(mkRichModel);
    const snap24 = evaluateQuotaRisk({ models }, { nowMs: NOW, window: '24h' });
    const p24 = buildQuotaPlotSpec(snap24, snap24.visibleBuckets, { metric: 'guardrail', dim: 'input_tps' })!;
    assert.equal(p24.pointCount, 4 * 288);
    assert.equal(p24.marks[0]?.gapMs, 450_000);
    const pMineAll = buildQuotaPlotSpec(snap24, snap24.visibleBuckets, { metric: 'mine', dim: 'qps' } as never)!;
    assert.equal(pMineAll.metric, 'mine');
    assert.equal(pMineAll.y.unit, 'req/s');
    const pMineOne = buildQuotaPlotSpec(snap24, [snap24.visibleBuckets[0]!], { metric: 'mine', dim: 'input_tps' } as never)!;
    assert.equal(pMineOne.marks.length, 2, 'single-slot mine includes Your rate + Guardrail ceiling');
    const pPoolOne = buildQuotaPlotSpec(snap24, [snap24.visibleBuckets[0]!], { metric: 'pool', dim: 'input_tps' })!;
    assert.equal(pPoolOne.marks.length, 3, 'single-slot pool includes Pool + Threshold + Your rate');

    const snap7d = evaluateQuotaRisk({ models }, { nowMs: NOW, window: '7d' });
    const p7d = buildQuotaPlotSpec(snap7d, snap7d.visibleBuckets, { metric: 'guardrail', dim: 'uncached_input_tps' })!;
    assert.equal(p7d.pointCount, 4 * 167, 'missing hour index 12 omitted for all 4 slots');
    assert.equal(p7d.marks[0]?.gapMs, 5_400_000);
    const p7dPool = buildQuotaPlotSpec(snap7d, snap7d.visibleBuckets, { metric: 'pool', dim: 'input_tps' })!;
    assert.equal(p7dPool.pointCount, 4 * 168);

    // 1-point snapshot-only slot on default 5m window uses 1h lookback and returns pointCount=1.
    const snapOnly = rawEvaluateQuotaRisk(
      {
        profiles: [{
          bucket_key: 'slot:snap', bucket_id: 'snap', display_name: 'Snap Slot', provider: 'router',
          pool_kind: 'slot', sharing_scope: 'shared_pool', updated_ms: NOW - MIN,
          constraints: [{ kind: 'shared_pool_guardrail', id: 'g', pool_id: 'snap', window_ms: 300_000, axes: [] }],
        }],
        snapshots: [{ bucket_key: 'slot:snap', constraint_id: 'g', ts_ms: NOW - 20 * MIN, remaining_fraction: 0.75 }],
      },
      { nowMs: NOW, window: '5m' },
    );
    const pSnap = buildQuotaPlotSpec(snapOnly, snapOnly.visibleBuckets, { metric: 'guardrail' })!;
    assert.equal(pSnap.metric, 'remaining');
    assert.equal(pSnap.pointCount, 1);
  });

  it('preserves server-resolved chrome_summary quota_top when routing.quotaDial is configured', () => {
    const routing = {
      defaultModel: 'router:slot-a',
      fallbacks: [],
      disabledProviders: [],
      quotaDial: 'slot-max',
    };
    const okSnap = buildChromeSummaryQuotaSnapshot(
      { pct: 18, window: '5m', health: 'ok' },
      NOW,
      { routing, models: [{ id: 'router:slot-a', provider: 'router', is_default: true }] },
    );
    assert.equal(okSnap.pill.capProximityPct, 18);
    assert.equal(okSnap.pill.gaugeFraction, 0.18);
    assert.equal(okSnap.pill.tone, 'ok');
    assert.equal(okSnap.pill.windowLabel, '5m');

    const unmeteredSnap = buildChromeSummaryQuotaSnapshot(
      { pct: null, window: '', health: 'unmetered' },
      NOW,
      { routing },
    );
    assert.equal(unmeteredSnap.pill.health, 'unmetered');
    assert.equal(unmeteredSnap.pill.gaugeFraction, null);

    const zeroSnap = buildChromeSummaryQuotaSnapshot(
      { pct: 0, window: '5m', health: 'ok' },
      NOW,
      { routing },
    );
    assert.equal(zeroSnap.pill.capProximityPct, 0);
    assert.equal(zeroSnap.pill.gaugeFraction, 0);
    assert.equal(zeroSnap.pill.tone, 'ok');

    const staleSnap = buildChromeSummaryQuotaSnapshot(
      { pct: null, window: '5m', health: 'stale' },
      NOW,
      { routing },
    );
    assert.equal(staleSnap.pill.gaugeFraction, null);
    assert.equal(staleSnap.pill.health, 'stale');

    const blockedSnap = buildChromeSummaryQuotaSnapshot(
      { pct: 100, window: '5m', health: 'blocked' },
      NOW,
      { routing },
    );
    assert.equal(blockedSnap.pill.gaugeFraction, 1);
    assert.equal(blockedSnap.pill.tone, 'danger');
  });

  it('EC1+EC2: selects max plugin-wired slot (ignoring overloaded-but-unblocked 0% and higher unrelated pool) and propagates summary.quota_dial with host setting precedence', async () => {
    const mkSlot = (key: string, ratio: number | null, cap: number, overloaded = false, circuitOpen = false) => ({
      bucket_key: key,
      provider: 'slot-prov',
      display_name: key,
      pool_kind: 'slot',
      sharing_scope: 'shared_pool',
      stale_after_ms: 900_000,
      updated_ms: NOW,
      ...(circuitOpen ? { circuit_open_until_ms: NOW + 60_000 } : {}),
      constraints: [
        {
          kind: 'shared_pool_guardrail',
          id: 'guardrail',
          window_ms: 300_000,
          require_overload: true,
          endpoint_overloaded: overloaded,
          would_trigger: false,
          sample_ts_ms: NOW,
          axes: [],
        },
      ],
      meta: {
        dial: {
          source: 'slot-max',
          ...(ratio !== null ? { value: ratio * 100, ratio } : {}),
          cap,
          unit: 'req/s',
          label: 'QPS',
          window: '5m',
          tsMs: NOW,
          staleAfterMs: 900_000,
          warnPct: 75,
          dangerPct: 90,
        },
      },
    });
    const unrelated = {
      bucket_key: 'other:primary:5m',
      provider: 'other',
      display_name: 'Other Pool',
      pool_kind: 'account',
      sharing_scope: 'shared_user',
      stale_after_ms: 900_000,
      updated_ms: NOW,
      constraints: [{ kind: 'rolling_budget', id: '5m', window_ms: 300_000, unit: 'tokens', remaining_fraction: 0.796 }],
    };
    const profiles = [
      mkSlot('slot:s1', 0.105, 100, false),
      mkSlot('slot:s2', 0.094, 100, false),
      mkSlot('slot:s3', 0, 100, false),
      mkSlot('slot:s4', 0, 100, true),
      unrelated,
    ];

    const snap = evaluateQuotaRisk(
      { profiles, routing: { defaultModel: null, fallbacks: [], disabledProviders: [], quotaDial: 'slot-max' } },
      { nowMs: NOW, window: '5m' },
    );
    assert.equal(snap.pill.health, 'ok');
    assert.equal(snap.pill.windowLabel, '5m');
    assert.equal(snap.pill.capProximityPct, 10.5);
    assert.equal(snap.pill.dialSource, 'slot-max');

    // Genuinely blocked (0-cap) still wins as blocked.
    const blockedZeroCap = evaluateQuotaRisk(
      { profiles: [...profiles, mkSlot('slot:s5', null, 0, false)], routing: { defaultModel: null, fallbacks: [], disabledProviders: [], quotaDial: 'slot-max' } },
      { nowMs: NOW, window: '5m' },
    );
    assert.equal(blockedZeroCap.pill.health, 'blocked');

    // Verified all-0% renders 0% (not missing).
    const allZero = evaluateQuotaRisk(
      { profiles: [mkSlot('slot:z1', 0, 100, false), mkSlot('slot:z2', 0, 100, true)], routing: { defaultModel: null, fallbacks: [], disabledProviders: [], quotaDial: 'slot-max' } },
      { nowMs: NOW, window: '5m' },
    );
    assert.equal(allZero.pill.health, 'ok');
    assert.equal(allZero.pill.capProximityPct, 0);

    // createHttpQuotaTransport: summary.quota_dial drives routing when host setting absent; host setting wins when present.
    const { createImpClient } = await import('@imp/core/host/client');
    const mockClient = createImpClient({
      fetch: async (input) => {
        const u = String(input);
        if (u.includes('/api/quota/summary')) {
          return new Response(JSON.stringify({ window: '5m', quota_profiles: profiles, quota_dial: 'slot-max' }), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        }
        return new Response(JSON.stringify({ models: [] }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      },
    });
    const trFromSummary = createHttpQuotaTransport({ client: mockClient });
    const loadedSummary = await trFromSummary.load('5m');
    assert.equal(loadedSummary.routing?.quotaDial, 'slot-max');
    const summarySnap = evaluateQuotaRisk(loadedSummary, { nowMs: NOW, window: '5m' });
    assert.equal(summarySnap.pill.capProximityPct, 10.5);

    const trHostWins = createHttpQuotaTransport({
      client: mockClient,
      getRouting: () => ({ quota_dial: 'default' }),
    });
    const loadedHost = await trHostWins.load('5m');
    assert.equal(loadedHost.routing?.quotaDial, 'default');
    const hostSnap = evaluateQuotaRisk(loadedHost, { nowMs: NOW, window: '5m' });
    assert.equal(hostSnap.pill.capProximityPct, 20.4);
  });

  it('registers models.quota, models.quota_detail & models.quota_pill via dist/index.js registerWidgets and tolerates standalone quota_model hooks', async () => {
    const idxMod = await import('../dist/index.js');
    const qmMod = await import('../dist/quota_model.js');
    assert.equal(typeof idxMod.registerWidgets, 'function');
    assert.equal(typeof idxMod.registerModelsWidgets, 'function');
    assert.equal(typeof idxMod.registerWorkbenchPlugin, 'function');
    assert.equal(typeof qmMod._bindModelsDomHooks, 'function');

    // Verify registerWidgets registers all three canonical kinds without throwing.
    const ac = new AbortController();
    const dummyState = {
      mutate: async () => ({}),
      local: (_s: string, _k: string, fb: unknown) => signal(fb),
    };
    const dummyTheme = signal({
      id: 'default',
      scheme: 'light' as const,
      contrast: 'normal' as const,
      density: 1,
      textScale: 1,
      motionScale: 1,
      reducedMotion: false,
      forcedColors: false,
    });
    const reg = createWidgetRegistry({ state: dummyState, theme: dummyTheme, allowFirstParty: true });
    idxMod.registerWidgets(reg, { signal: ac.signal });
    assert.equal(reg.has('models.quota'), true);
    assert.equal(reg.has('models.quota_detail'), true);
    assert.equal(reg.has('models.quota_pill'), true);
    ac.abort();
  });

  it('task-512: adopts @imp/components/section sticky headers in Quota main view & detail drawer including nested Metrics vs ceiling', () => {
    const quotaSrc = readFileSync(join(UI_DIR, 'quota.ts'), 'utf8');
    const drawerSrc = readFileSync(join(UI_DIR, 'quota_drawer.ts'), 'utf8');
    const drawerBodySrc = readFileSync(join(UI_DIR, 'quota_providers.ts'), 'utf8');
    const css = readFileSync(join(UI_DIR, 'quota.css'), 'utf8');
    assert.match(quotaSrc, /attachStickySections/);
    assert.match(drawerSrc, /attachStickySections/);
    assert.match(drawerSrc, /imp-open-change/);
    assert.match(drawerBodySrc, /metrics-subsec/);
    assert.match(drawerBodySrc, /imp-section-sticky-head/);
    assert.match(css, /scroll-padding-block-start:\s*calc\(var\(--_sticky-base,\s*0px\)\s*\+\s*var\(--_sticky-stack-h,\s*0px\)/);
    assert.doesNotMatch(css, /data-imp-host='ios'/);
    assert.match(css, /:scope\[data-mobile-docked='true'\]\[data-pane-docked='false'\] \.imp-section-sticky-head/);
    assert.match(css, /\.imp-section-sticky-head :focus-visible/);
    assert.match(css, /forced-colors:\s*active/);
  });

  it('projects and renders decode-slot capacity (ours / used / total), backing metadata, and plot series', () => {
    const now = 1_798_404_000_000;
    const mkConstraints = (slotId: string) => ([{
      kind: 'shared_pool_guardrail',
      id: 'shared_guardrail',
      pool_id: slotId,
      window_ms: 300_000,
      sample_ts_ms: now - 300_000,
      require_overload: true,
      endpoint_overloaded: false,
      volume_floor_met: true,
      would_trigger: false,
      clamp_hours: 2,
      axes: [
        { axis: 'qps', limit_share: 0.25, min_floor: 1, account_mine: { origin: 'reported', value: 0.2 }, pool_total: { origin: 'reported', value: 10 } },
        { axis: 'input_tps', limit_share: 0.25, min_floor: 5_000, account_mine: { origin: 'reported', value: 1_000 }, pool_total: { origin: 'reported', value: 50_000 } },
        { axis: 'output_tps', limit_share: 0.25, min_floor: 500, account_mine: { origin: 'reported', value: 500 }, pool_total: { origin: 'reported', value: 50_000 } },
      ],
    }]);
    const note = 'Ours est. = fleet used * (our out+thought tok / pool generated tok).';
    const mkInput = (used5m: number) => ({
      profiles: [
        {
          bucket_key: 'slot:alpha',
          bucket_id: 'alpha',
          provider: 'acme',
          display_name: 'Slot Alpha',
          pool_kind: 'slot',
          sharing_scope: 'shared_pool',
          updated_ms: now,
          active_agents: 6,
          constraints: mkConstraints('alpha'),
          meta: {
            slot_id: 'alpha',
            guardrail_bounds: {
              status: 'ok',
              endpoint: '/pool/alpha',
              window_seconds: 300,
              user_source: 'local',
              endpoint_source: 'remote',
              latest: {
                ts_ms: now - 300_000,
                endpoint_qps: 10,
                endpoint_input_tps: 50_000,
                endpoint_output_tps: 50_000,
                mine_requests: 60,
                mine_qps: 0.2,
                mine_input_tps: 1000,
                mine_output_tps: 500,
                capacity_slots_total: 600,
                capacity_slots_used: used5m,
                capacity_slots_ours: 4.2,
              },
              series_24h: [
                {
                  ts_ms: now - 600_000,
                  endpoint_qps: 9,
                  endpoint_input_tps: 45_000,
                  endpoint_output_tps: 40_000,
                  mine_qps: 0.1,
                  mine_input_tps: 800,
                  mine_output_tps: 400,
                  capacity_slots_total: 600,
                  capacity_slots_used: 300,
                  capacity_slots_ours: 3.0,
                },
                {
                  ts_ms: now - 300_000,
                  endpoint_qps: 10,
                  endpoint_input_tps: 50_000,
                  endpoint_output_tps: 50_000,
                  mine_qps: 0.2,
                  mine_input_tps: 1000,
                  mine_output_tps: 500,
                  capacity_slots_total: 600,
                  capacity_slots_used: used5m,
                  capacity_slots_ours: 4.2,
                },
              ],
            },
            slot_telemetry: {
              slot_id: 'alpha',
              status: 'ok',
              backing_model: 'Atlas-4 · 100B · 4-loop',
              backing_model_detail: 'atlas-4-rev9 · v20261221',
              backing_hardware: '512 XPU · 8:2:12 P:LR:D · zone-a',
              backing_hardware_detail: 'D 12x4x4 (192c)',
              capacity_slots_note: note,
              windows: {
                w24h: {
                  user_observed_hours: 24,
                  pool_observed_hours: 24,
                  total_hours: 24,
                  user: { requests: 100, tokens_in: 10_000, tokens_out: 2000, capacity_slots_ours: 2.5 },
                  pool: { requests: 5000, tokens_in: 500_000, tokens_out: 100_000, capacity_slots_total: 500, capacity_slots_used: 425 },
                },
              },
              series_7d: [
                { ts_ms: now - 7_200_000, user_requests: 10, pool_requests: 500, capacity_slots_total: 500, capacity_slots_used: 250, capacity_slots_ours: 2.0 },
                { ts_ms: now - 3_600_000, user_requests: 12, pool_requests: 600, capacity_slots_total: 600, capacity_slots_used: 360, capacity_slots_ours: 3.6 },
              ],
            },
          },
        },
        // Summary-only compact meta (before /api/usage/series loads), scaled-to-zero slot.
        {
          bucket_key: 'slot:beta',
          bucket_id: 'beta',
          provider: 'acme',
          display_name: 'Slot Beta',
          pool_kind: 'slot',
          sharing_scope: 'shared_pool',
          updated_ms: now,
          constraints: mkConstraints('beta'),
          meta: {
            slot_id: 'beta',
            backing_model: 'unknown',
            backing_hardware: '0 XPU · 0:0:0 P:LR:D · scaled down',
            capacity_slots_total: 0,
            capacity_slots_used: 0,
            capacity_slots_ours: 0,
            capacity_slots_note: note,
          },
        },
        // Provider with no capacity or backing metadata -> omitted cleanly.
        {
          bucket_key: 'slot:plain',
          bucket_id: 'plain',
          provider: 'acme',
          display_name: 'Slot Plain',
          pool_kind: 'slot',
          sharing_scope: 'shared_pool',
          updated_ms: now,
          constraints: mkConstraints('plain'),
          meta: {
            slot_id: 'plain',
          },
        },
      ],
    });

    const snap = rawEvaluateQuotaRisk(mkInput(360) as never, { nowMs: now, window: '5m' });
    const alpha = snap.buckets.find((b) => b.bucketKey === 'slot:alpha')!;
    const beta = snap.buckets.find((b) => b.bucketKey === 'slot:beta')!;
    const plain = snap.buckets.find((b) => b.bucketKey === 'slot:plain')!;

    assert.equal(normalizeSlotPlotDim('capacity_slots'), 'capacity_slots');
    assert.equal(normalizeSlotPlotDim('bogus'), 'input_tps');

    const cap5m = resolveSlotCapacity(alpha, '5m')!;
    assert.equal(cap5m.countsText, '4.2 / 360 / 600');
    assert.equal(cap5m.pctText, '0.7% ours · 60% used');
    assert.equal(cap5m.tone, 'ok');
    assert.match(cap5m.tooltip, /ours 0\.7% of total \(1\.2% of used\)/);
    assert.match(cap5m.tooltip, /fleet 60% of total/);
    assert.match(cap5m.tooltip, /6 active agents assigned/);
    assert.ok(cap5m.tooltip.includes(note));

    const cap24h = resolveSlotCapacity(alpha, '24h')!;
    assert.equal(cap24h.countsText, '2.5 / 425 / 500');
    assert.equal(cap24h.pctText, '0.5% ours · 85% used');
    assert.equal(cap24h.tone, 'warn');

    const capBeta = resolveSlotCapacity(beta, '5m')!;
    assert.equal(capBeta.countsText, '0 / 0 / 0');
    assert.equal(capBeta.pctText, '0 slots');
    assert.equal(beta.slotDetail?.backingModel, 'unknown');
    assert.equal(beta.slotDetail?.backingHardware, '0 XPU · 0:0:0 P:LR:D · scaled down');

    assert.equal(resolveSlotCapacity(plain, '5m'), null);

    // Search matches backing_model and backing_hardware.
    assert.deepEqual(filterQuotaBuckets(snap, { query: 'atlas-4' }).map((r) => r.bucket.bucketKey), ['slot:alpha']);
    assert.deepEqual(filterQuotaBuckets(snap, { query: 'zone-a' }).map((r) => r.bucket.bucketKey), ['slot:alpha']);

    // Signature updates when capacity changes, stays stable on identical capacity.
    const sig1 = slotGuardrailsSignature(snap, [alpha], '5m').sig;
    const snap2 = rawEvaluateQuotaRisk(mkInput(480) as never, { nowMs: now, window: '5m' });
    const sig2 = slotGuardrailsSignature(snap2, [snap2.buckets.find((b) => b.bucketKey === 'slot:alpha')!], '5m').sig;
    assert.notEqual(sig1, sig2);

    // Plot specs: single-slot % of total, raw 3-series overlay, zoomed ours, and 7d hourly.
    const pctSpec = buildQuotaPlotSpec(snap, [alpha], { metric: 'guardrail', dim: 'capacity_slots', strictPct: true, strictDim: true, strictMetric: true })!;
    assert.ok(pctSpec.availableDims?.includes('capacity_slots'));
    assert.equal(pctSpec.y.unit, '%');
    assert.deepEqual(pctSpec.marks.map((m) => m.label), ['Fleet used %', 'Ours %', '80% warn', '100% capacity']);
    assert.deepEqual((pctSpec.marks[0]!.data as Record<string, number[]>)['v'], [50, 60]);
    assert.deepEqual((pctSpec.marks[1]!.data as Record<string, number[]>)['v'], [0.5, 0.7]);
    assert.ok(pctSpec.note?.includes('4.2 / 360 / 600 (0.7% ours · 60% used)'));

    const rawSpec = buildQuotaPlotSpec(snap, [alpha], { metric: 'pool', dim: 'capacity_slots', strictDim: true, strictMetric: true })!;
    assert.equal(rawSpec.y.unit, 'slots');
    assert.deepEqual(rawSpec.marks.map((m) => m.label), ['Total slots', 'Fleet used', 'Ours (est.)']);
    assert.deepEqual((rawSpec.marks[0]!.data as Record<string, number[]>)['v'], [600, 600]);
    assert.deepEqual((rawSpec.marks[1]!.data as Record<string, number[]>)['v'], [300, 360]);
    assert.deepEqual((rawSpec.marks[2]!.data as Record<string, number[]>)['v'], [3, 4.2]);

    const mineSpec = buildQuotaPlotSpec(snap, [alpha], { metric: 'mine', dim: 'capacity_slots', strictDim: true, strictMetric: true })!;
    assert.deepEqual(mineSpec.marks.map((m) => m.label), ['Ours (est.)']);

    const h7d = buildQuotaPlotSpec(snap, [alpha], { metric: 'pool', dim: 'capacity_slots', window: '7d', strictDim: true })!;
    assert.deepEqual((h7d.marks[0]!.data as Record<string, number[]>)['v'], [500, 600]);
    assert.deepEqual((h7d.marks[1]!.data as Record<string, number[]>)['v'], [250, 360]);
    assert.deepEqual((h7d.marks[2]!.data as Record<string, number[]>)['v'], [2, 3.6]);

    // Multi-slot raw overlay emits total/used/ours series per slot.
    const alpha2 = { ...alpha, bucketKey: 'slot:gamma', displayName: 'Slot Gamma' };
    const multiRaw = buildQuotaPlotSpec(snap, [alpha, alpha2], { metric: 'pool', dim: 'capacity_slots', strictDim: true })!;
    const multiSeries = [...new Set((multiRaw.marks[0]!.data as Record<string, string[]>)['slot'])];
    assert.deepEqual(multiSeries, [
      'Slot Alpha · total', 'Slot Alpha · used', 'Slot Alpha · ours',
      'Slot Gamma · total', 'Slot Gamma · used', 'Slot Gamma · ours',
    ]);

    // Minimal DOM stub verifies card rendering (5 guardrail rows preserved + backing + capacity row).
    type FakeEl = {
      tag: string; attrs: Record<string, string>; dataset: Record<string, string>;
      style: Record<string, string>; classList: { add: (...c: string[]) => void };
      children: FakeEl[]; textContent: string; title: string; type?: string; hidden?: boolean;
      setAttribute: (k: string, v: string) => void; getAttribute: (k: string) => string | null;
      append: (...ns: FakeEl[]) => void; addEventListener: () => void;
    };
    const mkEl = (tag: string): FakeEl => {
      const el: FakeEl = {
        tag, attrs: {}, dataset: {}, style: {}, classList: { add: () => {} },
        children: [], textContent: '', title: '',
        setAttribute(k, v) { el.attrs[k] = v; },
        getAttribute(k) { return el.attrs[k] ?? null; },
        append(...ns) { for (const n of ns) if (n) el.children.push(n); },
        addEventListener() {},
      };
      return el;
    };
    const findAll = (root: FakeEl, part: string): FakeEl[] => {
      const out: FakeEl[] = [];
      if (root.attrs['data-part'] === part) out.push(root);
      for (const c of root.children) out.push(...findAll(c, part));
      return out;
    };
    const panel = renderSlotGuardrailsPanel({ createElement: mkEl } as unknown as Document, {
      snapshot: snap,
      buckets: [alpha, plain],
      window: '5m',
      onWindowChange: () => {},
      onInspectPool: () => {},
    } as never) as unknown as FakeEl;
    const cards = findAll(panel, 'slot-card');
    const alphaCard = cards.find((c) => c.dataset['bucketKey'] === 'slot:alpha')!;
    const plainCard = cards.find((c) => c.dataset['bucketKey'] === 'slot:plain')!;
    assert.equal(findAll(alphaCard, 'slot-metric-row').length, 5);
    assert.equal(findAll(alphaCard, 'slot-backing-model')[0]?.textContent, 'Atlas-4 · 100B · 4-loop');
    assert.equal(findAll(alphaCard, 'slot-backing-model')[0]?.title, 'Atlas-4 · 100B · 4-loop · atlas-4-rev9 · v20261221');
    assert.equal(findAll(alphaCard, 'slot-backing-hw')[0]?.textContent, '512 XPU · 8:2:12 P:LR:D · zone-a');
    assert.equal(findAll(alphaCard, 'slot-capacity-val')[0]?.textContent, '4.2 / 360 / 600');
    assert.equal(findAll(alphaCard, 'slot-capacity-pct')[0]?.textContent, '0.7% ours · 60% used');
    assert.equal(findAll(alphaCard, 'slot-capacity-fleet')[0]?.style['inlineSize'], '60%');
    assert.equal(findAll(alphaCard, 'slot-capacity-ours')[0]?.style['inlineSize'], '0.7%');
    assert.equal(findAll(alphaCard, 'slot-capacity-row')[0]?.title, cap5m.tooltip);
    assert.equal(findAll(plainCard, 'slot-backing').length, 0);
    assert.equal(findAll(plainCard, 'slot-capacity-row').length, 0);
    assert.equal(findAll(plainCard, 'slot-agents-row').length, 0);
  });

  it('parses and renders generic data-driven slot agent_attachments and updates signature', () => {
    const now = 1_800_000_000_000;
    assert.equal(parseSlotAgentAttachments(null), null);
    assert.equal(parseSlotAgentAttachments('bad'), null);
    assert.equal(parseSlotAgentAttachments({ attached_total: -1, active_10m_total: 0 }), null);
    assert.equal(parseSlotAgentAttachments({ attached_total: 2, active_10m_total: Number.NaN }), null);
    assert.equal(parseSlotAgentAttachments({ attached_total: 2 }), null);

    const parsed = parseSlotAgentAttachments({
      attached_total: 9,
      active_10m_total: 6,
      by_source: [
        { source: 'scheduler', attached: 0, active_10m: 0 },
        { source: ' fleet ', attached: 7, active_10m: 4 },
        { source: 'ide', attached: 1, active_10m: 1 },
        { source: 'cli', attached: 1, active_10m: 1 },
        { source: '   ', attached: 3, active_10m: 1 },
        { source: 'neg', attached: -2, active_10m: 0 },
        { source: 'nan', attached: 1, active_10m: Number.NaN },
        null,
      ],
      updated_at_ms: now - 15_000,
    });
    assert.deepEqual(parsed, {
      attachedTotal: 9,
      active10mTotal: 6,
      bySource: [
        { source: 'scheduler', attached: 0, active10m: 0 },
        { source: 'fleet', attached: 7, active10m: 4 },
        { source: 'ide', attached: 1, active10m: 1 },
        { source: 'cli', attached: 1, active10m: 1 },
      ],
      updatedAtMs: now - 15_000,
    });

    const mkProfile = (id: string, meta: Record<string, unknown>) => ({
      bucket_key: `slot:${id}`,
      bucket_id: id,
      provider: 'acme',
      display_name: `Slot ${id}`,
      pool_kind: 'slot',
      sharing_scope: 'shared_pool',
      updated_ms: now - 10_000,
      constraints: [{
        kind: 'shared_pool_guardrail',
        id: 'shared_guardrail',
        pool_id: id,
        window_ms: 300_000,
        sample_ts_ms: now - 10_000,
        require_overload: true,
        endpoint_overloaded: false,
        volume_floor_met: true,
        would_trigger: false,
        axes: [{ axis: 'qps', limit_share: 0.25, min_floor: 1, account_mine: { origin: 'reported', value: 1 }, pool_total: { origin: 'reported', value: 20 } }],
      }],
      meta: { slot_id: id, ...meta },
    });

    const mkSnap = (fleetAttached: number, active10m: number, updatedAtMs = now - 15_000) =>
      rawEvaluateQuotaRisk({
        profiles: [
          mkProfile('alpha', {
            agent_attachments: {
              attached_total: fleetAttached + 2,
              active_10m_total: active10m,
              by_source: [
                { source: 'scheduler', attached: 0, active_10m: 0 },
                { source: 'fleet', attached: fleetAttached, active_10m: Math.max(0, active10m - 2) },
                { source: 'ide', attached: 1, active_10m: 0 },
                { source: 'cli', attached: 1, active_10m: 2 },
              ],
              updated_at_ms: updatedAtMs,
            },
          }),
          mkProfile('malformed', { agent_attachments: { attached_total: -3, active_10m_total: 1 } }),
          mkProfile('plain', {}),
        ],
      } as unknown as Parameters<typeof rawEvaluateQuotaRisk>[0], { nowMs: now, window: '5m' });

    const snap1 = mkSnap(7, 6);
    const alpha1 = snap1.buckets.find((b) => b.bucketKey === 'slot:alpha')!;
    const bad = snap1.buckets.find((b) => b.bucketKey === 'slot:malformed')!;
    const plain = snap1.buckets.find((b) => b.bucketKey === 'slot:plain')!;
    assert.equal(alpha1.slotDetail?.agentAttachments?.attachedTotal, 9);
    assert.equal(bad.slotDetail?.agentAttachments ?? null, null);
    assert.equal(plain.slotDetail?.agentAttachments ?? null, null);

    // Signature stays stable when unchanged and flips on count or source changes.
    const sig1 = slotGuardrailsSignature(snap1, [alpha1], '5m').sig;
    const snapSame = mkSnap(7, 6);
    assert.equal(slotGuardrailsSignature(snapSame, [snapSame.buckets.find((b) => b.bucketKey === 'slot:alpha')!], '5m').sig, sig1);
    const snap2 = mkSnap(8, 6);
    assert.notEqual(slotGuardrailsSignature(snap2, [snap2.buckets.find((b) => b.bucketKey === 'slot:alpha')!], '5m').sig, sig1);

    interface FakeEl {
      tag: string; attrs: Record<string, string>; dataset: Record<string, string>;
      style: Record<string, string>; classList: { add: (...c: string[]) => void };
      children: FakeEl[]; textContent: string; title: string;
      setAttribute: (k: string, v: string) => void; getAttribute: (k: string) => string | null;
      append: (...ns: FakeEl[]) => void; addEventListener: () => void;
    }
    const mkEl = (tag: string): FakeEl => {
      const el: FakeEl = {
        tag, attrs: {}, dataset: {}, style: {}, classList: { add: () => {} },
        children: [], textContent: '', title: '',
        setAttribute(k, v) { el.attrs[k] = v; },
        getAttribute(k) { return el.attrs[k] ?? null; },
        append(...ns) { for (const n of ns) if (n) el.children.push(n); },
        addEventListener() {},
      };
      return el;
    };
    const findAll = (root: FakeEl, part: string): FakeEl[] => {
      const out: FakeEl[] = [];
      if (root.attrs['data-part'] === part) out.push(root);
      for (const c of root.children) out.push(...findAll(c, part));
      return out;
    };
    const panel = renderSlotGuardrailsPanel({ createElement: mkEl } as unknown as Document, {
      snapshot: snap1,
      buckets: [alpha1, bad, plain],
      window: '5m',
      onWindowChange: () => {},
      onInspectPool: () => {},
    } as unknown as Parameters<typeof renderSlotGuardrailsPanel>[1]) as unknown as FakeEl;
    const cards = findAll(panel, 'slot-card');
    const alphaCard = cards.find((c) => c.dataset['bucketKey'] === 'slot:alpha')!;
    const badCard = cards.find((c) => c.dataset['bucketKey'] === 'slot:malformed')!;
    const plainCard = cards.find((c) => c.dataset['bucketKey'] === 'slot:plain')!;
    assert.equal(findAll(alphaCard, 'slot-agents-val')[0]?.textContent, '9 attached · 6 active (10m)');
    assert.match(findAll(alphaCard, 'slot-agents-row')[0]?.title ?? '', /Attached \(live, 5m expiry\): 9 · Active \(10m traffic\): 6/);
    const chips = findAll(alphaCard, 'slot-agent-chip');
    assert.deepEqual(
      chips.map((c) => [c.tag, c.attrs['data-source'], c.textContent, c.attrs['tone'], c.attrs['variant'] ?? '', 'dot' in c.attrs]),
      [
        ['imp-badge', 'scheduler', 'scheduler 0', 'neutral', 'outline', false],
        ['imp-badge', 'fleet', 'fleet 7', 'accent', '', true],
        ['imp-badge', 'ide', 'ide 1', 'neutral', '', false],
        ['imp-badge', 'cli', 'cli 1', 'accent', '', true],
      ],
    );
    assert.equal(chips[1]?.attrs['aria-label'], 'fleet: 7 attached · 4 active (10m)');
    assert.equal(findAll(badCard, 'slot-agents-row').length, 0);
    assert.equal(findAll(plainCard, 'slot-agents-row').length, 0);
  });
});

describe('Vendor-neutral ProviderQuotaReport v1 (task-7624)', () => {
  it('parses, projects, filters, patches ages, and renders native polarity with zero closed provider enum', async () => {
    const {
      filterProviderQuotaCards,
      parseProviderQuotaReport,
      patchProviderQuotaAges,
      projectProviderQuotaCards,
      providerQuotaSignature,
      providerQuotaTone,
      renderProviderQuotaPanel,
    } = await import('../quota_providers.ts');

    assert.equal(providerQuotaTone(null), 'neutral');
    assert.equal(providerQuotaTone(0.5), 'ok');
    assert.equal(providerQuotaTone(0.75), 'warn');
    assert.equal(providerQuotaTone(0.9), 'danger');

    // Strips unsafe source_url and control characters; accepts arbitrary provider_id.
    const parsed = parseProviderQuotaReport({
      schema_version: 1,
      provider_id: 'custom-endpoint-x',
      display_name: 'Custom\x00 Endpoint X',
      source_url: 'javascript:alert(1)',
      status: 'ok',
      checked_at_ms: 1_800_000_000_000,
      buckets: [
        { id: 'u', label: 'Session', kind: 'percent_used', quoted_value: '80% used', used_fraction: 0.8 },
        { id: 'r', label: 'Pool', kind: 'percent_remaining', quoted_value: '80% left', used_fraction: 0.2 },
        { id: 'd', label: 'Legacy', kind: 'info', quoted_value: 'Disabled', used_fraction: 0.9, disabled: true },
        { id: 'm', label: 'Credits', kind: 'unmetered', quoted_value: 'Unlimited', used_fraction: 0.1 },
      ],
    });
    assert.ok(parsed);
    assert.equal(parsed.providerId, 'custom-endpoint-x');
    assert.equal(parsed.sourceUrl, null);
    assert.equal(parsed.buckets[2]?.usedFraction, null);
    assert.equal(parsed.buckets[3]?.usedFraction, null);

    const NOW = 1_800_000_000_000;
    const mkSnap = (nowMs: number) =>
      evaluateQuotaRisk(
        {
          profiles: [
            {
              bucket_key: 'claude:provider:quota',
              provider: 'claude',
              surface: 'provider',
              bucket_id: 'quota',
              display_name: 'Claude',
              pool_kind: 'account',
              stale_after_ms: 600_000,
              updated_ms: NOW,
              meta: {
                provider_quota: {
                  schema_version: 1,
                  provider_id: 'claude',
                  display_name: 'Claude',
                  sort_order: 10,
                  plan_label: 'Max',
                  auth_label: 'OAuth',
                  source_label: 'Claude OAuth usage API',
                  status: 'ok',
                  as_of_ms: NOW,
                  checked_at_ms: NOW,
                  buckets: [
                    {
                      id: 'five_hour',
                      label: 'Session',
                      window_label: '5h',
                      kind: 'percent_used',
                      quoted_value: '42% used',
                      used_fraction: 0.42,
                      reset_at_ms: NOW + 3_600_000,
                    },
                  ],
                },
              },
            },
            {
              bucket_key: 'custom-endpoint-x:provider:quota',
              provider: 'custom-endpoint-x',
              surface: 'provider',
              bucket_id: 'quota',
              display_name: 'Custom Endpoint X',
              pool_kind: 'account',
              stale_after_ms: 600_000,
              updated_ms: NOW,
              meta: {
                provider_quota: {
                  schema_version: 1,
                  provider_id: 'custom-endpoint-x',
                  display_name: 'Custom Endpoint X',
                  sort_order: 5,
                  auth_label: 'API key',
                  source_label: 'Status docs',
                  source_url: 'https://example.com/quota',
                  status: 'rate_limited',
                  status_message: 'HTTP 429; showing last known values.',
                  as_of_ms: NOW - 300_000,
                  checked_at_ms: NOW,
                  buckets: [
                    {
                      id: 'pool',
                      label: 'Primary pool',
                      kind: 'percent_remaining',
                      quoted_value: '10% left',
                      quoted_detail: '90% used',
                      used_fraction: 0.9,
                    },
                    {
                      id: 'local',
                      label: 'Tokens today',
                      kind: 'info',
                      quoted_value: '12,400 tokens',
                      is_local_usage: true,
                    },
                  ],
                },
              },
            },
            {
              bucket_key: 'hidden:provider:quota',
              provider: 'hidden',
              display_name: 'Hidden',
              pool_kind: 'account',
              updated_ms: NOW,
              meta: {
                hidden: true,
                provider_enabled: false,
                provider_quota: {
                  provider_id: 'hidden',
                  display_name: 'Hidden',
                  status: 'unavailable',
                  checked_at_ms: NOW,
                  buckets: [],
                },
              },
            },
            {
              // Legacy profile without meta.provider_quota stays excluded from provider cards.
              bucket_key: 'legacy:account:pro',
              provider: 'legacy',
              display_name: 'Legacy',
              pool_kind: 'account',
              remaining_fraction: 0.5,
              updated_ms: NOW,
            },
          ],
        },
        { nowMs, window: '5m' },
      );

    const cards = projectProviderQuotaCards(mkSnap(NOW));
    assert.deepEqual(cards.map((c) => c.providerId), ['custom-endpoint-x', 'claude']);
    assert.equal(cards[0]!.alertTone, 'danger');
    assert.equal(cards[0]!.badgeText, 'Rate limited');
    assert.match(cards[0]!.freshnessText, /Data as of .* · Checked /);
    // percent_remaining fills by remaining fraction (0.1), while tone tracks used_fraction (0.9 -> danger).
    assert.ok(Math.abs((cards[0]!.buckets[0]!.fillFraction ?? -1) - 0.1) < 1e-6);
    assert.equal(cards[0]!.buckets[0]!.tone, 'danger');
    assert.equal(cards[0]!.buckets[1]!.fillFraction, null);
    assert.ok(Math.abs((cards[1]!.buckets[0]!.fillFraction ?? -1) - 0.42) < 1e-6);
    assert.equal(cards[1]!.badgeText, null);

    // Filter tokens.
    assert.deepEqual(filterProviderQuotaCards(cards, 'provider:claude').map((c) => c.providerId), ['claude']);
    assert.deepEqual(filterProviderQuotaCards(cards, 'status:rate_limited').map((c) => c.providerId), ['custom-endpoint-x']);

    // Render + zero-churn age patching.
    interface FakeEl {
      tag: string; attrs: Record<string, string>; dataset: Record<string, string>;
      children: FakeEl[]; textContent: string; title: string; tabIndex: number;
      href?: string; target?: string; rel?: string; min?: number; max?: number; value?: number; tone?: string; label?: string;
      setAttribute: (k: string, v: string) => void;
      append: (...ns: FakeEl[]) => void;
      querySelectorAll: (sel: string) => FakeEl[];
    }
    const findAll = (root: FakeEl, part: string): FakeEl[] => {
      const out: FakeEl[] = [];
      if (root.attrs['data-part'] === part) out.push(root);
      for (const c of root.children) out.push(...findAll(c, part));
      return out;
    };
    const mkEl = (tag: string): FakeEl => {
      const el: FakeEl = {
        tag, attrs: {}, dataset: {}, children: [], textContent: '', title: '', tabIndex: 0,
        setAttribute(k, v) { el.attrs[k] = v; },
        append(...ns) { for (const n of ns) if (n) el.children.push(n); },
        querySelectorAll(sel) {
          const m = sel.match(/data-part="([^"]+)"/);
          return m ? findAll(el, m[1]!) : [];
        },
      };
      return el;
    };
    const panel = renderProviderQuotaPanel(
      { createElement: mkEl } as unknown as Document,
      cards,
      { showHeading: true },
    ) as unknown as FakeEl;
    assert.equal(findAll(panel, 'provider-card').length, 2);
    assert.equal(findAll(panel, 'provider-meter').length, 2, 'info/local bucket must render no meter');
    assert.equal(findAll(panel, 'provider-local-badge')[0]?.textContent, 'Local usage');
    assert.equal(findAll(panel, 'provider-source-link')[0]?.href, 'https://example.com/quota');
    assert.equal(findAll(panel, 'provider-source-link')[0]?.rel, 'noopener noreferrer');

    const sig1 = providerQuotaSignature(cards);
    const cardsLater = projectProviderQuotaCards(mkSnap(NOW + 120_000));
    const sig2 = providerQuotaSignature(cardsLater);
    assert.equal(sig1.sig, sig2.sig, 'ticking ages must not alter structural signature');
    patchProviderQuotaAges(panel as unknown as HTMLElement, sig2);
    const claudeFresh = findAll(panel, 'provider-freshness').find((e) => e.dataset['providerId'] === 'claude');
    assert.equal(claudeFresh?.textContent, cardsLater[1]!.freshnessText);
  });

  it('task-7684: quota.css clears desktop floating omnibox and prevents orphan wrapping of provider bucket values', () => {
    const quotaCss = readFileSync(join(UI_DIR, 'quota.css'), 'utf8');
    assert.match(
      quotaCss,
      /@media\s*\(width\s*>\s*768px\)\s*\{\s*:scope\[data-in-shell='true'\]:not\(\[data-omnibox-docked\] \*\)\s*\{[^}]*padding-block-end:\s*calc\(var\(--imp-space-8\)\s*\+\s*max\(var\(--imp-reserve-bottom,\s*0px\),\s*var\(--imp-space-16\)\)\);[^}]*scroll-padding-block-end:\s*calc\(var\(--imp-space-6\)\s*\+\s*max\(var\(--imp-reserve-bottom,\s*0px\),\s*var\(--imp-space-16\)\)\);/s,
    );
    assert.match(quotaCss, /\[data-part='provider-bucket-top'\]\s*\{[^}]*flex-wrap:\s*nowrap;/s);
    assert.match(quotaCss, /\[data-part='provider-bucket-lead'\]\s*\{[^}]*flex:\s*1 1 auto;[^}]*min-inline-size:\s*0;/s);
    assert.match(quotaCss, /\[data-part='provider-bucket-label'\]\s*\{[^}]*min-inline-size:\s*0;/s);
    assert.match(quotaCss, /\[data-part='provider-bucket-values'\]\s*\{[^}]*flex-shrink:\s*0;[^}]*max-inline-size:\s*65%;/s);
    assert.match(quotaCss, /\[data-part='provider-bucket-value'\]\s*\{[^}]*flex-shrink:\s*0;[^}]*white-space:\s*nowrap;/s);
  });

  it('projects one tab per provider (native, shared-slot meta.quota_tab, and WidgetRegistry custom tabs) and round-trips ?view=quota&tab=<id>', async () => {
    const {
      buildTopbarProviderTabs,
      parseQuotaTabMeta,
      projectQuotaProviderTabs,
      resolveActiveQuotaTab,
    } = await import('../quota_providers.ts');
    const NOW = 1_800_000_000_000;

    // URL route round-trip for provider tab IDs while keeping legacy tab normalization intact.
    assert.equal(formatQuotaRoute({ tab: 'claude' }), '?view=quota&tab=claude');
    assert.equal(formatQuotaRoute({ tab: 'custom-pool', window: '1h' }), '?view=quota&tab=custom-pool&window=1h');
    assert.deepEqual(parseQuotaRoute('?view=quota&tab=claude&window=1h'), { scope: 'shared-slot', tab: 'claude', window: '1h' });
    assert.deepEqual(parseQuotaRoute('?view=quota&tab=models'), { scope: 'shared-slot' });
    assert.deepEqual(parseQuotaRoute('?view=quota&tab=__proto__'), { scope: 'shared-slot' });

    // parseQuotaTabMeta rejects prototype keys, invalid IDs, and self-recursive widgets.
    assert.equal(parseQuotaTabMeta({ id: '__proto__', label: 'Bad' }), null);
    assert.equal(parseQuotaTabMeta({ id: 'models', label: 'Legacy' }), null);
    assert.deepEqual(parseQuotaTabMeta({ id: ' Pool-A ', label: 'Pool\x00 A', sort_order: 25, widget: 'models.quota' }), {
      id: 'pool-a',
      label: 'Pool  A',
      sortOrder: 25,
      widget: null,
    });
    assert.deepEqual(parseQuotaTabMeta({ id: 'pool-a', label: 'Pool A', sort_order: 25, widget: 'acme.quota_tab' }), {
      id: 'pool-a',
      label: 'Pool A',
      sortOrder: 25,
      widget: 'acme.quota_tab',
    });

    // Projects one tab per provider across native profiles, shared-slot meta.quota_tab, and WidgetRegistry slots.
    const snap = evaluateQuotaRisk(
      {
        profiles: [
          {
            bucket_key: 'claude:provider:quota',
            provider: 'claude',
            surface: 'provider',
            bucket_id: 'quota',
            display_name: 'Claude',
            pool_kind: 'account',
            updated_ms: NOW,
            meta: {
              provider_quota: {
                schema_version: 1,
                provider_id: 'claude',
                display_name: 'Claude',
                sort_order: 10,
                status: 'ok',
                checked_at_ms: NOW,
                buckets: [{ id: 's', label: 'Session', kind: 'percent_used', quoted_value: '20% used', used_fraction: 0.2 }],
              },
            },
          },
          {
            bucket_key: 'slot:pool-1',
            provider: 'router',
            surface: 'shared',
            bucket_id: 'pool-1',
            display_name: 'Pool 1',
            pool_kind: 'slot',
            sharing_scope: 'shared_pool',
            updated_ms: NOW,
            meta: {
              poolKind: 'slot',
              quota_tab: { id: 'shared-pool', label: 'Shared Pool', sort_order: 150 },
            },
          },
        ],
      },
      { nowMs: NOW },
    );

    const fakeState = {
      sync: signal({ phase: 'live' as const, storeId: 'default' }),
      query: () => signal({ items: [], completeness: 'complete' as const }),
      queryTable: () => signal({ items: [], completeness: 'complete' as const }),
      mutate: async () => ({ ok: true }),
      local: <T,>(_s: string, _k: string, fb: T) => signal(fb),
    };
    const fakeTheme = signal({
      id: 'default', scheme: 'dark' as const, contrast: 'normal' as const,
      density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false,
    });
    const reg = createWidgetRegistry({ state: fakeState as never, theme: fakeTheme, allowFirstParty: true });
    reg.register(
      {
        schemaVersion: 1,
        kind: 'acme.quota_tab',
        title: 'Acme',
        mode: 'module',
        slot: 'models.quota.tab:acme',
        order: 50,
        capabilities: { capabilities: ['ui.read'], reads: [], writes: [] },
      },
      { trust: 'first-party', factory: () => {} },
    );

    const tabs = projectQuotaProviderTabs(snap, reg);
    assert.deepEqual(
      tabs.map((t) => ({ id: t.id, label: t.label, kind: t.kind, widgetKind: t.widgetKind })),
      [
        { id: 'claude', label: 'Claude', kind: 'provider', widgetKind: null },
        { id: 'acme', label: 'Acme', kind: 'widget', widgetKind: 'acme.quota_tab' },
        { id: 'shared-pool', label: 'Shared Pool', kind: 'shared-slot', widgetKind: null },
      ],
    );
    assert.equal(resolveActiveQuotaTab(tabs, 'shared-pool', snap)?.id, 'shared-pool');
    assert.equal(resolveActiveQuotaTab(tabs, 'claude', snap)?.id, 'claude');
    assert.equal(resolveActiveQuotaTab(tabs, 'unknown')?.id, 'claude');
    // With snapshot: hasSharedSlotDefault(snap) picks the primary shared-slot tab on omitted/unknown/proto tab,
    // and tab=slots + legacy tabs map to the renamed primary shared-slot tab.
    assert.equal(resolveActiveQuotaTab(tabs, '', snap)?.id, 'shared-pool');
    assert.equal(resolveActiveQuotaTab(tabs, 'unknown', snap)?.id, 'shared-pool');
    assert.equal(resolveActiveQuotaTab(tabs, '__proto__', snap)?.id, 'shared-pool');
    assert.equal(resolveActiveQuotaTab(tabs, 'constructor', snap)?.id, 'shared-pool');
    for (const legacy of ['slots', 'models', 'guardrails', 'all', 'rules', 'buckets', 'endpoints', 'user']) {
      assert.equal(resolveActiveQuotaTab(tabs, legacy, snap)?.id, 'shared-pool', `tab=${legacy} -> primary slot tab`);
    }
    assert.equal(buildTopbarProviderTabs(tabs.slice(0, 1), '', () => {}, snap).tabs, null, 'single tab hides topbar strip');
    const tb = buildTopbarProviderTabs(tabs, 'acme', () => {}, snap);
    assert.equal(tb.tabs?.value, 'acme');
    assert.deepEqual(tb.tabs?.items.map((i) => i.id), ['claude', 'acme', 'shared-pool']);
    assert.equal(buildTopbarProviderTabs(tabs, '', () => {}, snap).tabs?.value, 'shared-pool');
  });

  it('enforces quota tab EC1-EC5: dialSource default, sort_order=0, provider meta.quota_tab, disabledPlugins, lazy ensurePlugin, mount error/fallback, and bucket filtering', async () => {
    const {
      filterProviderQuotaCards,
      hasRegisteredQuotaTabs,
      parseQuotaTabMeta,
      projectProviderQuotaCards,
      projectQuotaProviderTabs,
      resetFailedWidgetTab,
      resolveActiveQuotaTab,
      search,
      syncWidgetTab,
      unmountWidgetTab,
    } = await import('../quota_providers.ts');
    const NOW = 1_800_000_000_000;

    // quota_drawer.ts must NOT eagerly preload quota_providers.js at module import time (cold `/` boot).
    const drawerSrc = readFileSync(join(UI_DIR, 'quota_drawer.ts'), 'utf8');
    assert.doesNotMatch(drawerSrc, /^void ImpModelsQuotaDrawer\.preload\(\);/m);

    // Reject prototype-key widget segments in TS to match Rust QuotaTabMeta::normalized().
    assert.equal(parseQuotaTabMeta({ id: 'acme', label: 'Acme', widget: 'acme.constructor' })?.widget, null);
    assert.equal(parseQuotaTabMeta({ id: 'acme', label: 'Acme', widget: 'constructor.tab' })?.widget, null);
    assert.equal(parseQuotaTabMeta({ id: 'acme', label: 'Acme', widget: 'acme.prototype' })?.widget, null);
    assert.equal(parseQuotaTabMeta({ id: 'acme', label: 'Acme', widget: 'models.quota_pill' })?.widget, null);
    assert.equal(parseQuotaTabMeta({ id: 'acme', label: 'Acme', widget: 'models.quota_detail' })?.widget, null);
    assert.equal(parseQuotaTabMeta({ id: 'acme', label: 'Acme', widget: 'https://evil.example/x.js' })?.widget, null);

    // Unlabeled shared-slot tab defaults to sort_order=0, never merges into same-provider ProviderQuotaReport,
    // and provider meta.quota_tab.{id,label,sort_order,widget} is honored.
    const mkProv = (id: string, name: string, sortOrder: number, extraMeta: Record<string, unknown> = {}, buckets?: unknown[]) => ({
      bucket_key: `${id}:provider:quota`,
      provider: id,
      surface: 'provider',
      bucket_id: 'quota',
      display_name: name,
      pool_kind: 'account',
      updated_ms: NOW,
      meta: {
        provider_quota: {
          schema_version: 1,
          provider_id: id,
          display_name: name,
          sort_order: sortOrder,
          status: 'ok',
          checked_at_ms: NOW,
          buckets: buckets ?? [{ id: 's', label: 'Session', kind: 'percent_used', quoted_value: '10% used', used_fraction: 0.1 }],
        },
        ...extraMeta,
      },
    });
    const mkSlot = (key: string, provider: string, extraMeta: Record<string, unknown> = {}) => ({
      bucket_key: key,
      provider,
      surface: 'shared',
      bucket_id: key.replace(/^slot:/, ''),
      display_name: key,
      pool_kind: 'slot',
      sharing_scope: 'shared_pool',
      updated_ms: NOW,
      meta: { poolKind: 'slot', ...extraMeta },
    });

    const unlabeledSnap = evaluateQuotaRisk({
      profiles: [
        mkProv('alpha', 'Alpha', 100),
        mkProv('beta', 'Beta Raw', 110, { quota_tab: { id: 'beta-custom', label: 'Beta Pro', sort_order: 50, widget: 'beta.quota_tab' } }, [
          { id: 'b1', group: 'Fast', label: 'Flash RPM', kind: 'rate_limit', quoted_value: '90 left' },
          { id: 'b2', group: 'Heavy', label: 'Ultra TPM', kind: 'rate_limit', quoted_value: '40 left' },
        ]),
        mkSlot('slot:s1', 'alpha', {
          dial: { source: 'dial-pool', value: 10, cap: 100, unit: 'tok/s', label: 'In', window: '5m', tsMs: NOW },
        }),
      ],
    }, { nowMs: NOW });

    const unlabeledTabs = projectQuotaProviderTabs(unlabeledSnap);
    assert.deepEqual(
      unlabeledTabs.map((t) => ({ id: t.id, label: t.label, sortOrder: t.sortOrder, kind: t.kind })),
      [
        { id: 'slots', label: 'Slots', sortOrder: 0, kind: 'shared-slot' },
        { id: 'beta-custom', label: 'Beta Pro', sortOrder: 50, kind: 'provider' },
        { id: 'alpha', label: 'Alpha', sortOrder: 100, kind: 'provider' },
      ],
    );
    // Explicit shared meta.quota_tab.id merges slot bucket into that provider tab.
    const mergedSnap = evaluateQuotaRisk({
      profiles: [
        mkProv('alpha', 'Alpha', 100, { quota_tab: { id: 'alpha-all', label: 'Alpha Unified', sort_order: 20 } }),
        mkSlot('slot:a1', 'alpha', { quota_tab: { id: 'alpha-all', label: 'Alpha Unified', sort_order: 20 } }),
      ],
    }, { nowMs: NOW });
    const mergedTabs = projectQuotaProviderTabs(mergedSnap);
    assert.equal(mergedTabs.length, 1);
    assert.equal(mergedTabs[0]!.id, 'alpha-all');
    assert.deepEqual(mergedTabs[0]!.slotBucketKeys, ['slot:a1']);
    assert.ok(mergedTabs[0]!.card !== null);

    // dialSource takes precedence over hasSharedSlotDefault (matches tab id or slot bucket dial.source).
    const dialProvSnap = evaluateQuotaRisk({
      profiles: [
        mkProv('alpha', 'Alpha', 100),
        mkSlot('slot:p1', 'alpha', { quota_tab: { id: 'pool-a', label: 'Pool A', sort_order: 10 } }),
        mkSlot('slot:p2', 'alpha', {
          quota_tab: { id: 'pool-b', label: 'Pool B', sort_order: 200 },
          dial: { source: 'dial-b', value: 20, cap: 100, unit: 'tok/s', label: 'In', window: '5m', tsMs: NOW },
        }),
      ],
      routing: { quotaDial: 'dial-b' },
    }, { nowMs: NOW });
    const dialTabs = projectQuotaProviderTabs(dialProvSnap);
    assert.equal(dialProvSnap.pill.dialSource, 'dial-b');
    assert.equal(resolveActiveQuotaTab(dialTabs, '', dialProvSnap)?.id, 'pool-b');
    assert.equal(resolveActiveQuotaTab(dialTabs, 'slots', dialProvSnap)?.id, 'pool-a');
    assert.equal(resolveActiveQuotaTab(dialTabs, 'models', dialProvSnap)?.id, 'pool-a');
    const dialByIdSnap = { ...dialProvSnap, pill: { ...dialProvSnap.pill, dialSource: 'alpha' } };
    assert.equal(resolveActiveQuotaTab(dialTabs, '', dialByIdSnap)?.id, 'alpha');
    // No slots -> tab=slots and legacy map to first tab.
    const noSlotSnap = evaluateQuotaRisk({ profiles: [mkProv('gamma', 'Gamma', 30), mkProv('alpha', 'Alpha', 10)] }, { nowMs: NOW });
    const noSlotTabs = projectQuotaProviderTabs(noSlotSnap);
    assert.equal(resolveActiveQuotaTab(noSlotTabs, 'slots', noSlotSnap)?.id, 'alpha');
    assert.equal(resolveActiveQuotaTab(noSlotTabs, 'guardrails', noSlotSnap)?.id, 'alpha');

    // Per-tab narrowBuckets filters buckets & groups inside a provider card; search uses meta.quota_tab.id.
    const cards = projectProviderQuotaCards(unlabeledSnap);
    const narrowed = filterProviderQuotaCards(cards, 'flash', { narrowBuckets: true });
    assert.equal(narrowed.length, 1);
    assert.deepEqual(narrowed[0]!.buckets.map((b) => b.id), ['b1']);
    assert.deepEqual(narrowed[0]!.groups.map((g) => g.label), ['Fast']);
    let jumped = '';
    const sItems = search(unlabeledSnap, null, (tid) => { jumped = tid; });
    sItems.find((i) => i.id === 'quota:provider:beta')?.onSelect?.();
    assert.equal(jumped, 'beta-custom');

    // disabledPlugins + lazy ensurePlugin + override (no duplicate) + proto slot rejection + mount error/fallback.
    const fakeState = {
      sync: signal({ phase: 'live' as const, storeId: 'default' }),
      query: () => signal({ items: [], completeness: 'complete' as const }),
      queryTable: () => signal({ items: [], completeness: 'complete' as const }),
      mutate: async () => ({ ok: true }),
      local: <T,>(_s: string, _k: string, fb: T) => signal(fb),
    };
    const fakeTheme = signal({
      id: 'default', scheme: 'dark' as const, contrast: 'normal' as const,
      density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false,
    });
    const reg = createWidgetRegistry({ state: fakeState as never, theme: fakeTheme, allowFirstParty: true });
    // Overrides alpha without duplicating; derives id from plugin prefix on bare `models.quota.tab`.
    reg.register({
      schemaVersion: 1, kind: 'alpha.quota_tab', title: 'Alpha Widget', mode: 'module',
      slot: 'models.quota.tab', order: 10, capabilities: { capabilities: ['ui.read'], reads: [], writes: [] },
    }, { trust: 'first-party', factory: () => {} });
    // Invalid proto slot suffix is rejected (must not fall back to plugin prefix).
    reg.register({
      schemaVersion: 1, kind: 'sneaky.quota_tab', title: 'Sneaky', mode: 'module',
      slot: 'models.quota.tab:__proto__', order: 5, capabilities: { capabilities: ['ui.read'], reads: [], writes: [] },
    }, { trust: 'first-party', factory: () => {} });
    // Failing widget for error-state verification.
    let failBoom = true;
    reg.register({
      schemaVersion: 1, kind: 'boom.quota_tab', title: 'Boom', mode: 'module',
      slot: 'models.quota.tab:boom', order: 90, capabilities: { capabilities: ['ui.read'], reads: [], writes: [] },
    }, { trust: 'first-party', factory: () => { if (failBoom) throw new Error('mount exploded'); } });

    const disabled = signal<readonly string[]>(['alpha', 'boom']);
    const ensured: string[] = [];
    let registerBetaOnEnsure = false;
    const host = {
      disabledPlugins: disabled,
      ensurePlugin: async (name: string) => {
        ensured.push(name);
        if (name === 'beta' && registerBetaOnEnsure) {
          reg.register({
            schemaVersion: 1, kind: 'beta.quota_tab', title: 'Beta', mode: 'module',
            slot: 'models.quota.tab:beta-custom', order: 50, capabilities: { capabilities: ['ui.read'], reads: [], writes: [] },
          }, { trust: 'first-party', factory: () => {} });
          return true;
        }
        return false;
      },
    };
    assert.equal(hasRegisteredQuotaTabs(reg, host), false, 'disabled + proto-slot widgets ignored');
    const gatedTabs = projectQuotaProviderTabs(unlabeledSnap, reg, host);
    assert.deepEqual(ensured, [], 'projecting tabs must never call ensurePlugin');
    assert.equal(gatedTabs.some((t) => t.id === 'sneaky' || t.id === 'boom'), false);
    assert.equal(gatedTabs.find((t) => t.id === 'alpha')?.kind, 'provider', 'disabled widget leaves data-driven tab');
    assert.equal(gatedTabs.find((t) => t.id === 'beta-custom')?.widgetKind, 'beta.quota_tab', 'lazy widget recorded');

    // Minimal fake DOM element for syncWidgetTab lifecycle assertions.
    const mkNode = (): HTMLElement => {
      const attrs = new Map<string, string>();
      const kids: unknown[] = [];
      const n: Record<string, unknown> = {
        hidden: true,
        dataset: {} as Record<string, string>,
        get childElementCount() { return kids.length; },
        setAttribute: (k: string, v: string) => { attrs.set(k, v); },
        getAttribute: (k: string) => attrs.get(k) ?? null,
        removeAttribute: (k: string) => { attrs.delete(k); },
        replaceChildren: (...xs: unknown[]) => { kids.length = 0; kids.push(...xs); },
      };
      n['ownerDocument'] = { createElement: () => mkNode() };
      return n as unknown as HTMLElement;
    };
    const wrap = mkNode();
    const betaTab = gatedTabs.find((t) => t.id === 'beta-custom')!;
    // Disabled plugin is never passed to ensurePlugin.
    disabled.value = ['alpha', 'boom', 'beta'];
    assert.equal(syncWidgetTab(wrap, reg, betaTab, { window: '5m', query: '', readOnly: false, host }), 'fallback');
    assert.deepEqual(ensured, []);

    // Enabled but uninstalled lazy widget calls ensurePlugin once, then caches fallback.
    disabled.value = [];
    let stateChanges = 0;
    assert.equal(syncWidgetTab(wrap, reg, betaTab, { window: '5m', query: '', readOnly: false, host, onStateChange: () => { stateChanges += 1; } }), 'loading');
    await new Promise((r) => setTimeout(r, 10));
    assert.deepEqual(ensured, ['beta']);
    assert.equal(stateChanges, 1);
    assert.equal(syncWidgetTab(wrap, reg, betaTab, { window: '5m', query: '', readOnly: false, host }), 'fallback');
    assert.deepEqual(ensured, ['beta'], 'cached fallback must not re-call ensurePlugin on tick');

    // Reset + retry when plugin registers mounts cleanly.
    registerBetaOnEnsure = true;
    assert.equal(resetFailedWidgetTab(wrap), true);
    assert.equal(syncWidgetTab(wrap, reg, betaTab, { window: '5m', query: '', readOnly: true, host }), 'loading');
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(syncWidgetTab(wrap, reg, betaTab, { window: '1h', query: 'x', readOnly: true, host }), 'active');

    // Async mount rejection reports 'error' (never silently blank) and recovers after resetFailedWidgetTab.
    const allTabs = projectQuotaProviderTabs(unlabeledSnap, reg, host);
    assert.equal(allTabs.filter((t) => t.id === 'alpha').length, 1, 'widget overrides alpha without duplicating');
    assert.equal(allTabs.find((t) => t.id === 'alpha')?.kind, 'widget');
    const boomTab = allTabs.find((t) => t.id === 'boom')!;
    stateChanges = 0;
    assert.equal(syncWidgetTab(wrap, reg, boomTab, { window: '5m', query: '', readOnly: false, host, onStateChange: () => { stateChanges += 1; } }), 'loading');
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(stateChanges, 1);
    assert.equal(syncWidgetTab(wrap, reg, boomTab, { window: '5m', query: '', readOnly: false, host }), 'error');
    failBoom = false;
    assert.equal(resetFailedWidgetTab(wrap), true);
    syncWidgetTab(wrap, reg, boomTab, { window: '5m', query: '', readOnly: false, host });
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(syncWidgetTab(wrap, reg, boomTab, { window: '5m', query: '', readOnly: false, host }), 'active');
    unmountWidgetTab(wrap);

    // registerWidgets(registry, host) forwards disabledPlugins and ensurePlugin to view.setTabRegistry.
    const idxMod = await import('../index.ts');
    const reg2 = createWidgetRegistry({ state: fakeState as never, theme: fakeTheme, allowFirstParty: true });
    const ac = new AbortController();
    idxMod.registerWidgets(reg2, { signal: ac.signal, disabledPlugins: disabled, ensurePlugin: host.ensurePlugin });
    let capturedHost: { disabledPlugins?: unknown; ensurePlugin?: unknown } | undefined;
    const fakeView = {
      dataset: {},
      applyRoute() {},
      addEventListener() {},
      setTabRegistry(_r: unknown, h: { disabledPlugins?: unknown; ensurePlugin?: unknown }) { capturedHost = h; },
    };
    const root2 = mkNode();
    (root2 as unknown as { ownerDocument: unknown; closest: () => null }).ownerDocument = { createElement: () => fakeView };
    (root2 as unknown as { closest: () => null }).closest = () => null;
    const mv = await reg2.mount({ kind: 'models.quota', paneId: 'fw-host', root: root2, params: { view: 'quota' }, signal: ac.signal });
    assert.equal(capturedHost?.disabledPlugins, disabled);
    assert.equal(capturedHost?.ensurePlugin, host.ensurePlugin);
    mv.unmount();
    ac.abort();
  });
});
