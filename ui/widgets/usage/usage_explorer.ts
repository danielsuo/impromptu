import {
  createBadge,
  createButton,
  createField,
  createFilterBar,
  createStateCard,
  createTable,
  createTabs,
  createTimeseriesChart,
  evaluateFilterAst,
  formatFreshnessAge,
  niceAxisMax,
  parseFilterQuery,
  registerPureComponents,
  resolveQuotaRegime,
  syncSelectValue,
  type FilterAst,
  type FilterFacetDef,
  type TableColumn,
  type TimeseriesSeries,
} from '@imp/components';
import {
  renderSlotPoolView,
  selectSlotPoolsAndGuardrails,
  updateSlotPoolGuardrailInPlace,
  updateSlotPoolTelemetryInPlace,
  type SlotPoolViewCallbacks,
} from './slot_pool_view';
import { formatPtTime, renderPoolViews } from './pool_views';
import { computeGuardrailSummary, dangerStateInfo } from './regime';
import { ensureUsageQuotaStyles } from './styles';
import type {
  AgentSeriesItem,
  BreakdownTableRow,
  CatalogModelItem,
  EndpointRollupItem,
  GroupedSeriesItem,
  GuardrailBoundsInfo,
  GuardrailPoint,
  SlotPoolIntervalId,
  QuotaBucketItem,
  QuotaHistoryPayload,
  QuotaSampleItem,
  SlotEndpointRow,
  SlotEndpointTotals,
  SlotLatencySummary,
  SlotRollupItem,
  SlotTelemetryInfo,
  SlotTelemetryPoint,
  SlotTelemetryWindow,
  SourceLinkItem,
  TraceBucketPoint,
  UsageExplorerMode,
  UsageExplorerState,
  UsageGroupBy,
  UsageMetricId,
  UsageModelBreakdownRow,
  UsageQuotaHostAdapter,
  UsageSummaryEntityRow,
  UsageTimeWindow,
  UsageWindowCounts,
} from './types';

const VALID_MODES = new Set<UsageExplorerMode>(['explore', 'slots', 'pools', 'guardrails']);
const VALID_TW = new Set<UsageTimeWindow>(['15m', '1h', '6h', '20h', '24h', 'all']);
const VALID_SLOT_POOL_WINS = new Set<SlotPoolIntervalId>(['5m', '1h', '6h', '24h', '7d', 'peak_hour']);

function mapTwToSlotPoolInterval(tw: UsageTimeWindow): SlotPoolIntervalId {
  if (tw === '15m') return '5m';
  if (tw === '1h') return '1h';
  if (tw === '6h') return '6h';
  return '24h';
}
const VALID_METRICS = new Set<UsageMetricId>([
  'requests',
  'rpm',
  'qps',
  'tokens_all',
  'tokens_uncached',
  'tokens_cached',
  'tokens_out',
  'tokens_thought',
  'tok_per_s',
  'cache_hit_pct',
  'quota_remaining_pct',
  'error_429_pct',
  'latency_p95_ms',
]);
const VALID_GROUPS = new Set<UsageGroupBy>([
  'model',
  'agent',
  'source',
  'pool',
  'endpoint',
  'token_type',
  'total',
  'mine_vs_all',
]);

const SERIES_PALETTE = [
  'var(--accent)',
  'var(--working)',
  'var(--waiting)',
  'var(--bad)',
  'oklch(0.65 0.14 295)',
  'oklch(0.66 0.14 195)',
  'oklch(0.68 0.15 35)',
  'oklch(0.62 0.12 245)',
  'var(--muted)',
];

const METRIC_META: Record<
  UsageMetricId,
  { label: string; unit: string; isPct?: boolean }
> = {
  requests: { label: 'Requests', unit: 'req' },
  rpm: { label: 'RPM', unit: 'req/m' },
  qps: { label: 'QPS', unit: 'QPS' },
  tokens_all: { label: 'Tokens (All)', unit: 'tok' },
  tokens_uncached: { label: 'Tokens (Uncached In)', unit: 'tok' },
  tokens_cached: { label: 'Tokens (Cached In)', unit: 'tok' },
  tokens_out: { label: 'Tokens (Output)', unit: 'tok' },
  tokens_thought: { label: 'Tokens (Thought)', unit: 'tok' },
  tok_per_s: { label: 'Throughput', unit: 'tok/s' },
  cache_hit_pct: { label: 'Cache Hit %', unit: '%', isPct: true },
  quota_remaining_pct: { label: 'Quota Remaining %', unit: '%', isPct: true },
  error_429_pct: { label: '429 / Error %', unit: '%', isPct: true },
  latency_p95_ms: { label: 'Latency p95', unit: 'ms' },
};

const GROUP_OPTIONS: Array<{ id: UsageGroupBy; label: string }> = [
  { id: 'model', label: 'By Model' },
  { id: 'agent', label: 'By Agent' },
  { id: 'source', label: 'By Source' },
  { id: 'pool', label: 'By Pool / Slot' },
  { id: 'endpoint', label: 'By Endpoint' },
  { id: 'token_type', label: 'By Token Type' },
  { id: 'total', label: 'Total' },
  { id: 'mine_vs_all', label: 'Mine vs All Users (1h)' },
];

const SOURCE_LABELS: Record<string, string> = {
  impromptu: 'Impromptu',
  gemini_cli: 'Gemini CLI',
  claude_code: 'Claude Code',
  codex: 'Codex CLI',
  collector_1m: 'Collector (1m)',
};

function formatSourceLabel(raw: string): string {
  const k = raw.trim().toLowerCase();
  if (!k) return 'unknown';
  if (SOURCE_LABELS[k]) return SOURCE_LABELS[k];
  return k
    .split(/[_-]+/)
    .filter(Boolean)
    .map((part) => (part === 'cli' || part === 'ide' ? part.toUpperCase() : part[0].toUpperCase() + part.slice(1)))
    .join(' ');
}

const TW_OPTIONS: Array<{ id: UsageTimeWindow; label: string }> = [
  { id: '15m', label: '15m' },
  { id: '1h', label: '1h' },
  { id: '6h', label: '6h' },
  { id: '20h', label: '20h' },
  { id: '24h', label: '24h' },
  { id: 'all', label: 'All' },
];

function asNum(v: unknown, fb = 0): number {
  const n = Number(v);
  return Number.isFinite(n) ? n : fb;
}

function asOptNum(v: unknown): number | null {
  if (v == null || v === '') return null;
  const n = Number(v);
  return Number.isFinite(n) ? n : null;
}

function asStr(v: unknown, fb = ''): string {
  return typeof v === 'string' ? v : v == null ? fb : String(v);
}

function asArr(v: unknown): Array<Record<string, unknown>> {
  return Array.isArray(v) ? (v as Array<Record<string, unknown>>) : [];
}

function normSourceLinks(raw: unknown): SourceLinkItem[] {
  return asArr(raw)
    .filter((r) => r.active !== false && asStr(r.status).toLowerCase() !== 'inactive')
    .map((r) => ({
      kind: asStr(r.kind),
      label: asStr(r.label || r.target),
      target: asStr(r.target || r.label),
      url: asStr(r.url) || undefined,
      path: asStr(r.path) || undefined,
      detail: asStr(r.detail) || undefined,
      surface: asStr(r.surface) || undefined,
      primary: Boolean(r.primary),
    }));
}

function normOptStrArray(raw: unknown): string[] | undefined {
  if (!Array.isArray(raw)) return undefined;
  return raw.map((x) => asStr(x)).filter(Boolean);
}

function normBySourceMap(raw: unknown): Record<string, UsageSummaryEntityRow> | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined;
  const out: Record<string, UsageSummaryEntityRow> = {};
  for (const [k, v] of Object.entries(raw as Record<string, unknown>)) {
    if (typeof v === 'number' && Number.isFinite(v)) {
      out[k] = {
        key: k,
        requests: v,
        rpm: 0,
        tokensIn: 0,
        uncachedInputTokens: 0,
        tokensCached: 0,
        tokensOut: 0,
        tokensThought: 0,
        totalTokens: 0,
        errors429: 0,
        latencyP50Ms: null,
        latencyP95Ms: null,
        latencyP99Ms: null,
        sharePct: 0,
      };
    } else if (v && typeof v === 'object') {
      const r = v as Record<string, unknown>;
      const tokensIn = asNum(r.tokens_in ?? r.tokensIn);
      const tokensCached = asNum(r.tokens_cached ?? r.tokensCached);
      const tokensOut = asNum(r.tokens_out ?? r.tokensOut);
      const tokensThought = asNum(r.tokens_thought ?? r.tokensThought);
      out[k] = {
        key: asStr(r.key || k),
        requests: asNum(r.requests ?? r.reqs),
        rpm: asNum(r.rpm),
        tokensIn,
        uncachedInputTokens: asNum(
          r.uncached_input_tokens ?? r.uncachedInputTokens ?? Math.max(0, tokensIn - tokensCached),
        ),
        tokensCached,
        tokensOut,
        tokensThought,
        totalTokens: asNum(r.total_tokens ?? r.totalTokens ?? tokensIn + tokensOut + tokensThought),
        errors429: asNum(r.errors_429 ?? r.errors429),
        latencyP50Ms: asOptNum(r.latency_p50_ms ?? r.latencyP50Ms),
        latencyP95Ms: asOptNum(r.latency_p95_ms ?? r.latencyP95Ms),
        latencyP99Ms: asOptNum(r.latency_p99_ms ?? r.latencyP99Ms),
        sharePct: asNum(r.share_pct ?? r.sharePct),
      };
    }
  }
  return Object.keys(out).length ? out : undefined;
}

function floorMinute(v: number | null | undefined): number | null {
  return v != null && Number.isFinite(v) ? Math.floor(v / 60_000) : null;
}

function normGuardrailBoundsForSig(
  gb: GuardrailBoundsInfo | null | undefined,
): Record<string, unknown> | null {
  if (!gb) return null;
  return { ...gb, updatedMs: floorMinute(gb.updatedMs) };
}

function normSlotRollupForSig(sr: SlotRollupItem): Record<string, unknown> {
  return {
    ...sr,
    guardrailBounds: normGuardrailBoundsForSig(sr.guardrailBounds),
    slotTelemetry: sr.slotTelemetry
      ? { ...sr.slotTelemetry, updatedMs: floorMinute(sr.slotTelemetry.updatedMs) }
      : null,
  };
}

function buildPayloadDataSig(norm: QuotaHistoryPayload): string {
  return JSON.stringify({
    ...norm,
    nowMs: 0,
    sinceMs: 0,
    untilMs: 0,
    quotaBuckets: norm.quotaBuckets.map((b) => ({
      ...b,
      etaToExhaustMs: floorMinute(b.etaToExhaustMs),
      resetTimeMs: floorMinute(b.resetTimeMs),
      guardrailBounds: normGuardrailBoundsForSig(b.guardrailBounds),
    })),
    slotRollups: norm.slotRollups.map(normSlotRollupForSig),
  });
}

function buildSlotPoolPayloadSig(norm: QuotaHistoryPayload): string {
  const slotPools = selectSlotPoolsAndGuardrails(norm.slotRollups);
  const slotIds = new Set(slotPools.map((s) => s.slotId));
  const bucketKeys = new Set(slotPools.map((s) => s.bucketKey).filter(Boolean));
  return JSON.stringify({
    window: norm.window,
    perSource24h: norm.perSource24h,
    slotRollups: slotPools.map(normSlotRollupForSig),
    models: norm.models.filter(
      (m) => (m.slotId && slotIds.has(m.slotId)) || (m.bucketKey && bucketKeys.has(m.bucketKey)),
    ),
    quotaBuckets: norm.quotaBuckets
      .filter((b) => b.guardrailBounds != null || bucketKeys.has(b.bucketKey))
      .map((b) => ({
        bucketKey: b.bucketKey,
        status: b.scope,
        activeAgents: b.activeAgents,
        guardrailBounds: normGuardrailBoundsForSig(b.guardrailBounds),
      })),
  });
}

function normGuardrailBounds(raw: unknown): GuardrailBoundsInfo | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const bRaw =
    r.bounds && typeof r.bounds === 'object'
      ? (r.bounds as Record<string, unknown>)
      : null;
  const bounds = bRaw
    ? {
        maxQps: asNum(bRaw.max_qps ?? bRaw.maxQps),
        maxQpsShare: asNum(bRaw.max_qps_share ?? bRaw.maxQpsShare),
        maxInputTps: asNum(bRaw.max_input_tps ?? bRaw.maxInputTps),
        maxInputTpsShare: asNum(bRaw.max_input_tps_share ?? bRaw.maxInputTpsShare),
        maxOutputTps: asNum(bRaw.max_output_tps ?? bRaw.maxOutputTps),
        maxOutputTpsShare: asNum(bRaw.max_output_tps_share ?? bRaw.maxOutputTpsShare),
        minUserRequestsInWindow: asNum(
          bRaw.min_user_requests_in_window ?? bRaw.minUserRequestsInWindow,
        ),
        windowSeconds: asNum(bRaw.window_seconds ?? bRaw.windowSeconds ?? r.window_seconds, 300),
        clampHours: asOptNum(bRaw.clamp_hours ?? bRaw.clampHours),
        overloadErrorRateThreshold: asOptNum(
          bRaw.overload_error_rate_threshold ?? bRaw.overloadErrorRateThreshold,
        ),
        requireEndpointOverload:
          typeof (bRaw.require_endpoint_overload ?? bRaw.requireEndpointOverload) === 'boolean'
            ? Boolean(bRaw.require_endpoint_overload ?? bRaw.requireEndpointOverload)
            : undefined,
      }
    : null;

  const fRaw =
    r.frequency_24h && typeof r.frequency_24h === 'object'
      ? (r.frequency_24h as Record<string, unknown>)
      : r.frequency24h && typeof r.frequency24h === 'object'
        ? (r.frequency24h as Record<string, unknown>)
        : null;
  const frequency24h = fRaw
    ? {
        overloadedBuckets: asNum(
          fRaw.overloaded_windows ?? fRaw.overloaded_buckets ?? fRaw.overloadedBuckets,
        ),
        aboveFloorBuckets: asNum(
          fRaw.above_floor_windows ?? fRaw.above_floor_buckets ?? fRaw.aboveFloorBuckets,
        ),
        aboveShareBuckets: asNum(
          fRaw.above_share_windows ?? fRaw.above_share_buckets ?? fRaw.aboveShareBuckets,
        ),
        overBothDimBuckets: asNum(
          fRaw.above_both_windows ?? fRaw.over_both_dim_buckets ?? fRaw.overBothDimBuckets,
        ),
        trippedBuckets: asNum(
          fRaw.tripped_windows ?? fRaw.tripped_buckets ?? fRaw.trippedBuckets,
        ),
        totalBuckets: asNum(fRaw.window_count ?? fRaw.total_buckets ?? fRaw.totalBuckets),
      }
    : null;

  const normGuardrailPoint = (pt: Record<string, unknown>): GuardrailPoint => ({
    tsMs: asNum(pt.ts_ms ?? pt.tsMs),
    mineRequests: asNum(pt.mine_requests ?? pt.mineRequests),
    mineQps: asNum(pt.mine_qps ?? pt.mineQps),
    mineInputTps: asNum(pt.mine_input_tps ?? pt.mineInputTps),
    mineUncachedInputTps: asOptNum(pt.mine_uncached_input_tps ?? pt.mineUncachedInputTps),
    mineOutputTps: asNum(pt.mine_output_tps ?? pt.mineOutputTps),
    endpointQps: asNum(pt.endpoint_qps ?? pt.endpointQps),
    endpointInputTps: asNum(pt.endpoint_input_tps ?? pt.endpointInputTps),
    endpointUncachedInputTps: asOptNum(
      pt.endpoint_uncached_input_tps ?? pt.endpointUncachedInputTps,
    ),
    endpointOutputTps: asNum(pt.endpoint_output_tps ?? pt.endpointOutputTps),
    qpsShare: asNum(pt.qps_share ?? pt.qpsShare),
    inputTpsShare: asNum(pt.input_tps_share ?? pt.inputTpsShare),
    outputTpsShare: asNum(pt.output_tps_share ?? pt.outputTpsShare),
    endpointOverloaded: Boolean(pt.endpoint_overloaded ?? pt.endpointOverloaded),
    volumeFloorMet: Boolean(pt.volume_floor_met ?? pt.volumeFloorMet),
    wouldTrigger: Boolean(pt.would_trigger ?? pt.wouldTrigger),
    overloadErrorPct: asNum(
      pt.overload_error_pct ?? pt.overloadErrorPct ?? asNum(pt.overload_error_rate) * 100,
    ),
  });

  const series24h: GuardrailPoint[] = asArr(r.series_24h ?? r.series24h).map(normGuardrailPoint);
  const latest =
    r.latest && typeof r.latest === 'object'
      ? normGuardrailPoint(r.latest as Record<string, unknown>)
      : null;

  return {
    status: asStr(r.status),
    statusDetail: asStr(r.status_detail ?? r.statusDetail),
    userSource: asStr(r.user_source ?? r.userSource),
    userSourceLabel: asStr(r.user_source_label ?? r.userSourceLabel ?? r.user_source),
    endpointSource: asStr(r.endpoint_source ?? r.endpointSource),
    endpointSourceLabel: asStr(
      r.endpoint_source_label ?? r.endpointSourceLabel ?? r.endpoint_source,
    ),
    agentScopeNote: asStr(r.agent_scope_note ?? r.agentScopeNote) || undefined,
    endpointKey: asStr(r.endpoint ?? r.endpointKey),
    endpointDisplay: asStr(r.endpoint_display ?? r.endpointDisplay) || undefined,
    slotId: asStr(r.slot_id ?? r.slotId),
    updatedMs: asOptNum(r.updated_ms ?? r.updatedMs),
    bounds,
    frequency24h,
    latest,
    series24h,
    sourceLinks: normSourceLinks(r.source_links ?? r.sourceLinks),
  };
}

function normSlotTelemetryWindow(raw: unknown): SlotTelemetryWindow {
  const r = (raw && typeof raw === 'object' ? raw : {}) as Record<string, unknown>;
  const u = (r.user && typeof r.user === 'object' ? r.user : {}) as Record<string, unknown>;
  const fs = (r.fair_share ?? r.fairShare) as Record<string, unknown> | undefined;
  const fso = fs && typeof fs === 'object' ? fs : {};
  const p = (r.pool && typeof r.pool === 'object' ? r.pool : {}) as Record<string, unknown>;
  return {
    tsMs: asOptNum(r.ts_ms ?? r.tsMs),
    userObservedHours: asOptNum(r.user_observed_hours ?? r.userObservedHours) ?? undefined,
    poolObservedHours: asOptNum(r.pool_observed_hours ?? r.poolObservedHours) ?? undefined,
    poolInObservedHours: asOptNum(r.pool_in_observed_hours ?? r.poolInObservedHours) ?? undefined,
    poolOutObservedHours: asOptNum(r.pool_out_observed_hours ?? r.poolOutObservedHours) ?? undefined,
    poolThinkObservedHours: asOptNum(r.pool_think_observed_hours ?? r.poolThinkObservedHours) ?? undefined,
    poolDeniedObservedHours: asOptNum(r.pool_denied_observed_hours ?? r.poolDeniedObservedHours) ?? undefined,
    poolSmearedObservedHours: asOptNum(r.pool_smeared_observed_hours ?? r.poolSmearedObservedHours) ?? undefined,
    poolAdmittedObservedHours: asOptNum(r.pool_admitted_observed_hours ?? r.poolAdmittedObservedHours) ?? undefined,
    poolComputeObservedHours: asOptNum(r.pool_compute_observed_hours ?? r.poolComputeObservedHours) ?? undefined,
    poolBackendGenObservedHours: asOptNum(r.pool_backend_gen_observed_hours ?? r.poolBackendGenObservedHours) ?? undefined,
    poolGatewayGenObservedHours: asOptNum(r.pool_gateway_gen_observed_hours ?? r.poolGatewayGenObservedHours) ?? undefined,
    totalHours: asOptNum(r.total_hours ?? r.totalHours) ?? undefined,
    user: {
      requests: asNum(u.requests),
      errors429: asNum(u.errors_429 ?? u.errors429),
      tokensIn: asNum(u.tokens_in ?? u.tokensIn),
      tokensCached: asNum(u.tokens_cached ?? u.tokensCached),
      tokensOut: asNum(u.tokens_out ?? u.tokensOut),
      tokensThought: asNum(u.tokens_thought ?? u.tokensThought),
      totalTokens: asNum(u.total_tokens ?? u.totalTokens),
      cacheHitPct: asOptNum(u.cache_hit_pct ?? u.cacheHitPct),
      deniedPct: asOptNum(u.denied_pct ?? u.deniedPct),
    },
    fairShare: {
      requests: asNum(fso.requests),
      denied429: asNum(fso.denied_429 ?? fso.denied429),
      tokensIn: asNum(fso.tokens_in ?? fso.tokensIn),
      tokensOut: asNum(fso.tokens_out ?? fso.tokensOut),
      tokensThought: asNum(fso.tokens_thought ?? fso.tokensThought),
      totalTokens: asNum(fso.total_tokens ?? fso.totalTokens),
    },
    pool: {
      requests: asNum(p.requests),
      denied429: asNum(p.denied_429 ?? p.denied429),
      tokensIn: asNum(p.tokens_in ?? p.tokensIn),
      tokensOut: asNum(p.tokens_out ?? p.tokensOut),
      tokensThought: asNum(p.tokens_thought ?? p.tokensThought),
      totalTokens: asNum(p.total_tokens ?? p.totalTokens),
      cacheHitPct: asOptNum(p.cache_hit_pct ?? p.cacheHitPct),
      deniedPct: asOptNum(p.denied_pct ?? p.deniedPct),
      smearedComputeUnits: asNum(p.smeared_compute_units ?? p.smearedComputeUnits),
      admittedComputeUnits: asNum(p.admitted_compute_units ?? p.admittedComputeUnits),
      backendGeneratedTokens: asNum(p.backend_generated_tokens ?? p.backendGeneratedTokens),
      gatewayGeneratedTokens: asNum(p.gateway_generated_tokens ?? p.gatewayGeneratedTokens),
      ttftP50Ms: asOptNum(p.ttft_p50_ms ?? p.ttftP50Ms),
      ttftMeanMs: asOptNum(p.ttft_mean_ms ?? p.ttftMeanMs),
      decodeSlotUtilPct: asOptNum(p.decode_slot_util_pct ?? p.decodeSlotUtilPct),
    },
  };
}

function normSlotTelemetry(raw: unknown): SlotTelemetryInfo | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const wins = (r.windows && typeof r.windows === 'object' ? r.windows : {}) as Record<string, unknown>;
  const lbls = (r.labels && typeof r.labels === 'object' ? r.labels : {}) as Record<string, unknown>;
  const series7d: SlotTelemetryPoint[] = asArr(r.series_7d ?? r.series7d).map((pt) => ({
    tsMs: asNum(pt.ts_ms ?? pt.tsMs),
    userRequests: asOptNum(pt.user_requests ?? pt.userRequests),
    userErrors429: asOptNum(pt.user_errors_429 ?? pt.userErrors429),
    userTokensIn: asOptNum(pt.user_tokens_in ?? pt.userTokensIn),
    userTokensCached: asOptNum(pt.user_tokens_cached ?? pt.userTokensCached),
    userTokensOut: asOptNum(pt.user_tokens_out ?? pt.userTokensOut),
    userTokensThought: asOptNum(pt.user_tokens_thought ?? pt.userTokensThought),
    userTotalTokens: asOptNum(pt.user_total_tokens ?? pt.userTotalTokens),
    userCacheHitPct: asOptNum(pt.user_cache_hit_pct ?? pt.userCacheHitPct),
    poolRequests: asOptNum(pt.pool_requests ?? pt.poolRequests),
    poolDenied429: asOptNum(pt.pool_denied_429 ?? pt.poolDenied429),
    poolTokensIn: asOptNum(pt.pool_tokens_in ?? pt.poolTokensIn),
    poolTokensOut: asOptNum(pt.pool_tokens_out ?? pt.poolTokensOut),
    poolTokensThought: asOptNum(pt.pool_tokens_thought ?? pt.poolTokensThought),
    poolTotalTokens: asOptNum(pt.pool_total_tokens ?? pt.poolTotalTokens),
    poolOrigPrefillTokens: asOptNum(pt.pool_orig_prefill_tokens ?? pt.poolOrigPrefillTokens),
    poolCacheHitTokens: asOptNum(pt.pool_cache_hit_tokens ?? pt.poolCacheHitTokens),
    poolCacheHitPct: asOptNum(pt.pool_cache_hit_pct ?? pt.poolCacheHitPct),
    poolSmearedComputeUnits: asOptNum(pt.pool_smeared_compute_units ?? pt.poolSmearedComputeUnits),
    poolAdmittedComputeUnits: asOptNum(pt.pool_admitted_compute_units ?? pt.poolAdmittedComputeUnits),
    poolBackendGeneratedTokens: asOptNum(pt.pool_backend_generated_tokens ?? pt.poolBackendGeneratedTokens),
    poolTtftP50Ms: asOptNum(pt.pool_ttft_p50_ms ?? pt.poolTtftP50Ms),
    poolTtftMeanMs: asOptNum(pt.pool_ttft_mean_ms ?? pt.poolTtftMeanMs),
    poolDecodeSlotUtilPct: asOptNum(pt.pool_decode_slot_util_pct ?? pt.poolDecodeSlotUtilPct),
  }));
  return {
    slotId: asStr(r.slot_id ?? r.slotId),
    label: asStr(r.label),
    servingPath: asStr(r.serving_path ?? r.servingPath),
    backingRecipe: asStr(r.backing_recipe ?? r.backingRecipe),
    quotaPolicy: asStr(r.quota_policy ?? r.quotaPolicy),
    fairShareFraction: asOptNum(r.fair_share_fraction ?? r.fairShareFraction) ?? 0.25,
    status: asStr(r.status),
    statusDetail: asStr(r.status_detail ?? r.statusDetail),
    denyReasons: Array.isArray(r.deny_reasons ?? r.denyReasons)
      ? ((r.deny_reasons ?? r.denyReasons) as unknown[]).map((x) => asStr(x)).filter(Boolean)
      : [],
    labels: {
      computeTitle: asStr(lbls.compute_title ?? lbls.computeTitle),
      computeKpiTitle: asStr(lbls.compute_kpi_title ?? lbls.computeKpiTitle),
      computeSub: asStr(lbls.compute_sub ?? lbls.computeSub),
      genParityTitle: asStr(lbls.gen_parity_title ?? lbls.genParityTitle),
      genParityKpiTitle: asStr(lbls.gen_parity_kpi_title ?? lbls.genParityKpiTitle),
      genParityPrimary: asStr(lbls.gen_parity_primary ?? lbls.genParityPrimary),
      genParitySecondary: asStr(lbls.gen_parity_secondary ?? lbls.genParitySecondary),
    },
    updatedMs: asOptNum(r.updated_ms ?? r.updatedMs),
    windows: {
      w1h: normSlotTelemetryWindow(wins.w1h),
      w6h: normSlotTelemetryWindow(wins.w6h),
      w24h: normSlotTelemetryWindow(wins.w24h),
      w7d: normSlotTelemetryWindow(wins.w7d),
      peakHour: normSlotTelemetryWindow(wins.peak_hour ?? wins.peakHour),
    },
    series7d,
  };
}

function normCounts(raw: unknown): UsageWindowCounts {
  const r = (raw && typeof raw === 'object' ? raw : {}) as Record<string, unknown>;
  const reqs = asNum(r.requests ?? r.reqs);
  const tokensIn = asNum(r.tokens_in ?? r.tokensIn);
  const tokensCached = asNum(r.tokens_cached ?? r.tokensCached);
  const uncachedInputTokens = asNum(
    r.uncached_input_tokens ??
      r.uncachedInputTokens ??
      r.non_cached_tokens ??
      Math.max(0, tokensIn - tokensCached),
  );
  const tokensOut = asNum(r.tokens_out ?? r.tokensOut);
  const tokensThought = asNum(r.tokens_thought ?? r.tokensThought);
  const totalTokens = asNum(
    r.total_tokens ?? r.totalTokens ?? tokensIn + tokensOut + tokensThought,
  );
  const cacheHitPct =
    asOptNum(r.cache_hit_pct ?? r.cacheHitPct) ??
    (tokensIn > 0 ? (tokensCached / tokensIn) * 100 : null);
  return {
    reqs,
    rpm: asNum(r.requests_per_min ?? r.rpm),
    tokensIn,
    uncachedInputTokens,
    tokensCached,
    tokensOut,
    tokensThought,
    totalTokens,
    errors429: asNum(r.errors_429 ?? r.errors429),
    cacheHitPct,
  };
}

function normTracePoint(raw: Record<string, unknown>): TraceBucketPoint {
  const tokensIn = asNum(raw.tokens_in ?? raw.tokensIn);
  const tokensCached = asNum(raw.tokens_cached ?? raw.tokensCached);
  const uncachedInputTokens = asNum(
    raw.uncached_input_tokens ?? raw.uncachedInputTokens ?? Math.max(0, tokensIn - tokensCached),
  );
  const tokensOut = asNum(raw.tokens_out ?? raw.tokensOut);
  const tokensThought = asNum(raw.tokens_thought ?? raw.tokensThought);
  const totalTokens = asNum(
    raw.total_tokens ?? raw.totalTokens ?? tokensIn + tokensOut + tokensThought,
  );
  const chr = asOptNum(raw.cache_hit_ratio ?? raw.cacheHitRatio);
  return {
    tsMs: asNum(raw.ts_ms ?? raw.tsMs),
    requests: asNum(raw.requests),
    requestsPerMin: asNum(raw.requests_per_min ?? raw.requestsPerMin),
    tokensIn,
    uncachedInputTokens,
    tokensCached,
    tokensOut,
    tokensThought,
    totalTokens,
    tokensPerMin: asNum(raw.tokens_per_min ?? raw.tokensPerMin),
    cacheHitRatio: chr,
    errors429: asNum(raw.errors_429 ?? raw.errors429),
    latencyP50Ms: asOptNum(raw.latency_p50_ms ?? raw.latencyP50Ms),
    latencyP95Ms: asOptNum(raw.latency_p95_ms ?? raw.latencyP95Ms),
    latencyP99Ms: asOptNum(raw.latency_p99_ms ?? raw.latencyP99Ms),
  };
}

export function normalizeQuotaHistoryPayload(
  histRaw: Record<string, unknown> | undefined,
  modelsRaw: Record<string, unknown> | undefined,
  tw: UsageTimeWindow,
): QuotaHistoryPayload {
  const h = histRaw || {};
  const m = modelsRaw || {};
  const us = (h.usage_summary && typeof h.usage_summary === 'object'
    ? h.usage_summary
    : {}) as Record<string, unknown>;

  const traceBuckets = asArr(h.trace_buckets).map(normTracePoint);
  const byAgentSeries: AgentSeriesItem[] = asArr(h.by_agent_series).map((a) => ({
    agent: asStr(a.agent),
    totalTokens: asNum(a.total_tokens),
    requests: asNum(a.requests),
    sharePct: asNum(a.share_of_total_tokens_pct),
    lastModel: asStr(a.last_model),
    isOthers: Boolean(a.is_others),
    points: asArr(a.points).map(normTracePoint),
  }));

  const groupedSeries: GroupedSeriesItem[] = asArr(h.grouped_series).map((g) => ({
    key: asStr(g.key),
    label: asStr(g.label || g.key),
    requests: asNum(g.requests),
    totalTokens: asNum(g.total_tokens),
    sharePct: asOptNum(g.share_of_total_tokens_pct) ?? undefined,
    isOthers: Boolean(g.is_others),
    points: asArr(g.points).map(normTracePoint),
  }));

  const normSummaryMap = (
    rawMap: unknown,
  ): Record<string, UsageSummaryEntityRow> => {
    const obj =
      rawMap && typeof rawMap === 'object'
        ? (rawMap as Record<string, Record<string, unknown>>)
        : {};
    const out: Record<string, UsageSummaryEntityRow> = {};
    for (const [key, val] of Object.entries(obj)) {
      const c = normCounts(val);
      out[key] = {
        key,
        requests: c.reqs,
        rpm: c.rpm,
        tokensIn: c.tokensIn,
        uncachedInputTokens: c.uncachedInputTokens,
        tokensCached: c.tokensCached,
        tokensOut: c.tokensOut,
        tokensThought: c.tokensThought,
        totalTokens: c.totalTokens,
        errors429: c.errors429,
        latencyP50Ms: asOptNum(val.latency_p50_ms),
        latencyP95Ms: asOptNum(val.latency_p95_ms),
        latencyP99Ms: asOptNum(val.latency_p99_ms),
        sharePct: asNum(val.share_of_total_tokens_pct),
      };
    }
    return out;
  };

  const perAgent = normSummaryMap(us.per_agent);
  const perSource = normSummaryMap(us.per_source);
  const hMus =
    h.mine_usage_summary && typeof h.mine_usage_summary === 'object'
      ? (h.mine_usage_summary as Record<string, unknown>)
      : null;
  const mMus =
    m.mine_usage_summary && typeof m.mine_usage_summary === 'object'
      ? (m.mine_usage_summary as Record<string, unknown>)
      : null;
  const mUs =
    m.usage_summary && typeof m.usage_summary === 'object'
      ? (m.usage_summary as Record<string, unknown>)
      : null;
  const perSource24h: Record<string, UsageSummaryEntityRow> = { ...perSource };
  for (const extraMap of [
    normSummaryMap(us.per_source_24h ?? us.perSource24h),
    normBySourceMap(hMus?.by_source ?? hMus?.bySource),
    normBySourceMap(mMus?.by_source ?? mMus?.bySource),
    normSummaryMap(mUs?.per_source_24h ?? mUs?.perSource24h ?? mUs?.per_source),
  ]) {
    if (!extraMap) continue;
    for (const [k, row] of Object.entries(extraMap)) {
      const prev = perSource24h[k];
      if (
        !prev ||
        row.requests > prev.requests ||
        (row.requests === prev.requests && row.totalTokens > prev.totalTokens)
      ) {
        perSource24h[k] = row;
      }
    }
  }
  const perBucket = normSummaryMap(us.per_bucket);
  const perEndpoint = normSummaryMap(us.per_endpoint);

  const perSlotObj =
    us.per_slot && typeof us.per_slot === 'object'
      ? (us.per_slot as Record<string, Record<string, unknown>>)
      : {};
  const perSlotLatency: Record<string, SlotLatencySummary> = {};
  for (const [slotId, val] of Object.entries(perSlotObj)) {
    perSlotLatency[slotId] = {
      slotId,
      requests: asNum(val.requests),
      errors429: asNum(val.errors_429),
      latencyP50Ms: asOptNum(val.latency_p50_ms),
      latencyP95Ms: asOptNum(val.latency_p95_ms),
      latencyP99Ms: asOptNum(val.latency_p99_ms),
    };
  }

  const perModelObj =
    us.per_model && typeof us.per_model === 'object'
      ? (us.per_model as Record<string, Record<string, unknown>>)
      : {};
  const perModel: UsageModelBreakdownRow[] = Object.entries(perModelObj).map(([model, val]) => {
    const c = normCounts(val);
    return {
      model,
      requests: c.reqs,
      rpm: c.rpm,
      tokensIn: c.tokensIn,
      uncachedInputTokens: c.uncachedInputTokens,
      tokensCached: c.tokensCached,
      tokensOut: c.tokensOut,
      tokensThought: c.tokensThought,
      totalTokens: c.totalTokens,
      errors429: c.errors429,
      latencyP50Ms: asOptNum(val.latency_p50_ms),
      latencyP95Ms: asOptNum(val.latency_p95_ms),
      latencyP99Ms: asOptNum(val.latency_p99_ms),
      sharePct: asNum(val.share_of_total_tokens_pct),
    };
  });

  const samples: QuotaSampleItem[] = asArr(h.samples).map((s) => ({
    tsMs: asNum(s.ts_ms),
    bucketKey: asStr(s.bucket_key),
    remainingPct: asOptNum(s.remaining_pct),
    requests: asNum(s.requests),
    tokensIn: asNum(s.tokens_in),
    tokensCached: asNum(s.tokens_cached),
    tokensOut: asNum(s.tokens_out),
    tokensThought: asNum(s.tokens_thought),
    errors429: asNum(s.errors_429),
  }));

  const rawBuckets = asArr(h.quota_buckets).length
    ? asArr(h.quota_buckets)
    : asArr(m.quota_buckets);
  const quotaBuckets: QuotaBucketItem[] = rawBuckets.map((b) => {
    const meta = (b.meta && typeof b.meta === 'object' ? b.meta : {}) as Record<string, unknown>;
    const remFrac = asOptNum(b.remaining_fraction ?? b.remainingFraction);
    const remPct =
      asOptNum(b.remaining_pct ?? b.remainingPct) ??
      (remFrac != null ? remFrac * 100 : null);
    const topModelsRaw = Array.isArray(b.top_models)
      ? b.top_models
      : Array.isArray(meta.top_models)
        ? meta.top_models
        : [];
    const activeAgentsArr = Array.isArray(b.active_agents)
      ? b.active_agents.map((x) => asStr(x))
      : Array.isArray(meta.active_agents)
        ? (meta.active_agents as unknown[]).map((x) => asStr(x))
        : [];
    const activeAgentsCount = asNum(
      b.active_agents_count ?? b.activeAgentsCount ?? activeAgentsArr.length,
    );
    return {
      bucketKey: asStr(b.bucket_key ?? b.bucketKey),
      label: asStr(b.display_name || b.label || b.bucket_key || b.bucketKey),
      provider: asStr(b.provider),
      window: asStr(b.window),
      noLimit: Boolean(b.no_limit ?? b.noLimit),
      remainingFraction: remFrac,
      remainingPct: remPct,
      usedPct: asOptNum(b.used_pct ?? b.usedPct) ?? (remPct != null ? 100 - remPct : null),
      burnPctPerHr: asOptNum(b.burn_pct_per_hr ?? b.burnPctPerHr),
      etaToExhaustMs: asOptNum(b.eta_exhaust_ms ?? b.eta_to_exhaust_ms ?? b.etaToExhaustMs),
      resetTimeMs: asOptNum(b.reset_time_ms ?? b.resetTimeMs),
      capacity: asOptNum(b.capacity),
      capacityUnit: asStr(b.capacity_unit ?? b.capacityUnit),
      weightsText: asStr(
        b.weights_text ?? b.weightsText ?? meta.weights_text ?? meta.cost_summary ?? meta.mechanics,
      ),
      topModels: topModelsRaw.map((x) => asStr(x)),
      activeAgents: activeAgentsArr,
      activeAgentsCount,
      scope: asStr(b.sharing_scope ?? b.scope),
      aggregateRpm: asOptNum(b.aggregate_rpm ?? meta.aggregate_rpm),
      aggregateCapacity429Pct: asOptNum(
        b.aggregate_capacity_429_pct ?? meta.aggregate_capacity_429_pct,
      ),
      aggregateUserQuota429Pct: asOptNum(
        b.aggregate_user_quota_429_pct ?? meta.aggregate_user_quota_429_pct,
      ),
      aggregateErrors5xxPct: asOptNum(b.aggregate_errors_5xx_pct ?? meta.aggregate_errors_5xx_pct),
      sourceLinks: normSourceLinks(
        asArr(b.source_links).length ? b.source_links : meta.source_links,
      ),
      guardrailBounds: normGuardrailBounds(
        b.guardrail_bounds ?? b.guardrailBounds ?? meta.guardrail_bounds,
      ),
    };
  });

  const normSlotEndpointTotals = (raw: unknown): SlotEndpointTotals | null => {
    if (!raw || typeof raw !== 'object') return null;
    const a = raw as Record<string, unknown>;
    const reqs1h = asOptNum(a.reqs_1h ?? a.reqs1h);
    const rpm = asOptNum(a.rpm);
    const reqs24h = asOptNum(a.reqs_24h ?? a.reqs24h);
    const tokens24h = asOptNum(a.tokens_24h ?? a.tokens24h);
    const nonCachedTokens24h = asOptNum(
      a.non_cached_tokens_24h ?? a.nonCachedTokens24h,
    );
    const capacity429Pct = asOptNum(a.capacity_429_pct ?? a.capacity429Pct);
    const userQuota429Pct = asOptNum(a.user_quota_429_pct ?? a.userQuota429Pct);
    const errors5xxPct = asOptNum(a.errors_5xx_pct ?? a.errors5xxPct);
    if (
      reqs1h == null &&
      rpm == null &&
      reqs24h == null &&
      tokens24h == null &&
      capacity429Pct == null &&
      errors5xxPct == null
    ) {
      return null;
    }
    return {
      reqs1h,
      rpm,
      reqs24h,
      tokens24h,
      nonCachedTokens24h,
      capacity429Pct,
      userQuota429Pct,
      errors5xxPct,
    };
  };

  const normSlotByEndpoint = (raw: unknown): SlotEndpointRow[] | undefined => {
    const arr = asArr(raw);
    if (!arr.length) return undefined;
    const out: SlotEndpointRow[] = [];
    for (const e of arr) {
      const endpoint = asStr(e.endpoint).trim();
      if (!endpoint) continue;
      out.push({
        endpoint,
        mine1h: normCounts(e.mine_1h ?? e.mine1h),
        mine24h: normCounts(e.mine_24h ?? e.mine24h),
        allUsers: normSlotEndpointTotals(e.all_users_1h ?? e.allUsers1h ?? e.allUsers),
      });
    }
    return out.length ? out : undefined;
  };

  const rawSlots = asArr(h.slot_rollups).length
    ? asArr(h.slot_rollups)
    : asArr(m.slot_rollups);
  const slotRollups: SlotRollupItem[] = rawSlots.map((s) => {
    const guardrailBounds = normGuardrailBounds(s.guardrail_bounds ?? s.guardrailBounds);
    return {
      slotId: asStr(s.slot_id ?? s.slotId),
      label: asStr(s.label || s.slot_id || s.slotId),
      provider: asStr(s.provider),
      surface: asStr(s.surface),
      endpoint: asStr(
        s.endpoint ?? s.serving_path ?? s.servingPath ?? guardrailBounds?.endpointKey,
      ),
      endpointDisplay:
        asStr(s.endpoint_display ?? s.endpointDisplay ?? guardrailBounds?.endpointDisplay) ||
        undefined,
      servingPathDisplay: asStr(s.serving_path_display ?? s.servingPathDisplay) || undefined,
      bucketKey: asStr(s.bucket_key ?? s.bucketKey ?? s.slot_id),
      variants: Array.isArray(s.variants) ? s.variants.map((x) => asStr(x)) : [],
      activeAgents: Array.isArray(s.active_agents)
        ? s.active_agents.map((x) => asStr(x))
        : [],
      activeAgentsNow: normOptStrArray(s.active_agents_now ?? s.activeAgentsNow),
      recentAgents24h: normOptStrArray(s.recent_agents_24h ?? s.recentAgents24h),
      bySource: normBySourceMap(s.by_source ?? s.bySource),
      byEndpoint: normSlotByEndpoint(s.by_endpoint ?? s.byEndpoint),
      mine5m:
        (s.mine_5m ?? s.mine5m) && typeof (s.mine_5m ?? s.mine5m) === 'object'
          ? normCounts(s.mine_5m ?? s.mine5m)
          : null,
      mine1h: normCounts(s.mine_1h ?? s.mine1h),
      mine24h: normCounts(s.mine_24h ?? s.mine24h),
      allUsers1hRpm: asOptNum((s.all_users_1h as Record<string, unknown> | undefined)?.rpm),
      allUsers1hReqs: asOptNum((s.all_users_1h as Record<string, unknown> | undefined)?.reqs_1h),
      capacity429Pct: asOptNum((s.all_users_1h as Record<string, unknown> | undefined)?.capacity_429_pct),
      userQuota429Pct: asOptNum((s.all_users_1h as Record<string, unknown> | undefined)?.user_quota_429_pct),
      errors5xxPct: asOptNum((s.all_users_1h as Record<string, unknown> | undefined)?.errors_5xx_pct),
      variantBreakdown: asArr(s.variant_breakdown).map((v) => {
        const c = normCounts(v.mine_24h ?? v.mine24h ?? v);
        return {
          model: asStr(v.model),
          reqs: c.reqs,
          tokensIn: c.tokensIn,
          uncachedInputTokens: c.uncachedInputTokens,
          tokensCached: c.tokensCached,
          tokensOut: c.tokensOut,
          tokensThought: c.tokensThought,
          totalTokens: c.totalTokens,
          errors429: c.errors429,
        };
      }),
      guardrailBounds,
      slotTelemetry: normSlotTelemetry(s.slot_telemetry ?? s.slotTelemetry),
      sourceLinks: normSourceLinks(s.source_links),
    };
  });

  const variantToSlot = new Map<string, SlotRollupItem>();
  for (const sr of slotRollups) {
    for (const v of sr.variants) {
      if (v) variantToSlot.set(v, sr);
    }
    for (const vb of sr.variantBreakdown) {
      if (vb.model && !variantToSlot.has(vb.model)) variantToSlot.set(vb.model, sr);
    }
  }

  const rawEndpoints = asArr(h.endpoint_rollups).length
    ? asArr(h.endpoint_rollups)
    : asArr(m.endpoint_rollups);
  const endpointRollups: EndpointRollupItem[] = rawEndpoints.map((e) => ({
    endpoint: asStr(e.endpoint),
    provider: asStr(e.provider),
    surface: asStr(e.surface),
    models: Array.isArray(e.models) ? e.models.map((x) => asStr(x)) : [],
    activeAgents: Array.isArray(e.active_agents)
      ? e.active_agents.map((x) => asStr(x))
      : [],
    mine1h: normCounts(e.mine_1h),
    mine24h: normCounts(e.mine_24h),
    allUsers1hRpm: asOptNum((e.all_users_1h as Record<string, unknown> | undefined)?.rpm),
    allUsers1hReqs: asOptNum((e.all_users_1h as Record<string, unknown> | undefined)?.reqs_1h),
    capacity429Pct: asOptNum((e.all_users_1h as Record<string, unknown> | undefined)?.capacity_429_pct),
    errors5xxPct: asOptNum((e.all_users_1h as Record<string, unknown> | undefined)?.errors_5xx_pct),
    sourceLinks: normSourceLinks(e.source_links),
  }));

  const models: CatalogModelItem[] = asArr(m.models).map((item) => {
    const meta = (item.meta && typeof item.meta === 'object'
      ? item.meta
      : {}) as Record<string, unknown>;
    const id = asStr(item.id || item.slug || item.model);
    const matchedSlot = variantToSlot.get(id);
    return {
      id,
      label: asStr(item.label || item.id),
      provider: asStr(item.provider),
      bucketKey: asStr(item.bucket_key ?? meta.bucket_key ?? matchedSlot?.bucketKey),
      slotId: asStr(item.slot_id ?? meta.slot_id ?? meta.slot_family ?? matchedSlot?.slotId),
      endpoint: asStr(item.endpoint ?? meta.endpoint ?? matchedSlot?.endpoint),
      surface: asStr(item.surface ?? meta.surface),
      noLimit: Boolean(item.no_limit ?? meta.no_limit),
      quotaPct: asOptNum(item.quota_pct ?? meta.quota_pct),
      activeAgents: Array.isArray(item.active_agents)
        ? item.active_agents.map((x) => asStr(x))
        : [],
      aggregateRpm: asOptNum(item.aggregate_rpm ?? meta.aggregate_rpm),
      aggregateCapacity429Pct: asOptNum(
        item.aggregate_capacity_429_pct ?? meta.aggregate_capacity_429_pct,
      ),
      aggregateErrors5xxPct: asOptNum(
        item.aggregate_errors_5xx_pct ?? meta.aggregate_errors_5xx_pct,
      ),
      mineReqs1h: asNum(item.mine_reqs_1h ?? meta.mine_reqs_1h),
      mineTokens24h: asNum(item.mine_tokens_24h ?? meta.mine_tokens_24h),
      status: asStr(item.status || 'ok'),
    };
  });

  const activeAgents = asArr(m.active_agents).map((a) => ({
    agentId: asStr(a.agent_id ?? a.name),
    model: asStr(a.model),
    status: asStr(a.status),
  }));

  const stepMs = asNum(
    h.step_ms,
    traceBuckets.length >= 2
      ? Math.max(60_000, traceBuckets[1].tsMs - traceBuckets[0].tsMs)
      : 60_000,
  );
  const effectiveWindowMins = Math.max(
    1,
    asNum(
      us.effective_window_mins,
      asNum(h.window_ms, 86_400_000) / 60_000,
    ),
  );

  return {
    window: tw,
    sinceMs: asNum(h.since_ms),
    untilMs: asNum(h.until_ms),
    nowMs: asNum(h.now_ms, Date.now()),
    stepMs,
    effectiveWindowMins,
    groupedBy: asStr(h.group_by),
    queryFilter: asStr(h.q),
    traceBuckets,
    byAgentSeries,
    groupedSeries,
    perSlotLatency,
    perModel,
    perAgent,
    perSource,
    perSource24h,
    perBucket,
    perEndpoint,
    samples,
    quotaBuckets,
    slotRollups,
    endpointRollups,
    models,
    activeAgents,
  };
}

function metricValueFromPoint(
  pt: TraceBucketPoint,
  metric: UsageMetricId,
  stepSec: number,
  remainingPctFallback?: number | null,
): number | null {
  const stepMins = Math.max(1 / 60, stepSec / 60);
  switch (metric) {
    case 'requests':
      return pt.requests / stepMins;
    case 'rpm':
      return pt.requestsPerMin || (pt.requests * 60) / Math.max(1, stepSec);
    case 'qps':
      return pt.requests / Math.max(1, stepSec);
    case 'tokens_all':
      return pt.totalTokens / stepMins;
    case 'tokens_uncached':
      return pt.uncachedInputTokens / stepMins;
    case 'tokens_cached':
      return pt.tokensCached / stepMins;
    case 'tokens_out':
      return pt.tokensOut / stepMins;
    case 'tokens_thought':
      return pt.tokensThought / stepMins;
    case 'tok_per_s':
      return pt.totalTokens / Math.max(1, stepSec);
    case 'cache_hit_pct':
      if (pt.tokensIn <= 0) return null;
      if (pt.cacheHitRatio != null) return pt.cacheHitRatio * 100;
      return (pt.tokensCached / pt.tokensIn) * 100;
    case 'quota_remaining_pct':
      return remainingPctFallback ?? null;
    case 'error_429_pct':
      return pt.requests > 0 ? (pt.errors429 / pt.requests) * 100 : 0;
    case 'latency_p95_ms':
      return pt.latencyP95Ms;
  }
}

function metricFromBreakdown(
  row: BreakdownTableRow,
  metric: UsageMetricId,
  effectiveWindowSecs = 3600,
): number {
  switch (metric) {
    case 'requests':
      return row.requests;
    case 'rpm':
      return row.rpm;
    case 'qps':
      return row.rpm / 60;
    case 'tokens_all':
      return row.totalTokens;
    case 'tokens_uncached':
      return row.uncachedIn;
    case 'tokens_cached':
      return row.cachedIn;
    case 'tokens_out':
      return row.outputTokens;
    case 'tokens_thought':
      return row.thoughtTokens;
    case 'tok_per_s':
      return row.totalTokens / Math.max(1, effectiveWindowSecs);
    case 'cache_hit_pct':
      return row.cacheHitPct ?? 0;
    case 'quota_remaining_pct':
      return row.quotaRemainingPct ?? 0;
    case 'error_429_pct':
      return row.requests > 0 ? (row.errors429 / row.requests) * 100 : 0;
    case 'latency_p95_ms':
      return row.latencyP95Ms ?? 0;
  }
}

function apiGroupByForState(st: UsageExplorerState): string {
  if (st.mode === 'slots') return 'slot';
  if (st.mode === 'explore') {
    if (st.groupBy === 'total') return 'model';
    if (st.groupBy === 'mine_vs_all') return 'slot';
    if (st.groupBy === 'pool') return 'bucket';
    if (
      st.groupBy === 'model' ||
      st.groupBy === 'agent' ||
      st.groupBy === 'source' ||
      st.groupBy === 'endpoint' ||
      st.groupBy === 'token_type'
    ) {
      return st.groupBy;
    }
  }
  return 'slot';
}

function apiQueryForState(st: UsageExplorerState): string {
  if (st.mode !== 'explore') return '';
  return st.query
    .replace(/\b(?:by|sort):(?:"[^"]*"|\S+)/gi, ' ')
    .replace(/\s+/g, ' ')
    .trim();
}

function isAdditiveMetric(metric: UsageMetricId): boolean {
  return (
    metric === 'requests' ||
    metric === 'rpm' ||
    metric === 'qps' ||
    metric === 'tokens_all' ||
    metric === 'tokens_uncached' ||
    metric === 'tokens_cached' ||
    metric === 'tokens_out' ||
    metric === 'tokens_thought' ||
    metric === 'tok_per_s'
  );
}

function isPerBucketCountMetric(metric: UsageMetricId): boolean {
  return (
    metric === 'requests' ||
    metric === 'tokens_all' ||
    metric === 'tokens_uncached' ||
    metric === 'tokens_cached' ||
    metric === 'tokens_out' ||
    metric === 'tokens_thought'
  );
}

function fmtStepLabel(stepMs: number): string {
  const sec = Math.max(1, Math.round(stepMs / 1000));
  if (sec < 60) return `${sec}s`;
  const mins = Math.round(sec / 60);
  if (mins < 60) return `${mins}m`;
  const hrs = Math.round(mins / 60);
  return `${hrs}h`;
}

export function readStateFromSearch(search: string): UsageExplorerState {
  const sp = new URLSearchParams(search || '');
  const modeRaw = asStr(sp.get('mode')) as UsageExplorerMode;
  const hasExplicitMode = VALID_MODES.has(modeRaw);
  const slotParam = asStr(sp.get('slot')).trim();
  const poolParam = asStr(sp.get('pool')).trim();
  const agentParam = asStr(sp.get('agent')).trim();
  const modelParam = asStr(sp.get('model')).trim();
  const slotPoolParam = asStr(sp.get('slots')).trim();

  const rawWin = asStr(sp.get('window'));
  const rawTw = (asStr(sp.get('tw')) ||
    (VALID_TW.has(rawWin as UsageTimeWindow) ? rawWin : '24h')) as UsageTimeWindow;
  const metricRaw = asStr(sp.get('metric')) as UsageMetricId;
  const groupRaw = asStr(sp.get('group')) as UsageGroupBy;

  let mode: UsageExplorerMode = hasExplicitMode
    ? modeRaw === 'guardrails'
      ? 'slots'
      : modeRaw
    : 'explore';
  let groupBy: UsageGroupBy = VALID_GROUPS.has(groupRaw) ? groupRaw : 'model';
  let query = asStr(sp.get('q'));
  let focus = asStr(sp.get('focus'));
  let pendingModelRoute: string | undefined;

  if (!hasExplicitMode && (slotPoolParam === '1' || slotPoolParam === 'true')) {
    mode = 'slots';
  } else if (slotParam) {
    if (!hasExplicitMode) mode = 'slots';
    if (!focus) focus = slotParam;
  } else if (poolParam) {
    if (!hasExplicitMode) mode = 'pools';
    if (!focus) focus = poolParam;
  } else if (agentParam) {
    if (!hasExplicitMode) mode = 'explore';
    if (!VALID_GROUPS.has(groupRaw)) groupBy = 'agent';
    if (!query) query = `agent:${agentParam}`;
  } else if (modelParam) {
    if (!hasExplicitMode) pendingModelRoute = modelParam;
    if (!query) query = `model:${modelParam}`;
  }

  const tw: UsageTimeWindow = VALID_TW.has(rawTw) ? rawTw : '24h';
  const ltwRaw = asStr(sp.get('ltw')).trim() as SlotPoolIntervalId;
  const slotPoolTelemetryWin: SlotPoolIntervalId = VALID_SLOT_POOL_WINS.has(ltwRaw)
    ? ltwRaw
    : mapTwToSlotPoolInterval(tw);

  return {
    mode,
    tw,
    metric: VALID_METRICS.has(metricRaw) ? metricRaw : 'tokens_all',
    groupBy,
    query,
    focus,
    scale: 'linear',
    guardrailHighlight: 'all',
    hiddenSeries: new Set<string>(),
    pendingModelRoute,
    slotPoolTelemetryWin,
  };
}

export function writeStateToUrl(st: UsageExplorerState): void {
  if (typeof window === 'undefined' || !window.history?.replaceState) return;
  const url = new URL(window.location.href);
  const sp = url.searchParams;
  sp.set('window', 'Usage');
  sp.set('mode', st.mode);
  sp.set('tw', st.tw);
  if (
    (st.mode === 'slots' || st.mode === 'guardrails') &&
    st.slotPoolTelemetryWin &&
    st.slotPoolTelemetryWin !== mapTwToSlotPoolInterval(st.tw)
  ) {
    sp.set('ltw', st.slotPoolTelemetryWin);
  } else {
    sp.delete('ltw');
  }
  sp.set('metric', st.metric);
  sp.set('group', st.groupBy);
  if (st.query) sp.set('q', st.query);
  else sp.delete('q');
  if (st.focus) sp.set('focus', st.focus);
  else sp.delete('focus');
  sp.delete('scale');
  sp.delete('layer');
  sp.delete('qtl');
  sp.delete('gdim');
  if (!st.pendingModelRoute) {
    sp.delete('slot');
    sp.delete('pool');
    sp.delete('agent');
    sp.delete('model');
    sp.delete('slots');
  }
  window.history.replaceState(null, '', `${url.pathname}?${sp.toString()}${url.hash}`);
  window.dispatchEvent(new CustomEvent('imp:usage-quota-state', { detail: { mode: st.mode } }));
}

const USAGE_LIVE_SSE_DEBOUNCE_MS = 250;
const USAGE_LIVE_POLL_INTERVAL_MS = 60_000;
const USAGE_WAKE_REFRESH_AGE_MS = 15_000;
const USAGE_COLD_WARMUP_MS = 800;
const USAGE_FETCH_TIMEOUT_MS = 15_000;
const USAGE_LIVE_EVENT_KINDS = new Set([
  'quota.updated',
  'usage.synced',
  'refresh',
  'agent.start',
  'agent.stop',
  'agent.delete',
]);
const USAGE_LIVE_TABLES = new Set([
  'models',
  'quota_buckets',
  'quota_samples',
  'usage',
  'agents',
]);

export class UsageQuotaExplorerWidget {
  private readonly host: UsageQuotaHostAdapter;
  private readonly root: HTMLElement;
  private state: UsageExplorerState;
  private payload: QuotaHistoryPayload | null = null;
  private provisionalPayload: QuotaHistoryPayload | null = null;
  private loading = false;
  private refreshing = false;
  private loadError = '';
  private refreshError = '';
  private abortCtrl: AbortController | null = null;
  private inFlightCacheKey = '';
  private cache = new Map<string, { tsMs: number; payload: QuotaHistoryPayload; json: string }>();
  private cachedModelsData: { tsMs: number; data: Record<string, unknown> } | null = null;
  private shellEl: HTMLElement | null = null;
  private headerEl: HTMLElement | null = null;
  private twStripEl: HTMLElement | null = null;
  private freshnessEl: HTMLElement | null = null;
  private refreshErrorEl: HTMLElement | null = null;
  private refreshBtnEl: ReturnType<typeof createButton> | null = null;
  private tabsEl: ReturnType<typeof createTabs> | null = null;
  private trippedBadgeEl: HTMLElement | null = null;
  private expandedFloorSlots = new Set<string>();
  private slotPoolComparisonOpen = false;
  private slotPoolTelemetryOpen = false;
  private slotPoolAgentsOpen = false;
  private twButtons = new Map<
    UsageTimeWindow,
    { host: ReturnType<typeof createButton>; active: boolean }
  >();
  private lastTabCountsKey = '';
  private lastActiveModeTab = '';
  private lastPayloadJson = '';
  private lastSlotPoolPayloadJson = '';
  private payloadVersion = 0;
  private provisionalVersion = 0;
  private lastRenderSig = '';
  private lastFilterBarSig = '';
  private filterBarEl: ReturnType<typeof createFilterBar> | null = null;
  private bodyEl: HTMLElement | null = null;
  private cleanupListeners: Array<() => void> = [];
  private queryReloadTimer: ReturnType<typeof setTimeout> | null = null;
  private liveReloadTimer: ReturnType<typeof setTimeout> | null = null;
  private livePollTimer: ReturnType<typeof setInterval> | null = null;
  private coldWarmupTimer: ReturnType<typeof setTimeout> | null = null;
  private coldWarmupFallback = false;
  private lastFetchedAtMs = 0;
  private lastActiveStoreId = '';
  private dirtyWhileHidden = false;
  private pendingSilentReload = false;
  private destroyed = false;

  constructor(root: HTMLElement, host: UsageQuotaHostAdapter) {
    registerPureComponents();
    ensureUsageQuotaStyles();
    this.root = root;
    this.host = host;
    this.state = readStateFromSearch(
      typeof window !== 'undefined' ? window.location.search : '',
    );
    this.lastActiveStoreId = this.readActiveStoreId();

    if (typeof window !== 'undefined') {
      const onPop = (): void => {
        const next = readStateFromSearch(window.location.search);
        const prev = this.state;
        this.state = next;
        if (this.needsApiReload(prev, next)) void this.loadData(false);
        else this.render();
      };
      const onStoreEvent = (ev: Event): void => {
        const detail = (ev as CustomEvent<Record<string, unknown> | null>).detail;
        if (this.isRelevantStoreEvent(detail)) {
          this.scheduleLiveReload(USAGE_LIVE_SSE_DEBOUNCE_MS);
        }
      };
      const onStoreState = (): void => {
        const nextStoreId = this.readActiveStoreId();
        if (!nextStoreId) return;
        if (this.lastActiveStoreId && nextStoreId !== this.lastActiveStoreId) {
          this.lastActiveStoreId = nextStoreId;
          this.payload = null;
          this.provisionalPayload = null;
          this.lastPayloadJson = '';
          this.lastSlotPoolPayloadJson = '';
          this.expandedFloorSlots.clear();
          this.slotPoolComparisonOpen = false;
          this.slotPoolTelemetryOpen = false;
          this.slotPoolAgentsOpen = false;
          this.scheduleLiveReload(0);
        } else if (!this.lastActiveStoreId) {
          this.lastActiveStoreId = nextStoreId;
        }
      };
      const onOnline = (): void => {
        this.scheduleLiveReload(0);
      };
      window.addEventListener('popstate', onPop);
      window.addEventListener('imp:usage-quota-navigate', onPop);
      window.addEventListener('imp-store-event', onStoreEvent);
      window.addEventListener('imp-store-state', onStoreState);
      window.addEventListener('online', onOnline);
      this.cleanupListeners.push(
        () => window.removeEventListener('popstate', onPop),
        () => window.removeEventListener('imp:usage-quota-navigate', onPop),
        () => window.removeEventListener('imp-store-event', onStoreEvent),
        () => window.removeEventListener('imp-store-state', onStoreState),
        () => window.removeEventListener('online', onOnline),
      );
      if (typeof document !== 'undefined') {
        const onVisibility = (): void => {
          if (document.visibilityState === 'visible') {
            this.refreshIfStaleOrDirty();
          }
        };
        document.addEventListener('visibilitychange', onVisibility);
        this.cleanupListeners.push(() =>
          document.removeEventListener('visibilitychange', onVisibility),
        );
      }
      this.livePollTimer = setInterval(() => {
        if (this.destroyed || !this.root.isConnected || this.loading) return;
        if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
        void this.loadData(true, { silent: true });
      }, USAGE_LIVE_POLL_INTERVAL_MS);
    }
  }

  destroy(): void {
    this.destroyed = true;
    this.pendingSilentReload = false;
    if (this.queryReloadTimer != null) {
      clearTimeout(this.queryReloadTimer);
      this.queryReloadTimer = null;
    }
    if (this.liveReloadTimer != null) {
      clearTimeout(this.liveReloadTimer);
      this.liveReloadTimer = null;
    }
    if (this.livePollTimer != null) {
      clearInterval(this.livePollTimer);
      this.livePollTimer = null;
    }
    if (this.coldWarmupTimer != null) {
      clearTimeout(this.coldWarmupTimer);
      this.coldWarmupTimer = null;
    }
    this.abortCtrl?.abort();
    for (const fn of this.cleanupListeners.splice(0)) fn();
  }

  mount(): void {
    void this.loadData(false);
  }

  /** Flushes any deferred/aged refresh when a preserved Usage pane is shown again. */
  notifyShown(): void {
    if (typeof window !== 'undefined') {
      const sp = new URLSearchParams(window.location.search);
      const hasExplicitDeepLink = Boolean(
        sp.get('mode') ||
          sp.get('slot') ||
          sp.get('pool') ||
          sp.get('agent') ||
          sp.get('model') ||
          sp.get('slots') ||
          sp.get('focus') ||
          sp.get('tw') ||
          sp.get('ltw') ||
          sp.get('metric') ||
          sp.get('group') ||
          sp.get('q'),
      );
      if (hasExplicitDeepLink) {
        const next = readStateFromSearch(window.location.search);
        const prev = this.state;
        const changed =
          next.mode !== prev.mode ||
          next.tw !== prev.tw ||
          next.slotPoolTelemetryWin !== prev.slotPoolTelemetryWin ||
          next.metric !== prev.metric ||
          next.groupBy !== prev.groupBy ||
          next.query !== prev.query ||
          next.focus !== prev.focus ||
          next.pendingModelRoute !== prev.pendingModelRoute;
        if (changed) {
          this.state = next;
          if (this.needsApiReload(prev, next)) void this.loadData(false);
          else this.render();
          return;
        }
      }
    }
    this.refreshIfStaleOrDirty();
  }

  private readActiveStoreId(): string {
    try {
      return asStr(this.host.state?.()?.active_store_id).trim();
    } catch {
      return '';
    }
  }

  private isRelevantStoreEvent(detail: Record<string, unknown> | null | undefined): boolean {
    if (!detail || typeof detail !== 'object') return false;
    const evStore = asStr(detail.store_id).trim();
    const curStore = this.readActiveStoreId() || this.lastActiveStoreId;
    if (evStore && curStore && evStore !== curStore) return false;
    const kind = asStr(detail.kind).trim();
    if (USAGE_LIVE_EVENT_KINDS.has(kind)) return true;
    if (kind.startsWith('table.')) {
      const payload =
        detail.payload && typeof detail.payload === 'object'
          ? (detail.payload as Record<string, unknown>)
          : null;
      const tbl = asStr(payload?.table ?? detail.table).trim();
      return !tbl || USAGE_LIVE_TABLES.has(tbl);
    }
    return false;
  }

  private refreshIfStaleOrDirty(): void {
    if (this.destroyed || !this.root.isConnected) return;
    const aged =
      this.lastFetchedAtMs > 0 && Date.now() - this.lastFetchedAtMs >= USAGE_WAKE_REFRESH_AGE_MS;
    if (this.dirtyWhileHidden || aged) {
      this.scheduleLiveReload(0);
    }
  }

  private scheduleLiveReload(delayMs: number): void {
    if (this.destroyed) return;
    this.cache.clear();
    this.cachedModelsData = null;
    const hidden =
      !this.root.isConnected ||
      (typeof document !== 'undefined' && document.visibilityState === 'hidden');
    if (hidden) {
      this.dirtyWhileHidden = true;
      return;
    }
    if (this.liveReloadTimer != null) return;
    this.liveReloadTimer = setTimeout(() => {
      this.liveReloadTimer = null;
      if (this.destroyed) return;
      if (
        !this.root.isConnected ||
        (typeof document !== 'undefined' && document.visibilityState === 'hidden')
      ) {
        this.dirtyWhileHidden = true;
        return;
      }
      this.dirtyWhileHidden = false;
      void this.loadData(true, { silent: true });
    }, delayMs);
  }

  private buildFilterAst(): FilterAst | null {
    if (!this.state.query.trim()) return null;
    return parseFilterQuery(this.state.query, this.buildFacetDefs()).ast;
  }

  private buildFacetDefs(): FilterFacetDef[] {
    const p = this.payload;
    const models = Array.from(new Set((p?.models || []).map((m) => m.id).filter(Boolean))).slice(
      0,
      25,
    );
    const agents = Array.from(
      new Set((p?.byAgentSeries || []).map((a) => a.agent).filter((a) => a && a !== 'Others')),
    ).slice(0, 25);
    const sources = Array.from(
      new Set([
        ...Object.keys(p?.perSource || {}),
        'impromptu',
        'gemini_cli',
        'claude_code',
        'codex',
      ].filter(Boolean)),
    ).slice(0, 25);
    const pools = Array.from(
      new Set([
        ...(p?.quotaBuckets || []).map((b) => b.bucketKey),
        ...(p?.slotRollups || []).map((s) => s.slotId),
      ].filter(Boolean)),
    ).slice(0, 25);
    const endpoints = Array.from(
      new Set((p?.endpointRollups || []).map((e) => e.endpoint).filter(Boolean)),
    ).slice(0, 25);
    const providers = Array.from(
      new Set((p?.models || []).map((m) => m.provider).filter(Boolean)),
    );

    return [
      { key: 'model', label: 'Model', values: models },
      { key: 'agent', label: 'Agent', values: agents },
      { key: 'source', label: 'Source', aliases: ['src'], values: sources },
      { key: 'pool', label: 'Pool / Slot', aliases: ['slot', 'bucket'], values: pools },
      { key: 'endpoint', label: 'Endpoint', values: endpoints },
      { key: 'provider', label: 'Provider', values: providers },
      {
        key: 'regime',
        label: 'Quota Regime',
        values: ['shared_guardrail', 'windowed_pool', 'rate_ceiling', 'unmetered'],
      },
    ];
  }

  private async forceRefresh(): Promise<void> {
    if (this.destroyed || this.refreshing) return;
    this.refreshing = true;
    this.loadError = '';
    this.refreshError = '';
    this.cache.clear();
    this.cachedModelsData = null;
    this.render();
    let collectorErr = '';
    try {
      try {
        const refRes = await this.host.api<Record<string, unknown>>(
          '/api/models/refresh?force=true',
          { method: 'POST', body: { force: true } },
        );
        if (!refRes.ok) {
          collectorErr = refRes.error || 'Collector refresh failed';
        }
      } catch (err) {
        collectorErr = err instanceof Error ? err.message : 'Collector refresh failed';
      }
      const loadOk = await this.loadData(true);
      if (!this.destroyed && !this.refreshError && collectorErr) {
        this.refreshError = `${collectorErr} (showing last data)`;
      } else if (loadOk && !collectorErr) {
        this.refreshError = '';
      }
    } finally {
      this.refreshing = false;
      if (!this.destroyed) {
        this.render();
      }
    }
  }

  private async loadData(force: boolean, opts?: { silent?: boolean }): Promise<boolean> {
    if (this.destroyed) return false;
    if (opts?.silent && this.loading) {
      this.pendingSilentReload = true;
      return true;
    }
    const silent = Boolean(opts?.silent && this.payload != null);
    const apiGroupBy = apiGroupByForState(this.state);
    const apiQuery = apiQueryForState(this.state);
    const apiRankBy = this.state.mode === 'explore' ? this.state.metric : '';
    const apiFocus = this.state.mode === 'explore' ? this.state.focus.trim() : '';
    const cacheKey = `${this.state.tw}|${apiGroupBy}|${apiQuery}|${apiRankBy}|${apiFocus}`;
    const cached = this.cache.get(cacheKey);
    if (!force && cached && Date.now() - cached.tsMs < 15_000) {
      if (this.payload !== cached.payload) {
        this.payload = cached.payload;
        this.lastPayloadJson = cached.json;
        this.lastSlotPoolPayloadJson = buildSlotPoolPayloadSig(cached.payload);
        this.payloadVersion++;
      }
      this.loadError = '';
      this.refreshError = '';
      this.render();
      return true;
    }
    if (!force && this.loading && this.inFlightCacheKey === cacheKey) {
      this.render();
      return true;
    }

    this.abortCtrl?.abort();
    const ctrl = new AbortController();
    this.abortCtrl = ctrl;
    this.inFlightCacheKey = cacheKey;
    this.loading = true;
    if (force) {
      this.coldWarmupFallback = false;
    }
    if (this.coldWarmupTimer != null) {
      clearTimeout(this.coldWarmupTimer);
      this.coldWarmupTimer = null;
    }
    if (!silent && !this.refreshing) {
      this.loadError = '';
      this.render();
    }

    let timedOut = false;
    if (!this.payload && !force && !silent && !this.coldWarmupFallback && typeof setTimeout === 'function') {
      this.coldWarmupTimer = setTimeout(() => {
        this.coldWarmupTimer = null;
        if (!this.destroyed && this.abortCtrl === ctrl && !this.payload && this.loading) {
          this.coldWarmupFallback = true;
          this.render();
        }
      }, USAGE_COLD_WARMUP_MS);
    }
    const fetchTimeoutTimer =
      typeof setTimeout === 'function'
        ? setTimeout(() => {
            if (!this.destroyed && this.abortCtrl === ctrl) {
              timedOut = true;
              ctrl.abort();
            }
          }, USAGE_FETCH_TIMEOUT_MS)
        : null;

    let succeeded = false;
    const prevPayloadVersion = this.payloadVersion;
    try {
      const q = new URLSearchParams({ window: this.state.tw, group_by: apiGroupBy });
      if (apiQuery) q.set('q', apiQuery);
      if (apiRankBy) q.set('rank_by', apiRankBy);
      if (apiFocus) q.set('focus', apiFocus);
      if (force) q.set('force', 'true');
      const modelsPath = force ? '/api/models?force=true' : '/api/models';
      const useCachedModels =
        !force &&
        this.cachedModelsData != null &&
        Date.now() - this.cachedModelsData.tsMs < 15_000;
      const histPromise = this.host.api<Record<string, unknown>>(
        `/api/quota/history?${q.toString()}`,
        { signal: ctrl.signal },
      );
      const modelsPromise = useCachedModels
        ? Promise.resolve({ ok: true, data: this.cachedModelsData!.data, error: undefined })
        : this.host.api<Record<string, unknown>>(modelsPath, { signal: ctrl.signal });
      void modelsPromise.then((modelsRes) => {
        if (
          this.destroyed ||
          this.abortCtrl !== ctrl ||
          ctrl.signal.aborted ||
          this.payload != null ||
          !modelsRes.ok ||
          !modelsRes.data
        ) {
          return;
        }
        if (!useCachedModels) {
          this.cachedModelsData = { tsMs: Date.now(), data: modelsRes.data };
        }
        const provisional = normalizeQuotaHistoryPayload(
          undefined,
          modelsRes.data,
          this.state.tw,
        );
        if (selectSlotPoolsAndGuardrails(provisional.slotRollups).length > 0) {
          this.provisionalPayload = provisional;
          this.provisionalVersion++;
          if (this.state.mode === 'slots' || this.state.mode === 'guardrails') {
            this.render();
          }
        }
      }).catch(() => {});
      const [histRes, modelsRes] = await Promise.all([histPromise, modelsPromise]);
      if (ctrl.signal.aborted) {
        if (timedOut) {
          this.coldWarmupFallback = false;
          const timeoutMsg = 'Usage telemetry request timed out. Retry or click Force Refresh.';
          if (!silent && !this.payload) {
            this.loadError = timeoutMsg;
          } else if (force) {
            this.refreshError = 'Usage telemetry request timed out (showing last data)';
          }
        }
        return false;
      }

      if (!useCachedModels && modelsRes.ok && modelsRes.data) {
        this.cachedModelsData = { tsMs: Date.now(), data: modelsRes.data };
      }

      if (!histRes.ok && !modelsRes.ok) {
        this.coldWarmupFallback = false;
        const msg = histRes.error || modelsRes.error || 'Failed to load usage telemetry.';
        if (!silent && !this.payload) {
          this.loadError = msg;
        } else if (force) {
          this.refreshError = `${msg} (showing last data)`;
        }
      } else if (!histRes.ok && this.payload != null) {
        // Keep last good telemetry mounted across a transient history fetch error,
        // while surfacing non-blocking inline feedback when the user clicked Force Refresh.
        if (force) {
          const msg = histRes.error || 'Failed to refresh usage telemetry.';
          this.refreshError = `${msg} (showing last data)`;
        }
      } else {
        this.coldWarmupFallback = false;
        this.loadError = '';
        this.refreshError = '';
        succeeded = true;
        const fetchedAt = Date.now();
        this.lastFetchedAtMs = fetchedAt;
        const norm = normalizeQuotaHistoryPayload(
          histRes.data,
          modelsRes.data,
          this.state.tw,
        );
        // Retain last-good slot-pool/guardrail slot rollups across transient empty reads in the same store.
        if (
          this.payload != null &&
          selectSlotPoolsAndGuardrails(this.payload.slotRollups).length > 0 &&
          selectSlotPoolsAndGuardrails(norm.slotRollups).length === 0
        ) {
          norm.slotRollups = this.payload.slotRollups;
        }
        const dataSig = buildPayloadDataSig(norm);
        const slotPoolSig = buildSlotPoolPayloadSig(norm);
        const isSlotPoolView = this.state.mode === 'slots' || this.state.mode === 'guardrails';
        if (this.payload && dataSig === this.lastPayloadJson) {
          this.payload.nowMs = norm.nowMs;
          this.payload.sinceMs = norm.sinceMs;
          this.payload.untilMs = norm.untilMs;
          this.cache.set(cacheKey, { tsMs: fetchedAt, payload: this.payload, json: dataSig });
        } else if (silent && this.payload && isSlotPoolView && slotPoolSig === this.lastSlotPoolPayloadJson) {
          // Coalesce idle background SSE churn when non-slot-pool slices drift without affecting Slot Pools & Guardrails.
          this.payload = norm;
          this.lastPayloadJson = dataSig;
          this.cache.set(cacheKey, { tsMs: fetchedAt, payload: norm, json: dataSig });
        } else {
          this.payload = norm;
          this.lastPayloadJson = dataSig;
          this.lastSlotPoolPayloadJson = slotPoolSig;
          this.payloadVersion++;
          this.cache.set(cacheKey, { tsMs: fetchedAt, payload: norm, json: dataSig });
        }
        if (this.state.pendingModelRoute) {
          const modelQ = this.state.pendingModelRoute;
          const m = norm.models.find((cm) => cm.id === modelQ);
          const s = norm.slotRollups.find(
            (sr) =>
              sr.slotId === m?.slotId ||
              sr.variants.includes(modelQ) ||
              sr.variantBreakdown.some((vb) => vb.model === modelQ),
          );
          const b = m ? norm.quotaBuckets.find((qb) => qb.bucketKey === m.bucketKey) : null;
          const gb = s?.guardrailBounds ?? b?.guardrailBounds;
          if (resolveQuotaRegime(m, b, gb) === 'shared_guardrail' && s) {
            this.state = {
              ...this.state,
              mode: 'slots',
              focus: s.slotId,
              pendingModelRoute: undefined,
            };
          } else {
            this.state = { ...this.state, pendingModelRoute: undefined };
          }
          writeStateToUrl(this.state);
        }
      }
    } catch (err) {
      if (ctrl.signal.aborted && !timedOut) return false;
      this.coldWarmupFallback = false;
      const msg = timedOut
        ? 'Usage telemetry request timed out. Retry or click Force Refresh.'
        : err instanceof Error
          ? err.message
          : 'Failed to load usage telemetry.';
      if (!silent && !this.payload) {
        this.loadError = msg;
      } else if (force) {
        this.refreshError = timedOut
          ? 'Usage telemetry request timed out (showing last data)'
          : `${msg} (showing last data)`;
      }
    } finally {
      if (fetchTimeoutTimer != null) clearTimeout(fetchTimeoutTimer);
      if (this.coldWarmupTimer != null) {
        clearTimeout(this.coldWarmupTimer);
        this.coldWarmupTimer = null;
      }
      if (this.abortCtrl === ctrl) {
        this.loading = false;
        this.coldWarmupFallback = false;
        this.provisionalPayload = null;
        this.inFlightCacheKey = '';
        if (!this.destroyed) {
          const skipSilentNoopRender =
            silent &&
            prevPayloadVersion === this.payloadVersion &&
            this.lastRenderSig !== '';
          if (!skipSilentNoopRender) {
            this.render();
          }
          if (this.pendingSilentReload) {
            this.pendingSilentReload = false;
            this.scheduleLiveReload(USAGE_LIVE_SSE_DEBOUNCE_MS);
          }
        }
      }
    }
    return succeeded;
  }

  private needsApiReload(prev: UsageExplorerState, next: UsageExplorerState): boolean {
    if (
      this.payload != null &&
      (next.mode === 'slots' || next.mode === 'guardrails' || next.mode === 'pools') &&
      next.tw === this.payload.window &&
      this.payload.queryFilter === apiQueryForState(next) &&
      (this.payload.slotRollups.length > 0 || this.payload.quotaBuckets.length > 0)
    ) {
      return false;
    }
    const nextFocus = next.focus.trim();
    const hasOthersInPayload = Boolean(this.payload?.groupedSeries.some((g) => g.isOthers));
    const focusMissingFromSeries =
      next.mode === 'explore' &&
      nextFocus !== '' &&
      next.groupBy !== 'token_type' &&
      this.payload != null &&
      !this.payload.groupedSeries.some((g) => !g.isOthers && g.key === nextFocus);
    const metricNeedsReRank =
      next.mode === 'explore' &&
      next.metric !== prev.metric &&
      hasOthersInPayload;
    return (
      next.tw !== prev.tw ||
      (this.payload != null &&
        (next.mode === 'explore' || next.mode === 'pools') &&
        next.tw !== this.payload.window) ||
      apiGroupByForState(next) !== apiGroupByForState(prev) ||
      apiQueryForState(next) !== apiQueryForState(prev) ||
      focusMissingFromSeries ||
      metricNeedsReRank ||
      (this.payload != null &&
        (this.payload.groupedBy !== apiGroupByForState(next) ||
          this.payload.queryFilter !== apiQueryForState(next)))
    );
  }

  private updateState(patch: Partial<UsageExplorerState>, opts?: { refetch?: boolean }): void {
    const prev = this.state;
    const normalizedPatch =
      patch.mode === 'guardrails' ? { ...patch, mode: 'slots' as UsageExplorerMode } : patch;
    const nextState: UsageExplorerState = { ...this.state, ...normalizedPatch };
    if (patch.focus && patch.focus.trim() && nextState.hiddenSeries.has(patch.focus.trim())) {
      const nextHidden = new Set(nextState.hiddenSeries);
      nextHidden.delete(patch.focus.trim());
      nextState.hiddenSeries = nextHidden;
    }
    this.state = nextState;
    writeStateToUrl(this.state);

    const needApiReload = opts?.refetch || this.needsApiReload(prev, this.state);
    if (needApiReload) {
      void this.loadData(Boolean(opts?.refetch));
    } else {
      this.render();
    }
  }

  private buildBreakdownRows(payload: QuotaHistoryPayload): BreakdownTableRow[] {
    const ast = this.buildFilterAst();
    const g = this.state.groupBy;
    const rows: BreakdownTableRow[] = [];
    const effectiveWindowSecs = Math.max(60, payload.effectiveWindowMins * 60);
    const activeApiQ = apiQueryForState(this.state);
    const serverFiltered =
      this.state.mode === 'explore' &&
      activeApiQ !== '' &&
      payload.queryFilter === activeApiQ;

    const matchItem = (facets: Record<string, string | number | readonly string[]>, text: string): boolean => {
      if (!ast || serverFiltered) return true;
      const item = { facets, text };
      return evaluateFilterAst(ast, item, {
        text: (x) => x.text,
        facets: (x) => x.facets,
      });
    };

    if (g === 'agent') {
      const agentEntries = Object.values(payload.perAgent);
      if (agentEntries.length > 0) {
        for (const a of agentEntries) {
          const seriesItem = payload.byAgentSeries.find((x) => x.agent === a.key);
          const activeItem = payload.activeAgents.find((x) => x.agentId === a.key);
          const lastModel = seriesItem?.lastModel || activeItem?.model || '';
          const matchedModel = payload.models.find((m) => m.id === lastModel);
          const facets = {
            agent: a.key,
            model: lastModel,
            pool: matchedModel?.bucketKey || '',
            endpoint: matchedModel?.endpoint || '',
            provider: matchedModel?.provider || '',
          };
          if (!matchItem(facets, `${a.key} ${lastModel} ${facets.pool}`)) continue;
          rows.push({
            key: a.key,
            entity: a.key,
            sublabel: lastModel || '—',
            regime: '—',
            requests: a.requests,
            rpm: a.rpm,
            totalTokens: a.totalTokens,
            uncachedIn: a.uncachedInputTokens,
            cachedIn: a.tokensCached,
            outputTokens: a.tokensOut,
            thoughtTokens: a.tokensThought,
            cacheHitPct: a.tokensIn > 0 ? (a.tokensCached / a.tokensIn) * 100 : null,
            errors429: a.errors429,
            latencyP50Ms: a.latencyP50Ms,
            latencyP95Ms: a.latencyP95Ms,
            latencyP99Ms: a.latencyP99Ms,
            sharePct: a.sharePct,
          });
        }
      } else {
        for (const a of payload.byAgentSeries) {
          const totIn = a.points.reduce((s, p) => s + p.tokensIn, 0);
          const totCached = a.points.reduce((s, p) => s + p.tokensCached, 0);
          const totOut = a.points.reduce((s, p) => s + p.tokensOut, 0);
          const totThought = a.points.reduce((s, p) => s + p.tokensThought, 0);
          const totUncached = Math.max(0, totIn - totCached);
          const errs = a.points.reduce((s, p) => s + p.errors429, 0);
          const matchedModel = payload.models.find((m) => m.id === a.lastModel);
          const facets = {
            agent: a.agent,
            model: a.lastModel,
            pool: matchedModel?.bucketKey || '',
            endpoint: matchedModel?.endpoint || '',
            provider: matchedModel?.provider || '',
          };
          if (!matchItem(facets, `${a.agent} ${a.lastModel} ${facets.pool}`)) continue;
          rows.push({
            key: a.agent,
            entity: a.agent,
            sublabel: a.lastModel || '—',
            regime: '—',
            requests: a.requests,
            rpm: a.requests / Math.max(1, payload.effectiveWindowMins),
            totalTokens: a.totalTokens,
            uncachedIn: totUncached,
            cachedIn: totCached,
            outputTokens: totOut,
            thoughtTokens: totThought,
            cacheHitPct: totIn > 0 ? (totCached / totIn) * 100 : null,
            errors429: errs,
            latencyP50Ms: null,
            latencyP95Ms: null,
            latencyP99Ms: null,
            sharePct: a.sharePct,
          });
        }
      }
    } else if (g === 'source') {
      const sourceEntries = Object.values(payload.perSource || {});
      if (sourceEntries.length > 0) {
        for (const src of sourceEntries) {
          const label = formatSourceLabel(src.key);
          const facets = { source: src.key };
          if (!matchItem(facets, `${src.key} ${label}`)) continue;
          rows.push({
            key: src.key,
            entity: label,
            sublabel: label.toLowerCase() === src.key.toLowerCase() ? '—' : src.key,
            regime: '—',
            requests: src.requests,
            rpm: src.rpm,
            totalTokens: src.totalTokens,
            uncachedIn: src.uncachedInputTokens,
            cachedIn: src.tokensCached,
            outputTokens: src.tokensOut,
            thoughtTokens: src.tokensThought,
            cacheHitPct: src.tokensIn > 0 ? (src.tokensCached / src.tokensIn) * 100 : null,
            errors429: src.errors429,
            latencyP50Ms: src.latencyP50Ms,
            latencyP95Ms: src.latencyP95Ms,
            latencyP99Ms: src.latencyP99Ms,
            sharePct: src.sharePct,
          });
        }
      } else if (payload.groupedBy === 'source') {
        for (const gs of payload.groupedSeries) {
          if (gs.isOthers) continue;
          const label = formatSourceLabel(gs.key);
          const facets = { source: gs.key };
          if (!matchItem(facets, `${gs.key} ${label}`)) continue;
          const totIn = gs.points.reduce((s, p) => s + p.tokensIn, 0);
          const totCached = gs.points.reduce((s, p) => s + p.tokensCached, 0);
          const totOut = gs.points.reduce((s, p) => s + p.tokensOut, 0);
          const totThought = gs.points.reduce((s, p) => s + p.tokensThought, 0);
          const totUncached = Math.max(0, totIn - totCached);
          const errs = gs.points.reduce((s, p) => s + p.errors429, 0);
          rows.push({
            key: gs.key,
            entity: label,
            sublabel: label.toLowerCase() === gs.key.toLowerCase() ? '—' : gs.key,
            regime: '—',
            requests: gs.requests,
            rpm: gs.requests / Math.max(1, payload.effectiveWindowMins),
            totalTokens: gs.totalTokens,
            uncachedIn: totUncached,
            cachedIn: totCached,
            outputTokens: totOut,
            thoughtTokens: totThought,
            cacheHitPct: totIn > 0 ? (totCached / totIn) * 100 : null,
            errors429: errs,
            latencyP50Ms: null,
            latencyP95Ms: null,
            latencyP99Ms: null,
            sharePct: gs.sharePct ?? 0,
          });
        }
      }
    } else if (g === 'pool') {
      const bucketEntries = Object.values(payload.perBucket);
      if (bucketEntries.length > 0) {
        for (const bk of bucketEntries) {
          const b = payload.quotaBuckets.find((qb) => qb.bucketKey === bk.key);
          const s = payload.slotRollups.find(
            (sr) => sr.bucketKey === bk.key || sr.slotId === bk.key,
          );
          const m = payload.models.find(
            (cm) => cm.bucketKey === bk.key || (s && cm.slotId === s.slotId),
          );
          const regime = resolveQuotaRegime(m, b, b?.guardrailBounds ?? s?.guardrailBounds);
          const facets = {
            pool: bk.key,
            slot: s?.slotId || m?.slotId || '',
            bucket: bk.key,
            endpoint: s?.endpoint || m?.endpoint || '',
            provider: b?.provider || s?.provider || m?.provider || '',
            regime,
            agent: b?.activeAgents || s?.activeAgents || [],
            model: b?.topModels || s?.variants || [],
          };
          const label = b?.label || s?.label || bk.key;
          if (!matchItem(facets, `${bk.key} ${label} ${facets.endpoint} ${regime}`)) continue;
          rows.push({
            key: bk.key,
            entity: bk.key,
            sublabel: b?.label && b.label !== bk.key ? b.label : facets.provider || '—',
            regime,
            requests: bk.requests,
            rpm: bk.rpm,
            totalTokens: bk.totalTokens,
            uncachedIn: bk.uncachedInputTokens,
            cachedIn: bk.tokensCached,
            outputTokens: bk.tokensOut,
            thoughtTokens: bk.tokensThought,
            cacheHitPct: bk.tokensIn > 0 ? (bk.tokensCached / bk.tokensIn) * 100 : null,
            errors429: bk.errors429,
            latencyP50Ms: bk.latencyP50Ms,
            latencyP95Ms: bk.latencyP95Ms,
            latencyP99Ms: bk.latencyP99Ms,
            quotaRemainingPct: b?.remainingPct ?? null,
            sharePct: bk.sharePct,
          });
        }
      } else {
        const grandTokens = Math.max(
          1,
          payload.slotRollups.reduce((s, r) => s + r.mine24h.totalTokens, 0),
        );
        for (const s of payload.slotRollups) {
          const b = payload.quotaBuckets.find(
            (qb) => qb.bucketKey === s.bucketKey || qb.bucketKey === s.slotId,
          );
          const m = payload.models.find((cm) => cm.slotId === s.slotId);
          const regime = resolveQuotaRegime(m, b, s.guardrailBounds);
          const facets = {
            pool: s.slotId,
            slot: s.slotId,
            bucket: s.bucketKey,
            endpoint: s.endpoint,
            provider: s.provider,
            regime,
            agent: s.activeAgents,
            model: s.variantBreakdown.map((v) => v.model),
          };
          if (!matchItem(facets, `${s.slotId} ${s.label} ${s.endpoint} ${regime}`)) continue;
          const c = this.state.tw === '1h' || this.state.tw === '15m' ? s.mine1h : s.mine24h;
          const lat = payload.perSlotLatency[s.slotId];
          rows.push({
            key: s.slotId,
            entity: s.label || s.slotId,
            sublabel: s.endpoint || s.provider,
            regime,
            requests: c.reqs,
            rpm: c.rpm,
            totalTokens: c.totalTokens,
            uncachedIn: c.uncachedInputTokens,
            cachedIn: c.tokensCached,
            outputTokens: c.tokensOut,
            thoughtTokens: c.tokensThought,
            cacheHitPct: c.cacheHitPct,
            errors429: c.errors429,
            latencyP50Ms: lat?.latencyP50Ms ?? null,
            latencyP95Ms: lat?.latencyP95Ms ?? null,
            latencyP99Ms: lat?.latencyP99Ms ?? null,
            quotaRemainingPct: b?.remainingPct ?? null,
            sharePct: (c.totalTokens / grandTokens) * 100,
          });
        }
      }
    } else if (g === 'endpoint') {
      const epEntries = Object.values(payload.perEndpoint);
      if (epEntries.length > 0) {
        for (const ep of epEntries) {
          const r = payload.endpointRollups.find((x) => x.endpoint === ep.key);
          const facets = {
            endpoint: ep.key,
            provider: r?.provider || '',
            agent: r?.activeAgents || [],
            model: r?.models || [],
          };
          if (!matchItem(facets, `${ep.key} ${facets.provider} ${facets.model.join(' ')}`)) continue;
          rows.push({
            key: ep.key,
            entity: ep.key,
            sublabel: r?.provider || r?.surface || '—',
            regime: '—',
            requests: ep.requests,
            rpm: ep.rpm,
            totalTokens: ep.totalTokens,
            uncachedIn: ep.uncachedInputTokens,
            cachedIn: ep.tokensCached,
            outputTokens: ep.tokensOut,
            thoughtTokens: ep.tokensThought,
            cacheHitPct: ep.tokensIn > 0 ? (ep.tokensCached / ep.tokensIn) * 100 : null,
            errors429: ep.errors429,
            latencyP50Ms: ep.latencyP50Ms,
            latencyP95Ms: ep.latencyP95Ms,
            latencyP99Ms: ep.latencyP99Ms,
            sharePct: ep.sharePct,
          });
        }
      } else {
        const grandTokens = Math.max(
          1,
          payload.endpointRollups.reduce((s, e) => s + e.mine24h.totalTokens, 0),
        );
        for (const e of payload.endpointRollups) {
          const facets = {
            endpoint: e.endpoint,
            provider: e.provider,
            agent: e.activeAgents,
            model: e.models,
          };
          if (!matchItem(facets, `${e.endpoint} ${e.provider} ${e.models.join(' ')}`)) continue;
          const c = this.state.tw === '1h' || this.state.tw === '15m' ? e.mine1h : e.mine24h;
          rows.push({
            key: e.endpoint,
            entity: e.endpoint,
            sublabel: e.provider || e.surface,
            regime: '—',
            requests: c.reqs,
            rpm: c.rpm,
            totalTokens: c.totalTokens,
            uncachedIn: c.uncachedInputTokens,
            cachedIn: c.tokensCached,
            outputTokens: c.tokensOut,
            thoughtTokens: c.tokensThought,
            cacheHitPct: c.cacheHitPct,
            errors429: c.errors429,
            latencyP50Ms: null,
            latencyP95Ms: null,
            latencyP99Ms: null,
            sharePct: (c.totalTokens / grandTokens) * 100,
          });
        }
      }
    } else if (g === 'token_type') {
      const totals = payload.traceBuckets.reduce(
        (acc, pt) => {
          acc.uncached += pt.uncachedInputTokens;
          acc.cached += pt.tokensCached;
          acc.out += pt.tokensOut;
          acc.thought += pt.tokensThought;
          acc.reqs += pt.requests;
          return acc;
        },
        { uncached: 0, cached: 0, out: 0, thought: 0, reqs: 0 },
      );
      const grand = Math.max(1, totals.uncached + totals.cached + totals.out + totals.thought);
      const types: Array<{ key: string; label: string; tok: number }> = [
        { key: 'uncached', label: 'Uncached Input', tok: totals.uncached },
        { key: 'cached', label: 'Cached Input', tok: totals.cached },
        { key: 'output', label: 'Output', tok: totals.out },
        { key: 'thought', label: 'Thought / Reasoning', tok: totals.thought },
      ];
      for (const t of types) {
        rows.push({
          key: t.key,
          entity: t.label,
          sublabel: 'Token bucket',
          regime: '—',
          requests: totals.reqs,
          rpm: totals.reqs / Math.max(1, payload.effectiveWindowMins),
          totalTokens: t.tok,
          uncachedIn: t.key === 'uncached' ? t.tok : 0,
          cachedIn: t.key === 'cached' ? t.tok : 0,
          outputTokens: t.key === 'output' ? t.tok : 0,
          thoughtTokens: t.key === 'thought' ? t.tok : 0,
          cacheHitPct: null,
          errors429: 0,
          latencyP50Ms: null,
          latencyP95Ms: null,
          latencyP99Ms: null,
          sharePct: (t.tok / grand) * 100,
        });
      }
    } else if (g === 'mine_vs_all') {
      for (const s of payload.slotRollups) {
        const facets = {
          pool: s.slotId,
          endpoint: s.endpoint,
          provider: s.provider,
          agent: s.activeAgents,
        };
        if (!matchItem(facets, `${s.slotId} ${s.label} ${s.endpoint}`)) continue;
        const lat = payload.perSlotLatency[s.slotId];
        rows.push({
          key: s.slotId,
          entity: `${s.label} (Mine vs All 1h)`,
          sublabel:
            s.allUsers1hRpm != null
              ? `Mine ${s.mine1h.rpm.toFixed(1)} RPM · All ${s.allUsers1hRpm.toFixed(1)} RPM`
              : `Mine ${s.mine1h.rpm.toFixed(1)} RPM`,
          regime: s.guardrailBounds ? 'shared_guardrail' : 'pool',
          requests: s.mine1h.reqs,
          rpm: s.mine1h.rpm,
          totalTokens: s.mine1h.totalTokens,
          uncachedIn: s.mine1h.uncachedInputTokens,
          cachedIn: s.mine1h.tokensCached,
          outputTokens: s.mine1h.tokensOut,
          thoughtTokens: s.mine1h.tokensThought,
          cacheHitPct: s.mine1h.cacheHitPct,
          errors429: s.mine1h.errors429,
          latencyP50Ms: lat?.latencyP50Ms ?? null,
          latencyP95Ms: lat?.latencyP95Ms ?? null,
          latencyP99Ms: lat?.latencyP99Ms ?? null,
          sharePct:
            s.allUsers1hRpm && s.allUsers1hRpm > 0
              ? (s.mine1h.rpm / s.allUsers1hRpm) * 100
              : 0,
        });
      }
    } else {
      // 'model' or 'total'
      for (const r of payload.perModel) {
        const m = payload.models.find((cm) => cm.id === r.model);
        const s = payload.slotRollups.find(
          (sr) =>
            sr.slotId === m?.slotId ||
            sr.variants.includes(r.model) ||
            sr.variantBreakdown.some((vb) => vb.model === r.model),
        );
        const b = m ? payload.quotaBuckets.find((qb) => qb.bucketKey === m.bucketKey) : null;
        const regime = resolveQuotaRegime(m, b, b?.guardrailBounds ?? s?.guardrailBounds);
        const facets = {
          model: r.model,
          provider: m?.provider || '',
          pool: m?.bucketKey || m?.slotId || '',
          endpoint: m?.endpoint || '',
          regime,
          agent: m?.activeAgents || [],
        };
        if (!matchItem(facets, `${r.model} ${facets.provider} ${facets.pool}`)) continue;
        rows.push({
          key: r.model,
          entity: r.model,
          sublabel: m?.provider || m?.slotId || '—',
          regime,
          requests: r.requests,
          rpm: r.rpm,
          totalTokens: r.totalTokens,
          uncachedIn: r.uncachedInputTokens,
          cachedIn: r.tokensCached,
          outputTokens: r.tokensOut,
          thoughtTokens: r.tokensThought,
          cacheHitPct: r.tokensIn > 0 ? (r.tokensCached / r.tokensIn) * 100 : null,
          errors429: r.errors429,
          latencyP50Ms: r.latencyP50Ms,
          latencyP95Ms: r.latencyP95Ms,
          latencyP99Ms: r.latencyP99Ms,
          quotaRemainingPct: b?.remainingPct ?? null,
          sharePct: r.sharePct,
        });
      }
    }

    return rows.sort(
      (a, b) =>
        metricFromBreakdown(b, this.state.metric, effectiveWindowSecs) -
        metricFromBreakdown(a, this.state.metric, effectiveWindowSecs),
    );
  }

  private buildExploreSeries(
    payload: QuotaHistoryPayload,
    rows: readonly BreakdownTableRow[],
    rowColors: ReadonlyMap<string, string>,
  ): TimeseriesSeries[] {
    const trace = payload.traceBuckets;
    const stepSec = Math.max(1, Math.round(payload.stepMs / 1000));
    const metric = this.state.metric;
    const g = this.state.groupBy;
    const focusKey = this.state.focus.trim();

    if (g === 'token_type') {
      const divUnit = metric === 'tok_per_s' ? stepSec : Math.max(1 / 60, stepSec / 60);
      const tokenSpecs: Array<{
        key: string;
        label: string;
        color: string;
        pick: (p: TraceBucketPoint) => number;
      }> = [
        {
          key: 'uncached',
          label: 'Uncached Input',
          color: rowColors.get('uncached') || SERIES_PALETTE[0],
          pick: (p) => p.uncachedInputTokens / divUnit,
        },
        {
          key: 'cached',
          label: 'Cached Input',
          color: rowColors.get('cached') || SERIES_PALETTE[1],
          pick: (p) => p.tokensCached / divUnit,
        },
        {
          key: 'output',
          label: 'Output',
          color: rowColors.get('output') || SERIES_PALETTE[2],
          pick: (p) => p.tokensOut / divUnit,
        },
        {
          key: 'thought',
          label: 'Thought',
          color: rowColors.get('thought') || SERIES_PALETTE[3],
          pick: (p) => p.tokensThought / divUnit,
        },
      ];
      const activeSpecs = focusKey
        ? tokenSpecs.filter((s) => s.key === focusKey)
        : tokenSpecs;
      return activeSpecs.map((spec) => ({
        key: spec.key,
        label: spec.label,
        color: spec.color,
        hidden: focusKey ? false : this.state.hiddenSeries.has(spec.key),
        fillArea: true,
        fillOpacity: focusKey ? 0.14 : 0.08,
        points: trace.map((pt) => ({ tsMs: pt.tsMs, value: spec.pick(pt) })),
      }));
    }

    if (g === 'pool' && metric === 'quota_remaining_pct' && payload.samples.length > 0) {
      const byBucket = new Map<string, QuotaSampleItem[]>();
      for (const s of payload.samples) {
        if (!s.bucketKey || s.remainingPct == null) continue;
        if (focusKey && s.bucketKey !== focusKey) continue;
        const arr = byBucket.get(s.bucketKey) || [];
        arr.push(s);
        byBucket.set(s.bucketKey, arr);
      }
      const orderedKeys = focusKey
        ? [focusKey].filter((k) => byBucket.has(k))
        : rows
            .map((r) => r.key)
            .filter((k) => byBucket.has(k))
            .concat(Array.from(byBucket.keys()).filter((k) => !rows.some((r) => r.key === k)))
            .slice(0, 8);
      return orderedKeys.map((k, idx) => ({
        key: k,
        label: k,
        color: rowColors.get(k) || SERIES_PALETTE[idx % 8],
        hidden: this.state.hiddenSeries.has(k),
        points: (byBucket.get(k) || [])
          .slice()
          .sort((a, b) => a.tsMs - b.tsMs)
          .map((p) => ({ tsMs: p.tsMs, value: p.remainingPct })),
      }));
    }

    const expectedApiGroup = apiGroupByForState(this.state);
    const useGrouped =
      g === 'model' ||
      g === 'agent' ||
      g === 'source' ||
      g === 'pool' ||
      g === 'endpoint' ||
      g === 'mine_vs_all' ||
      (g === 'total' && Boolean(focusKey));
    if (useGrouped && payload.groupedBy === expectedApiGroup) {
      const gsMap = new Map<string, GroupedSeriesItem>();
      let serverOthers: GroupedSeriesItem | undefined;
      for (const gs of payload.groupedSeries) {
        if (gs.isOthers) serverOthers = gs;
        else gsMap.set(gs.key, gs);
      }

      const emptyBucketVal = (): number | null =>
        isAdditiveMetric(metric) || metric === 'error_429_pct' ? 0 : null;

      const buildSeriesFromItem = (
        key: string,
        label: string,
        color: string,
        item: GroupedSeriesItem | undefined,
        fillArea: boolean,
        forceVisible = false,
      ): TimeseriesSeries => {
        const ptMap = new Map<number, TraceBucketPoint>();
        for (const pt of item?.points || []) {
          ptMap.set(pt.tsMs, pt);
        }
        const gridTs = trace.length > 0 ? trace.map((p) => p.tsMs) : (item?.points || []).map((p) => p.tsMs);
        return {
          key,
          label,
          color,
          hidden: forceVisible ? false : this.state.hiddenSeries.has(key),
          fillArea,
          fillOpacity: fillArea ? 0.14 : undefined,
          points: gridTs.map((tsMs) => {
            const pt = ptMap.get(tsMs);
            return {
              tsMs,
              value: pt ? metricValueFromPoint(pt, metric, stepSec) : emptyBucketVal(),
            };
          }),
        };
      };

      // Focused single-entity view: plot ONLY the focused entity's authentic series (NEVER grand-total traceBuckets).
      if (focusKey) {
        const focusedRow = rows.find((r) => r.key === focusKey);
        const gs = gsMap.get(focusKey);
        return [
          buildSeriesFromItem(
            focusKey,
            focusedRow?.entity || gs?.label || focusKey,
            rowColors.get(focusKey) || SERIES_PALETTE[0],
            gs,
            true,
            true,
          ),
        ];
      }

      // Multi-entity view: follow exact Breakdown row order & colors (top 8 + optional Others for additive metrics).
      const topRows = rows.slice(0, 8);
      const out: TimeseriesSeries[] = topRows.map((r, idx) =>
        buildSeriesFromItem(
          r.key,
          r.entity,
          rowColors.get(r.key) || SERIES_PALETTE[idx % 8],
          gsMap.get(r.key),
          false,
        ),
      );

      if (rows.length > 8 && isAdditiveMetric(metric)) {
        const tailRows = rows.slice(8);
        const othersByTs = new Map<number, TraceBucketPoint>();
        const addPtToOthers = (pt: TraceBucketPoint): void => {
          const prev = othersByTs.get(pt.tsMs);
          if (!prev) {
            othersByTs.set(pt.tsMs, { ...pt });
          } else {
            prev.requests += pt.requests;
            prev.tokensIn += pt.tokensIn;
            prev.uncachedInputTokens += pt.uncachedInputTokens;
            prev.tokensCached += pt.tokensCached;
            prev.tokensOut += pt.tokensOut;
            prev.tokensThought += pt.tokensThought;
            prev.totalTokens += pt.totalTokens;
            prev.errors429 += pt.errors429;
          }
        };
        for (const r of tailRows) {
          const item = gsMap.get(r.key);
          if (!item) continue;
          for (const pt of item.points) addPtToOthers(pt);
        }
        const activeApiQ = apiQueryForState(this.state);
        const serverFilteredOrUnfiltered =
          !this.buildFilterAst() || payload.queryFilter === activeApiQ;
        if (serverOthers && serverFilteredOrUnfiltered) {
          for (const pt of serverOthers.points) addPtToOthers(pt);
        }
        if (othersByTs.size > 0) {
          const gridTs = trace.length > 0 ? trace.map((p) => p.tsMs) : Array.from(othersByTs.keys()).sort((a, b) => a - b);
          out.push({
            key: 'Others',
            label: `Others (${tailRows.length})`,
            color: 'var(--muted)',
            hidden: this.state.hiddenSeries.has('Others'),
            points: gridTs.map((tsMs) => {
              const agg = othersByTs.get(tsMs);
              return {
                tsMs,
                value: agg ? metricValueFromPoint(agg, metric, stepSec) : emptyBucketVal(),
              };
            }),
          });
        }
      }
      return out;
    }

    // Total / Mine-vs-All fallback (never used for focused model/agent/pool/endpoint).
    if (metric === 'quota_remaining_pct') {
      const byBucket = new Map<string, QuotaSampleItem[]>();
      for (const s of payload.samples) {
        if (!s.bucketKey || s.remainingPct == null) continue;
        if (focusKey && s.bucketKey !== focusKey) continue;
        const arr = byBucket.get(s.bucketKey) || [];
        arr.push(s);
        byBucket.set(s.bucketKey, arr);
      }
      return Array.from(byBucket.entries())
        .slice(0, 8)
        .map(([k, pts], idx) => ({
          key: k,
          label: k,
          color: SERIES_PALETTE[idx % 8],
          hidden: this.state.hiddenSeries.has(k),
          points: pts
            .slice()
            .sort((a, b) => a.tsMs - b.tsMs)
            .map((p) => ({ tsMs: p.tsMs, value: p.remainingPct })),
        }));
    }

    return [
      {
        key: 'total',
        label: METRIC_META[metric].label,
        color: SERIES_PALETTE[0],
        hidden: this.state.hiddenSeries.has('total'),
        fillArea: true,
        fillOpacity: 0.12,
        points: trace.map((pt) => ({
          tsMs: pt.tsMs,
          value: metricValueFromPoint(pt, metric, stepSec),
        })),
      },
    ];
  }

  private renderAtAGlanceStrip(payload: QuotaHistoryPayload): HTMLElement {
    const grid = document.createElement('div');
    grid.className = 'uq-glance-grid';
    grid.dataset.usageGlance = '1';

    // 1. "How much am I using?"
    const totals = payload.traceBuckets.reduce(
      (acc, pt) => {
        acc.requests += pt.requests;
        acc.tokensIn += pt.tokensIn;
        acc.tokensCached += pt.tokensCached;
        acc.tokensOut += pt.tokensOut;
        acc.totalTokens += pt.tokensIn + pt.tokensOut;
        acc.errors429 += pt.errors429;
        return acc;
      },
      { requests: 0, tokensIn: 0, tokensCached: 0, tokensOut: 0, totalTokens: 0, errors429: 0 },
    );
    const winMins = Math.max(
      1,
      payload.effectiveWindowMins ||
        Math.max(1, (payload.untilMs - payload.sinceMs) / 60_000) ||
        1440,
    );
    const rpm = totals.requests / winMins;
    const uncachedTok = Math.max(0, totals.totalTokens - totals.tokensCached);
    const cachePct =
      totals.tokensIn > 0 ? Math.min(100, (totals.tokensCached / totals.tokensIn) * 100) : null;

    const usageCard = document.createElement('div');
    usageCard.className = 'uq-glance-card';
    usageCard.dataset.glanceCard = 'usage';
    const uK = document.createElement('div');
    uK.className = 'uq-glance-k';
    uK.textContent = `My Usage (${this.state.tw})`;
    const uV = document.createElement('div');
    uV.className = 'uq-glance-v';
    uV.textContent = `${this.host.fmtCompact(totals.requests)} reqs · ${this.host.fmtCompact(totals.totalTokens)} tok`;
    const uSub = document.createElement('div');
    uSub.className = 'uq-glance-sub';
    const uParts: string[] = [`${rpm >= 10 ? rpm.toFixed(0) : rpm.toFixed(1)} req/min`];
    if (cachePct != null && totals.tokensCached > 0) {
      uParts.push(`${cachePct.toFixed(0)}% cached (${this.host.fmtCompact(uncachedTok)} uncached)`);
    } else if (totals.totalTokens > 0) {
      uParts.push(`${this.host.fmtCompact(totals.totalTokens / winMins)} tok/min`);
    }
    const activeSrcLabels = Object.values(payload.perSource || {})
      .filter((r) => r.requests > 0 || r.totalTokens > 0)
      .sort((a, b) => b.requests - a.requests || b.totalTokens - a.totalTokens || a.key.localeCompare(b.key))
      .map((r) => formatSourceLabel(r.key));
    if (activeSrcLabels.length > 1) {
      uParts.push(`${activeSrcLabels.slice(0, 4).join(' + ')} totaled`);
    }
    if (totals.errors429 > 0) {
      uParts.push(`${totals.errors429} 429s`);
    }
    uSub.textContent = totals.requests > 0 ? uParts.join(' · ') : 'No local requests recorded in window';
    usageCard.append(uK, uV, uSub);

    // 2. "What are the limits & how close am I?"
    let tightestBucket: {
      key: string;
      label: string;
      remPct: number;
      burn: number | null;
      resetMs: number | null;
    } | null = null;
    for (const b of payload.quotaBuckets) {
      const rem =
        b.remainingPct ?? (b.remainingFraction != null ? b.remainingFraction * 100 : null);
      if (rem == null) continue;
      if (!tightestBucket || rem < tightestBucket.remPct) {
        const parts = b.bucketKey.split(':').map((p) => p.trim()).filter(Boolean);
        const surf = parts.length >= 3 ? parts[1] : '';
        const base = (b.label || b.bucketKey).trim();
        const lbl = surf && !base.toLowerCase().includes(surf.toLowerCase()) ? `${base} · ${surf}` : base;
        tightestBucket = {
          key: b.bucketKey,
          label: lbl,
          remPct: rem,
          burn: b.burnPctPerHr,
          resetMs: b.resetTimeMs,
        };
      }
    }
    const limitCard = document.createElement('div');
    limitCard.className = `uq-glance-card${tightestBucket ? ' is-clickable' : ''}`;
    limitCard.dataset.glanceCard = 'limit';
    const lK = document.createElement('div');
    lK.className = 'uq-glance-k';
    lK.textContent = 'Closest Limit';
    const lV = document.createElement('div');
    const lSub = document.createElement('div');
    lSub.className = 'uq-glance-sub';
    if (tightestBucket) {
      const tone =
        tightestBucket.remPct <= 15
          ? ' is-bad'
          : tightestBucket.remPct <= 35
            ? ' is-warn'
            : ' is-ok';
      lV.className = `uq-glance-v${tone}`;
      lV.textContent = `${tightestBucket.remPct.toFixed(0)}% left`;
      const lBits = [tightestBucket.label];
      if (tightestBucket.burn != null && tightestBucket.burn > 0.05) {
        lBits.push(`${tightestBucket.burn.toFixed(1)}%/hr`);
      }
      if (tightestBucket.resetMs) {
        const rt = formatPtTime(tightestBucket.resetMs);
        if (rt) lBits.push(`Reset ${rt}`);
      }
      lSub.textContent = lBits.join(' · ');
      const focusKey = tightestBucket.key;
      limitCard.addEventListener('click', () => {
        this.updateState({ mode: 'pools', focus: focusKey });
      });
    } else {
      lV.className = 'uq-glance-v is-ok';
      lV.textContent = 'Unmetered';
      lSub.textContent = 'No windowed quota pool cap active in Store';
    }
    limitCard.append(lK, lV, lSub);

    // 3. "Am I hitting guardrails or throttles?" (strictly live Danger Model severity)
    const guardrailSlots = payload.slotRollups.filter((s) => s.guardrailBounds != null);
    const verdictRank = (v: string): number =>
      v === 'TRIPPED' ? 3 : v === 'SLOT OVERLOADED' ? 2 : v === 'WATCH' ? 1 : 0;
    let worstSlot: {
      slotId: string;
      label: string;
      live: number;
      peak: number;
      verdict: string;
      rank: number;
      dangerLabel: string;
      dangerTone: 'ok' | 'warn' | 'bad' | 'info';
    } | null = null;
    for (const s of guardrailSlots) {
      if (!s.guardrailBounds) continue;
      const gs = computeGuardrailSummary(s.guardrailBounds);
      const rank = verdictRank(gs.verdict);
      const dInfo = dangerStateInfo(gs);
      const better =
        !worstSlot ||
        rank > worstSlot.rank ||
        (rank === worstSlot.rank &&
          (gs.liveProximity > worstSlot.live ||
            (gs.liveProximity === worstSlot.live && gs.peakProximity > worstSlot.peak)));
      if (better) {
        worstSlot = {
          slotId: s.slotId,
          label: s.label || s.slotId,
          live: gs.liveProximity,
          peak: gs.peakProximity,
          verdict: gs.verdict,
          rank,
          dangerLabel: dInfo.label,
          dangerTone: dInfo.tone,
        };
      }
    }
    const healthCard = document.createElement('div');
    healthCard.className = `uq-glance-card${worstSlot ? ' is-clickable' : ''}`;
    healthCard.dataset.glanceCard = 'health';
    const hK = document.createElement('div');
    hK.className = 'uq-glance-k';
    hK.textContent = 'Guardrails & Throttles';
    const hV = document.createElement('div');
    const hSub = document.createElement('div');
    hSub.className = 'uq-glance-sub';
    if (worstSlot && worstSlot.verdict === 'TRIPPED') {
      hV.className = 'uq-glance-v is-bad';
      hV.textContent = worstSlot.dangerLabel;
      hSub.textContent = `${worstSlot.label} hit cap · 24h peak ${(worstSlot.peak * 100).toFixed(0)}% of limit`;
    } else if (worstSlot && worstSlot.verdict === 'SLOT OVERLOADED') {
      hV.className = 'uq-glance-v is-warn';
      hV.textContent = worstSlot.dangerLabel;
      hSub.textContent = `${worstSlot.label} pool errors · 24h peak ${(worstSlot.peak * 100).toFixed(0)}% of limit`;
    } else if (totals.errors429 > 0) {
      const ratePct = totals.requests > 0 ? (totals.errors429 / totals.requests) * 100 : 0;
      hV.className = `uq-glance-v${ratePct >= 2 ? ' is-bad' : ' is-warn'}`;
      hV.textContent = `${totals.errors429} throttled (429)`;
      hSub.textContent = worstSlot
        ? `${ratePct.toFixed(2)}% of reqs · ${guardrailSlots.length} shared slots (24h peak ${(worstSlot.peak * 100).toFixed(0)}% of limit)`
        : `${ratePct.toFixed(2)}% of requests in ${this.state.tw}`;
    } else if (worstSlot) {
      const toneClass = worstSlot.dangerTone === 'bad' ? ' is-bad' : worstSlot.dangerTone === 'warn' ? ' is-warn' : ' is-ok';
      hV.className = `uq-glance-v${toneClass}`;
      hV.textContent = worstSlot.verdict === 'WATCH' ? 'Approaching limit' : 'Normal';
      hSub.textContent =
        worstSlot.verdict === 'WATCH'
          ? `Now ${(worstSlot.live * 100).toFixed(0)}% of limit · ${guardrailSlots.length} shared slots (24h peak ${(worstSlot.peak * 100).toFixed(0)}%)`
          : `0 throttles · ${guardrailSlots.length} shared slots (24h peak ${(worstSlot.peak * 100).toFixed(0)}% of limit)`;
    } else {
      hV.className = 'uq-glance-v is-ok';
      hV.textContent = 'Normal';
      hSub.textContent = `0 rate-limit 429s in ${this.state.tw}`;
    }
    if (worstSlot) {
      const slotId = worstSlot.slotId;
      healthCard.addEventListener('click', () => {
        this.updateState({ mode: 'slots', focus: slotId });
      });
    }
    healthCard.append(hK, hV, hSub);

    grid.append(usageCard, limitCard, healthCard);
    return grid;
  }

  private renderExploreView(payload: QuotaHistoryPayload): HTMLElement {
    const wrap = document.createElement('div');
    wrap.className = 'uq-stack';
    wrap.dataset.usageMode = 'explore';

    wrap.appendChild(this.renderAtAGlanceStrip(payload));

    const meta = METRIC_META[this.state.metric];
    const controls = document.createElement('div');
    controls.className = 'uq-controls';

    const leftCtrls = document.createElement('div');
    leftCtrls.className = 'uq-ctrl-group';

    const metricField = createField({
      label: 'Metric',
      type: 'select',
      options: (
        Object.entries(METRIC_META) as Array<[UsageMetricId, { label: string; unit: string }]>
      ).map(([id, mInfo]) => ({ value: id, label: mInfo.label })),
      value: this.state.metric,
      onChange: (val) => {
        if (metricField.controlEl instanceof HTMLSelectElement) {
          syncSelectValue(metricField.controlEl, val);
        }
        this.updateState({ metric: val as UsageMetricId });
      },
    });
    metricField.classList.add('uq-metric-field');
    if (metricField.controlEl instanceof HTMLSelectElement) {
      metricField.controlEl.classList.add('uq-select');
      metricField.controlEl.setAttribute('aria-label', 'Usage metric');
      syncSelectValue(metricField.controlEl, this.state.metric);
    }

    leftCtrls.appendChild(metricField);

    const rightCtrls = document.createElement('div');
    rightCtrls.className = 'uq-ctrl-group';

    const focusSlot = payload.slotRollups.find(
      (s) =>
        s.slotId === this.state.focus ||
        (s.guardrailBounds != null &&
          (this.state.query.includes(s.slotId) || this.state.focus === s.bucketKey)),
    );
    if (this.state.focus) {
      rightCtrls.appendChild(
        createButton({
          label: 'Clear focus',
          variant: 'ghost',
          size: 'sm',
          onClick: () => this.updateState({ focus: '' }),
        }),
      );
    }
    if (focusSlot?.guardrailBounds) {
      rightCtrls.appendChild(
        createButton({
          label: 'Overlay Quota / Guardrail →',
          variant: 'tonal',
          size: 'sm',
          onClick: () =>
            this.updateState({ mode: 'slots', focus: focusSlot.slotId }),
        }),
      );
    }

    controls.append(leftCtrls, rightCtrls);
    wrap.appendChild(controls);

    const rows = this.buildBreakdownRows(payload);
    this.filterBarEl?.setResultCount(rows.length);

    const rowColors = new Map<string, string>();
    rows.forEach((r, idx) => {
      if (idx < 8 || r.key === this.state.focus) {
        rowColors.set(r.key, SERIES_PALETTE[idx % 8]);
      }
    });

    const series = this.buildExploreSeries(payload, rows, rowColors);
    const plottedKeys = new Set(series.map((s) => s.key));

    const isTokenBreakdown =
      this.state.groupBy === 'token_type' && this.state.metric !== 'tok_per_s';
    const chartUnit = isTokenBreakdown ? 'tok' : meta.unit;
    const chartIsPct = isTokenBreakdown ? false : meta.isPct;
    const stepLabel = fmtStepLabel(payload.stepMs);
    const showCadenceUnit =
      isTokenBreakdown || isPerBucketCountMetric(this.state.metric);
    const chartUnitDisplay = showCadenceUnit ? `${chartUnit}/min` : chartUnit;

    const visibleSeries = series.filter((s) => !s.hidden);
    const legendIsolatedKey =
      !this.state.focus &&
      this.state.hiddenSeries.size > 0 &&
      visibleSeries.length === 1 &&
      visibleSeries[0].key !== 'Others' &&
      visibleSeries[0].key !== 'total'
        ? visibleSeries[0].key
        : '';
    const activeSummaryKey = this.state.focus || legendIsolatedKey;

    const chartCard = document.createElement('div');
    chartCard.className = 'uq-card uq-chart-card';
    const chartHdr = document.createElement('div');
    chartHdr.className = 'uq-card-hdr';
    const titleWrap = document.createElement('div');
    titleWrap.className = 'uq-ctrl-group';
    const chartTitle = document.createElement('strong');
    chartTitle.textContent = `${isTokenBreakdown ? 'Token Breakdown' : meta.label} (${chartUnitDisplay}) · ${
      GROUP_OPTIONS.find((g) => g.id === this.state.groupBy)?.label || ''
    }`;
    titleWrap.appendChild(chartTitle);
    if (showCadenceUnit && stepLabel) {
      const binHint = document.createElement('span');
      binHint.className = 'uq-muted uq-bin-hint';
      binHint.style.fontSize = '11px';
      binHint.textContent = `${stepLabel} bins`;
      titleWrap.appendChild(binHint);
    }

    const focusedRow = activeSummaryKey
      ? rows.find((r) => r.key === activeSummaryKey)
      : undefined;
    if (focusedRow) {
      const effectiveWindowSecs = Math.max(60, payload.effectiveWindowMins * 60);
      const focusedVal = metricFromBreakdown(focusedRow, this.state.metric, effectiveWindowSecs);
      const valFmt =
        this.state.metric === 'latency_p95_ms'
          ? `${Math.round(focusedVal)}ms`
          : chartIsPct
            ? `${focusedVal.toFixed(1)}%`
            : this.state.metric === 'rpm' || this.state.metric === 'qps'
              ? focusedVal.toFixed(1)
              : this.host.fmtCompact(focusedVal);
      const focusSummary = document.createElement('span');
      focusSummary.className = 'uq-focus-summary';
      focusSummary.dataset.focusSummary = focusedRow.key;
      focusSummary.textContent = isPerBucketCountMetric(this.state.metric)
        ? `· ${focusedRow.entity}: Σ ${valFmt} in ${this.state.tw} (${this.host.fmtCompact(focusedRow.requests)} reqs · ${this.host.fmtCompact(focusedRow.totalTokens)} tok)`
        : `· ${focusedRow.entity}: ${valFmt} in ${this.state.tw} (${this.host.fmtCompact(focusedRow.requests)} reqs · ${this.host.fmtCompact(focusedRow.totalTokens)} tok)`;
      titleWrap.appendChild(focusSummary);
    }

    const legend = document.createElement('div');
    legend.className = 'uq-legend';
    for (const s of series) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = `uq-legend-pill${s.hidden ? ' is-hidden' : ''}`;
      btn.setAttribute('aria-pressed', s.hidden ? 'false' : 'true');
      const dot = document.createElement('span');
      dot.className = 'uq-dot';
      dot.style.background = s.color || 'var(--accent)';
      const txt = document.createElement('span');
      txt.textContent = s.label;
      btn.append(dot, txt);
      btn.addEventListener('click', () => {
        const nextHidden = new Set(this.state.hiddenSeries);
        if (nextHidden.has(s.key)) nextHidden.delete(s.key);
        else nextHidden.add(s.key);
        this.state.hiddenSeries = nextHidden;
        this.render();
      });
      legend.appendChild(btn);
    }
    chartHdr.append(titleWrap, legend);

    const maxVal = series
      .filter((s) => !s.hidden)
      .reduce(
        (m, s) =>
          Math.max(
            m,
            ...(s.points || []).map((p) => (typeof p.value === 'number' ? p.value : 0)),
          ),
        0,
      );

    const isSyncingGroup =
      this.loading &&
      (this.state.groupBy === 'model' ||
        this.state.groupBy === 'agent' ||
        this.state.groupBy === 'source' ||
        this.state.groupBy === 'pool' ||
        this.state.groupBy === 'endpoint' ||
        this.state.groupBy === 'mine_vs_all' ||
        (this.state.groupBy === 'total' && Boolean(this.state.focus))) &&
      payload.groupedBy !== apiGroupByForState(this.state);

    const chartYMax = chartIsPct
      ? this.state.metric === 'error_429_pct'
        ? Math.min(100, niceAxisMax(Math.max(1, maxVal * 1.15)))
        : 100
      : niceAxisMax(maxVal * 1.15);

    const chart = createTimeseriesChart({
      series: isSyncingGroup ? [] : series,
      yMode: chartIsPct ? 'percent' : 'auto',
      yUnit: chartUnitDisplay,
      yScale: 'linear',
      yMin: 0,
      yMax: chartYMax,
      yFmt: (v) =>
        chartIsPct ? `${v.toFixed(1)}%` : this.host.fmtCompact(v),
      height: 230,
      ariaLabel: `${meta.label} single-axis time-series`,
      emptyText: isSyncingGroup
        ? `Loading ${GROUP_OPTIONS.find((g) => g.id === this.state.groupBy)?.label || ''} series…`
        : `No samples recorded in the last ${this.state.tw}.`,
    });
    chartCard.append(chartHdr, chart);
    wrap.appendChild(chartCard);

    // Breakdown <imp-table>
    const tableCard = document.createElement('div');
    tableCard.className = 'uq-card uq-table-wrap';
    const tblHdr = document.createElement('div');
    tblHdr.className = 'uq-card-hdr';
    const tblTitle = document.createElement('strong');
    tblTitle.textContent = `Breakdown (${rows.length})`;
    tblHdr.appendChild(tblTitle);

    interface DisplayRow extends Record<string, unknown> {
      key: string;
      entity: string;
      swatch: string;
      requests: string;
      rpm: string;
      totalTokens: string;
      uncachedIn: string;
      cachedIn: string;
      outputTokens: string;
      thoughtTokens: string;
      cacheHitPct: string;
      errors429: number;
      latencyP95Ms: string;
      sharePct: string;
      rawRequests: number;
      rawRpm: number;
      rawTotalTokens: number;
      rawUncachedIn: number;
      rawCachedIn: number;
      rawOutputTokens: number;
      rawThoughtTokens: number;
      rawCacheHitPct: number | null;
      rawLatencyP95Ms: number | null;
      rawSharePct: number;
    }
    const displayRows: DisplayRow[] = rows.map((r) => ({
      key: r.key,
      entity: r.entity,
      swatch: plottedKeys.has(r.key) ? (rowColors.get(r.key) || '') : '',
      requests: this.host.fmtCompact(r.requests),
      rpm: r.rpm.toFixed(1),
      totalTokens: this.host.fmtCompact(r.totalTokens),
      uncachedIn: this.host.fmtCompact(r.uncachedIn),
      cachedIn: this.host.fmtCompact(r.cachedIn),
      outputTokens: this.host.fmtCompact(r.outputTokens),
      thoughtTokens: this.host.fmtCompact(r.thoughtTokens),
      cacheHitPct: r.cacheHitPct != null ? `${r.cacheHitPct.toFixed(1)}%` : '—',
      errors429: r.errors429,
      latencyP95Ms: r.latencyP95Ms != null ? `${Math.round(r.latencyP95Ms)}ms` : '—',
      sharePct: `${r.sharePct.toFixed(1)}%`,
      rawRequests: r.requests,
      rawRpm: r.rpm,
      rawTotalTokens: r.totalTokens,
      rawUncachedIn: r.uncachedIn,
      rawCachedIn: r.cachedIn,
      rawOutputTokens: r.outputTokens,
      rawThoughtTokens: r.thoughtTokens,
      rawCacheHitPct: r.cacheHitPct,
      rawLatencyP95Ms: r.latencyP95Ms,
      rawSharePct: r.sharePct,
    }));
    const cols: TableColumn<DisplayRow>[] = [
      {
        key: 'entity',
        label: 'Entity',
        sortable: true,
        value: (r) => r.entity,
        render: (r) => {
          if (!r.swatch) {
            const plain = document.createElement('span');
            plain.textContent = r.entity;
            plain.title = r.entity;
            return plain;
          }
          const span = document.createElement('span');
          span.className = 'uq-entity-cell';
          span.title = r.entity;
          const dot = document.createElement('span');
          dot.className = 'uq-dot';
          dot.style.background = r.swatch;
          const lbl = document.createElement('span');
          lbl.textContent = r.entity;
          span.append(dot, lbl);
          return span;
        },
      },
      { key: 'requests', label: 'Reqs', numeric: true, sortable: true, value: (r) => r.rawRequests, render: (r) => r.requests },
      { key: 'rpm', label: 'RPM', numeric: true, sortable: true, value: (r) => r.rawRpm, render: (r) => r.rpm },
      { key: 'totalTokens', label: 'Tokens', numeric: true, sortable: true, value: (r) => r.rawTotalTokens, render: (r) => r.totalTokens },
      { key: 'uncachedIn', label: 'Uncached In', numeric: true, sortable: true, value: (r) => r.rawUncachedIn, render: (r) => r.uncachedIn },
      { key: 'cachedIn', label: 'Cached In', numeric: true, sortable: true, value: (r) => r.rawCachedIn, render: (r) => r.cachedIn },
      { key: 'outputTokens', label: 'Output', numeric: true, sortable: true, value: (r) => r.rawOutputTokens, render: (r) => r.outputTokens },
      { key: 'thoughtTokens', label: 'Thought', numeric: true, sortable: true, value: (r) => r.rawThoughtTokens, render: (r) => r.thoughtTokens },
      { key: 'cacheHitPct', label: 'Cache Hit', numeric: true, sortable: true, value: (r) => r.rawCacheHitPct, render: (r) => r.cacheHitPct },
      { key: 'errors429', label: '429s', numeric: true, sortable: true, value: (r) => r.errors429, render: (r) => r.errors429 },
      { key: 'latencyP95Ms', label: 'p95', numeric: true, sortable: true, value: (r) => r.rawLatencyP95Ms, render: (r) => r.latencyP95Ms },
      { key: 'sharePct', label: 'Share', numeric: true, sortable: true, value: (r) => r.rawSharePct, render: (r) => r.sharePct },
    ];
    const hiddenByLegend = (rowKey: string): boolean => {
      if (this.state.hiddenSeries.size === 0) return false;
      if (plottedKeys.has(rowKey)) return this.state.hiddenSeries.has(rowKey);
      return this.state.hiddenSeries.has('Others');
    };
    const tbl = createTable({
      columns: cols,
      rows: displayRows,
      getKey: (r) => r.key,
      rowClass: (r) => {
        if (this.state.focus) {
          return r.key === this.state.focus ? 'is-focused' : 'is-dimmed';
        }
        if (legendIsolatedKey && r.key === legendIsolatedKey) return 'is-focused';
        if (hiddenByLegend(r.key)) return 'is-dimmed';
        return undefined;
      },
      onRowClick: (r) => {
        const clicked = String(r.key);
        this.updateState({ focus: this.state.focus === clicked ? '' : clicked });
      },
    });
    tableCard.append(tblHdr, tbl);
    wrap.appendChild(tableCard);

    return wrap;
  }

  private ensureShell(): void {
    if (this.shellEl && this.shellEl.parentElement === this.root) return;
    const shell = document.createElement('div');
    shell.className = 'uq-shell';
    shell.dataset.widget = 'usage-quota';

    const hdr = document.createElement('div');
    hdr.className = 'uq-header';

    const left = document.createElement('div');
    left.className = 'uq-header-left';
    const h2 = document.createElement('h2');
    h2.className = 'uq-title';
    h2.textContent = 'Usage & Quota';

    const tabs = createTabs({
      items: [
        { id: 'explore', label: 'Explore Usage' },
        { id: 'slots', label: 'Slot Pools & Guardrails' },
        { id: 'pools', label: 'Quota Pools' },
      ],
      activeId: this.state.mode === 'guardrails' ? 'slots' : this.state.mode,
      ariaLabel: 'Usage and quota modes',
      onSelect: (id: string) => {
        this.updateState({ mode: id as UsageExplorerMode });
      },
    });
    const slotPoolTabBtn = tabs.querySelector<HTMLElement>('[data-tab-id="slots"]');
    if (slotPoolTabBtn) {
      slotPoolTabBtn.title = 'Slot Pools & Dynamic Guardrails (shared model slots)';
    }
    const trippedBadge = createBadge('Throttled', { variant: 'state', state: 'bad' });
    trippedBadge.hidden = true;
    left.append(h2, trippedBadge, tabs);

    const right = document.createElement('div');
    right.className = 'uq-header-right';

    const twStrip = document.createElement('div');
    twStrip.className = 'uq-tw-strip';
    twStrip.setAttribute('role', 'group');
    twStrip.setAttribute('aria-label', 'Time window');
    this.twButtons.clear();
    for (const tw of TW_OPTIONS) {
      const active = this.state.tw === tw.id;
      const btnWrap = createButton({
        label: tw.label,
        variant: active ? 'tonal' : 'outlined',
        size: 'sm',
        pressed: active,
        className: `uq-btn-pill${active ? ' is-active' : ''}`,
        onClick: () =>
          this.updateState(
            {
              tw: tw.id,
              slotPoolTelemetryWin: mapTwToSlotPoolInterval(tw.id),
            },
            { refetch: true },
          ),
      });
      const inner = btnWrap.querySelector('button');
      if (inner) inner.dataset.usageTw = tw.id;
      this.twButtons.set(tw.id, { host: btnWrap, active });
      twStrip.appendChild(btnWrap);
    }

    const refreshErrorEl = document.createElement('span');
    refreshErrorEl.className = 'uq-refresh-error';
    refreshErrorEl.dataset.usageRefreshError = '1';
    refreshErrorEl.setAttribute('role', 'status');
    refreshErrorEl.hidden = true;

    const freshnessEl = document.createElement('span');
    freshnessEl.className = 'uq-freshness-pill uq-num';
    freshnessEl.dataset.usageFreshness = '1';
    freshnessEl.textContent = '';

    const refreshBtn = createButton({
      label: '↻ Refresh',
      variant: 'outlined',
      size: 'sm',
      className: 'uq-btn-pill uq-refresh-btn',
      ariaLabel: 'Refresh live telemetry',
      title: 'Bypass cache and trigger live collector refresh',
      onClick: () => void this.forceRefresh(),
    });
    const refreshInner = refreshBtn.querySelector('button');
    if (refreshInner) {
      refreshInner.dataset.usageForceRefresh = '1';
    }

    right.append(twStrip, refreshErrorEl, freshnessEl, refreshBtn);
    hdr.append(left, right);
    this.twStripEl = twStrip;
    this.refreshErrorEl = refreshErrorEl;
    this.freshnessEl = freshnessEl;
    this.refreshBtnEl = refreshBtn;
    this.tabsEl = tabs;
    this.trippedBadgeEl = trippedBadge;
    this.lastTabCountsKey = '0|0';

    const filterBar = createFilterBar({
      query: this.state.query,
      placeholder: 'Filter (e.g. -regime:unmetered)…',
      facets: this.buildFacetDefs(),
      groupOptions: GROUP_OPTIONS,
      groupId: this.state.groupBy,
      enableOperators: true,
      enableAutocomplete: true,
      onChange: (fs) => {
        const queryChanged = fs.query !== this.state.query;
        const groupChanged =
          Boolean(fs.groupId) &&
          VALID_GROUPS.has(fs.groupId as UsageGroupBy) &&
          fs.groupId !== this.state.groupBy;
        this.state.query = fs.query;
        if (groupChanged) {
          this.state.groupBy = fs.groupId as UsageGroupBy;
          this.state.focus = '';
        }
        writeStateToUrl(this.state);
        this.renderBody();
        if (groupChanged) {
          if (this.queryReloadTimer != null) {
            clearTimeout(this.queryReloadTimer);
            this.queryReloadTimer = null;
          }
          void this.loadData(false);
        } else if (queryChanged && this.state.mode === 'explore') {
          if (this.queryReloadTimer != null) clearTimeout(this.queryReloadTimer);
          this.queryReloadTimer = setTimeout(() => {
            this.queryReloadTimer = null;
            void this.loadData(false);
          }, 160);
        }
      },
      onReset: () => {
        this.updateState({ query: '', groupBy: 'model', focus: '' });
      },
    });

    const body = document.createElement('div');
    body.className = 'uq-stack';

    shell.append(hdr, filterBar, body);
    this.shellEl = shell;
    this.headerEl = hdr;
    this.filterBarEl = filterBar;
    this.bodyEl = body;
    this.root.replaceChildren(shell);
  }

  private renderHeader(): void {
    if (!this.headerEl) return;

    const hdrSlots =
      (this.payload || this.provisionalPayload)?.slotRollups || [];
    const slotCount = selectSlotPoolsAndGuardrails(hdrSlots).length;
    const anyTripped = hdrSlots.some(
      (s) => s.guardrailBounds && computeGuardrailSummary(s.guardrailBounds).verdict === 'TRIPPED',
    );

    if (this.tabsEl) {
      const countsKey = `${slotCount}`;
      if (countsKey !== this.lastTabCountsKey) {
        this.lastTabCountsKey = countsKey;
        const slotPoolLabel = slotCount ? `Slot Pools & Guardrails (${slotCount})` : 'Slot Pools & Guardrails';
        const slotPoolLblEl = this.tabsEl.querySelector<HTMLElement>('[data-tab-id="slots"] > span');
        if (slotPoolLblEl && slotPoolLblEl.textContent !== slotPoolLabel) slotPoolLblEl.textContent = slotPoolLabel;
      }
      const targetTab = this.state.mode === 'guardrails' ? 'slots' : this.state.mode;
      if (this.lastActiveModeTab !== targetTab) {
        this.lastActiveModeTab = targetTab;
        this.tabsEl.setActive(targetTab);
      }
      const tablist = this.tabsEl.querySelector<HTMLElement>('.imp-tablist');
      const activeBtn = tablist?.querySelector<HTMLElement>('.imp-tab.is-active');
      if (tablist && activeBtn && tablist.scrollWidth > tablist.clientWidth + 1) {
        const left = activeBtn.offsetLeft;
        const right = left + activeBtn.offsetWidth;
        if (left < tablist.scrollLeft) {
          tablist.scrollLeft = Math.max(0, left - 8);
        } else if (right > tablist.scrollLeft + tablist.clientWidth) {
          tablist.scrollLeft = right - tablist.clientWidth + 8;
        }
      }
    }

    if (this.trippedBadgeEl && this.trippedBadgeEl.hidden !== !anyTripped) {
      this.trippedBadgeEl.hidden = !anyTripped;
    }
    const hideTwStrip =
      this.state.mode === 'slots' || this.state.mode === 'guardrails';
    if (this.twStripEl && this.twStripEl.hidden !== hideTwStrip) {
      this.twStripEl.hidden = hideTwStrip;
    }

    if (this.refreshErrorEl) {
      const nextErr = !this.refreshing ? this.refreshError : '';
      if (this.refreshErrorEl.textContent !== nextErr) {
        this.refreshErrorEl.textContent = nextErr;
      }
      this.refreshErrorEl.hidden = !nextErr;
    }

    if (this.freshnessEl) {
      let nextFreshTxt = '';
      let isLiveFresh = false;
      if (this.refreshing) {
        nextFreshTxt = 'Refreshing…';
      } else if (this.coldWarmupFallback && !this.payload && this.loading) {
        nextFreshTxt = 'Warming telemetry…';
      } else if (this.lastFetchedAtMs > 0) {
        const refNow = this.payload?.nowMs && this.payload.nowMs > 0 ? this.payload.nowMs : Date.now();
        const ageMs = Math.max(0, refNow - this.lastFetchedAtMs);
        nextFreshTxt = `Updated ${formatFreshnessAge(ageMs)}`;
        isLiveFresh = !this.refreshError && ageMs < 90_000;
      }
      if (this.freshnessEl.textContent !== nextFreshTxt) {
        this.freshnessEl.textContent = nextFreshTxt;
      }
      this.freshnessEl.classList.toggle('is-live', isLiveFresh);
      const showSlotPoolStatus =
        this.refreshing || (this.coldWarmupFallback && !this.payload && this.loading);
      this.freshnessEl.hidden = !nextFreshTxt || (hideTwStrip && !showSlotPoolStatus);
    }

    if (this.refreshBtnEl) {
      const wantLabel = this.refreshing ? 'Refreshing…' : '↻ Refresh';
      const inner = this.refreshBtnEl.querySelector('button');
      const curLabel = inner?.textContent || '';
      if (curLabel !== wantLabel || Boolean(inner?.disabled) !== this.refreshing) {
        this.refreshBtnEl.config = {
          ...this.refreshBtnEl.config,
          label: wantLabel,
          disabled: this.refreshing,
        };
        const updatedInner = this.refreshBtnEl.querySelector('button');
        if (updatedInner) {
          updatedInner.dataset.usageForceRefresh = '1';
          if (this.refreshing) {
            updatedInner.setAttribute('aria-busy', 'true');
          } else {
            updatedInner.removeAttribute('aria-busy');
          }
        }
      }
    }

    for (const tw of TW_OPTIONS) {
      const entry = this.twButtons.get(tw.id);
      if (!entry) continue;
      const active = this.state.tw === tw.id;
      if (entry.active !== active) {
        entry.active = active;
        entry.host.config = {
          ...entry.host.config,
          variant: active ? 'tonal' : 'outlined',
          pressed: active,
          className: `uq-btn-pill${active ? ' is-active' : ''}`,
        };
        const inner = entry.host.querySelector('button');
        if (inner) inner.dataset.usageTw = tw.id;
      }
    }
  }

  private renderLoadingSkeleton(): HTMLElement {
    const wrap = document.createElement('div');
    wrap.className = 'uq-stack';
    wrap.dataset.usageLoading = '1';
    wrap.setAttribute('aria-busy', 'true');
    wrap.setAttribute('aria-label', 'Loading usage & quota telemetry…');

    if (this.state.mode === 'explore') {
      const grid = document.createElement('div');
      grid.className = 'uq-glance-grid';
      for (const kLabel of [`My Usage (${this.state.tw})`, 'Closest Limit', 'Guardrails & Throttles']) {
        const card = document.createElement('div');
        card.className = 'uq-glance-card';
        const k = document.createElement('div');
        k.className = 'uq-glance-k';
        k.textContent = kLabel;
        const v = document.createElement('div');
        v.className = 'uq-skeleton-line is-lg';
        const sub = document.createElement('div');
        sub.className = 'uq-skeleton-line is-sm';
        card.append(k, v, sub);
        grid.appendChild(card);
      }

      const ctrls = document.createElement('div');
      ctrls.className = 'uq-controls';
      const ctrlLbl = document.createElement('span');
      ctrlLbl.className = 'uq-ctrl-lbl';
      ctrlLbl.textContent = 'Loading usage & quota telemetry…';
      ctrls.appendChild(ctrlLbl);

      const chartCard = document.createElement('div');
      chartCard.className = 'uq-card uq-chart-card';
      const chartSkel = document.createElement('div');
      chartSkel.className = 'uq-skeleton-chart';
      chartCard.appendChild(chartSkel);

      const tblCard = document.createElement('div');
      tblCard.className = 'uq-card uq-table-wrap';
      for (let i = 0; i < 4; i++) {
        const row = document.createElement('div');
        row.className = 'uq-skeleton-line';
        tblCard.appendChild(row);
      }

      wrap.append(grid, ctrls, chartCard, tblCard);
      return wrap;
    }

    const card = document.createElement('div');
    card.className = 'uq-card uq-chart-card';
    card.appendChild(
      createStateCard({
        state: 'loading',
        title: 'Loading usage & quota telemetry…',
      }),
    );
    wrap.appendChild(card);
    return wrap;
  }

  private renderBody(): void {
    if (!this.bodyEl) return;

    if (this.loadError && !this.payload) {
      this.bodyEl.replaceChildren(
        createStateCard({
          state: 'error',
          title: 'Failed to load usage telemetry',
          message: this.loadError,
          actionLabel: 'Retry',
          onAction: () => void this.loadData(true),
        }),
      );
      return;
    }

    const activePayload =
      this.payload ||
      (this.state.mode === 'slots' || this.state.mode === 'guardrails'
        ? this.provisionalPayload
        : null);

    if (!activePayload && this.loading && !this.coldWarmupFallback) {
      this.bodyEl.replaceChildren(this.renderLoadingSkeleton());
      return;
    }

    const payload =
      activePayload || normalizeQuotaHistoryPayload(undefined, undefined, this.state.tw);

    if (this.state.mode === 'slots' || this.state.mode === 'guardrails') {
      const slotPoolCallbacks: SlotPoolViewCallbacks = {
        onSelectSlot: (slotId) => this.updateState({ focus: slotId }),
        onOpenGuardrail: (slotId) => {
          this.updateState({ mode: 'slots', focus: slotId });
          const sec = this.bodyEl?.querySelector('[data-slot-pool-guardrail-section="1"]');
          if (sec && typeof sec.scrollIntoView === 'function') {
            sec.scrollIntoView({ behavior: 'smooth', block: 'start' });
          }
        },
        onForceRefresh: () => void this.forceRefresh(),
        loading: this.loading && !this.payload,
        refreshing: this.refreshing,
        lastFetchedAtMs: this.lastFetchedAtMs,
        expandedFloorSlots: this.expandedFloorSlots,
        onToggleFloorExplainer: (slotId) => {
          if (this.expandedFloorSlots.has(slotId)) {
            this.expandedFloorSlots.delete(slotId);
          } else {
            this.expandedFloorSlots.add(slotId);
          }
          this.render();
        },
        comparisonOpen: this.slotPoolComparisonOpen,
        onToggleComparisonDrawer: () => {
          this.slotPoolComparisonOpen = !this.slotPoolComparisonOpen;
          this.render();
        },
        telemetryOpen: this.slotPoolTelemetryOpen,
        onToggleTelemetryDrawer: () => {
          this.slotPoolTelemetryOpen = !this.slotPoolTelemetryOpen;
          this.render();
        },
        agentsOpen: this.slotPoolAgentsOpen,
        onToggleAgentsDrawer: () => {
          this.slotPoolAgentsOpen = !this.slotPoolAgentsOpen;
          this.render();
        },
        guardrail: {
          onSelectSlot: (slotId) => {
            const prevSec = this.bodyEl?.querySelector<HTMLElement>(
              '[data-slot-pool-guardrail-section="1"]',
            );
            const prevTop = prevSec ? prevSec.getBoundingClientRect().top : null;
            this.updateState({ focus: slotId });
            if (prevTop != null) {
              const nextSec = this.bodyEl?.querySelector<HTMLElement>(
                '[data-slot-pool-guardrail-section="1"]',
              );
              if (nextSec) {
                const delta = nextSec.getBoundingClientRect().top - prevTop;
                if (Math.abs(delta) > 1) {
                  let cur: HTMLElement | null = nextSec.parentElement;
                  while (cur && cur !== document.documentElement) {
                    const oy = getComputedStyle(cur).overflowY;
                    if (
                      (oy === 'auto' || oy === 'scroll') &&
                      cur.scrollHeight > cur.clientHeight
                    ) {
                      cur.scrollTop = Math.max(0, cur.scrollTop + delta);
                      return;
                    }
                    cur = cur.parentElement;
                  }
                  window.scrollBy(0, delta);
                }
              }
            }
          },
          onToggleHighlight: (mode) => {
            this.state.guardrailHighlight = mode;
            const livePayload = this.payload || payload;
            if (
              this.bodyEl &&
              updateSlotPoolGuardrailInPlace(this.bodyEl, livePayload, this.state, this.host, slotPoolCallbacks)
            ) {
              this.lastRenderSig = this.buildRenderSig();
              writeStateToUrl(this.state);
            } else {
              this.render();
            }
          },
          onExploreSlotUsage: (slotId) =>
            this.updateState({
              mode: 'explore',
              groupBy: 'model',
              query: slotId ? `pool:${slotId}` : '',
              focus: '',
            }),
          onSwitchAgents: (slotId) => {
            if (this.host.openAgentSwitch) void this.host.openAgentSwitch(slotId);
            else if (this.host.openModelsWindow) void this.host.openModelsWindow(slotId);
          },
        },
        telemetry: {
          onSelectWindow: (win) => {
            this.state.slotPoolTelemetryWin = win;
            if (win === '1h' || win === '6h' || win === '24h') {
              this.state.tw = win;
            }
            const livePayload = this.payload || payload;
            if (
              this.bodyEl &&
              updateSlotPoolTelemetryInPlace(this.bodyEl, livePayload, this.state, this.host, slotPoolCallbacks)
            ) {
              this.lastRenderSig = this.buildRenderSig();
              writeStateToUrl(this.state);
            } else {
              writeStateToUrl(this.state);
              this.render();
            }
          },
          onSelectLayer: (layer) => {
            this.state.slotPoolTelemetryLayer = layer;
            const livePayload = this.payload || payload;
            if (
              this.bodyEl &&
              updateSlotPoolTelemetryInPlace(this.bodyEl, livePayload, this.state, this.host, slotPoolCallbacks)
            ) {
              this.lastRenderSig = this.buildRenderSig();
              writeStateToUrl(this.state);
            } else {
              writeStateToUrl(this.state);
              this.render();
            }
          },
        },
      };
      this.bodyEl.replaceChildren(renderSlotPoolView(payload, this.state, this.host, slotPoolCallbacks));
    } else if (this.state.mode === 'pools') {
      const ast = this.buildFilterAst();
      const filterPoolsPayload = (p: QuotaHistoryPayload): { payload: QuotaHistoryPayload; count: number } => {
        if (!ast) {
          const seen = new Set(p.quotaBuckets.map((b) => b.bucketKey));
          const extraSlots = p.slotRollups.filter((s) => !seen.has(s.bucketKey) && !seen.has(s.slotId));
          return { payload: p, count: p.quotaBuckets.length + extraSlots.length };
        }
        const filteredBuckets = p.quotaBuckets.filter((b) => {
          const matchedModel = p.models.find((m) => m.bucketKey === b.bucketKey) || null;
          const matchedSlot =
            p.slotRollups.find(
              (s) =>
                s.bucketKey === b.bucketKey ||
                s.slotId === b.bucketKey ||
                (matchedModel?.slotId ? s.slotId === matchedModel.slotId : false),
            ) || null;
          const regime = resolveQuotaRegime(matchedModel, b, b.guardrailBounds || matchedSlot?.guardrailBounds || null);
          const item = {
            text: `${b.bucketKey} ${b.label} ${b.provider} ${b.scope} ${regime} ${b.topModels.join(' ')}`,
            facets: {
              pool: [b.bucketKey, b.label],
              slot: matchedSlot ? [matchedSlot.slotId, matchedSlot.label] : [],
              provider: b.provider,
              model: b.topModels,
              agent: b.activeAgents,
              regime,
            },
          };
          return evaluateFilterAst(ast, item, { text: (x) => x.text, facets: (x) => x.facets });
        });
        const filteredBucketKeys = new Set(filteredBuckets.map((b) => b.bucketKey));
        const filteredBucketSlotIds = new Set(
          filteredBuckets
            .map((b) => {
              const mm = p.models.find((m) => m.bucketKey === b.bucketKey);
              return mm?.slotId || '';
            })
            .filter(Boolean),
        );
        const filteredSlots = p.slotRollups.filter((s) => {
          if (
            filteredBucketKeys.has(s.bucketKey) ||
            filteredBucketKeys.has(s.slotId) ||
            filteredBucketSlotIds.has(s.slotId)
          ) {
            return true;
          }
          const matchedModel = p.models.find((m) => m.slotId === s.slotId) || null;
          const regime = resolveQuotaRegime(matchedModel, undefined, s.guardrailBounds || null);
          const item = {
            text: `${s.slotId} ${s.label} ${s.provider} ${s.surface} ${s.endpoint} ${regime} ${s.variants.join(' ')}`,
            facets: {
              pool: [s.bucketKey, s.slotId, s.label],
              slot: [s.slotId, s.label],
              provider: s.provider,
              endpoint: s.endpoint,
              model: s.variants,
              agent: s.activeAgents,
              regime,
            },
          };
          return evaluateFilterAst(ast, item, { text: (x) => x.text, facets: (x) => x.facets });
        });
        const seen = new Set(filteredBuckets.map((b) => b.bucketKey));
        for (const sid of filteredBucketSlotIds) seen.add(sid);
        const extraSlots = filteredSlots.filter((s) => !seen.has(s.bucketKey) && !seen.has(s.slotId));
        return {
          payload: { ...p, quotaBuckets: filteredBuckets, slotRollups: filteredSlots },
          count: filteredBuckets.length + extraSlots.length,
        };
      };
      const { payload: poolPayload, count } = filterPoolsPayload(payload);
      this.filterBarEl?.setResultCount(count);
      this.bodyEl.replaceChildren(
        renderPoolViews(poolPayload, this.state.focus, this.host, {
          onSelectPool: (key) => this.updateState({ focus: key }),
          onOpenGuardrail: (slotId) =>
            this.updateState({ mode: 'slots', focus: slotId }),
          onExplorePoolUsage: (query) =>
            this.updateState({ mode: 'explore', query, focus: '' }),
        }),
      );
    } else {
      this.bodyEl.replaceChildren(this.renderExploreView(payload));
    }
  }

  private buildRenderSig(): string {
    const st = this.state;
    const activePayload =
      this.payload ||
      (st.mode === 'slots' || st.mode === 'guardrails'
        ? this.provisionalPayload
        : null);
    const showingError = Boolean(this.loadError && !this.payload);
    const showingSkeleton = Boolean(!activePayload && this.loading && !this.coldWarmupFallback);
    const payloadKey = this.payload
      ? this.payloadVersion
      : activePayload
        ? `p:${this.provisionalVersion}`
        : -1;
    return JSON.stringify({
      showingError,
      loadError: showingError ? this.loadError : '',
      showingSkeleton,
      loading: this.loading,
      coldWarmupFallback: this.coldWarmupFallback,
      payloadKey,
      refreshing: this.refreshing,
      expandedFloor: Array.from(this.expandedFloorSlots).sort(),
      slotPoolComparisonOpen: this.slotPoolComparisonOpen,
      slotPoolTelemetryOpen: this.slotPoolTelemetryOpen,
      slotPoolAgentsOpen: this.slotPoolAgentsOpen,
      mode: st.mode,
      tw: st.tw,
      slotPoolTelemetryWin: st.slotPoolTelemetryWin || '24h',
      slotPoolTelemetryLayer: st.slotPoolTelemetryLayer || 'pool',
      groupBy: st.groupBy,
      metric: st.metric,
      query: st.query,
      focus: st.focus,
      scale: st.scale,
      guardrailHighlight: st.guardrailHighlight,
      hiddenSeries: Array.from(st.hiddenSeries).sort(),
      pendingModelRoute: st.pendingModelRoute || '',
    });
  }

  private render(): void {
    this.ensureShell();
    const nextRenderSig = this.buildRenderSig();
    if (
      this.lastRenderSig === nextRenderSig &&
      this.bodyEl &&
      this.bodyEl.childElementCount > 0
    ) {
      return;
    }
    this.lastRenderSig = nextRenderSig;
    this.renderHeader();
    if (this.filterBarEl) {
      const hideFilterBar =
        this.state.mode === 'guardrails' || this.state.mode === 'slots';
      if (this.filterBarEl.hidden !== hideFilterBar) {
        this.filterBarEl.hidden = hideFilterBar;
      }
      const nextGroupOptions = this.state.mode === 'explore' ? GROUP_OPTIONS : undefined;
      const nextFacets = this.buildFacetDefs();
      const nextFbSig = JSON.stringify({
        query: this.state.query,
        groupOptions: nextGroupOptions,
        groupId: this.state.groupBy,
        facets: nextFacets,
      });
      if (this.lastFilterBarSig !== nextFbSig) {
        this.lastFilterBarSig = nextFbSig;
        this.filterBarEl.config = {
          ...this.filterBarEl.config,
          query: this.state.query,
          groupOptions: nextGroupOptions,
          groupId: this.state.groupBy,
          facets: nextFacets,
        };
      }
    }
    this.renderBody();
  }
}

export function mountUsageQuotaExplorer(
  el: HTMLElement,
  host: UsageQuotaHostAdapter,
): () => void {
  const widget = new UsageQuotaExplorerWidget(el, host);
  widget.mount();
  return () => widget.destroy();
}
